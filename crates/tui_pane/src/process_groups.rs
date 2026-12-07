//! Unix process-group signals and process table probes.

use std::io;
use std::io::ErrorKind;

use rustix::process::Pid;
use rustix::process::Signal;
use rustix::process::getpgrp;
use rustix::process::kill_process_group;
use rustix::process::test_kill_process;
use rustix::process::test_kill_process_group;

/// Send `SIGKILL` to the process group.
///
/// # Errors
///
/// Return an error if the group ID is invalid or the signal fails.
/// Use `protected_group_error` if the ID names the caller's group.
pub fn hard_kill_process_group(
    process_group_id: u32,
    protected_group_error: &str,
) -> io::Result<()> {
    signal_process_group(process_group_id, Signal::KILL, protected_group_error)
}

/// Return true if `kill(pid, 0)` reaches the process.
///
/// A process that exits stays reachable until its parent reaps it.
/// A false result can also indicate an invalid PID or insufficient permission.
#[must_use]
pub fn process_exists(process_id: u32) -> bool {
    signal_target_pid(process_id).is_ok_and(|target_pid| test_kill_process(target_pid).is_ok())
}

/// Return true if `kill(-pgid, 0)` reaches the process group.
#[must_use]
pub fn process_group_exists(process_group_id: u32) -> bool {
    signal_target_pid(process_group_id)
        .is_ok_and(|process_group_pid| test_kill_process_group(process_group_pid).is_ok())
}

/// Send `SIGTERM` to the process group.
///
/// # Errors
///
/// Return an error if the group ID is invalid or the signal fails.
/// Use `protected_group_error` if the ID names the caller's group.
pub fn terminate_process_group(
    process_group_id: u32,
    protected_group_error: &str,
) -> io::Result<()> {
    signal_process_group(process_group_id, Signal::TERM, protected_group_error)
}

/// Convert a process or group ID to the [`Pid`] that the signal and probe functions accept.
fn signal_target_pid(process_id: u32) -> io::Result<Pid> {
    let raw_pid = i32::try_from(process_id)
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "signal target exceeds pid_t"))?;
    Pid::from_raw(raw_pid)
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "signal target must be nonzero"))
}

fn signal_process_group(
    process_group_id: u32,
    signal: Signal,
    protected_group_error: &str,
) -> io::Result<()> {
    let target_pid = signal_target_pid(process_group_id)?;
    if target_pid == getpgrp() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            protected_group_error.to_owned(),
        ));
    }
    kill_process_group(target_pid, signal).map_err(io::Error::from)
}
