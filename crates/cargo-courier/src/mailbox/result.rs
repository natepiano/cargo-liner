//! What the mailbox knows about one message ID.

use std::num::NonZeroU64;

use serde::Deserialize;
use serde::Serialize;

use super::Mailbox;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::pending;
use super::receipts;
use super::receipts::ReceiptEntry;
use super::receipts::ReceiptError;
use super::receipts::ReceiptResult;
use super::record::RecordError;
use super::schedule::Schedule;
use super::schedule::ScheduleError;
use crate::budget::Budget;
use crate::constants::HomeError;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::message::Timestamp;

/// A question about one message. Only its sender gets an answer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ResultQuery {
    pub(crate) id:        MessageId,
    pub(crate) sender:    SenderKey,
    pub(crate) recipient: MailboxId,
}

impl From<&StoredMessage> for ResultQuery {
    fn from(message: &StoredMessage) -> Self {
        Self {
            id:        message.id,
            sender:    SenderKey::from(message),
            recipient: message.mailbox(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StoredResult {
    Saved,
    Claimed {
        delivery: DeliveryId,
    },
    Confirmed {
        at: Timestamp,
    },
    Failed {
        at: Timestamp,
    },
    /// The mailbox has no record for this sender. It never means a failure.
    Unknown,
}

impl From<EntryState> for StoredResult {
    fn from(state: EntryState) -> Self {
        match state {
            EntryState::Pending => Self::Saved,
            EntryState::Claimed(delivery) => Self::Claimed { delivery },
        }
    }
}

impl From<&ReceiptEntry> for StoredResult {
    fn from(entry: &ReceiptEntry) -> Self {
        match entry.result {
            ReceiptResult::Confirmed => Self::Confirmed { at: entry.at },
            ReceiptResult::Failed | ReceiptResult::Rejected => Self::Failed { at: entry.at },
        }
    }
}

/// What two uses of one message ID must have in common.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MessageFacts {
    id:        MessageId,
    sender:    SenderKey,
    recipient: MailboxId,
    priority:  Priority,
    sent_at:   Timestamp,
    checksum:  Checksum,
}

impl MessageFacts {
    /// The facts of a message in the index of `recipient`.
    pub(super) fn from_index(entry: IndexEntry, recipient: MailboxId) -> Self {
        Self {
            id: entry.id,
            sender: entry.sender,
            recipient,
            priority: entry.priority,
            sent_at: entry.sent_at,
            checksum: entry.checksum,
        }
    }
}

impl From<ReceiptEntry> for MessageFacts {
    fn from(entry: ReceiptEntry) -> Self {
        Self {
            id:        entry.id,
            sender:    entry.sender,
            recipient: entry.recipient,
            priority:  entry.priority,
            sent_at:   entry.sent_at,
            checksum:  entry.checksum,
        }
    }
}

impl From<&StoredMessage> for MessageFacts {
    fn from(message: &StoredMessage) -> Self {
        Self {
            id:        message.id,
            sender:    SenderKey::from(message),
            recipient: message.mailbox(),
            priority:  message.priority,
            sent_at:   message.sent_at,
            checksum:  pending::checksum(message),
        }
    }
}

/// Whether a message is the stored one or another message with its ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Sameness {
    Same,
    Different,
}

/// Why the stored result was not read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ResultError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Receipt(#[from] ReceiptError),
    #[error(transparent)]
    Schedule(#[from] ScheduleError),
    #[error("the index cannot be read")]
    Index(#[from] RecordError),
}

/// Reads the stored result of one message. It takes no lock, and reads no body and no claim.
pub(super) fn lookup(
    mailbox: &Mailbox,
    query: &ResultQuery,
    budget: &mut Budget,
) -> Result<StoredResult, ResultError> {
    let pages = match Schedule::read(&mailbox.folder, budget) {
        // The mailbox never had a message, or a cleanup removed its files.
        Err(ScheduleError::Record(RecordError::Missing)) => return Ok(StoredResult::Unknown),
        schedule => schedule?.receipt_pages,
    };
    if let Some(result) = receipt(mailbox, query, pages, budget)? {
        return Ok(result);
    }
    if let Some(entry) = Index::read(&mailbox.folder, budget)?.find(query.id) {
        if (&entry.sender, &mailbox.id) != (&query.sender, &query.recipient) {
            return Ok(StoredResult::Unknown);
        }
        return Ok(entry.state.into());
    }
    // A delivery that ends between the two reads stores the receipt before it removes the entry.
    Ok(receipt(mailbox, query, pages, budget)?.unwrap_or(StoredResult::Unknown))
}

fn receipt(
    mailbox: &Mailbox,
    query: &ResultQuery,
    pages: NonZeroU64,
    budget: &mut Budget,
) -> Result<Option<StoredResult>, ReceiptError> {
    let entry = receipts::find(&mailbox.folder, query.id, pages, budget)?;
    Ok(entry.map(|entry| {
        if entry.sender != query.sender || entry.recipient != query.recipient {
            return StoredResult::Unknown;
        }
        StoredResult::from(&entry)
    }))
}

pub(super) fn same_message(stored: &MessageFacts, message: &StoredMessage) -> Sameness {
    if *stored == MessageFacts::from(message) {
        Sameness::Same
    } else {
        Sameness::Different
    }
}
