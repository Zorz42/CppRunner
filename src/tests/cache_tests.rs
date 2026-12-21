use crate::cache::{Entry, Key, MAX_CACHED_OUTPUT_BYTES, Measured, ResultCache};
use crate::result::Output;
use crate::{Limits, RunResult};
use tempfile::TempDir;

fn ok(output: &str) -> RunResult {
    RunResult::Ok {
        time_ms: 12,
        memory_kb: 3456,
        output: output.to_owned(),
    }
}

fn every_kind() -> Vec<RunResult> {
    vec![
        ok(""),
        ok("YES\n"),
        ok("multi word\nline \u{fffd} end"),
        RunResult::TimedOut,
        RunResult::MemoryLimitExceeded,
        RunResult::ExitCode(-3),
        RunResult::Signal(11),
        RunResult::OutputLimitExceeded,
    ]
}

#[test]
fn what_is_cacheable() {
    assert!(String::entry(&ok(&"x".repeat(MAX_CACHED_OUTPUT_BYTES))).is_some());
    assert!(String::entry(&ok(&"x".repeat(MAX_CACHED_OUTPUT_BYTES + 1))).is_none());
    for failure in &every_kind()[3..] {
        assert!(String::entry(failure).is_some(), "{failure:?}");
    }
}

#[test]
fn every_kind_of_result_survives_the_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let limits = [
        Limits::new(),
        Limits {
            output_bytes: 9,
            ..Limits::new().with_time_ms(7).with_memory_mb(64)
        },
    ];
    let writer = ResultCache::new(path.clone());
    for (i, result) in every_kind().iter().enumerate() {
        for (j, &limits) in limits.iter().enumerate() {
            writer.insert(Key::new(i as u64, &j.to_string(), limits), result, 0);
        }
    }

    let reader = ResultCache::new(path);
    for (i, result) in every_kind().iter().enumerate() {
        for (j, &limits) in limits.iter().enumerate() {
            assert_eq!(
                reader.get(&Key::new(i as u64, &j.to_string(), limits), 0),
                Some(result.clone())
            );
        }
    }
}

#[test]
fn uncacheable_results_are_not_stored() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let cache = ResultCache::new(path.clone());
    let key = Key::new(1, "input", Limits::new());
    cache.insert(key, &ok(&"x".repeat(MAX_CACHED_OUTPUT_BYTES + 1)), 0);
    assert_eq!(cache.get::<String>(&key, 0), None);
    assert!(!path.exists());
}

#[test]
fn keys_differ_by_program_input_and_limits() {
    let key = Key::new(1, "input", Limits::new());
    assert_eq!(key, Key::new(1, "input", Limits::new()));
    assert_ne!(key, Key::new(2, "input", Limits::new()));
    assert_ne!(key, Key::new(1, "input2", Limits::new()));
    assert_ne!(key, Key::new(1, "input", Limits::new().with_time_ms(2)));
}

#[test]
fn damaged_lines_are_ignored() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let good = ResultCache::new(path.clone());
    let key = Key::new(5, "in", Limits::new());
    good.insert(key, &RunResult::<String>::TimedOut, 0);

    let passed = Measured {
        entry: Entry::Run(ok("1")),
        retries: 0,
    };
    let better = serde_json::to_string(&(key, &passed)).unwrap();
    let checked = Key::checked(5, "in", 7, Limits::new());
    let mismatched = serde_json::to_string(&(checked, &passed)).unwrap();
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.insert_str(0, &format!("garbage\n\n[1, 2]\n{mismatched}\n{better} extra\n"));
    text.push_str(&better[..better.len() / 2]);
    std::fs::write(&path, text).unwrap();

    let reader = ResultCache::new(path);
    assert_eq!(reader.get(&key, 0), Some(RunResult::<String>::TimedOut));
    assert_eq!(reader.get::<String>(&checked, 0), None);
    assert_eq!(reader.get::<bool>(&checked, 0), None);
}

#[test]
fn missing_file_is_an_empty_cache() {
    let dir = TempDir::new().unwrap();
    assert_eq!(
        ResultCache::new(dir.path().join("missing")).get::<String>(&Key::new(1, "", Limits::new()), 0),
        None
    );
}

#[test]
fn the_better_result_is_kept() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let key = Key::new(1, "in", Limits::new());
    let cache = ResultCache::new(path.clone());
    let fast = RunResult::Ok {
        time_ms: 5,
        memory_kb: 1,
        output: "1".to_owned(),
    };
    for result in [
        RunResult::TimedOut,
        ok("1"),
        RunResult::ExitCode(1),
        fast.clone(),
        ok("1"),
    ] {
        cache.insert(key, &result, 0);
    }
    assert_eq!(cache.get(&key, 0), Some(fast.clone()));
    assert_eq!(ResultCache::new(path.clone()).get(&key, 0), Some(fast));
    assert_eq!(std::fs::read_to_string(path).unwrap().lines().count(), 3);
}

#[test]
fn a_failure_does_not_replace_another() {
    let dir = TempDir::new().unwrap();
    let key = Key::new(1, "in", Limits::new());
    let cache = ResultCache::new(dir.path().join("results.cache"));
    cache.insert(key, &RunResult::<String>::TimedOut, 0);
    cache.insert(key, &RunResult::<String>::MemoryLimitExceeded, 0);
    assert_eq!(cache.get(&key, 0), Some(RunResult::<String>::TimedOut));
}

fn every_checked_result() -> Vec<RunResult<bool>> {
    vec![
        RunResult::Ok {
            time_ms: 7,
            memory_kb: 890,
            output: true,
        },
        RunResult::Ok {
            time_ms: 7,
            memory_kb: 890,
            output: false,
        },
        RunResult::TimedOut,
        RunResult::MemoryLimitExceeded,
        RunResult::ExitCode(3),
        RunResult::Signal(6),
        RunResult::OutputLimitExceeded,
    ]
}

#[test]
fn every_checked_result_survives_the_file() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let writer = ResultCache::new(path.clone());
    for (i, &result) in every_checked_result().iter().enumerate() {
        writer.insert(Key::checked(i as u64, "in", 42, Limits::new()), &result, 0);
    }
    let reader = ResultCache::new(path);
    for (i, &result) in every_checked_result().iter().enumerate() {
        assert_eq!(
            reader.get(&Key::checked(i as u64, "in", 42, Limits::new()), 0),
            Some(result)
        );
        assert_eq!(reader.get::<bool>(&Key::new(i as u64, "in", Limits::new()), 0), None);
    }
}

#[test]
fn checked_keys_differ_by_check() {
    let key = Key::checked(1, "input", 2, Limits::new());
    assert_eq!(key, Key::checked(1, "input", 2, Limits::new()));
    assert_ne!(key, Key::checked(1, "input", 3, Limits::new()));
    assert_ne!(key, Key::new(1, "input", Limits::new()));
}

#[test]
fn a_rejected_run_does_not_replace_an_accepted_one() {
    let dir = TempDir::new().unwrap();
    let key = Key::checked(1, "in", 2, Limits::new());
    let cache = ResultCache::new(dir.path().join("results.cache"));
    let run = |time_ms, output| RunResult::Ok {
        time_ms,
        memory_kb: 1,
        output,
    };
    cache.insert(key, &run(5, false), 0);
    cache.insert(key, &run(9, true), 0);
    cache.insert(key, &run(1, false), 0);
    assert_eq!(cache.get(&key, 0), Some(run(9, true)));
}

#[test]
fn retain_programs_drops_the_results_of_other_programs() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let cache = ResultCache::new(path.clone());
    let (kept, dropped) = (Key::new(1, "input", Limits::new()), Key::new(2, "input", Limits::new()));
    cache.insert(kept, &ok("1"), 0);
    cache.insert(dropped, &ok("2"), 0);
    let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut file, b"garbage\n").unwrap();
    drop(file);

    cache.retain_programs(|program| program == 1);
    assert_eq!(cache.get(&kept, 0), Some(ok("1")));
    assert_eq!(cache.get::<String>(&dropped, 0), None);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    let reader = ResultCache::new(path);
    assert_eq!(reader.get(&kept, 0), Some(ok("1")));
    assert_eq!(reader.get::<String>(&dropped, 0), None);
}

#[test]
fn retain_programs_leaves_a_file_with_nothing_to_drop_alone() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let cache = ResultCache::new(path.clone());
    cache.insert(Key::new(1, "input", Limits::new()), &ok("1"), 0);
    let before = std::fs::read_to_string(&path).unwrap();
    cache.retain_programs(|_| true);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(crate::tests::common::files_in(dir.path()), [path]);
}

#[test]
fn retain_programs_creates_no_file() {
    let dir = TempDir::new().unwrap();
    ResultCache::new(dir.path().join("results.cache")).retain_programs(|_| false);
    assert_eq!(
        crate::tests::common::files_in(dir.path()),
        Vec::<std::path::PathBuf>::new()
    );
}

#[test]
fn a_line_cut_inside_a_character_spoils_no_other() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let (kept, dropped) = (Key::new(1, "input", Limits::new()), Key::new(2, "input", Limits::new()));
    let cache = ResultCache::new(path.clone());
    cache.insert(kept, &ok("\u{161}"), 0);
    cache.insert(dropped, &ok("2"), 0);
    let mut bytes = std::fs::read(&path).unwrap();
    let inside_a_character = bytes.iter().position(|byte| !byte.is_ascii()).unwrap() + 1;
    bytes.extend_from_within(..inside_a_character);
    std::fs::write(&path, &bytes).unwrap();

    let reader = ResultCache::new(path.clone());
    assert_eq!(reader.get(&kept, 0), Some(ok("\u{161}")));
    reader.retain_programs(|program| program == 1);
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
    assert_eq!(ResultCache::new(path).get(&kept, 0), Some(ok("\u{161}")));
}

#[test]
fn results_near_the_limit_need_enough_retries() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("results.cache");
    let cache = ResultCache::new(path.clone());
    let (near, far) = (
        Key::new(1, "in", Limits::new().with_time_ms(20)),
        Key::new(1, "in", Limits::new()),
    );
    for key in [near, far] {
        cache.insert(key, &ok("1"), 1);
    }
    assert_eq!(cache.get(&near, 1), Some(ok("1")));
    assert_eq!(cache.get::<String>(&near, 2), None);
    assert_eq!(cache.get(&far, 2), Some(ok("1")));

    // No better, but it settles that more retries do not help.
    cache.insert(near, &RunResult::<String>::TimedOut, 2);
    assert_eq!(cache.get(&near, 2), Some(ok("1")));
    assert_eq!(ResultCache::new(path).get(&near, 2), Some(ok("1")));
}
