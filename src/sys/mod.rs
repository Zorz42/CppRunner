use std::io;
use std::process::{Child, Command};
use std::sync::Mutex;

#[cfg(unix)]
pub mod memory;
#[cfg(unix)]
pub mod sample;
#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{is_out_of_memory, limit, until_ended, wait};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{is_out_of_memory, limit, until_ended, wait};

#[cfg(not(any(unix, windows)))]
compile_error!("cpprunner supports only Unix and Windows");

/// Starts a program. Apple's systems cannot make a pipe that is closed on `exec` in one step, so a
/// program started by another thread in between would inherit it, and keep this program from seeing
/// the end of its input. There, programs start one at a time.
pub fn spawn(command: &mut Command) -> io::Result<Child> {
    static STARTING: Mutex<()> = Mutex::new(());
    let _starting = cfg!(target_vendor = "apple").then(|| STARTING.lock());
    command.spawn()
}
