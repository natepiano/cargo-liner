//! The endpoint file of the Courier and the wake that a sender writes to it.

use std::fs::File;
use std::io::ErrorKind;
use std::io::Write;
use std::net::Shutdown;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error as SerdeError;

use super::constants::COURIER_FOLDER;
use super::constants::COURIER_NAME_DIGITS;
use super::constants::DESCENT_STEPS;
use super::constants::ENDPOINT_FILE;
use super::constants::ENDPOINT_LIMITS;
use super::constants::PROTOCOL_VERSION;
use super::held_folder::HeldFolder;
use super::peer::PeerError;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::constants::CHECKSUM_PREFIX;
use crate::identity::Checksum;
use crate::identity::NativeId;
use crate::process;
use crate::process::Liveness;
use crate::process::Pid;
use crate::process::ProcessStart;
use crate::routing::DutyHolder;
use crate::stream;
use crate::stream::TimedStream;

/// The Courier process and its wake socket. `listen` writes this file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Endpoint {
    /// The conversation of the Courier. The name of the folder has only a part of its checksum.
    pub(super) session:     NativeId,
    /// The Claude process that started `listen`, directly or through other processes.
    pub(super) pid:         Pid,
    pub(super) start:       ProcessStart,
    pub(super) wake_socket: PathBuf,
}

impl Endpoint {
    /// Reads the endpoint of `holder` and requires that its Courier process runs.
    pub(super) fn of_holder(
        run_root: &Path,
        holder: &DutyHolder,
        budget: &mut Budget,
    ) -> Result<Self, EndpointError> {
        Self::read(run_root, &holder.session, budget)
    }

    /// Requires that the Courier process of `session` and its `listen` process run. This changes
    /// no file and sends no wake.
    pub(super) fn require_usable(
        run_root: &Path,
        session: &NativeId,
        budget: &mut Budget,
    ) -> Result<(), EndpointError> {
        Self::read(run_root, session, budget)?.require_listener(run_root)
    }

    fn read(
        run_root: &Path,
        session: &NativeId,
        budget: &mut Budget,
    ) -> Result<Self, EndpointError> {
        let path = folder(run_root, session).join(ENDPOINT_FILE);
        let file = File::open(path).map_err(|error| match error.kind() {
            ErrorKind::NotFound => EndpointError::Absent,
            _ => ReadError::Io(error).into(),
        })?;
        let text = bounded::read_capped(file, ENDPOINT_LIMITS.bytes, budget)?;
        let endpoint: Self = json_shape::parse(&text, ENDPOINT_LIMITS)?;
        if endpoint.session != *session {
            return Err(EndpointError::OtherConversation);
        }
        endpoint.require_live(budget)?;
        Ok(endpoint)
    }

    /// Requires that a `listen` process of this conversation runs. The file of a `listen` that a
    /// signal ended stays while the Courier runs, but its lock on the folder does not.
    fn require_listener(&self, run_root: &Path) -> Result<(), EndpointError> {
        if HeldFolder::is_held(&folder(run_root, &self.session)).map_err(ReadError::Io)? {
            Ok(())
        } else {
            Err(EndpointError::NoListener)
        }
    }

    pub(super) fn require_live(&self, budget: &mut Budget) -> Result<(), PeerError> {
        if process::liveness(self.pid, &self.start, budget)? == Liveness::Alive {
            Ok(())
        } else {
            Err(PeerError::NoCourier)
        }
    }

    /// Requires that the Courier process runs and started `pid`, directly or through a few others.
    pub(super) fn require_descendant(
        &self,
        mut pid: Pid,
        budget: &mut Budget,
    ) -> Result<(), PeerError> {
        self.require_live(budget)?;
        for _ in 0..DESCENT_STEPS {
            pid = process::parent(pid, budget)?;
            if pid == self.pid {
                return Ok(());
            }
        }
        Err(PeerError::NoDescendant)
    }

    /// Tells the Courier about the request and waits until `listen` closes the connection.
    pub(super) fn wake(
        &self,
        request_socket: PathBuf,
        budget: &mut Budget,
    ) -> Result<(), WakeError> {
        let wake = serde_json::to_vec(&Wake {
            version: PROTOCOL_VERSION,
            session: self.session.clone(),
            request_socket,
        })?;
        let stream = stream::connect(&self.wake_socket).map_err(ReadError::Io)?;
        let mut timed = TimedStream::new(&stream, budget.deadline);
        timed.write_all(&wake).map_err(ReadError::Io)?;
        stream.shutdown(Shutdown::Write).map_err(ReadError::Io)?;
        bounded::read_capped(timed, 0, budget)?;
        Ok(())
    }
}

/// Why a conversation has no usable endpoint.
#[derive(Debug, thiserror::Error)]
pub(super) enum EndpointError {
    #[error("the conversation of the Courier has no endpoint")]
    Absent,
    #[error("the endpoint of the Courier is not readable")]
    Read(#[from] ReadError),
    #[error("the endpoint of the Courier has an unknown form")]
    Form(#[from] JsonError),
    #[error("the endpoint names a different conversation")]
    OtherConversation,
    #[error("the endpoint is not the one of the duty holder")]
    OtherCourier,
    #[error("no `listen` process runs for the conversation of the Courier")]
    NoListener,
    #[error(transparent)]
    Peer(#[from] PeerError),
}

#[derive(Debug, thiserror::Error)]
pub(super) enum WakeError {
    #[error("write the wake")]
    Form(#[from] SerdeError),
    #[error("the Courier does not accept the wake")]
    Read(#[from] ReadError),
}

/// The call that names an open request. It carries no message text.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wake {
    #[serde(rename = "v")]
    pub(super) version:        u64,
    /// The conversation of the Courier.
    pub(super) session:        NativeId,
    pub(super) request_socket: PathBuf,
}

/// The folder of the Courier with the conversation `session`.
pub(super) fn folder(run_root: &Path, session: &NativeId) -> PathBuf {
    let (NativeId::Claude(id) | NativeId::Codex(id)) = session;
    let name: String = Checksum::of(id)
        .to_string()
        .chars()
        .skip(CHECKSUM_PREFIX.len())
        .take(COURIER_NAME_DIGITS)
        .collect();
    run_root.join(COURIER_FOLDER).join(name)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::NativeId;
    use super::PROTOCOL_VERSION;
    use super::Wake;
    use crate::constants::CONVERSATION_LENGTH;
    use crate::constants::SOCKET_PATH_BYTES;
    use crate::transport::claude::constants::WAKE_LIMITS;

    #[test]
    fn the_largest_wake_fits_its_limit() {
        let wake = serde_json::to_vec(&Wake {
            version:        PROTOCOL_VERSION,
            session:        NativeId::Claude("a".repeat(CONVERSATION_LENGTH)),
            request_socket: "a".repeat(SOCKET_PATH_BYTES - 1).into(),
        })
        .unwrap();
        assert!(wake.len() <= WAKE_LIMITS.bytes, "{}", wake.len());
    }
}
