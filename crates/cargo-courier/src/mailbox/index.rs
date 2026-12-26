//! The index of the pending mail. It holds no body.

use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::constants::INDEX_FILE;
use super::constants::INDEX_LIMITS;
use super::pending;
use super::record;
use super::record::RecordError;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::message::Timestamp;

/// Whether a delivery has the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EntryState {
    Pending,
    Claimed(DeliveryId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "EntryRecord", into = "EntryRecord")]
pub(crate) struct IndexEntry {
    pub(super) id:       MessageId,
    pub(super) priority: Priority,
    /// The size of the stored file.
    pub(crate) bytes:    u64,
    /// The checksum of the body.
    pub(super) checksum: Checksum,
    pub(super) sent_at:  Timestamp,
    pub(super) sender:   SenderKey,
    pub(super) state:    EntryState,
}

impl IndexEntry {
    /// The entry of a message that no delivery has. Its file has `bytes` bytes.
    pub(super) fn pending(message: &StoredMessage, bytes: u64) -> Self {
        Self {
            id: message.id,
            priority: message.priority,
            bytes,
            checksum: pending::checksum(message),
            sent_at: message.sent_at,
            sender: SenderKey::from(message),
            state: EntryState::Pending,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StateRecord {
    Pending,
    Claimed,
}

/// The file form of an entry.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EntryRecord {
    id:       MessageId,
    priority: Priority,
    bytes:    u64,
    checksum: Checksum,
    sent_at:  Timestamp,
    sender:   SenderKey,
    state:    StateRecord,
    delivery: Option<DeliveryId>,
}

/// The state of the entry and its delivery ID do not agree.
#[derive(Debug, thiserror::Error)]
#[error("the entry of message {0} has a state that does not agree with its delivery")]
struct EntryError(MessageId);

impl From<IndexEntry> for EntryRecord {
    fn from(entry: IndexEntry) -> Self {
        let (state, delivery) = match entry.state {
            EntryState::Pending => (StateRecord::Pending, None),
            EntryState::Claimed(delivery) => (StateRecord::Claimed, Some(delivery)),
        };
        Self {
            id: entry.id,
            priority: entry.priority,
            bytes: entry.bytes,
            checksum: entry.checksum,
            sent_at: entry.sent_at,
            sender: entry.sender,
            state,
            delivery,
        }
    }
}

impl TryFrom<EntryRecord> for IndexEntry {
    type Error = EntryError;

    fn try_from(record: EntryRecord) -> Result<Self, Self::Error> {
        let state = match (record.state, record.delivery) {
            (StateRecord::Pending, None) => EntryState::Pending,
            (StateRecord::Claimed, Some(delivery)) => EntryState::Claimed(delivery),
            _ => return Err(EntryError(record.id)),
        };
        Ok(Self {
            id: record.id,
            priority: record.priority,
            bytes: record.bytes,
            checksum: record.checksum,
            sent_at: record.sent_at,
            sender: record.sender,
            state,
        })
    }
}

/// The pending mail in arrival order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Index {
    pub(super) version: u64,
    pub(super) entries: Vec<IndexEntry>,
}

impl Index {
    /// The index of a mailbox with no mail.
    pub(super) const fn first() -> Self {
        Self {
            version: 1,
            entries: Vec::new(),
        }
    }

    pub(super) fn read(folder: &Path, budget: &mut Budget) -> Result<Self, RecordError> {
        record::read(&folder.join(INDEX_FILE), INDEX_LIMITS, budget)
    }

    /// The content of the file, which `read` accepts.
    pub(super) fn to_bytes(&self) -> Result<Vec<u8>, JsonError> {
        record::to_bytes(self, INDEX_LIMITS)
    }

    pub(super) fn find(&self, id: MessageId) -> Option<&IndexEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// The first message of `priority` that no delivery has.
    pub(crate) fn oldest_unclaimed(&self, priority: Priority) -> Option<&IndexEntry> {
        self.unclaimed(priority).next()
    }

    /// The messages that `delivery` has, in arrival order.
    pub(super) fn claimed(&self, delivery: DeliveryId) -> impl Iterator<Item = &IndexEntry> {
        self.entries
            .iter()
            .filter(move |entry| entry.state == EntryState::Claimed(delivery))
    }

    /// The messages of `priority` that no delivery has, in arrival order.
    pub(super) fn unclaimed(&self, priority: Priority) -> impl Iterator<Item = &IndexEntry> {
        self.entries
            .iter()
            .filter(move |entry| entry.priority == priority && entry.state == EntryState::Pending)
    }
}
