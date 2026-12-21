use crate::exec::{Usage, poll_interval};
use crate::sys::memory;
use crate::sys::sample::sample;
use crate::{Limits, RunResult};
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::resource::{Resource, getrlimit, setrlimit};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// How often a pipe that is not ready checks whether the program has ended.
const ENDED_INTERVAL_MS: u8 = 10;

pub fn limit(command: &mut Command, limits: Limits) {
    let cpu_seconds = limits.cpu_seconds();
    let memory_cap = if cfg!(target_os = "linux") {
        limits.memory_cap_bytes()
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let parent = nix::unistd::getpid();

    // As high as `cap` and the hard limit allow.
    let set_soft_limit = |resource, cap: Option<u64>| {
        if let Ok((soft, hard)) = getrlimit(resource) {
            let wanted = cap.map_or(hard, |cap| cap.min(hard));
            if soft != wanted {
                let _ = setrlimit(resource, wanted, hard);
            }
        }
    };
    // Only async-signal-safe calls between fork and exec.
    command.process_group(0);
    unsafe {
        command.pre_exec(move || {
            #[cfg(target_os = "linux")]
            {
                let _ = nix::sys::prctl::set_pdeathsig(Signal::SIGKILL);
                if nix::unistd::getppid() != parent {
                    return Err(Errno::ESRCH.into());
                }
            }
            let _ = setrlimit(Resource::RLIMIT_CPU, cpu_seconds, cpu_seconds + 5);
            set_soft_limit(Resource::RLIMIT_STACK, None);
            set_soft_limit(Resource::RLIMIT_AS, memory_cap);
            Ok(())
        });
    }
}

pub fn is_out_of_memory(err: &io::Error) -> bool {
    err.raw_os_error() == Some(Errno::ENOMEM as i32)
}

/// This process's end of a program's pipe, which ends with the program: a process the program started
/// that left its group, and so outlives it, can hold the other end open for as long as it likes.
pub struct UntilEnded<'run, P> {
    pipe: P,
    ended: &'run AtomicBool,
}

/// `ended` is to be set once the program has ended. What it wrote until then can still be read.
pub fn until_ended<P: AsFd>(pipe: P, ended: &AtomicBool) -> UntilEnded<'_, P> {
    // This is not shared with the program's end. A pipe left blocking only ends later.
    let _ = fcntl(&pipe, FcntlArg::F_SETFL(OFlag::O_NONBLOCK));
    UntilEnded { pipe, ended }
}

impl<P: AsFd> UntilEnded<'_, P> {
    /// Does `transfer` once the pipe is ready, or gives zero if it is not and the program has ended.
    fn when_ready<F: FnMut(&mut P) -> io::Result<usize>>(
        &mut self,
        events: PollFlags,
        mut transfer: F,
    ) -> io::Result<usize> {
        loop {
            // Checked first, so that whatever the program did before it ended is seen by `transfer`.
            let ended = self.ended.load(Ordering::Acquire);
            match transfer(&mut self.pipe) {
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }
            if ended {
                return Ok(0);
            }
            poll(&mut [PollFd::new(self.pipe.as_fd(), events)], ENDED_INTERVAL_MS)?;
        }
    }
}

impl<P: AsFd + Read> Read for UntilEnded<'_, P> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.when_ready(PollFlags::POLLIN, |pipe| pipe.read(buffer))
    }
}

impl<P: AsFd + Write> Write for UntilEnded<'_, P> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.when_ready(PollFlags::POLLOUT, |pipe| pipe.write(buffer))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pipe.flush()
    }
}

/// Waits for the program to end, or stops it once it is over a limit, whichever it passes first.
///
/// The program runs in its own process group, which is killed once the program ends, so that
/// processes it started do not outlive it. One that left the group does; see [`until_ended`].
#[allow(clippy::needless_pass_by_ref_mut, reason = "the Windows version needs it")]
pub fn wait(program: &mut Child, limits: Limits, deadline: Option<Instant>) -> io::Result<Usage> {
    let pid = program.id() as libc::pid_t;
    let start = Instant::now();
    let mut sampled_kb = None;
    let stopped = loop {
        let used = sample(program.id());
        sampled_kb = sampled_kb.max(used.memory_kb);
        if has_ended(pid)? {
            break None;
        }
        let blocked = deadline.is_some_and(|deadline| Instant::now() >= deadline);
        if blocked || used.cpu_time_ms > limits.effective_time_ms() {
            break Some(RunResult::TimedOut);
        }
        if limits.is_over_memory(sampled_kb.unwrap_or(0)) {
            break Some(RunResult::MemoryLimitExceeded);
        }
        std::thread::sleep(poll_interval(start.elapsed()));
    };
    // Until it is reaped, the program's pid, which names its group, cannot be reused.
    let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
    let mut usage = wait4(pid)?;
    let peak_kb = memory::peak_kb(usage.peak_memory_kb, sampled_kb, memory::own_peak_kb());
    usage.peak_memory_kb = peak_kb.max(sampled_kb.unwrap_or(0));
    usage.failure = stopped.or(usage.failure);
    Ok(usage)
}

/// Whether the program has ended, without reaping it.
fn has_ended(pid: libc::pid_t) -> io::Result<bool> {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &raw mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        } == 0
        {
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Reaps the program, waiting for it to end.
fn wait4(pid: libc::pid_t) -> io::Result<Usage> {
    let mut status = 0;
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    while unsafe { libc::wait4(pid, &raw mut status, 0, &raw mut usage) } == -1 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }

    let status = ExitStatus::from_raw(status);
    let failure = match (status.code(), status.signal()) {
        (Some(0), _) => None,
        // SIGXCPU is the CPU limit, in whole seconds, for a program that was not stopped before; a SIGKILL from its hard limit is caught by measuring CPU time.
        (_, Some(signal)) if signal == Signal::SIGXCPU as i32 => Some(RunResult::TimedOut),
        (_, Some(signal)) => Some(RunResult::Signal(signal)),
        (code, None) => Some(RunResult::ExitCode(code.unwrap_or(-1))),
    };
    let microseconds = |time: libc::timeval| time.tv_sec as u64 * 1_000_000 + time.tv_usec as u64;
    let peak_memory = usage.ru_maxrss as u64;
    Ok(Usage {
        failure,
        cpu_time_ms: (microseconds(usage.ru_utime) + microseconds(usage.ru_stime)) / 1000,
        // ru_maxrss is in bytes on macOS and in kilobytes elsewhere.
        peak_memory_kb: if cfg!(target_os = "macos") {
            peak_memory / 1024
        } else {
            peak_memory
        },
    })
}
