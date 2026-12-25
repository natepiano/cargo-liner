//! What a test needs to know about a process that runs.

#[cfg(target_os = "linux")]
use std::fs;
use std::io;
use std::io::ErrorKind;
#[cfg(target_os = "macos")]
use std::process::Command;
use std::thread;
use std::time::Duration;
use std::time::Instant;

const POLL_INTERVAL: Duration = Duration::from_millis(1);
/// The longest wait for a step of a process. A test that passes does not wait so long.
pub(crate) const WAIT_LIMIT: Duration = Duration::from_secs(30);

/// Asks `next` again after a short time until it gives a value.
pub(crate) fn poll<T>(mut next: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let start = Instant::now();
    loop {
        if let Some(value) = next()? {
            return Ok(value);
        }
        if start.elapsed() > WAIT_LIMIT {
            return Err(ErrorKind::TimedOut.into());
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// The start of a process in the form of a session record.
#[cfg(target_os = "linux")]
pub(crate) fn process_start(pid: u32) -> io::Result<String> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // The name of the process can have spaces. The start is field 22, and field 3 is the first one
    // after the name.
    text.rsplit(')')
        .next()
        .and_then(|fields| fields.split_ascii_whitespace().nth(19))
        .map(str::to_owned)
        .ok_or_else(|| ErrorKind::InvalidData.into())
}

/// The start of a process in the form of a session record.
#[cfg(target_os = "macos")]
pub(crate) fn process_start(pid: u32) -> io::Result<String> {
    let output = Command::new("/bin/ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
