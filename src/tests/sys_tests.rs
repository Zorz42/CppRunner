use crate::sys::memory::{high_water_kb, own_peak_kb, peak_kb};
use crate::sys::sample::sample;
use crate::sys::until_ended;
use std::io::{Read, Write};
use std::sync::atomic::AtomicBool;

#[test]
fn reading_ends_with_the_program_while_the_pipe_is_open() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"written before the end").unwrap();
    let mut output = String::new();
    until_ended(reader, &AtomicBool::new(true))
        .read_to_string(&mut output)
        .unwrap();
    assert_eq!(output, "written before the end");
    drop(writer);
}

#[test]
fn writing_ends_with_the_program_while_the_pipe_is_full() {
    let (reader, writer) = std::io::pipe().unwrap();
    until_ended(writer, &AtomicBool::new(true))
        .write_all(&vec![0; 1 << 20])
        .unwrap_err();
    drop(reader);
}

#[test]
fn a_running_program_is_waited_for() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    let writing = std::thread::spawn(move || {
        for part in [b"a", b"b"] {
            std::thread::sleep(std::time::Duration::from_millis(50));
            writer.write_all(part).unwrap();
        }
    });
    let mut output = String::new();
    until_ended(reader, &AtomicBool::new(false))
        .read_to_string(&mut output)
        .unwrap();
    assert_eq!(output, "ab");
    writing.join().unwrap();
}

#[test]
fn the_peak_is_read_from_the_status() {
    assert_eq!(
        high_water_kb("Name:\tp1\nVmPeak:\t   99999 kB\nVmHWM:\t    1234 kB\nVmRSS:\t     999 kB\n"),
        Some(1234)
    );
    assert_eq!(high_water_kb("Name:\tp1\nState:\tZ (zombie)\n"), None);
    assert_eq!(high_water_kb(""), None);
}

#[test]
fn a_running_process_is_sampled() {
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_millis(100) {}
    let used = sample(std::process::id());
    assert!((20..60_000).contains(&used.cpu_time_ms), "{} ms", used.cpu_time_ms);
    let memory_kb = used.memory_kb.unwrap();
    assert!((500..4 << 20).contains(&memory_kb), "{memory_kb} kB");
    assert_eq!(own_peak_kb().is_some(), cfg!(target_os = "linux"));
}

#[test]
fn a_peak_that_may_be_this_process_s_is_not_the_program_s() {
    const MB: u64 = 1 << 10;
    // This process holds 1000 MB, so only a report well over that is the program's own.
    assert_eq!(peak_kb(1000 * MB, Some(2 * MB), Some(1000 * MB)), 2 * MB);
    assert_eq!(peak_kb(1005 * MB, Some(900 * MB), Some(1000 * MB)), 900 * MB);
    assert_eq!(peak_kb(1500 * MB, Some(1490 * MB), Some(1000 * MB)), 1500 * MB);
    // One that ended before it was sampled is small, and never over what was reported.
    assert_eq!(peak_kb(1000 * MB, None, Some(1000 * MB)), 4 * MB);
    assert_eq!(peak_kb(2 * MB, None, Some(10 * MB)), 2 * MB);
    // Without another measurement, the report has to do.
    assert_eq!(peak_kb(1000 * MB, None, None), 1000 * MB);
}
