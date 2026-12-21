use crate::compiler::{Compiler, canonicalize, find_compiler, install};
use crate::tests::common::{HELLO_WORLD, files_in};
use crate::{Error, Limits, Runner};
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn compile(dir: &Path, source_code: &str) -> crate::Result<PathBuf> {
    compile_with(dir, source_code, Runner::DEFAULT_COMPILE_LIMITS)
}

fn stdout_of(executable: &Path) -> String {
    let output = Command::new(executable).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn env_var_names_the_compiler() {
    let fallback = find_compiler(None).unwrap();
    let name = fallback.file_name().unwrap();
    assert_eq!(find_compiler(Some(fallback.as_os_str())).unwrap(), fallback);
    assert_eq!(find_compiler(Some(name)).unwrap().file_name().unwrap(), name);
}

#[test]
fn env_var_naming_no_compiler_is_an_error_without_fallback() {
    assert!(matches!(
        find_compiler(Some(OsStr::new("no-such-compiler-cpprunner"))),
        Err(Error::CompilerNotFound)
    ));
    assert!(matches!(
        find_compiler(Some(OsStr::new("/no/such/dir/g++"))),
        Err(Error::CompilerNotFound)
    ));
}

#[test]
fn empty_env_var_counts_as_unset() {
    assert_eq!(
        find_compiler(Some(OsStr::new(""))).unwrap(),
        find_compiler(None).unwrap()
    );
}

#[test]
fn detect_finds_an_executable() {
    let path = find_compiler(None).unwrap();
    assert!(path.is_absolute(), "{path:?}");
    assert!(path.is_file(), "{path:?}");
}

#[test]
fn compile_and_run() {
    let dir = TempDir::new().unwrap();
    let executable = compile(
        dir.path(),
        "#include <iostream>\nint main() { std::cout << 1234567 << std::endl; }",
    )
    .unwrap();
    assert!(stdout_of(&executable).contains("1234567"));
}

#[test]
fn compiles_as_cpp17() {
    let dir = TempDir::new().unwrap();
    compile(
        dir.path(),
        "#include <optional>\nint main() { std::optional<int> x = 1; if constexpr (true) { return *x - 1; } }",
    )
    .unwrap();
}

#[test]
fn compile_error_keeps_the_messages() {
    let dir = TempDir::new().unwrap();
    let result = compile(dir.path(), "int main() { undeclared_identifier_xyz; }");
    let Err(Error::CompilerError { stderr, .. }) = result else {
        unreachable!("expected a compiler error, got {result:?}")
    };
    assert!(stderr.contains("undeclared_identifier_xyz"), "{stderr}");
}

#[test]
fn missing_source_is_a_compiler_error() {
    let dir = TempDir::new().unwrap();
    let result = Compiler::detect().unwrap().compile(
        &dir.path().join("missing.cpp"),
        &dir.path().join("missing"),
        Runner::DEFAULT_COMPILE_LIMITS,
    );
    assert!(matches!(result, Err(Error::CompilerError { .. })), "{result:?}");
}

#[test]
fn executable_path_sits_next_to_the_source() {
    let executable = Compiler::executable_path(Path::new("/build/p1.cpp"));
    #[cfg(windows)]
    assert_eq!(executable, Path::new("/build/p1.exe"));
    #[cfg(unix)]
    assert_eq!(executable, Path::new("/build/p1"));
}

#[test]
fn program_hash_depends_on_the_source() {
    let compiler = Compiler::detect().unwrap();
    assert_eq!(compiler.program_hash(HELLO_WORLD), compiler.program_hash(HELLO_WORLD));
    assert_eq!(
        compiler.program_hash(HELLO_WORLD),
        Compiler::detect().unwrap().program_hash(HELLO_WORLD)
    );
    assert_ne!(
        compiler.program_hash(HELLO_WORLD),
        compiler.program_hash("int main() {}")
    );
}

#[test]
fn compile_cached_reuses_the_executable() {
    let dir = TempDir::new().unwrap();
    let build_folder = canonicalize(dir.path()).unwrap();
    let compiler = Compiler::detect().unwrap();
    let first = compiler
        .compile_cached(&build_folder, HELLO_WORLD, Runner::DEFAULT_COMPILE_LIMITS)
        .unwrap();
    let modified = std::fs::metadata(&first).unwrap().modified().unwrap();

    let second = compiler
        .compile_cached(&build_folder, HELLO_WORLD, Runner::DEFAULT_COMPILE_LIMITS)
        .unwrap();

    assert_eq!(first, second);
    assert_eq!(
        std::fs::read_to_string(first.with_extension("cpp")).unwrap(),
        HELLO_WORLD
    );
    assert!(stdout_of(&first).contains("Hello, World!"));
    assert_eq!(std::fs::metadata(&second).unwrap().modified().unwrap(), modified);
    assert_eq!(files_in(dir.path()).len(), 2, "{:?}", files_in(dir.path()));
}

#[test]
fn compile_cached_failure_keeps_only_the_source() {
    let dir = TempDir::new().unwrap();
    let result = Compiler::detect().unwrap().compile_cached(
        &canonicalize(dir.path()).unwrap(),
        "int main() { oops }",
        Runner::DEFAULT_COMPILE_LIMITS,
    );
    assert!(matches!(result, Err(Error::CompilerError { .. })));

    let files = files_in(dir.path());
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].extension().unwrap(), "cpp");
}

#[test]
#[cfg(unix)]
fn no_executable_is_left_without_its_source() {
    let (tools, dir) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let loses_the_source =
        crate::tests::common::fake_compiler(tools.path(), "rm \"$(dirname \"$output\")\"/*.cpp\n: > \"$output\"");
    let result = loses_the_source.compile_cached(
        &canonicalize(dir.path()).unwrap(),
        "int main() {}",
        Runner::DEFAULT_COMPILE_LIMITS,
    );
    assert!(matches!(result, Err(Error::Io { .. })), "{result:?}");
    assert_eq!(files_in(dir.path()), Vec::<PathBuf>::new());
}

#[test]
fn install_keeps_an_existing_destination() {
    let dir = TempDir::new().unwrap();
    let (scratch, destination) = (dir.path().join("scratch"), dir.path().join("destination"));
    std::fs::write(&scratch, "new").unwrap();
    install(&scratch, &destination).unwrap();
    assert_eq!(std::fs::read_to_string(&destination).unwrap(), "new");
    assert!(!scratch.exists());

    install(&scratch, &destination).unwrap();
    assert!(install(&scratch, &dir.path().join("missing")).is_err());
}

#[test]
fn runner_reuses_what_another_compiled() {
    let dir = TempDir::new().unwrap();
    let compiled = Compiler::detect()
        .unwrap()
        .compile_cached(
            &canonicalize(dir.path()).unwrap(),
            HELLO_WORLD,
            Runner::DEFAULT_COMPILE_LIMITS,
        )
        .unwrap();
    let modified = std::fs::metadata(&compiled).unwrap().modified().unwrap();

    Runner::new(dir.path())
        .unwrap()
        .spawn(HELLO_WORLD, "", crate::Limits::default())
        .unwrap()
        .wait()
        .unwrap();

    assert_eq!(std::fs::metadata(&compiled).unwrap().modified().unwrap(), modified);
    assert_eq!(
        files_in(dir.path())
            .into_iter()
            .filter(|file| !file.ends_with("results.cache"))
            .count(),
        2
    );
}

/// A program whose initializer the preprocessor expands to `10^levels` numbers. A million take a
/// compiler about a second and 200 MB.
pub fn macro_bomb(levels: usize) -> String {
    let mut source = String::from("#define L0 1,1,1,1,1,1,1,1,1,1\n");
    for level in 1..levels {
        writeln!(
            source,
            "#define L{level} {}",
            vec![format!("L{}", level - 1); 10].join(",")
        )
        .unwrap();
    }
    writeln!(
        source,
        "int numbers[] = {{ L{} }};\nint main() {{ return numbers[0] - 1; }}",
        levels - 1
    )
    .unwrap();
    source
}

fn compile_error(result: crate::Result<PathBuf>) -> String {
    match result {
        Err(Error::CompilerError { stderr, .. }) => stderr,
        other => unreachable!("expected a compiler error, got {other:?}"),
    }
}

#[test]
fn a_compile_over_the_time_limit_is_stopped() {
    let dir = TempDir::new().unwrap();
    let start = Instant::now();
    let result = Compiler::detect().unwrap().compile_cached(
        &canonicalize(dir.path()).unwrap(),
        &macro_bomb(7),
        Limits::new().with_time_ms(500),
    );
    let stderr = compile_error(result);
    assert!(stderr.contains("limit of 500 ms"), "{stderr}");
    assert!(start.elapsed() < Duration::from_secs(8), "took {:?}", start.elapsed());
    // The compiler's temporary files went to the scratch folder, and went with it.
    let files = files_in(dir.path());
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].extension().unwrap(), "cpp");
}

#[test]
fn a_compile_over_the_memory_limit_fails() {
    let dir = TempDir::new().unwrap();
    let limits = Limits::new().with_time_ms(60_000).with_memory_mb(120);
    let stderr = compile_error(compile_with(dir.path(), &macro_bomb(6), limits));
    assert!(stderr.contains("over the limit of 122880 kB"), "{stderr}");
    compile_with(dir.path(), "int main() { return 0; }", limits).unwrap();
}

fn compile_with(dir: &Path, source_code: &str, limits: Limits) -> crate::Result<PathBuf> {
    let source = dir.join("test.cpp");
    std::fs::write(&source, source_code).unwrap();
    let executable = Compiler::executable_path(&source);
    Compiler::detect()?.compile(&source, &executable, limits)?;
    Ok(executable)
}

#[test]
fn diagnostics_are_cut_at_the_output_limit() {
    let dir = TempDir::new().unwrap();
    let limits = Limits {
        output_bytes: 100,
        ..Runner::DEFAULT_COMPILE_LIMITS
    };
    let stderr = compile_error(compile_with(
        dir.path(),
        "int main() { undeclared_identifier_xyz; }",
        limits,
    ));
    assert!(stderr.len() <= 100, "{stderr}");
}

#[test]
#[cfg(unix)]
fn program_hash_depends_on_the_compiler_version() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let compiler = dir.path().join("fake-g++");
    std::fs::write(&compiler, "#!/bin/sh\ncat \"$(dirname \"$0\")/version\"\n").unwrap();
    std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o755)).unwrap();
    let hash_with_version = |version: &str| {
        std::fs::write(dir.path().join("version"), version).unwrap();
        Compiler::new(compiler.clone()).program_hash(HELLO_WORLD)
    };
    assert_eq!(hash_with_version("g++ 14.2.0"), hash_with_version("g++ 14.2.0"));
    assert_ne!(hash_with_version("g++ 14.2.0"), hash_with_version("g++ 15.1.0"));
}
