use crate::cache::ResultCache;
use crate::compiler::{Compiler, is_program_source};
use crate::exec::run_executable;
use crate::lock::lock;
use crate::scratch::{SCRATCH_PREFIX, scratch_folder};
use crate::{Error, Limits, Result, RunResult, Runner};
use log::{debug, warn};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// A compiled program or scratch folder not used for this long is removed when a runner is dropped.
pub const UNUSED_FILE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How often a runner marks a program it keeps using as used, so that other runners do not remove it.
pub const MARK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a compile error is remembered. It is almost always the program's fault, but can be the
/// machine's, such as a full disk.
pub const COMPILE_ERROR_LIFETIME: Duration = Duration::from_secs(60);

/// A program's last use is the modification time of its source, as its executable cannot be
/// written to while it runs on Windows.
fn mark_used(source: &Path) {
    let marked = std::fs::File::options()
        .write(true)
        .open(source)
        .and_then(|file| file.set_modified(SystemTime::now()));
    match marked {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            debug!("{} is gone, so it was not marked as used", source.display());
        }
        Err(err) => warn!("Could not mark {} as used: {err}", source.display()),
    }
}

/// Removes a file unless it is already gone.
fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn unused_for(path: &Path) -> Option<Duration> {
    SystemTime::now()
        .duration_since(path.metadata().ok()?.modified().ok()?)
        .ok()
}

/// A program this runner compiled or is compiling. Whatever needs it first compiles it, and whatever
/// needs it meanwhile waits for that.
pub struct Program {
    hash: u64,
    source_code: Box<str>,
    compiled: Mutex<Option<Compiled>>,
}

struct Compiled {
    executable: Result<Arc<Path>>,
    limits: Limits,
    at: Instant,
}

/// The programs of a runner and the build folder they are in, which other runners may share.
pub struct Programs {
    compiler: Compiler,
    compile_limits: Mutex<Limits>,
    pub build_folder: PathBuf,
    known: Mutex<HashMap<u64, Arc<Program>>>,
    marked: Mutex<HashMap<u64, Instant>>,
    pub mark_interval: Duration,
    pub compile_error_lifetime: Duration,
}

impl Programs {
    pub fn new(compiler: Compiler, build_folder: PathBuf) -> Self {
        Self {
            compiler,
            compile_limits: Mutex::new(Runner::DEFAULT_COMPILE_LIMITS),
            build_folder,
            known: Mutex::new(HashMap::new()),
            marked: Mutex::new(HashMap::new()),
            mark_interval: MARK_INTERVAL,
            compile_error_lifetime: COMPILE_ERROR_LIFETIME,
        }
    }

    pub fn set_compile_limits(&self, limits: Limits) {
        *lock(&self.compile_limits) = limits;
    }

    pub fn hash(&self, source_code: &str) -> u64 {
        self.compiler.program_hash(source_code)
    }

    /// The program, and whether it is new to this runner or to be compiled again.
    pub fn program(&self, hash: u64, source_code: &str) -> (Arc<Program>, bool) {
        let mut known = lock(&self.known);
        if let Some(program) = known.get(&hash).filter(|program| !self.is_worth_retrying(program)) {
            return (program.clone(), false);
        }
        known.retain(|_, program| !self.is_worth_retrying(program));
        let program = Arc::new(Program {
            hash,
            source_code: source_code.into(),
            compiled: Mutex::new(None),
        });
        known.insert(hash, program.clone());
        (program, true)
    }

    /// Whether a program that failed to compile is worth another try: its error is old, came from
    /// other limits, or was no compile error.
    fn is_worth_retrying(&self, program: &Program) -> bool {
        // One that is locked is compiling.
        let Ok(compiled) = program.compiled.try_lock() else {
            return false;
        };
        compiled.as_ref().is_some_and(|compiled| match compiled.executable {
            Ok(_) => false,
            Err(Error::CompilerError { .. }) => {
                compiled.at.elapsed() >= self.compile_error_lifetime || compiled.limits != *lock(&self.compile_limits)
            }
            Err(_) => true,
        })
    }

    /// Compiles the program unless it already is, or again if its executable is gone, as another
    /// runner removes it once it seems unused for a week. If it did not compile, everything that
    /// already waits for it gets the error; [`program`](Self::program) decides when to try again.
    pub fn executable(&self, program: &Program) -> Result<Arc<Path>> {
        let mut slot = lock(&program.compiled);
        let is_gone = |compiled: &Compiled| compiled.executable.as_ref().is_ok_and(|path| !path.exists());
        let compiled = match slot.take().filter(|compiled| !is_gone(compiled)) {
            Some(compiled) => slot.insert(compiled),
            None => slot.insert(self.compile(&program.source_code)),
        };
        match &compiled.executable {
            Ok(executable) => {
                self.mark_used(program.hash);
                Ok(executable.clone())
            }
            Err(err) => Err(err.duplicate()),
        }
    }

    fn compile(&self, source_code: &str) -> Compiled {
        // Copied out first: a guard among the arguments would be held for the whole compile, and so
        // let only one program compile at a time.
        let limits = *lock(&self.compile_limits);
        let executable = self.compiler.compile_cached(&self.build_folder, source_code, limits);
        Compiled {
            executable: executable.map(Into::into),
            limits,
            at: Instant::now(),
        }
    }

    /// Runs a program in an empty folder of its own, so that programs running at once cannot touch
    /// each other's files.
    pub fn run(&self, program: &Program, input: &str, limits: Limits) -> Result<RunResult> {
        let executable = self.executable(program)?;
        let folder = scratch_folder(&self.build_folder)?;
        run_executable(&executable, &[], folder.path(), input, limits)
    }

    /// Marks a program used, at most once per `mark_interval`.
    pub fn mark_used(&self, hash: u64) {
        let now = Instant::now();
        let mut marked = lock(&self.marked);
        if marked
            .get(&hash)
            .is_none_or(|last| now.duration_since(*last) >= self.mark_interval)
        {
            marked.insert(hash, now);
            drop(marked);
            mark_used(&Compiler::source_path(&self.build_folder, hash));
        }
    }

    /// Removes the programs and scratch folders nobody used for [`UNUSED_FILE_LIFETIME`]. A
    /// program's executable goes before its source, so that one still running elsewhere keeps its
    /// source and is tried again next time. A scratch folder that old belongs to no live compile.
    /// Once a program goes, the `cache` drops every program whose source is gone.
    pub fn remove_unused(&self, cache: &ResultCache) {
        let Ok(entries) = std::fs::read_dir(&self.build_folder) else {
            return;
        };
        let mut removed_a_program = false;
        for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
            if unused_for(&path).is_none_or(|unused| unused < UNUSED_FILE_LIFETIME) {
                continue;
            }
            let removed = if is_program_source(&path) {
                remove_file(&Compiler::executable_path(&path)).and_then(|()| std::fs::remove_file(&path))
            } else if path.is_dir()
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(SCRATCH_PREFIX))
            {
                std::fs::remove_dir_all(&path)
            } else {
                continue;
            };
            match removed {
                Ok(()) => {
                    debug!("Removed {}, unused for over a week", path.display());
                    removed_a_program |= is_program_source(&path);
                }
                Err(err) => warn!("Could not remove {} from the build folder: {err}", path.display()),
            }
        }
        if removed_a_program {
            let mut present = HashMap::new();
            cache.retain_programs(|hash| {
                *present
                    .entry(hash)
                    .or_insert_with(|| Compiler::source_path(&self.build_folder, hash).exists())
            });
        }
    }
}
