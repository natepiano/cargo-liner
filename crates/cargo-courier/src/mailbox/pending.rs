//! The files of the messages that wait for a receipt. A published file is never changed.

use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Error;
use sha2::Digest;
use sha2::Sha256;

use super::constants::MESSAGE_LIMITS;
use super::constants::PENDING_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::durable;
use super::durable::DurableError;
use super::lock::MailboxLock;
use super::record;
use super::record::RecordError;
use crate::budget::Budget;
use crate::identity::Checksum;
use crate::identity::MessageId;
use crate::message::StoredMessage;

/// A complete message file that no reader can find yet.
#[derive(Debug)]
#[must_use = "publish the message, or remove its file"]
pub(super) struct TemporaryMessage {
    id:               MessageId,
    path:             PathBuf,
    /// The size of the file.
    pub(super) bytes: u64,
}

/// Why a message file was not written or not read.
#[derive(Debug, thiserror::Error)]
pub(super) enum PendingError {
    #[error("message {0} has no JSON form")]
    Form(MessageId, #[source] Error),
    #[error("the file of message {0} is larger than its limit")]
    TooLarge(MessageId),
    #[error("message {0} cannot be read")]
    Record(MessageId, #[source] RecordError),
    #[error("the file has message {found}, not message {expected}")]
    OtherMessage {
        expected: MessageId,
        found:    MessageId,
    },
    #[error(transparent)]
    Durable(#[from] DurableError),
}

impl TemporaryMessage {
    /// Gives the file its name in `pending/`.
    pub(super) fn publish(self, lock: &MailboxLock) -> Result<(), PendingError> {
        Ok(durable::publish(
            lock,
            &self.path,
            &path(lock.folder(), self.id),
        )?)
    }
}

/// Writes the message to `tmp/` and flushes it. It needs no lock, because no reader uses the file.
pub(super) fn write_temporary(
    folder: &Path,
    message: &StoredMessage,
) -> Result<TemporaryMessage, PendingError> {
    let id = message.id;
    let bytes = serde_json::to_vec(message).map_err(|error| PendingError::Form(id, error))?;
    if bytes.len() > MESSAGE_LIMITS.bytes {
        return Err(PendingError::TooLarge(id));
    }
    let path = durable::temporary_path(folder, OsStr::new(&id.to_string()));
    durable::write_flushed(&path, &bytes)?;
    Ok(TemporaryMessage {
        id,
        path,
        bytes: bytes.len() as u64,
    })
}

pub(super) fn read(
    folder: &Path,
    id: MessageId,
    budget: &mut Budget,
) -> Result<StoredMessage, PendingError> {
    let message: StoredMessage = record::read(&path(folder, id), MESSAGE_LIMITS, budget)
        .map_err(|error| PendingError::Record(id, error))?;
    if message.id != id {
        return Err(PendingError::OtherMessage {
            expected: id,
            found:    message.id,
        });
    }
    Ok(message)
}

/// The checksum of the body.
pub(super) fn checksum(message: &StoredMessage) -> Checksum {
    Checksum::from(<[u8; 32]>::from(Sha256::digest(&message.body)))
}

fn path(folder: &Path, id: MessageId) -> PathBuf {
    folder
        .join(PENDING_FOLDER)
        .join(format!("{id}{RECORD_SUFFIX}"))
}
