use crate::compiler::{Compiler, canonicalize, is_program_source};
use crate::programs::{MARK_INTERVAL, Programs, UNUSED_FILE_LIFETIME};
use crate::tests::common::{ECHO, HELLO_WORLD, logging_echo, precompile, run_on, runs_logged};
use crate::{Limits, RunResult, Runner};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const OTHER: &str = "int main() { return 0; }";

fn source_of(build_folder: &Path, source_code: &str) -> PathBuf {
    Compiler::source_path(
        &canonicalize(build_folder).unwrap(),
        Compiler::detect().unwrap().program_hash(source_code),
    )
}

fn exists(source: &Path) -> bool {
    source.exists() && Compiler::executable_path(source).exists()
}

fn age(source: &Path, by: Duration) {
    let file = std::fs::File::options().write(true).open(source).unwrap();
    file.set_modified(SystemTime::now() - by).unwrap();
}

fn compiled_and_aged(dir: &TempDir, programs: &[&str], old: &[&str]) -> Vec<PathBuf> {
    for program in programs {
        precompile(dir.path(), program);
    }
    let sources = programs.iter().map(|program| source_of(dir.path(), program)).collect();
    for program in old {
        age(
            &source_of(dir.path(), program),
            UNUSED_FILE_LIFETIME + Duration::from_secs(3600),
        );
    }
    sources
}

#[test]
fn programs_unused_for_a_week_are_removed_when_the_runner_is_dropped() {
    let dir = TempDir::new().unwrap();
    let [old, recent] = compiled_and_aged(&dir, &[HELLO_WORLD, OTHER], &[HELLO_WORLD])
        .try_into()
        .unwrap();

    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, ECHO, "1", Limits::default()).unwrap();
    let echo = source_of(dir.path(), ECHO);
    assert!(exists(&old), "removed before the runner was dropped");
    drop(runner);

    assert!(!old.exists());
    assert!(!Compiler::executable_path(&old).exists());
    assert!(exists(&recent));
    assert!(exists(&echo));
}

#[test]
fn programs_unused_for_under_a_week_stay() {
    let dir = TempDir::new().unwrap();
    let [source] = compiled_and_aged(&dir, &[HELLO_WORLD], &[]).try_into().unwrap();
    age(&source, UNUSED_FILE_LIFETIME - Duration::from_secs(3600));
    drop(Runner::new(dir.path()).unwrap());
    assert!(exists(&source));
}

#[test]
fn running_a_program_counts_as_using_it() {
    let dir = TempDir::new().unwrap();
    let [source] = compiled_and_aged(&dir, &[ECHO], &[ECHO]).try_into().unwrap();
    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, ECHO, "1", Limits::default()).unwrap();
    drop(runner);
    assert!(exists(&source));
    assert!(source.metadata().unwrap().modified().unwrap().elapsed().unwrap() < Duration::from_secs(3600));
}

#[test]
fn a_cached_result_counts_as_using_the_program() {
    let dir = TempDir::new().unwrap();
    let log = dir.path().join("log");
    let program = logging_echo(&log);
    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, &program, "1", Limits::default()).unwrap();
    let source = source_of(dir.path(), &program);
    drop(runner);
    age(&source, UNUSED_FILE_LIFETIME * 2);

    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, &program, "1", Limits::default()).unwrap();
    drop(runner);
    assert_eq!(runs_logged(&log), ["1"]);
    assert!(exists(&source));
}

#[test]
fn a_program_without_its_executable_is_removed() {
    let dir = TempDir::new().unwrap();
    let [source] = compiled_and_aged(&dir, &[HELLO_WORLD], &[HELLO_WORLD])
        .try_into()
        .unwrap();
    std::fs::remove_file(Compiler::executable_path(&source)).unwrap();
    drop(Runner::new(dir.path()).unwrap());
    assert!(!source.exists());
}

#[test]
fn other_files_are_left_alone() {
    let dir = TempDir::new().unwrap();
    let others =
        ["notes.cpp", "p1.cpp", "p1", "p1.exe", "cpprunner-1.cpp", "cpprunner-1"].map(|name| dir.path().join(name));
    for other in &others {
        std::fs::write(other, "").unwrap();
        age(other, UNUSED_FILE_LIFETIME * 2);
    }
    drop(Runner::new(dir.path()).unwrap());
    for other in &others {
        assert!(other.exists(), "{}", other.display());
    }
}

#[test]
fn program_sources_are_recognised_by_name() {
    for hash in [0, 0xabc, u64::MAX] {
        let source = Compiler::source_path(Path::new("build"), hash);
        assert!(is_program_source(&source), "{}", source.display());
        assert!(!is_program_source(&Compiler::executable_path(&source)));
    }
    for name in [
        "p1.cpp",
        "p12345678901234567890.cpp",
        "notes.cpp",
        "cpprunner-.cpp",
        "cpprunner-1.cpp",
        "cpprunner-0123456789ABCDEF.cpp",
        "cpprunner-+123456789abcdef.cpp",
        "cpprunner-0123456789abcdef0.cpp",
        "cpprunner-0123456789abcdef.cpp.bak",
        "0123456789abcdef.cpp",
    ] {
        assert!(!is_program_source(Path::new(name)), "{name}");
    }
}

fn age_folder(folder: &Path, by: Duration) {
    let mut options = std::fs::File::options();
    #[cfg(unix)]
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        options
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    }
    options
        .open(folder)
        .unwrap()
        .set_modified(SystemTime::now() - by)
        .unwrap();
}

#[test]
fn old_scratch_folders_are_removed() {
    let dir = TempDir::new().unwrap();
    let (old, recent) = (dir.path().join(".scratch-old"), dir.path().join(".scratch-recent"));
    for scratch in [&old, &recent] {
        std::fs::create_dir_all(scratch).unwrap();
        std::fs::write(scratch.join("p1.cpp"), "").unwrap();
    }
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    for folder in [&old, &other] {
        age_folder(folder, UNUSED_FILE_LIFETIME * 2);
    }
    drop(Runner::new(dir.path()).unwrap());
    assert!(!old.exists());
    assert!(recent.exists());
    assert!(other.exists());
}

fn cache_text(build_folder: &Path) -> String {
    std::fs::read_to_string(build_folder.join("results.cache")).unwrap()
}

fn mentions(cache: &str, source_code: &str) -> bool {
    cache.contains(&format!(
        "\"program\":{},",
        Compiler::detect().unwrap().program_hash(source_code)
    ))
}

#[test]
fn results_of_removed_programs_are_dropped_from_the_cache() {
    let dir = TempDir::new().unwrap();
    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, HELLO_WORLD, "", Limits::default()).unwrap();
    run_on(&runner, ECHO, "1", Limits::default()).unwrap();
    drop(runner);
    assert!(mentions(&cache_text(dir.path()), HELLO_WORLD));
    age(&source_of(dir.path(), HELLO_WORLD), UNUSED_FILE_LIFETIME * 2);

    drop(Runner::new(dir.path()).unwrap());
    let cache = cache_text(dir.path());
    assert!(!mentions(&cache, HELLO_WORLD), "{cache}");
    assert!(mentions(&cache, ECHO), "{cache}");
}

#[test]
fn the_cache_is_not_rewritten_when_no_program_is_removed() {
    let dir = TempDir::new().unwrap();
    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, ECHO, "1", Limits::default()).unwrap();
    drop(runner);
    std::fs::remove_file(source_of(dir.path(), ECHO)).unwrap();
    let before = cache_text(dir.path());

    drop(Runner::new(dir.path()).unwrap());
    assert_eq!(cache_text(dir.path()), before);
}

#[test]
fn a_long_lived_runner_survives_other_runners_cleaning_up() {
    let dir = TempDir::new().unwrap();
    let runner = Runner::new(dir.path()).unwrap();
    runner.set_result_cache(false);
    assert!(matches!(
        run_on(&runner, HELLO_WORLD, "", Limits::new()),
        Ok(RunResult::Ok { .. })
    ));

    // A week later, without this runner having marked the program used since, another runner is dropped.
    age(
        &source_of(dir.path(), HELLO_WORLD),
        UNUSED_FILE_LIFETIME + Duration::from_secs(3600),
    );
    drop(Runner::new(dir.path()).unwrap());

    assert!(matches!(
        run_on(&runner, HELLO_WORLD, "", Limits::new()),
        Ok(RunResult::Ok { .. })
    ));
}

/// Whether running a program again marks it used, by a runner that compiled it long ago.
fn is_marked_again_after(mark_interval: Duration) -> bool {
    let dir = TempDir::new().unwrap();
    let compiler = Compiler::detect().unwrap();
    let hash = compiler.program_hash(OTHER);
    let mut programs = Programs::new(compiler, canonicalize(dir.path()).unwrap());
    programs.mark_interval = mark_interval;
    let (program, _new) = programs.program(hash, OTHER);
    programs.executable(&program).unwrap();
    let source = source_of(dir.path(), OTHER);
    age(&source, UNUSED_FILE_LIFETIME);

    programs.executable(&program).unwrap();
    source.metadata().unwrap().modified().unwrap().elapsed().unwrap() < Duration::from_secs(3600)
}

#[test]
fn a_compiled_program_is_marked_again_once_the_interval_passed() {
    assert!(is_marked_again_after(Duration::ZERO));
    assert!(!is_marked_again_after(MARK_INTERVAL));
}
