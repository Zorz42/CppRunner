use crate::hash::stable_hash;
use crate::{Error, Limits, Result, RunResult, sys};
use log::{debug, trace};
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Names the C++ compiler to use, as a path or a program on `PATH`. If unset, the first of `g++`,
/// `c++` and `clang++` found is used.
pub const COMPILER_ENV_VAR: &str = "GCC_PATH";
pub const SCRATCH_PREFIX: &str = ".scratch-";
/// Starts the name of every program in the build folder. Unused ones are removed, so it has to be one
/// nobody gives a file of their own.
const PROGRAM_PREFIX: &str = "cpprunner-";

pub fn canonicalize(path: &Path) -> Result<PathBuf> {
    dunce::canonicalize(path).map_err(Error::io(path))
}

pub fn find_compiler(from_env: Option<&OsStr>) -> Result<PathBuf> {
    if let Some(compiler) = from_env.filter(|compiler| !compiler.is_empty()) {
        return which::which(compiler).map_err(|_not_found| Error::CompilerNotFound);
    }

    let candidates = if cfg!(windows) {
        ["g++", "mingw32-g++", "x86_64-w64-mingw32-g++", "c++"].as_slice()
    } else {
        ["g++", "c++", "clang++"].as_slice()
    };

    if let Some(path) = candidates.iter().find_map(|candidate| which::which(candidate).ok()) {
        return Ok(path);
    }

    #[cfg(windows)]
    {
        let possible_dirs = [
            "C:\\msys64\\ucrt64\\bin",
            "C:\\msys64\\mingw64\\bin",
            "C:\\msys64\\mingw32\\bin",
            "C:\\msys32\\mingw32\\bin",
            "C:\\MinGW\\bin",
            "C:\\mingw64\\bin",
            "C:\\mingw-w64\\bin",
            "C:\\ProgramData\\chocolatey\\bin",
            "C:\\Program Files\\mingw64\\bin",
        ];

        for dir in possible_dirs {
            for candidate in candidates {
                let path = PathBuf::from(dir).join(format!("{candidate}.exe"));
                if path.is_file() {
                    return Ok(path);
                }
            }
        }
    }

    Err(Error::CompilerNotFound)
}

fn has_static_libraries(compiler: &Path) -> bool {
    ["libstdc++.a", "libc.a"].iter().all(|library| {
        let found = Command::new(compiler)
            .arg(format!("-print-file-name={library}"))
            .output();
        found.is_ok_and(|output| Path::new(String::from_utf8_lossy(&output.stdout).trim()).is_absolute())
    })
}

/// On Windows the rename fails while `destination` is open, but names are content hashes, so an
/// existing `destination` is already correct.
pub fn install(scratch: &Path, destination: &Path) -> Result<()> {
    std::fs::rename(scratch, destination).or_else(|err| {
        let _ = std::fs::remove_file(scratch);
        if destination.exists() {
            Ok(())
        } else {
            Err(Error::io(destination)(err))
        }
    })
}

fn source_name(hash: u64) -> String {
    format!("{PROGRAM_PREFIX}{hash:016x}.cpp")
}

/// Whether [`source_name`] gives this name for some hash.
pub fn is_program_source(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.strip_prefix(PROGRAM_PREFIX)
        .and_then(|name| name.strip_suffix(".cpp"))
        .and_then(|hash| u64::from_str_radix(hash, 16).ok())
        .is_some_and(|hash| name == source_name(hash))
}

/// At most `max_bytes` of a compiler's output; a compiler writing more is stopped by the closed pipe.
fn read_diagnostics<R: Read>(pipe: Option<R>, max_bytes: u64) -> String {
    let mut bytes = Vec::new();
    if let Some(pipe) = pipe {
        let _ = pipe.take(max_bytes).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub struct Compiler {
    path: PathBuf,
    /// What `--version` printed, so that a compiler upgraded in place compiles programs anew.
    version: Vec<u8>,
    links_statically: OnceLock<bool>,
}

impl Compiler {
    pub fn detect() -> Result<Self> {
        Ok(Self::new(find_compiler(std::env::var_os(COMPILER_ENV_VAR).as_deref())?))
    }

    pub fn new(path: PathBuf) -> Self {
        let version = Command::new(&path)
            .arg("--version")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map(|output| output.stdout);
        debug!("Using the C++ compiler {}", path.display());
        Self {
            path,
            version: version.unwrap_or_default(),
            links_statically: OnceLock::new(),
        }
    }

    /// Where the source of the program with this [`program_hash`](Self::program_hash) is kept.
    pub fn source_path(build_folder: &Path, hash: u64) -> PathBuf {
        build_folder.join(source_name(hash))
    }

    pub fn executable_path(source: &Path) -> PathBuf {
        source.with_extension(std::env::consts::EXE_EXTENSION)
    }

    /// Compiles under `limits`, as a program runs under them, except that output past
    /// `limits.output_bytes` is cut. A compile over a limit is a [`Error::CompilerError`] naming it.
    pub fn compile(&self, source: &Path, executable: &Path, limits: Limits) -> Result<()> {
        let mut command = Command::new(&self.path);
        command.args(["-std=c++17", "-O2"]);

        #[cfg(windows)]
        command.args(["-static", "-Wl,--stack,536870912"]);

        #[cfg(target_os = "macos")]
        command.arg("-Wl,-stack_size,0x20000000");

        if cfg!(target_os = "linux") {
            let links_statically = *self.links_statically.get_or_init(|| has_static_libraries(&self.path));
            command.arg(if links_statically { "-static" } else { "-Wl,--as-needed" });
        }

        command.arg(source).arg("-o").arg(executable);
        // A compiler stopped at a limit leaves its temporary files behind, so they go next to the
        // executable, in the folder made for the compile, instead of the system's temporary folder.
        if let Some(folder) = executable.parent().filter(|folder| !folder.as_os_str().is_empty()) {
            command.env("TMPDIR", folder).env("TMP", folder).env("TEMP", folder);
        }

        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        sys::limit(&mut command, limits);
        debug!("Running command: {command:?}");
        let mut process = sys::spawn(&mut command).map_err(Error::io(&self.path))?;
        let deadline = Instant::now().checked_add(limits.wall_clock());
        let ended = &AtomicBool::new(false);
        let stdout = process.stdout.take().map(|stdout| sys::until_ended(stdout, ended));
        let stderr = process.stderr.take().map(|stderr| sys::until_ended(stderr, ended));
        let (usage, stdout, stderr) = std::thread::scope(|scope| {
            let stdout = scope.spawn(move || read_diagnostics(stdout, limits.output_bytes));
            let stderr = scope.spawn(move || read_diagnostics(stderr, limits.output_bytes));
            let usage = sys::wait(&mut process, limits, deadline).inspect_err(|_| drop(process.kill()));
            ended.store(true, Ordering::Release);
            (
                usage,
                stdout.join().unwrap_or_default(),
                stderr.join().unwrap_or_default(),
            )
        });
        let usage = usage.map_err(Error::io(&self.path))?;

        let over_limit = if usage.failure == Some(RunResult::TimedOut) || usage.cpu_time_ms > limits.effective_time_ms()
        {
            Some(format!(
                "Compiling was stopped: it took longer than the limit of {} ms.",
                limits.time_ms
            ))
        } else if let Some(limit_kb) = limits.memory_kb.filter(|&limit_kb| usage.peak_memory_kb > limit_kb) {
            Some(format!(
                "Compiling used {} kB of memory, over the limit of {limit_kb} kB.",
                usage.peak_memory_kb
            ))
        } else {
            None
        };
        match over_limit {
            Some(reason) => Err(Error::CompilerError {
                stderr: format!("{reason}\n{stderr}"),
                stdout,
            }),
            None if usage.failure.is_some() => Err(Error::CompilerError { stderr, stdout }),
            None => Ok(()),
        }
    }

    pub fn program_hash(&self, source_code: &str) -> u64 {
        stable_hash(&[
            source_code.as_bytes(),
            self.path.as_os_str().as_encoded_bytes(),
            &self.version,
            env!("CARGO_PKG_VERSION").as_bytes(),
        ])
    }

    /// Compiles in a private scratch folder and renames the results into place, so that threads and
    /// processes sharing the build folder never see half-written files. The source goes first, as an
    /// executable without one would never be removed. Gives the path of the executable.
    pub fn compile_cached(&self, build_folder: &Path, source_code: &str, limits: Limits) -> Result<PathBuf> {
        let hash = self.program_hash(source_code);
        let source = Self::source_path(build_folder, hash);
        let executable = Self::executable_path(&source);
        if !executable.exists() {
            trace!("Compiling: {}", executable.display());
            let scratch = tempfile::Builder::new()
                .prefix(SCRATCH_PREFIX)
                .tempdir_in(build_folder)
                .map_err(Error::io(build_folder))?;
            let scratch_source = scratch.path().join(source_name(hash));
            std::fs::write(&scratch_source, source_code).map_err(Error::io(&scratch_source))?;
            let scratch_executable = Self::executable_path(&scratch_source);
            let compiled = self.compile(&scratch_source, &scratch_executable, limits);
            install(&scratch_source, &source)?;
            compiled?;
            install(&scratch_executable, &executable)?;
        }
        Ok(executable)
    }
}
