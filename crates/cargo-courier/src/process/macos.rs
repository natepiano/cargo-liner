//! The process records of macOS from `libproc`.

use std::io;
use std::io::Error;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use jiff::Timestamp;
use libproc::bsd_info::BSDInfo;
use libproc::proc_pid;
use nix::sys::socket;
use nix::sys::socket::sockopt::LocalPeerPid;
use rustix::io::Errno;
use rustix::process;

use super::Pid;
use super::ProcessError;
use super::ProcessRecord;
use super::ProcessStart;
use super::constants::EXITED_STATUS;
use super::constants::FIND_EXITED;
use super::constants::START_FORMAT;
use crate::bounded::ReadError;
use crate::budget::Budget;

pub(super) fn record(pid: Pid, budget: &mut Budget) -> Result<ProcessRecord, ProcessError> {
    debit(budget).map_err(|source| ProcessError::Budget { pid, source })?;
    let info = proc_pid::pidinfo::<BSDInfo>(native(pid)?, FIND_EXITED)
        .map_err(|_| unreadable(pid, io::Error::last_os_error()))?;
    if info.pbi_status == EXITED_STATUS {
        return Err(ProcessError::Gone(pid));
    }
    let start = i64::try_from(info.pbi_start_tvsec)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .ok_or(ProcessError::Malformed(pid))?;
    Ok(ProcessRecord {
        start:  ProcessStart(start.strftime(START_FORMAT).to_string()),
        parent: Pid(info.pbi_ppid),
    })
}

/// Counts the record as one read, because `libproc` reads it with no `Read`.
fn debit(budget: &mut Budget) -> Result<(), ReadError> {
    budget.deadline.remaining()?;
    let bytes = size_of::<BSDInfo>() as u64;
    let reservation = budget.reads.reserve(bytes)?;
    budget.reads.settle(reservation, bytes);
    Ok(())
}

pub(super) fn executable(pid: Pid) -> Result<PathBuf, ProcessError> {
    proc_pid::pidpath(native(pid)?)
        .map(PathBuf::from)
        .map_err(|_| unreadable(pid, io::Error::last_os_error()))
}

pub(super) fn peer(socket: &UnixStream) -> io::Result<Pid> {
    let pid = socket::getsockopt(socket, LocalPeerPid)?;
    Ok(Pid(pid.unsigned_abs()))
}

/// The system gives no process a larger number than the native type holds.
fn native(pid: Pid) -> Result<i32, ProcessError> {
    i32::try_from(pid.0).map_err(|_| ProcessError::Gone(pid))
}

/// `libproc` gives its failure as text, so a signal check shows whether the process exists.
fn unreadable(pid: Pid, source: Error) -> ProcessError {
    let found = native(pid)
        .ok()
        .and_then(process::Pid::from_raw)
        .map_or(Err(Errno::SRCH), process::test_kill_process);
    if found == Err(Errno::SRCH) {
        ProcessError::Gone(pid)
    } else {
        ProcessError::Unreadable { pid, source }
    }
}
