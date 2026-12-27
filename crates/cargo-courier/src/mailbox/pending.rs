//! The files of the messages that wait for a receipt. A published file is never changed.

use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;

use serde_json::Error;

use super::constants::MESSAGE_LIMITS;
use super::constants::PENDING_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::durable;
use super::durable::DurableError;
use super::lock::MailboxLock;
use super::record;
use super::record::RecordError;
use super::support;
use crate::budget::Budget;
use crate::identity::Checksum;
use crate::identity::MessageId;
use crate::message::StoredMessage;

/// A complete message file that no reader can find yet. The file goes away with this value, or at
/// its publication.
#[derive(Debug)]
#[must_use = "publish the message"]
pub(super) struct TemporaryMessage {
    id:     MessageId,
    /// The folder of the mailbox.
    folder: PathBuf,
    path:   PathBuf,
}

/// Why a message file was not written or not read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PendingError {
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

impl PendingError {
    /// Whether the file of the message is absent or damaged, so that a later read finds no message.
    pub(super) const fn is_lost(&self) -> bool {
        match self {
            Self::OtherMessage { .. } => true,
            Self::Record(_, error) => error.is_lost(),
            _ => false,
        }
    }

    /// The text of this error and of each error below it. A `JsonError` can quote the text of the
    /// message, so its own text is not here.
    pub(super) fn cause_text(&self) -> String {
        match self {
            Self::Record(_, RecordError::Json(_)) => {
                format!("{self}: the file holds no valid message")
            },
            cause => support::text_with_causes(cause),
        }
    }

    /// The text about a message that is lost for this cause.
    pub(super) fn into_loss_text(self) -> String {
        format!("a stored message is lost: {}", self.cause_text())
    }
}

impl TemporaryMessage {
    /// Gives the file its name in `pending/`.
    pub(super) fn publish(self, lock: &MailboxLock) -> Result<(), PendingError> {
        Ok(durable::publish(lock, &self.path, &file_name(self.id))?)
    }

    /// The size of the disk blocks of the file.
    pub(super) fn allocated_bytes(&self) -> Result<u64, PendingError> {
        Ok(durable::allocated_bytes(&self.path)?)
    }
}

impl Drop for TemporaryMessage {
    fn drop(&mut self) {
        // A published file has no temporary name.
        durable::remove_temporary(&self.folder, &self.path);
    }
}

/// The content of the file of `message`.
pub(super) fn to_bytes(message: &StoredMessage) -> Result<Vec<u8>, PendingError> {
    let bytes =
        serde_json::to_vec(message).map_err(|error| PendingError::Form(message.id, error))?;
    if bytes.len() > MESSAGE_LIMITS.bytes {
        return Err(PendingError::TooLarge(message.id));
    }
    Ok(bytes)
}

/// Writes the content of message `id` to `tmp/` and flushes it. It needs no lock, because no reader
/// uses the file.
pub(super) fn write_temporary(
    folder: &Path,
    id: MessageId,
    bytes: &[u8],
) -> Result<TemporaryMessage, PendingError> {
    let temporary = TemporaryMessage {
        id,
        folder: folder.to_owned(),
        path: durable::temporary_path(folder, OsStr::new(&id.to_string())),
    };
    durable::write_flushed(folder, &temporary.path, bytes)?;
    Ok(temporary)
}

/// Whether message `id` has its final file.
pub(super) fn is_published(folder: &Path, id: MessageId) -> Result<bool, PendingError> {
    let path = path(folder, id);
    Ok(path.try_exists().map_err(DurableError::at(&path))?)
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

/// The messages `ids` in this order.
pub(super) fn read_all(
    folder: &Path,
    ids: &[MessageId],
    budget: &mut Budget,
) -> Result<Vec<StoredMessage>, PendingError> {
    ids.iter().map(|id| read(folder, *id, budget)).collect()
}

/// The size of the disk blocks of the file of message `id`.
pub(super) fn allocated_bytes(folder: &Path, id: MessageId) -> Result<u64, PendingError> {
    Ok(durable::allocated_bytes(&path(folder, id))?)
}

/// Removes the files of the messages `ids`, and gives the size of their disk blocks. Before this
/// call, each message has a durable receipt or a name in `moved/`, or its sender got no result.
pub(super) fn remove(lock: &MailboxLock, ids: &[MessageId]) -> Result<u64, PendingError> {
    let files: Vec<_> = ids.iter().copied().map(file_name).collect();
    Ok(durable::remove(lock, &files)?)
}

/// The checksum of the body.
pub(super) fn checksum(message: &StoredMessage) -> Checksum { Checksum::of(&message.body) }

/// The path of the final file of message `id`.
pub(super) fn path(folder: &Path, id: MessageId) -> PathBuf { folder.join(file_name(id)) }

/// The file of message `id` in the folder of the mailbox.
fn file_name(id: MessageId) -> String { format!("{PENDING_FOLDER}/{id}{RECORD_SUFFIX}") }

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::PendingError;
    use super::RecordError;
    use crate::bounded::json_shape::JsonError;
    use crate::identity::MessageId;
    use crate::message::StoredMessage;

    #[test]
    fn the_text_of_a_loss_has_the_cause_and_not_the_content() {
        let id = MessageId::new();
        let syntax = serde_json::from_str::<StoredMessage>(r#""private""#).unwrap_err();
        assert!(syntax.to_string().contains("private"), "{syntax}");
        let damaged = "the file holds no valid message";
        for (error, cause) in [
            (RecordError::Json(syntax.into()), damaged),
            (
                RecordError::Json(JsonError::DuplicateKey("private".to_owned())),
                damaged,
            ),
            (RecordError::Missing, "the file does not exist"),
        ] {
            assert_eq!(
                PendingError::Record(id, error).into_loss_text(),
                format!("a stored message is lost: message {id} cannot be read: {cause}")
            );
        }
    }
}
