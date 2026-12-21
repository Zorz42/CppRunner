//! Peak memory on Linux, where `wait4` counts what a process held before `exec` towards its peak. A
//! program is forked from this process, so that is this process's memory, not the program's.

use std::fs::read_to_string;
use std::path::Path;

/// What `wait4` reports is the program's own peak if it is over this process's by more than this,
/// as the kernel counts memory only roughly.
const MARGIN_KB: u64 = 16 << 10;

/// The most a program that ended before it was first sampled is taken to have used.
const UNSAMPLED_KB: u64 = 4 << 10;

/// The peak in the text of a `/proc/<pid>/status`, which starts anew at `exec`. A process that has
/// ended has none.
pub fn high_water_kb(status: &str) -> Option<u64> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?
        .trim()
        .strip_suffix("kB")?
        .trim_end()
        .parse()
        .ok()
}

/// This process's peak, or `None` where `wait4` can be trusted or there is no `/proc`.
pub fn own_peak_kb() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    high_water_kb(&read_to_string("/proc/self/status").ok()?)
}

/// The highest peak so far of a program and the processes it started, as `wait4` also takes the
/// highest of them. A compiler does its work in such processes.
pub fn sample_kb(pid: u32) -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let mut peak = None;
    let mut pending = vec![pid.to_string()];
    while let Some(pid) = pending.pop() {
        let process = Path::new("/proc").join(&pid);
        peak = peak.max(
            read_to_string(process.join("status"))
                .ok()
                .and_then(|status| high_water_kb(&status)),
        );
        if let Ok(children) = read_to_string(process.join("task").join(&pid).join("children")) {
            pending.extend(children.split_whitespace().map(str::to_owned));
        }
    }
    peak
}

/// The program's peak: what `wait4` `reported` if that cannot be this process's memory, and the
/// highest sample otherwise, which misses only what the program allocated just before it ended.
pub fn peak_kb(reported: u64, sampled: Option<u64>, own_peak: Option<u64>) -> u64 {
    match own_peak {
        Some(own_peak) if reported <= own_peak + MARGIN_KB => sampled.unwrap_or(UNSAMPLED_KB).min(reported),
        _ => reported,
    }
}
