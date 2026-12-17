use crate::exec::{Usage, poll_interval};
use crate::{Limits, RunResult};
use nix::errno::Errno;
use nix::sys::resource::{Resource, getrlimit, setrlimit};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::time::Instant;

pub fn limit(command: &mut Command, limits: Limits) {
    let cpu_seconds = limits.cpu_seconds();
    let memory_cap = if cfg!(target_os = "linux") { limits.memory_cap_bytes() } else { None };
    #[cfg(target_os = "linux")]
    let parent = nix::unistd::getpid();

    let raise = |resource, cap: Option<u64>| {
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
            raise(Resource::RLIMIT_STACK, None);
            raise(Resource::RLIMIT_AS, memory_cap);
            Ok(())
        });
    }
}

pub fn is_out_of_memory(err: &io::Error) -> bool {
    err.raw_os_error() == Some(Errno::ENOMEM as i32)
}

/// The program runs in its own process group, which is killed once the program ends, so that
/// processes it started cannot keep its output open and hold up the run.
#[allow(clippy::needless_pass_by_ref_mut, reason = "the Windows version needs it")]
pub fn wait(program: &mut Child, _limits: Limits, deadline: Option<Instant>) -> io::Result<Usage> {
    let pid = program.id() as libc::pid_t;
    let start = Instant::now();
    let mut timed_out = false;
    while !has_ended(pid)? {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            timed_out = true;
            break;
        }
        std::thread::sleep(poll_interval(start.elapsed()));
    }
    // Until it is reaped, the program's pid, which names its group, cannot be reused.
    let _ = killpg(Pid::from_raw(pid), Signal::SIGKILL);
    let usage = wait4(pid)?;
    Ok(if timed_out {
        Usage {
            failure: Some(RunResult::TimedOut),
            ..usage
        }
    } else {
        usage
    })
}

/// Whether the program has ended, without reaping it.
fn has_ended(pid: libc::pid_t) -> io::Result<bool> {
    loop {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        if unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &raw mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) } == 0 {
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
        // SIGXCPU is the CPU limit; a SIGKILL from its hard limit is caught by measuring CPU time.
        (_, Some(signal)) if signal == Signal::SIGXCPU as i32 => Some(RunResult::TimedOut),
        (_, Some(signal)) => Some(RunResult::Signal(signal)),
        (code, None) => Some(RunResult::ExitCode(code.unwrap_or(-1))),
    };
    let ms = |time: libc::timeval| time.tv_sec as u64 * 1000 + time.tv_usec as u64 / 1000;
    let peak_memory = usage.ru_maxrss as u64;
    Ok(Usage {
        failure,
        cpu_time_ms: ms(usage.ru_utime) + ms(usage.ru_stime),
        // ru_maxrss is in bytes on macOS and in kilobytes elsewhere.
        peak_memory_kb: if cfg!(target_os = "macos") { peak_memory / 1024 } else { peak_memory },
    })
}
