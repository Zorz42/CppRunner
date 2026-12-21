//! What a running program has used so far, so that it can be stopped once it is over a limit.

#[cfg(target_os = "linux")]
use crate::sys::memory::high_water_kb;

/// Systems other than Linux and macOS give no samples. There the limits set before the program
/// started stop it, and it is measured once it ended.
#[derive(Clone, Copy, Default)]
pub struct Sample {
    /// The CPU time of the program itself, without the processes it started.
    pub cpu_time_ms: u64,
    pub memory_kb: Option<u64>,
}

#[cfg(target_os = "linux")]
pub fn sample(pid: u32) -> Sample {
    use nix::sys::time::TimeValLike;
    use nix::time::{ClockId, clock_getcpuclockid};
    use nix::unistd::Pid;
    let cpu_time = clock_getcpuclockid(Pid::from_raw(pid as libc::pid_t)).and_then(ClockId::now);
    Sample {
        cpu_time_ms: cpu_time.map_or(0, |time| time.num_milliseconds() as u64),
        memory_kb: highest_peak_kb(pid),
    }
}

/// The highest peak so far of a program and the processes it started, as `wait4` also takes the
/// highest of them. A compiler does its work in such processes.
#[cfg(target_os = "linux")]
fn highest_peak_kb(pid: u32) -> Option<u64> {
    use std::fs::read_to_string;
    let mut peak = None;
    let mut pending = vec![pid.to_string()];
    while let Some(pid) = pending.pop() {
        let process = std::path::Path::new("/proc").join(&pid);
        let status = read_to_string(process.join("status")).ok();
        peak = peak.max(status.and_then(|status| high_water_kb(&status)));
        if let Ok(children) = read_to_string(process.join("task").join(&pid).join("children")) {
            pending.extend(children.split_whitespace().map(str::to_owned));
        }
    }
    peak
}

#[cfg(target_os = "macos")]
#[allow(deprecated, reason = "libc would rather have the mach2 crate used for the timebase")]
pub fn sample(pid: u32) -> Sample {
    let mut usage: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    let mut timebase = libc::mach_timebase_info { numer: 0, denom: 0 };
    let sampled = unsafe {
        libc::mach_timebase_info(&raw mut timebase) == 0
            && libc::proc_pid_rusage(pid as libc::pid_t, libc::RUSAGE_INFO_V4, (&raw mut usage).cast()) == 0
    };
    if !sampled || timebase.denom == 0 {
        return Sample::default();
    }
    let ticks = u128::from(usage.ri_user_time) + u128::from(usage.ri_system_time);
    let nanoseconds = ticks * u128::from(timebase.numer) / u128::from(timebase.denom);
    Sample {
        cpu_time_ms: (nanoseconds / 1_000_000) as u64,
        memory_kb: Some(usage.ri_resident_size / 1024),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn sample(_pid: u32) -> Sample {
    Sample::default()
}
