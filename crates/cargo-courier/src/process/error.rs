//! Why no fact about a process is known.

use std::io::Error;

use rustix::io::Errno;
use rustix::process;

use super::Pid;
use crate::bounded::ReadError;

/// Why no fact about a process is known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProcessError {
    #[error("process {0} does not run")]
    Gone(Pid),
    #[error("process {0} belongs to another user")]
    OtherUser(Pid),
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

/// The cause of a failed read. A signal check shows whether the process exists and whether it
/// belongs to another user.
pub(super) fn unreadable(pid: Pid, source: Error) -> ProcessError {
    let found = i32::try_from(pid.0)
        .ok()
        .and_then(process::Pid::from_raw)
        .map_or(Err(Errno::SRCH), process::test_kill_process);
    match found {
        Err(Errno::SRCH) => ProcessError::Gone(pid),
        Err(Errno::PERM) => ProcessError::OtherUser(pid),
        _ => ProcessError::Unreadable { pid, source },
    }
}
