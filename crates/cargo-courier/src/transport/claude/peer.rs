//! The program at the other end of a socket.

#[cfg(target_os = "linux")]
use std::io::Error;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use crate::process;
use crate::process::Pid;
use crate::process::ProcessError;

/// Why a process is not a valid peer.
#[derive(Debug, thiserror::Error)]
pub(super) enum PeerError {
    #[error(transparent)]
    Process(#[from] ProcessError),
    #[error("the peer runs a different program")]
    OtherProgram,
    #[error("the process does not descend from the Courier process")]
    NoDescendant,
    #[error("the Courier process does not run")]
    NoCourier,
    #[cfg(target_os = "linux")]
    #[error("the end of the Courier process cannot be watched")]
    Watch(#[source] Error),
}

/// The executable of this process. A new version at the same path is the same program.
#[derive(Debug)]
pub(super) struct Program {
    executable: PathBuf,
}

impl Program {
    /// Linux changes the path of a running program after the file is replaced, so a process that
    /// stays active must call this at its start.
    pub(super) fn current() -> Result<Self, ProcessError> {
        Ok(Self {
            executable: process::executable(Pid::from(std::process::id()))?,
        })
    }

    /// Requires that the process at the other end of `stream` runs this program.
    pub(super) fn require(&self, stream: &UnixStream) -> Result<Pid, PeerError> {
        let pid = process::peer(stream)?;
        if process::executable(pid)? == self.executable {
            Ok(pid)
        } else {
            Err(PeerError::OtherProgram)
        }
    }
}
