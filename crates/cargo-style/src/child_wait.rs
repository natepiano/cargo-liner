//! Wait for a child with a time limit and read its output from files.

use std::fs::File;
use std::io;
use std::io::Read as _;
use std::io::Seek as _;
use std::process::Child;
use std::process::ExitStatus;
use std::thread;
use std::time::Duration;
use std::time::Instant;

pub(crate) enum ChildWait {
    Exited(ExitStatus),
    TimedOut,
}

pub(crate) fn wait_for_exit(
    child: &mut Child,
    timeout: Duration,
    poll_interval: Duration,
) -> io::Result<ChildWait> {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(ChildWait::Exited(status));
        }
        let remaining = timeout.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            return Ok(ChildWait::TimedOut);
        }
        thread::sleep(remaining.min(poll_interval));
    }
}

pub(crate) fn read_output(file: &mut File) -> io::Result<Vec<u8>> {
    file.rewind()?;
    let mut bytes = Vec::new();
    let _ = file.read_to_end(&mut bytes)?;
    Ok(bytes)
}
