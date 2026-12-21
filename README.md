# CPP Runner

Compile and run C++ programs from Rust, with CPU time, memory and output limits. Works on Linux,
macOS and Windows.

```rust
use cpprunner::{Limits, RunResult, Runner};

let build_folder = tempfile::tempdir()?;
let runner = Runner::new(build_folder.path())?;
let sum = "#include <iostream>\nint main() { int a, b; std::cin >> a >> b; std::cout << a + b; }";

let limits = Limits::new().with_time_ms(1000).with_memory_mb(256);
match runner.spawn(sum, "1 2", limits)?.wait()? {
    RunResult::Ok { output, time_ms, memory_kb } => println!("{output} ({time_ms} ms, {memory_kb} kB)"),
    verdict => println!("{verdict:?}"),
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

- Programs are identified by their source and the compiler's path and version, and compiled once
  with `-std=c++17 -O2`, using `g++`, `c++`, `clang++` or MinGW, or the compiler in `GCC_PATH`.
  Compiled programs stay in the build folder, which can be shared between threads and processes,
  until a runner is dropped after they went unused for a week.
- Compiles are limited as runs are, by `set_compile_limits`: by default to 10 s of CPU time and
  2 GiB of memory, so that a program the compiler chokes on, such as a huge initialized array,
  fails with a compile error naming the limit.
- `spawn` queues a run and returns at once with a handle to `wait` for; dropping the handle skips
  the run if it has not started. The first run of a program queues its compile ahead of every
  queued run, and a cached result needs no compile. Runs start in order, except that those of a
  program still compiling let others go first. Up to `set_workers` compiles and runs (by default
  the number of cores, at most 4) go at once.
- A run ends as `Ok`, `TimedOut`, `MemoryLimitExceeded`, `ExitCode` (non-zero), `Signal` or
  `OutputLimitExceeded`. `Err` means something outside the program failed, such as a compile error,
  which every run of that program gets from `wait`. It is remembered for a minute, unless the compile
  limits change. `compile` compiles a program and returns its compile error at once.
- A program is stopped within milliseconds of going over its time or memory limit, and the limit it
  goes over first is the one reported.
- Each run gets an empty working folder of its own, removed when it ends, so runs at the same time
  cannot mix up their files. That is no sandbox: a program can do anything your own process can, so
  do not run programs you do not trust.
- `spawn_checked` compares the output with an answer: its `Ok` holds whether the output was
  accepted instead of the output. `Check::Tokens` compares whitespace-separated tokens, and
  `Check::Program` runs a C++ checker as `checker input output answer`, which exits with 0 to accept
  and 1 or 2 to reject, as testlib checkers do. `spawn_check` checks an output alone.
- Checked runs, time outs, memory limits, crashes and outputs of at most 64 bytes are cached in the
  build folder; of two results of the same run, the better is kept. Results of removed programs
  are dropped from it when a runner is dropped. `set_result_cache(false)` turns caching off.
- `set_timing_retries(n)` measures a run `n` more times when it timed out or used over half its time
  limit, and keeps the best measurement. A cached result that near its limit is measured again if it
  was given fewer retries.
- Programs get a large stack for deep recursion: 512 MiB on Windows and macOS, and the system's
  maximum on Linux.
