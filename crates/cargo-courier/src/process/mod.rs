//! The identity and the state of a process.

mod constants;
mod error;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests;

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process;

use rustix::io::Errno;
use rustix::process as system_process;
use serde::Deserialize;
use serde::Serialize;

pub(crate) use self::constants::FDINFO_BYTES;
pub(crate) use self::constants::RECORD_BYTES;
pub(crate) use self::error::ProcessError;
#[cfg(target_os = "linux")]
use self::linux as platform;
#[cfg(target_os = "linux")]
pub(crate) use self::linux::arguments;
#[cfg(target_os = "linux")]
pub(crate) use self::linux::named;
#[cfg(target_os = "linux")]
pub(crate) use self::linux::visit_environment;
#[cfg(target_os = "linux")]
pub(crate) use self::linux::visit_writable_files;
#[cfg(target_os = "macos")]
use self::macos as platform;
use crate::budget::Budget;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pid(u32);

impl From<u32> for Pid {
    fn from(pid: u32) -> Self { Self(pid) }
}

impl Display for Pid {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { self.0.fmt(formatter) }
}

/// The start of a process in the form of `procStart` in a Claude session record: clock ticks on
/// Linux and the `lstart` text of `ps` on macOS. A `Pid` and its start name one process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProcessStart(String);

/// One process. Another process never has the same identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProcessIdentity {
    pub(crate) pid:   Pid,
    pub(crate) start: ProcessStart,
}

impl ProcessIdentity {
    /// This process.
    pub(crate) fn current(budget: &mut Budget) -> Result<Self, ProcessError> {
        let pid = Pid::from(process::id());
        Ok(Self {
            pid,
            start: process_start(pid, budget)?,
        })
    }

    pub(crate) fn liveness(&self, budget: &mut Budget) -> Result<Liveness, ProcessError> {
        liveness(self.pid, &self.start, budget)
    }
}

/// Whether the process that had a `Pid` and a `ProcessStart` still runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Liveness {
    /// It runs, or the system refused the read and nothing proves its end.
    Alive,
    /// It exited. Its parent can still have to collect its status.
    Gone,
    /// Another process has its `Pid` now.
    Replaced,
}

/// The part of the system record of a process that both platforms have.
struct ProcessRecord {
    start:  ProcessStart,
    parent: Pid,
}

pub(crate) fn process_start(pid: Pid, budget: &mut Budget) -> Result<ProcessStart, ProcessError> {
    platform::record(pid, budget).map(|record| record.start)
}

pub(crate) fn parent(pid: Pid, budget: &mut Budget) -> Result<Pid, ProcessError> {
    platform::record(pid, budget).map(|record| record.parent)
}

/// On Linux, `ProcessError::Gone` can also mean that only the first thread of the process ended.
pub(crate) fn executable(pid: Pid) -> Result<PathBuf, ProcessError> { platform::executable(pid) }

/// The process that connected the other end of `socket`.
pub(crate) fn peer(socket: &UnixStream) -> Result<Pid, ProcessError> {
    platform::peer(socket).map_err(ProcessError::Peer)
}

/// Checks that the process exists and that it does not belong to another user. The check sends no
/// signal.
pub(crate) fn require_own(pid: Pid) -> Result<(), ProcessError> {
    let found = i32::try_from(pid.0)
        .ok()
        .and_then(system_process::Pid::from_raw)
        .map_or(Err(Errno::SRCH), system_process::test_kill_process);
    match found {
        Err(Errno::SRCH) => Err(ProcessError::Gone(pid)),
        Err(Errno::PERM) => Err(ProcessError::OtherUser(pid)),
        _ => Ok(()),
    }
}

/// Gives `ProcessError::Budget` when the budget does not permit the read.
///
/// Only processes of the current user are recorded, so `ProcessError::OtherUser` means that another
/// process has the `Pid` now.
pub(crate) fn liveness(
    pid: Pid,
    start: &ProcessStart,
    budget: &mut Budget,
) -> Result<Liveness, ProcessError> {
    match process_start(pid, budget) {
        Ok(found) if found == *start => Ok(Liveness::Alive),
        Ok(_) | Err(ProcessError::OtherUser(_)) => Ok(Liveness::Replaced),
        Err(ProcessError::Gone(_)) => Ok(Liveness::Gone),
        Err(error @ ProcessError::Budget { .. }) => Err(error),
        Err(_) => Ok(Liveness::Alive),
    }
}
