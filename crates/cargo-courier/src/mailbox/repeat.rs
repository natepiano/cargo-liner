//! The record of repeated texts. The last counted message of a text is not counted again.

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;

use super::constants::REPEAT_ENTRY_BYTES;
use super::constants::REPEAT_ENTRY_VALUES;
use super::constants::REPEAT_FILE;
use super::durable;
use super::durable::DurableError;
use super::lock::MailboxLock;
use super::record;
use super::record::RecordError;
use crate::budget::Budget;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::identity::MessageId;
use crate::message::Protection;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::message::Timestamp;

/// Whether the repeat rule holds a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RepeatDecision {
    Pass,
    /// The message is copy number `copy` of one text from one sender.
    Hold {
        copy: u64,
    },
}

/// Why a message was not counted.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RepeatError {
    #[error("the repeat record cannot be read")]
    Record(#[from] RecordError),
    #[error("the repeat record has no JSON form")]
    Form(#[from] Error),
    #[error(transparent)]
    Durable(#[from] DurableError),
}

/// The texts of the last window. The text with the oldest last copy is the first one.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepeatRecord {
    entries: Vec<RepeatEntry>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepeatEntry {
    /// The checksum of the sender key and the body.
    fingerprint: Checksum,
    count:       u64,
    last:        Timestamp,
    /// The last counted message.
    id:          MessageId,
}

/// Counts `message` as one more copy of its text. The same message again gets the same decision and
/// is not counted.
pub(super) fn count(
    lock: &MailboxLock,
    message: &StoredMessage,
    protection: Protection,
    now: Timestamp,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<RepeatDecision, RepeatError> {
    if protection == Protection::Protected {
        return Ok(RepeatDecision::Pass);
    }
    let limits = &settings.repeats;
    let keys = usize::try_from(limits.keys).unwrap_or(usize::MAX);
    let path = lock.folder().join(REPEAT_FILE);
    let shape = record::list_limits(keys, REPEAT_ENTRY_BYTES, REPEAT_ENTRY_VALUES);
    let mut record: RepeatRecord = match record::read(&path, shape, budget) {
        Err(RecordError::Missing) => RepeatRecord::default(),
        record => record?,
    };
    let entries = &mut record.entries;
    entries.retain(|entry| now < entry.last.plus(limits.window));

    let text = format!("{}\n{}", SenderKey::from(message), message.body);
    let fingerprint = Checksum::of(text);
    let stored = entries
        .iter()
        .position(|entry| entry.fingerprint == fingerprint)
        .map(|position| entries.remove(position));
    let copy = match stored {
        Some(entry) if entry.id == message.id => return Ok(decision(entry.count, settings)),
        Some(entry) => entry.count.saturating_add(1),
        None => 1,
    };
    let excess = (entries.len() + 1).saturating_sub(keys);
    entries.drain(..excess);
    entries.push(RepeatEntry {
        fingerprint,
        count: copy,
        last: now,
        id: message.id,
    });
    durable::replace(lock, &path, &serde_json::to_vec(&record)?)?;
    Ok(decision(copy, settings))
}

const fn decision(copy: u64, settings: &Settings) -> RepeatDecision {
    if copy < settings.repeats.count {
        RepeatDecision::Pass
    } else {
        RepeatDecision::Hold { copy }
    }
}
