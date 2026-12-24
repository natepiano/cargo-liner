//! A mailbox in a temporary folder and the messages of the scenarios.

use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::Mailbox;
use super::MailboxError;
use super::index::EntryState;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::pending;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::message::Timestamp;

pub(super) const WAIT: Duration = Duration::from_secs(10);

/// A mailbox in its own state folder.
pub(super) struct Fixture {
    root:                TempDir,
    pub(super) settings: Settings,
    pub(super) budget:   Budget,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let root = TempDir::new().unwrap();
        // A folder with no settings file gives the approved defaults.
        let settings = Settings::load(root.path());
        Self {
            root,
            settings,
            budget: budget(),
        }
    }

    pub(super) fn open(&mut self) -> Result<Mailbox, MailboxError> {
        let id = MailboxId::try_from("staff-s0a1b2c3d4e5").unwrap();
        Mailbox::open_in(self.root.path(), &id, &self.settings, &mut self.budget)
    }
}

pub(super) fn budget() -> Budget {
    Budget {
        reads:    ReadAllowance::new(64 * 1_024 * 1_024),
        deadline: Deadline::after(WAIT),
    }
}

pub(super) fn time(text: &str) -> Timestamp { Timestamp::try_from(text).unwrap() }

pub(super) fn message(body: &str) -> StoredMessage { message_from("session:a", body) }

/// A message of the conversation `sender`.
pub(super) fn message_from(sender: &str, body: &str) -> StoredMessage {
    serde_json::from_value(json!({
        "id": MessageId::new(),
        "from": { "name": "builder", "identity": { "kind": "session", "native_id": sender } },
        "sender_family": "claude",
        "to": "director",
        "address_type": "name",
        "recipient": { "kind": "staff", "staff_id": "s0a1b2c3d4e5" },
        "reply_route": { "address": "session:a", "machine": "laptop" },
        "sent_at": "2026-02-28T10:00:00Z",
        "priority": "routine",
        "body": body,
    }))
    .unwrap()
}

/// The index entry of a pending message, with a size that no scenario reads.
pub(super) fn index_entry(message: &StoredMessage) -> IndexEntry {
    IndexEntry {
        id:       message.id,
        priority: message.priority,
        bytes:    500,
        checksum: pending::checksum(message),
        sent_at:  message.sent_at,
        sender:   SenderKey::from(message),
        state:    EntryState::Pending,
    }
}

/// Publishes `message` and gives its index entry.
pub(super) fn publish(
    lock: &MailboxLock,
    message: &StoredMessage,
    priority: Priority,
) -> IndexEntry {
    let temporary = pending::write_temporary(lock.folder(), message).unwrap();
    let bytes = temporary.bytes;
    temporary.publish(lock).unwrap();
    IndexEntry {
        priority,
        bytes,
        ..index_entry(message)
    }
}

pub(super) fn stored(folder: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(folder.join(file)).unwrap()).unwrap()
}
