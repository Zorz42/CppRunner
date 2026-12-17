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

- Programs are identified by their source and compiled once with `-std=c++17 -O2`, using `g++`,
  `c++`, `clang++` or MinGW, or the compiler in `GCC_PATH`. Compiled programs stay in the build
  folder until a runner is dropped after they went unused for a week.
- One runner at a time uses a build folder: `Runner::new` waits while a runner in another process
  uses it, and fails if one in this process does. A runner can be shared between threads.
- `spawn` queues a run and returns a handle to `wait` for or `cancel` at once; dropping the handle
  cancels it. The first run of a program queues its compile ahead of every queued run, and a cached
  result needs no compile. Compiles start first, runs start in order, and up to `set_workers` of
  them (by default the number of cores, at most 4) go at once.
- A run ends as `Ok`, `TimedOut`, `MemoryLimitExceeded`, `ExitCode` (non-zero), `Signal` or
  `OutputLimitExceeded`. `Err` means something outside the program failed, such as a compile error,
  which every queued run of that program gets from `wait`. `compile` compiles a program and returns
  its compile error at once.
- `spawn_checked` compares the output with an answer: its `Ok` holds whether the output was
  accepted instead of the output. `Check::Tokens` compares whitespace-separated tokens, and
  `Check::Program` runs a C++ checker as `checker input output answer`, which exits with 0 to accept
  and 1 or 2 to reject, as testlib checkers do. `spawn_check` checks an output alone.
- Checked runs, time outs, memory limits, crashes and outputs of at most 64 bytes are cached in the
  build folder; of two results of the same run, the better is kept. Results of removed programs
  are dropped from it when a runner is dropped. `set_result_cache(false)` turns caching off.
- `set_timing_retries(n)` measures a run `n` more times when it timed out or used over half its time
  limit, and keeps the best measurement.
- Programs get a large stack for deep recursion: 512 MiB on Windows and macOS, and the system's
  maximum on Linux. On macOS memory is not capped while running, so a program over its
  limit is only reported as `MemoryLimitExceeded` once it finishes.
