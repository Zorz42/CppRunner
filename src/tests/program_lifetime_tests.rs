use crate::compiler::{Compiler, canonicalize, is_program_source};
use crate::runner::UNUSED_FILE_LIFETIME;
use crate::tests::common::{ECHO, HELLO_WORLD, precompile, run_on};
use crate::{Limits, Runner};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const OTHER: &str = "int main() { return 0; }";

fn source_of(build_folder: &Path, source_code: &str) -> PathBuf {
    canonicalize(build_folder).unwrap().join(format!("p{}.cpp", Compiler::detect().unwrap().program_hash(source_code)))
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
        age(&source_of(dir.path(), program), UNUSED_FILE_LIFETIME + Duration::from_secs(3600));
    }
    sources
}

#[test]
fn programs_unused_for_a_week_are_removed_when_the_runner_is_dropped() {
    let dir = TempDir::new().unwrap();
    let [old, recent] = compiled_and_aged(&dir, &[HELLO_WORLD, OTHER], &[HELLO_WORLD]).try_into().unwrap();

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
    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, ECHO, "1", Limits::default()).unwrap();
    let source = source_of(dir.path(), ECHO);
    drop(runner);
    age(&source, UNUSED_FILE_LIFETIME * 2);

    let runner = Runner::new(dir.path()).unwrap();
    assert!(runner.spawn(ECHO, "1", Limits::default()).unwrap().is_cached());
    drop(runner);
    assert!(exists(&source));
}

#[test]
fn a_program_without_its_executable_is_removed() {
    let dir = TempDir::new().unwrap();
    let [source] = compiled_and_aged(&dir, &[HELLO_WORLD], &[HELLO_WORLD]).try_into().unwrap();
    std::fs::remove_file(Compiler::executable_path(&source)).unwrap();
    drop(Runner::new(dir.path()).unwrap());
    assert!(!source.exists());
}

#[test]
fn other_files_are_left_alone() {
    let dir = TempDir::new().unwrap();
    let other = dir.path().join("notes.cpp");
    std::fs::write(&other, "").unwrap();
    age(&other, UNUSED_FILE_LIFETIME * 2);
    drop(Runner::new(dir.path()).unwrap());
    assert!(other.exists());
}

#[test]
fn program_sources_are_recognised_by_name() {
    for name in ["p0.cpp", "p12345678901234567890.cpp"] {
        assert!(is_program_source(Path::new(name)), "{name}");
    }
    for name in ["p.cpp", "pabc.cpp", "q12.cpp", "p12.exe", "p12", "notes.cpp", "p12.cpp.bak"] {
        assert!(!is_program_source(Path::new(name)), "{name}");
    }
}

#[test]
fn leftover_scratch_files_are_removed_when_a_runner_opens_the_folder() {
    let dir = TempDir::new().unwrap();
    let (folder, file) = (dir.path().join(".scratch-folder"), dir.path().join(".scratch-p1"));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("p1.cpp"), "").unwrap();
    std::fs::write(&file, "").unwrap();
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();

    let runner = Runner::new(dir.path()).unwrap();
    assert!(!folder.exists());
    assert!(!file.exists());
    assert!(other.exists());
    drop(runner);
}

fn cache_text(build_folder: &Path) -> String {
    std::fs::read_to_string(build_folder.join("results.cache")).unwrap()
}

fn mentions(cache: &str, source_code: &str) -> bool {
    cache.contains(&format!("\"program\":{},", Compiler::detect().unwrap().program_hash(source_code)))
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
    let runner = Runner::new(dir.path()).unwrap();
    assert!(runner.spawn(ECHO, "1", Limits::default()).unwrap().is_cached());
    assert!(!runner.spawn(HELLO_WORLD, "", Limits::default()).unwrap().is_cached());
}

#[test]
fn results_of_programs_whose_source_is_gone_are_dropped_from_the_cache() {
    let dir = TempDir::new().unwrap();
    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, ECHO, "1", Limits::default()).unwrap();
    drop(runner);
    std::fs::remove_file(source_of(dir.path(), ECHO)).unwrap();

    drop(Runner::new(dir.path()).unwrap());
    assert!(!mentions(&cache_text(dir.path()), ECHO));
}

#[test]
fn a_cache_with_nothing_stale_is_not_rewritten() {
    let dir = TempDir::new().unwrap();
    let runner = Runner::new(dir.path()).unwrap();
    run_on(&runner, ECHO, "1", Limits::default()).unwrap();
    drop(runner);
    let cache = dir.path().join("results.cache");
    let old = SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&cache).unwrap().set_modified(old).unwrap();

    drop(Runner::new(dir.path()).unwrap());
    assert!(cache.metadata().unwrap().modified().unwrap().elapsed().unwrap() > Duration::from_secs(1800));
}
