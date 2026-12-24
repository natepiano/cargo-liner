//! The process records of macOS from `libproc`.

use std::io;
use std::io::Error;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use chrono::DateTime;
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

pub(super) fn record(pid: Pid) -> Result<ProcessRecord, ProcessError> {
    let info = proc_pid::pidinfo::<BSDInfo>(native(pid)?, FIND_EXITED)
        .map_err(|_| unreadable(pid, io::Error::last_os_error()))?;
    if info.pbi_status == EXITED_STATUS {
        return Err(ProcessError::Gone(pid));
    }
    let start = i64::try_from(info.pbi_start_tvsec)
        .ok()
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
        .ok_or(ProcessError::Malformed(pid))?;
    Ok(ProcessRecord {
        start:  ProcessStart(start.format(START_FORMAT).to_string()),
        parent: Pid(info.pbi_ppid),
    })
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
