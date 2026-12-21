use crate::tests::common::{
    ALLOCATE, CPU_MS, ECHO, HELLO_WORLD, assert_output, output, run, run_on, run_with, run_within,
};
use crate::{Limits, RunResult};
use std::time::{Duration, Instant};

fn busy_loop() -> String {
    format!(
        "#include <iostream>\n{CPU_MS}\nint main() {{ long long ms; std::cin >> ms; while (cpu_ms() < ms) {{}} std::cout << \"done\"; }}"
    )
}

#[test]
fn hello_world() {
    assert_output(&run(HELLO_WORLD, "", 1000), "Hello, World!");
}

#[test]
fn reads_stdin() {
    assert_output(&run(ECHO, "-123456789012\n", 1000), "-123456789012");
}

#[test]
fn empty_input_is_end_of_file() {
    let source =
        "#include <iostream>\nint main() { int x, count = 0; while (std::cin >> x) count++; std::cout << count; }";
    assert_output(&run(source, "", 1000), "0");
}

#[test]
fn empty_output() {
    assert_eq!(output(&run("int main() {}", "", 1000)), Some(""));
}

#[test]
fn output_is_exact() {
    let source = "#include <cstdio>\nint main() { std::printf(\"  a\\n\\nb  \\n\"); }";
    assert_eq!(output(&run(source, "", 1000)), Some("  a\n\nb  \n"));
}

#[test]
fn invalid_utf8_output_is_replaced() {
    let source = "#include <cstdio>\nint main() { std::printf(\"a\\xff\\xfe b\"); }";
    assert_eq!(output(&run(source, "", 1000)), Some("a\u{fffd}\u{fffd} b"));
}

#[test]
fn infinite_loop_times_out() {
    assert_eq!(run("int main() { while (true) {} }", "", 1000), RunResult::TimedOut);
}

#[test]
fn infinite_loop_is_stopped_soon_after_the_limit() {
    let start = Instant::now();
    assert_eq!(run("int main() { while (true) {} }", "", 500), RunResult::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(20), "took {:?}", start.elapsed());
}

#[test]
fn over_a_sub_second_limit_is_a_timeout() {
    let (_dir, runner) = crate::tests::common::runner();
    assert_eq!(
        run_on(&runner, &busy_loop(), "400", Limits::new().with_time_ms(100)).unwrap(),
        RunResult::TimedOut
    );
    assert_output(
        &run_on(&runner, &busy_loop(), "400", Limits::new().with_time_ms(5000)).unwrap(),
        "done",
    );
}

#[test]
fn cpu_time_is_measured() {
    let RunResult::Ok { time_ms, .. } = run(&busy_loop(), "300", 5000) else {
        unreachable!()
    };
    assert!(
        (200..3000).contains(&time_ms),
        "a 300 ms busy loop was measured at {time_ms} ms"
    );

    let RunResult::Ok { time_ms, .. } = run(HELLO_WORLD, "", 5000) else {
        unreachable!()
    };
    assert!(time_ms < 200, "hello world was measured at {time_ms} ms");
}

#[test]
fn blocked_program_is_stopped_by_the_wall_clock() {
    let source =
        "#include <chrono>\n#include <thread>\nint main() { std::this_thread::sleep_for(std::chrono::hours(1)); }";
    let start = Instant::now();
    assert_eq!(
        run_within(Duration::from_secs(60), "a program that sleeps", move || run(
            source, "", 100
        )),
        RunResult::TimedOut
    );
    assert!(start.elapsed() < Duration::from_secs(10), "took {:?}", start.elapsed());
}

#[test]
fn program_waiting_for_input_gets_end_of_file() {
    let source = "#include <iostream>\nint main() { std::string s; while (std::cin >> s) {} std::cout << \"eof\"; }";
    assert_output(
        &run_within(Duration::from_secs(30), "a program reading all input", move || {
            run(source, "a b c", 1000)
        }),
        "eof",
    );
}

#[test]
fn deep_recursion_has_a_large_stack() {
    let source = "#include <iostream>
        void recurse(int depth) { volatile char frame[1024]; for (int i = 0; i < 1024; ++i) frame[i] = (char)i; if (depth > 0) recurse(depth - 1); if (frame[0] != 0) std::cout << 'x'; }
        int main() { recurse(100000); std::cout << \"Success\"; }";
    assert_output(&run(source, "", 2000), "Success");
}

#[test]
fn nonzero_exit_code_is_a_crash() {
    assert_eq!(run("int main() { return 3; }", "", 1000), RunResult::ExitCode(3));
}

#[test]
fn exit_code_with_output_is_still_a_crash() {
    let source = "#include <cstdio>\n#include <cstdlib>\nint main() { std::printf(\"partial\"); std::exit(1); }";
    assert_eq!(run(source, "", 1000), RunResult::ExitCode(1));
}

#[test]
fn segfault_is_a_crash() {
    let result = run("int main() { volatile int* p = nullptr; *p = 1; }", "", 1000);
    assert!(
        matches!(result, RunResult::Signal(_) | RunResult::ExitCode(_)),
        "{result:?}"
    );
}

#[test]
#[cfg(unix)]
fn abort_is_a_signal() {
    assert_eq!(
        run("#include <cstdlib>\nint main() { std::abort(); }", "", 1000),
        RunResult::Signal(libc::SIGABRT)
    );
}

#[test]
fn uncaught_exception_is_a_crash() {
    let result = run(
        "#include <stdexcept>\nint main() { throw std::runtime_error(\"boom\"); }",
        "",
        1000,
    );
    assert!(
        matches!(result, RunResult::Signal(_) | RunResult::ExitCode(_)),
        "{result:?}"
    );
}

#[test]
fn ignoring_most_of_the_input_does_not_block() {
    let input = format!(
        "7\n{}",
        (0..500_000).map(|i| i.to_string()).collect::<Vec<_>>().join(" ")
    );
    let result = run_within(
        Duration::from_secs(90),
        "running a program that ignores its input",
        move || run(ECHO, &input, 5000),
    );
    assert_output(&result, "7");
}

#[test]
fn large_input_and_large_output() {
    let count = 200_000_usize;
    let input = (0..count).map(|i| i.to_string()).collect::<Vec<_>>().join("\n");
    let source = "#include <iostream>
        int main() { std::ios_base::sync_with_stdio(false); long long sum = 0, x; while (std::cin >> x) { sum += x; std::cout << x << '\\n'; } std::cout << \"sum \" << sum; }";

    let result = run_within(
        Duration::from_secs(90),
        "running a program with large input and output",
        move || run(source, &input, 10000),
    );

    let RunResult::Ok { output, .. } = result else {
        unreachable!("expected OK, got {result:?}")
    };
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines.len(), count + 1);
    assert_eq!(lines[count], format!("sum {}", count * (count - 1) / 2));
}

#[test]
fn stderr_is_discarded() {
    let source = "#include <iostream>\nint main() { std::cerr << \"debug 123\\ntrailing\"; std::cout << 42; }";
    assert_eq!(output(&run(source, "", 1000)), Some("42"));
}

#[test]
fn lots_of_stderr_does_not_block() {
    let source = "#include <iostream>\n#include <string>
        int main() { std::string line(1 << 12, 'd'); for (int i = 0; i < 4096; i++) std::cerr << line << '\\n'; std::cout << 42; }";
    assert_output(&run(source, "", 5000), "42");
}

#[test]
fn runaway_output_is_stopped() {
    let source = "#include <cstdio>\n#include <string>
        int main() { std::string chunk(1 << 20, 'x'); for (;;) fwrite(chunk.data(), 1, chunk.size(), stdout); }";
    assert_eq!(
        run_within(
            Duration::from_secs(60),
            "a program that never stops printing",
            move || run(source, "", 5000)
        ),
        RunResult::OutputLimitExceeded
    );
}

#[test]
fn output_limit_is_exact() {
    let source = "#include <iostream>\n#include <string>\nint main() { int n; std::cin >> n; std::cout << std::string(n, 'x'); }";
    let limits = Limits {
        output_bytes: 100,
        ..Limits::new()
    };
    assert_eq!(output(&run_with(source, "100", limits)).map(str::len), Some(100));
    assert_eq!(run_with(source, "101", limits), RunResult::OutputLimitExceeded);
}

#[test]
fn output_limit_extremes() {
    let source = "#include <iostream>\n#include <string>\nint main() { int n; std::cin >> n; std::cout << std::string(n, 'x'); }";
    assert_eq!(
        output(&run_with(
            source,
            "0",
            Limits {
                output_bytes: 0,
                ..Limits::new()
            }
        )),
        Some("")
    );
    assert_eq!(
        run_with(
            source,
            "1",
            Limits {
                output_bytes: 0,
                ..Limits::new()
            }
        ),
        RunResult::OutputLimitExceeded
    );
    assert_eq!(
        output(&run_with(
            source,
            "5",
            Limits {
                output_bytes: 1 << 40,
                ..Limits::new()
            }
        )),
        Some("xxxxx")
    );
}

#[test]
fn peak_memory_is_reported() {
    let peak = |megabytes: usize| match run(ALLOCATE, &megabytes.to_string(), 5000) {
        RunResult::Ok { memory_kb, .. } => memory_kb,
        other => unreachable!("expected OK, got {other:?}"),
    };
    let (small, large) = (peak(1), peak(100));
    assert!(small > 0);
    assert!(small < 50 << 10, "a program using 1 MB was measured at {small} kB");
    assert!(
        (100 << 10..200 << 10).contains(&large),
        "a program using 100 MB was measured at {large} kB"
    );
}

#[test]
fn memory_limit() {
    let limited = |megabytes: usize, limit_megabytes: u64| {
        run_with(
            ALLOCATE,
            &megabytes.to_string(),
            Limits::new().with_time_ms(5000).with_memory_mb(limit_megabytes),
        )
    };
    assert_output(&limited(10, 64), &(10 << 20).to_string());
    assert_eq!(limited(200, 64), RunResult::MemoryLimitExceeded);
}

#[test]
fn no_memory_limit_allows_large_allocations() {
    assert_output(&run(ALLOCATE, "300", 5000), &(300 << 20).to_string());
}

#[test]
fn runaway_memory_is_stopped() {
    let result = run_with(ALLOCATE, "8192", Limits::new().with_time_ms(5000).with_memory_mb(64));
    assert!(
        matches!(
            result,
            RunResult::MemoryLimitExceeded | RunResult::ExitCode(_) | RunResult::Signal(_)
        ),
        "got {result:?}"
    );
}

#[test]
fn the_limit_passed_first_counts() {
    let limits = Limits::new().with_time_ms(500).with_memory_mb(64);
    let allocate = "std::vector<char> v(200 << 20, 1); volatile char* p = v.data();";
    let memory_first = format!("#include <vector>\nint main() {{ {allocate} while (p[0]) {{}} }}");
    assert_eq!(run_with(&memory_first, "", limits), RunResult::MemoryLimitExceeded);

    let busy = "while (cpu_ms() < 1000) {}";
    let time_first = format!("{CPU_MS}\n#include <vector>\nint main() {{ {busy} {allocate} return p[0] - 1; }}");
    assert_eq!(run_with(&time_first, "", limits), RunResult::TimedOut);
}

#[test]
fn a_program_over_the_time_limit_is_stopped_at_once() {
    let (_dir, runner) = crate::tests::common::runner();
    let hang = "int main() { volatile bool forever = true; while (forever) {} }";
    runner.compile(hang).unwrap();
    let start = Instant::now();
    let result = run_on(&runner, hang, "", Limits::new().with_time_ms(100)).unwrap();
    assert_eq!(result, RunResult::TimedOut);
    // The system's own limit is in whole seconds.
    assert!(
        start.elapsed() < Duration::from_millis(900),
        "took {:?}",
        start.elapsed()
    );
}

#[test]
fn a_program_over_the_memory_limit_is_stopped_at_once() {
    let source = "#include <chrono>\n#include <thread>\n#include <vector>
        int main() { std::vector<char> v(200 << 20, 1); volatile char* p = v.data(); if (p[0]) std::this_thread::sleep_for(std::chrono::seconds(20)); }";
    let limits = Limits::new().with_time_ms(20_000).with_memory_mb(64);
    let start = Instant::now();
    assert_eq!(run_with(source, "", limits), RunResult::MemoryLimitExceeded);
    assert!(start.elapsed() < Duration::from_secs(15), "took {:?}", start.elapsed());
}

#[test]
fn the_largest_limits_mean_no_limit() {
    let unlimited = Limits {
        time_ms: u64::MAX,
        memory_kb: Some(u64::MAX),
        output_bytes: u64::MAX,
    };
    assert_output(&run_with(ECHO, "5", unlimited), "5");
}

#[test]
#[cfg(unix)]
fn a_forked_child_does_not_hold_up_the_run() {
    let source = "#include <iostream>\n#include <unistd.h>
        int main() { if (fork() == 0) { sleep(30); return 0; } std::cout << \"parent\" << std::flush; }";
    let result = run_within(Duration::from_secs(15), "a run whose child sleeps", move || {
        run_with(source, "", Limits::new())
    });
    assert_output(&result, "parent");
}

#[test]
#[cfg(unix)]
fn a_child_in_its_own_session_does_not_hold_up_the_run() {
    let source = "#include <iostream>\n#include <unistd.h>
        int main() { if (fork() == 0) { setsid(); sleep(20); return 0; } sleep(1); std::cout << \"parent\" << std::flush; }";
    let unread_input = "x".repeat(1 << 20);
    let result = run_within(Duration::from_secs(15), "a run whose child left its group", move || {
        run_with(source, &unread_input, Limits::new())
    });
    assert_output(&result, "parent");
}

#[test]
fn the_memory_of_this_process_does_not_count() {
    let held = std::hint::black_box(vec![1_u8; 300 << 20]);
    let result = run_with(HELLO_WORLD, "", Limits::new().with_memory_mb(64));
    assert_output(&result, "Hello, World!");
    drop(held);
}

#[test]
#[cfg(unix)]
fn a_program_killed_at_once_did_not_time_out() {
    let source = "#include <csignal>\nint main() { raise(SIGKILL); }";
    assert_eq!(run_with(source, "", Limits::new()), RunResult::Signal(9));
}
