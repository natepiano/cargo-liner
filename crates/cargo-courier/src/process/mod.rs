//! The identity and the state of a process.

mod constants;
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
use std::io::Error;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

#[cfg(target_os = "linux")]
use self::linux as platform;
#[cfg(target_os = "macos")]
use self::macos as platform;
use crate::bounded::ReadError;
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

/// Whether the process that had a `Pid` and a `ProcessStart` still runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Liveness {
    /// It runs, or the system refused the read and nothing proves its end.
    Alive,
    /// It exited. Its parent can still have to collect its status.
    Gone,
    /// Another process has its `Pid` now.
    Replaced,
}

/// Why no fact about a process is known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProcessError {
    #[error("process {0} does not run")]
    Gone(Pid),
    #[error("the record of process {pid} is not readable")]
    Unreadable { pid: Pid, source: Error },
    #[error("the record of process {0} has an unknown form")]
    Malformed(Pid),
    /// The budget is used up. This says nothing about the process.
    #[error("the budget does not permit the read of process {pid}")]
    Budget { pid: Pid, source: ReadError },
    #[error("the process at the other end of the socket is not known")]
    Peer(#[source] Error),
}

/// The part of the system record of a process that both platforms have.
struct ProcessRecord {
    start:  ProcessStart,
    parent: Pid,
}

pub(crate) fn process_start(pid: Pid, budget: &mut Budget) -> Result<ProcessStart, ProcessError> {
    platform::record(pid, budget).map(|record| record.start)
}

#[cfg_attr(not(test), expect(dead_code, reason = "first user: the routing index"))]
pub(crate) fn parent(pid: Pid, budget: &mut Budget) -> Result<Pid, ProcessError> {
    platform::record(pid, budget).map(|record| record.parent)
}

#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Claude route"))]
pub(crate) fn executable(pid: Pid) -> Result<PathBuf, ProcessError> { platform::executable(pid) }

/// The process that connected the other end of `socket`.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Claude route"))]
pub(crate) fn peer(socket: &UnixStream) -> Result<Pid, ProcessError> {
    platform::peer(socket).map_err(ProcessError::Peer)
}

/// Gives `ProcessError::Budget` when the budget does not permit the read.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the claims"))]
fn liveness(pid: Pid, start: &ProcessStart, budget: &mut Budget) -> Result<Liveness, ProcessError> {
    match process_start(pid, budget) {
        Ok(found) if found == *start => Ok(Liveness::Alive),
        Ok(_) => Ok(Liveness::Replaced),
        Err(ProcessError::Gone(_)) => Ok(Liveness::Gone),
        Err(error @ ProcessError::Budget { .. }) => Err(error),
        Err(_) => Ok(Liveness::Alive),
    }
}
