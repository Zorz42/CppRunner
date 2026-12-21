use crate::tests::common::{ECHO, binaries_in, logging_echo, precompile, runner, runs_logged};
use crate::{Check, Error, Limits, RunResult, Runner};

/// Accepts any output that is a number at least the input, whatever the answer.
const AT_LEAST_INPUT: &str = "#include <fstream>
    int main(int argc, char** argv) { std::ifstream in(argv[1]), out(argv[2]); long long n, got; in >> n; if (!(out >> got)) return 1; return got >= n ? 0 : 1; }";
/// Accepts the output if its first token is the answer's, and reports a failure on an empty answer.
const FIRST_TOKEN: &str = "#include <fstream>\n#include <string>
    int main(int argc, char** argv) { std::ifstream out(argv[2]), ans(argv[3]); std::string got, want; if (!(ans >> want)) return 3; out >> got; return got == want ? 0 : 2; }";
const PRINT_LINES: &str =
    "#include <iostream>\nint main() { int n; std::cin >> n; for (int i = 0; i < n; i++) std::cout << i << '\\n'; }";

fn checked(runner: &Runner, source: &str, input: &str, answer: &str, check: &Check) -> crate::Result<RunResult<bool>> {
    runner
        .spawn_checked(source, input, answer, check, Limits::default())?
        .wait()
}

fn accepted(result: &RunResult<bool>) -> bool {
    matches!(result, RunResult::Ok { output: true, .. })
}

fn rejected(result: &RunResult<bool>) -> bool {
    matches!(result, RunResult::Ok { output: false, .. })
}

#[test]
fn tokens_are_compared() {
    let (_dir, runner) = runner();
    assert!(accepted(&checked(&runner, ECHO, "42", "42", &Check::Tokens).unwrap()));
    assert!(accepted(
        &checked(&runner, ECHO, "42", "  42\n\n", &Check::Tokens).unwrap()
    ));
    assert!(rejected(&checked(&runner, ECHO, "42", "43", &Check::Tokens).unwrap()));
    assert!(rejected(&checked(&runner, ECHO, "42", "42 0", &Check::Tokens).unwrap()));
    assert!(rejected(&checked(&runner, ECHO, "42", "4 2", &Check::Tokens).unwrap()));
}

#[test]
fn the_default_check_compares_tokens() {
    assert_eq!(Check::default(), Check::Tokens);
}

#[test]
fn accepted_runs_are_measured() {
    let (_dir, runner) = runner();
    let result = checked(&runner, ECHO, "1", "1", &Check::Tokens).unwrap();
    assert!(
        matches!(result, RunResult::Ok { output: true, memory_kb, .. } if memory_kb > 0),
        "{result:?}"
    );
    let result = checked(&runner, ECHO, "1", "2", &Check::Tokens).unwrap();
    assert!(
        matches!(result, RunResult::Ok { output: false, memory_kb, .. } if memory_kb > 0),
        "{result:?}"
    );
}

#[test]
fn failed_runs_keep_their_result() {
    let (_dir, runner) = runner();
    let limits = Limits::new().with_time_ms(100);
    let hang = runner
        .spawn_checked("int main() { while (true) {} }", "", "", &Check::Tokens, limits)
        .unwrap();
    assert_eq!(hang.wait().unwrap(), RunResult::TimedOut);
    assert_eq!(
        checked(&runner, "int main() { return 3; }", "", "", &Check::Tokens).unwrap(),
        RunResult::ExitCode(3)
    );
    let limits = Limits {
        output_bytes: 10,
        ..Limits::new()
    };
    let flood = runner
        .spawn_checked(PRINT_LINES, "1000", "", &Check::Tokens, limits)
        .unwrap();
    assert_eq!(flood.wait().unwrap(), RunResult::OutputLimitExceeded);
}

#[test]
fn a_failed_run_is_not_checked() {
    let (_dir, runner) = runner();
    let failing_checker = Check::Program("int main() { return 3; }".to_owned());
    assert_eq!(
        checked(&runner, "int main() { return 1; }", "", "", &failing_checker).unwrap(),
        RunResult::ExitCode(1)
    );
}

#[test]
fn checks_of_long_outputs_are_cached() {
    let (dir, runner) = runner();
    let answer = (0..1000).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
    let first = runner
        .spawn_checked(PRINT_LINES, "1000", answer.as_str(), &Check::Tokens, Limits::default())
        .unwrap();
    assert!(accepted(&first.wait().unwrap()));

    // Without its executable the program cannot run again, so only the cache can answer.
    std::fs::remove_file(&binaries_in(dir.path())[0]).unwrap();
    let again = runner
        .spawn_checked(PRINT_LINES, "1000", answer.as_str(), &Check::Tokens, Limits::default())
        .unwrap();
    assert!(accepted(&again.wait().unwrap()));
    let cache = std::fs::read_to_string(dir.path().join("results.cache")).unwrap();
    assert!(cache.len() < 300, "{cache}");
}

#[test]
fn checked_and_unchecked_runs_are_cached_apart() {
    let (dir, runner) = runner();
    let log = dir.path().join("log");
    let program = logging_echo(&log);
    runner.spawn(&program, "a", Limits::default()).unwrap().wait().unwrap();
    checked(&runner, &program, "a", "a", &Check::Tokens).unwrap();
    checked(&runner, &program, "a", "a", &Check::Tokens).unwrap();
    runner.spawn(&program, "a", Limits::default()).unwrap().wait().unwrap();
    assert_eq!(runs_logged(&log), ["a", "a"]);
}

#[test]
fn the_cache_key_holds_the_answer_and_the_checker() {
    let (dir, runner) = runner();
    let log = dir.path().join("log");
    let program = logging_echo(&log);
    let first_token = Check::Program(FIRST_TOKEN.to_owned());
    assert!(accepted(&checked(&runner, &program, "a", "a", &Check::Tokens).unwrap()));
    assert!(rejected(&checked(&runner, &program, "a", "b", &Check::Tokens).unwrap()));
    assert!(accepted(&checked(&runner, &program, "a", "a", &first_token).unwrap()));
    assert!(accepted(&checked(&runner, &program, "a", "a", &Check::Tokens).unwrap()));
    assert!(accepted(&checked(&runner, &program, "a", "a", &first_token).unwrap()));
    assert_eq!(runs_logged(&log), ["a", "a", "a"]);
}

#[test]
fn checked_runs_are_not_cached_when_caching_is_off() {
    let (dir, runner) = runner();
    runner.set_result_cache(false);
    let log = dir.path().join("log");
    let program = logging_echo(&log);
    checked(&runner, &program, "a", "a", &Check::Tokens).unwrap();
    checked(&runner, &program, "a", "a", &Check::Tokens).unwrap();
    assert_eq!(runs_logged(&log), ["a", "a"]);
}

#[test]
fn checked_results_outlive_the_runner() {
    let (dir, runner) = runner();
    let log = dir.path().join("log");
    let program = logging_echo(&log);
    checked(&runner, &program, "a", "b", &Check::Tokens).unwrap();
    drop(runner);
    let runner = Runner::new(dir.path()).unwrap();
    let again = runner
        .spawn_checked(&program, "a", "b", &Check::Tokens, Limits::default())
        .unwrap();
    assert!(rejected(&again.wait().unwrap()));
    assert_eq!(runs_logged(&log), ["a"]);
}

#[test]
fn a_checker_reads_the_input_output_and_answer() {
    let (_dir, runner) = runner();
    let at_least_input = Check::Program(AT_LEAST_INPUT.to_owned());
    let print_five = "#include <iostream>\nint main() { std::cout << 5; }";
    assert!(accepted(
        &checked(&runner, print_five, "3", "unused", &at_least_input).unwrap()
    ));
    assert!(accepted(
        &checked(&runner, print_five, "5", "unused", &at_least_input).unwrap()
    ));
    assert!(rejected(
        &checked(&runner, print_five, "6", "unused", &at_least_input).unwrap()
    ));

    let first_token = Check::Program(FIRST_TOKEN.to_owned());
    assert!(accepted(
        &checked(&runner, print_five, "", "5 and more", &first_token).unwrap()
    ));
    assert!(rejected(&checked(&runner, print_five, "", "4", &first_token).unwrap()));
}

#[test]
fn a_checker_failing_is_an_error() {
    let (_dir, runner) = runner();
    let first_token = Check::Program(FIRST_TOKEN.to_owned());
    let result = checked(&runner, ECHO, "1", "", &first_token);
    assert!(matches!(result, Err(Error::CheckerFailed { .. })), "{result:?}");
    let crashing = Check::Program("#include <cstdlib>\nint main() { std::abort(); }".to_owned());
    let result = checked(&runner, ECHO, "1", "1", &crashing);
    assert!(matches!(result, Err(Error::CheckerFailed { .. })), "{result:?}");
}

#[test]
fn a_checker_that_fails_is_not_cached() {
    let (dir, runner) = runner();
    let log = dir.path().join("log");
    let program = logging_echo(&log);
    let first_token = Check::Program(FIRST_TOKEN.to_owned());
    checked(&runner, &program, "a", "", &first_token).unwrap_err();
    checked(&runner, &program, "a", "", &first_token).unwrap_err();
    assert_eq!(runs_logged(&log), ["a", "a"]);
}

#[test]
fn a_checker_that_does_not_compile_is_reported_when_waited_for() {
    let (_dir, runner) = runner();
    let broken = Check::Program("int main() { syntax error }".to_owned());
    let result = runner
        .spawn_checked(ECHO, "1", "1", &broken, Limits::default())
        .unwrap()
        .wait();
    assert!(matches!(result, Err(Error::CompilerError { .. })), "{:?}", result.err());
}

#[test]
fn a_checker_leaves_no_files_behind() {
    let (dir, runner) = runner();
    let first_token = Check::Program(FIRST_TOKEN.to_owned());
    checked(&runner, ECHO, "1", "1", &first_token).unwrap();
    let scratch: Vec<_> = crate::tests::common::files_in(dir.path())
        .into_iter()
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(scratch, Vec::<std::path::PathBuf>::new());
}

#[test]
fn outputs_can_be_checked_alone() {
    let (_dir, runner) = runner();
    let tokens = runner.spawn_check(&Check::Tokens, "", "1 2", "1\n2\n").unwrap();
    assert!(tokens.wait().unwrap());
    assert!(
        !runner
            .spawn_check(&Check::Tokens, "", "1 2", "1")
            .unwrap()
            .wait()
            .unwrap()
    );

    let at_least_input = Check::Program(AT_LEAST_INPUT.to_owned());
    assert!(
        runner
            .spawn_check(&at_least_input, "3", "", "4")
            .unwrap()
            .wait()
            .unwrap()
    );
    assert!(
        !runner
            .spawn_check(&at_least_input, "3", "", "2")
            .unwrap()
            .wait()
            .unwrap()
    );
    let failed = runner
        .spawn_check(&Check::Program(FIRST_TOKEN.to_owned()), "", "", "x")
        .unwrap()
        .wait();
    assert!(matches!(failed, Err(Error::CheckerFailed { .. })), "{failed:?}");
}

#[test]
fn dropped_checked_runs_do_not_start() {
    let (dir, runner) = runner();
    runner.set_workers(1);
    let log = dir.path().join("log");
    let program = logging_echo(&log);
    precompile(dir.path(), &program);
    let limits = Limits::new().with_time_ms(300);
    let busy = runner
        .spawn_checked("int main() { while (true) {} }", "", "", &Check::Tokens, limits)
        .unwrap();
    drop(
        runner
            .spawn_checked(&program, "dropped", "dropped", &Check::Tokens, Limits::default())
            .unwrap(),
    );
    let kept = runner
        .spawn_checked(&program, "kept", "kept", &Check::Tokens, Limits::default())
        .unwrap();
    assert_eq!(busy.wait().unwrap(), RunResult::TimedOut);
    assert!(accepted(&kept.wait().unwrap()));
    assert_eq!(runs_logged(&log), ["kept"]);
}
