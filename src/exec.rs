use crate::sys;
use crate::{Error, Limits, Result, RunResult};
use log::{debug, trace};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Usage {
    pub failure: Option<RunResult>,
    pub cpu_time_ms: u64,
    pub peak_memory_kb: u64,
}

pub fn poll_interval(elapsed: Duration) -> Duration {
    (elapsed / 8).clamp(Duration::from_micros(50), Duration::from_millis(2))
}

pub fn read_output<R: Read>(stdout: R, max_bytes: u64) -> std::io::Result<Option<Vec<u8>>> {
    let mut output = Vec::new();
    stdout.take(max_bytes.saturating_add(1)).read_to_end(&mut output)?;
    Ok((output.len() as u64 <= max_bytes).then_some(output))
}

/// Runs an already compiled executable in `folder` under `limits` with `input` on stdin; its stderr is
/// discarded.
pub fn run_executable(
    executable: &Path,
    args: &[&Path],
    folder: &Path,
    input: &str,
    limits: Limits,
) -> Result<RunResult> {
    let mut command = Command::new(executable);
    command
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    sys::limit(&mut command, limits);
    trace!("Running command: {command:?}");
    let mut program = match sys::spawn(&mut command) {
        Ok(program) => program,
        Err(err) if limits.memory_kb.is_some() && sys::is_out_of_memory(&err) => {
            return Ok(RunResult::MemoryLimitExceeded);
        }
        Err(err) => {
            return Err(Error::run_failed(format!(
                "could not start {}: {err}",
                executable.display()
            )));
        }
    };
    // None if the wall-clock limit is too far off to represent, which is as good as none.
    let deadline = Instant::now().checked_add(limits.wall_clock());
    let ended = &AtomicBool::new(false);
    let stdin = program.stdin.take().map(|stdin| sys::until_ended(stdin, ended));
    let stdout = program.stdout.take().map(|stdout| sys::until_ended(stdout, ended));

    // Both pipes are serviced concurrently: one filling up unread would deadlock.
    let (stdout, usage) = std::thread::scope(|scope| {
        if let Some(mut stdin) = stdin {
            scope.spawn(move || drop(stdin.write_all(input.as_bytes())));
        }
        let stdout_reader = scope.spawn(move || {
            stdout.map_or_else(
                || Ok(Some(Vec::new())),
                |stdout| read_output(stdout, limits.output_bytes),
            )
        });
        let usage = sys::wait(&mut program, limits, deadline).inspect_err(|_| drop(program.kill()));
        ended.store(true, Ordering::Release);
        let stdout = stdout_reader
            .join()
            .unwrap_or_else(|_panic| Err(std::io::Error::other("the thread reading stdout panicked")));
        (stdout, usage)
    });

    let usage =
        usage.map_err(|err| Error::run_failed(format!("could not wait for {}: {err}", executable.display())))?;
    let stdout = stdout
        .map_err(|err| Error::run_failed(format!("could not read the output of {}: {err}", executable.display())))?;
    trace!("Program ended: {usage:?}");

    let Some(stdout) = stdout else {
        debug!(
            "Program wrote more than {} bytes to stdout and was stopped",
            limits.output_bytes
        );
        return Ok(RunResult::OutputLimitExceeded);
    };

    let time_ms = usage.cpu_time_ms;
    let over_memory_limit = limits.is_over_memory(usage.peak_memory_kb);

    // Over the time limit, how the program ended does not matter: killed by the hard CPU limit or
    // not, it ran too long.
    let timed_out = usage.failure == Some(RunResult::TimedOut) || time_ms > limits.effective_time_ms();
    Ok(match usage.failure {
        _ if timed_out => RunResult::TimedOut,
        _ if over_memory_limit => RunResult::MemoryLimitExceeded,
        Some(failure) => failure,
        None => {
            let output =
                String::from_utf8(stdout).unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
            #[cfg(windows)]
            let output = output.replace("\r\n", "\n");
            RunResult::Ok {
                time_ms,
                memory_kb: usage.peak_memory_kb,
                output,
            }
        }
    })
}
