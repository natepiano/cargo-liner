//! Why no fact about a process is known.

use std::io::Error;

use super::Pid;
use crate::bounded::ReadError;

/// Why no fact about a process is known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ProcessError {
    /// A live process can give empty text briefly while its program starts.
    /// This says nothing about the program.
    #[cfg(target_os = "linux")]
    #[error("the command line or the environment of process {0} is empty")]
    Empty(Pid),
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
    #[cfg(target_os = "linux")]
    #[error("the list of the processes is not readable")]
    List(#[source] Error),
    #[error("the process at the other end of the socket is not known")]
    Peer(#[source] Error),
}

/// The cause of a failed read.
pub(super) fn unreadable(pid: Pid, source: Error) -> ProcessError {
    super::require_own(pid)
        .err()
        .unwrap_or(ProcessError::Unreadable { pid, source })
}
