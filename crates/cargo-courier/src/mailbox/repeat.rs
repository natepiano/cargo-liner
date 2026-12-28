//! The record of repeated texts. The last counted messages of a text are not counted again.

use serde::Deserialize;
use serde::Serialize;

use super::MailboxError;
use super::constants::REPEAT_COPIES;
use super::constants::REPEAT_FILE;
use super::constants::REPEAT_LIMITS;
use super::constants::REPEAT_TEXTS;
use super::durable;
use super::durable::Flush;
use super::lock::MailboxLock;
use super::record;
use super::record::RecordError;
use super::settlement;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::budget::Deadline;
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

/// Stored mail keeps the decision even if the write fails.
/// Direct mail can undo only a count that this attempt added.
#[derive(Debug)]
pub(super) struct Count {
    pub(super) decision: RepeatDecision,
    pub(super) change:   Result<CopyChange, MailboxError>,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum CopyChange {
    Added,
    Unchanged,
}

impl CopyChange {
    /// A stored admission keeps its original failure if removal also fails.
    pub(super) fn undo(
        self,
        lock: &MailboxLock,
        id: MessageId,
        settings: &Settings,
        deadline: Deadline,
    ) {
        if matches!(self, Self::Added) {
            let _ = take_back(lock, id, settings, deadline);
        }
    }
}

/// One counted message.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CountedCopy {
    id: MessageId,
    at: Timestamp,
}

/// One text of one sender.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepeatEntry {
    /// The checksum of the sender key and the body.
    fingerprint: Checksum,
    count:       u64,
    /// The last counted copies in the order of their count, direct, stored or held. The number of
    /// copies has the limit `REPEAT_COPIES`.
    copies:      Vec<CountedCopy>,
}

impl RepeatEntry {
    /// Whether the last copy is inside the window at `now`. A copy from the future is inside only
    /// when the permitted difference of two clocks explains it.
    fn is_recent(&self, now: Timestamp, settings: &Settings) -> bool {
        self.copies.last().is_some_and(|last| {
            now < last.at.plus(settings.repeats.window) && last.at.since(now) <= settings.clock_skew
        })
    }

    /// The current number of `id`. Removing an earlier copy reduces this number.
    fn number_of(&self, id: MessageId) -> Option<u64> {
        let later = self.copies.iter().rev().position(|copy| copy.id == id)?;
        Some(self.count.saturating_sub(later as u64))
    }
}

/// The texts of the last window. The text with the oldest last copy is the first one.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepeatRecord {
    entries: Vec<RepeatEntry>,
}

impl RepeatRecord {
    /// Reads the record. An absent or damaged one is empty, because it only counts copies and must
    /// stop no mail.
    fn read(lock: &MailboxLock, budget: &mut Budget) -> Result<Self, RecordError> {
        match Self::load(lock, budget) {
            Err(error) if error.is_lost() => Ok(Self::default()),
            record => record,
        }
    }

    fn load(lock: &MailboxLock, budget: &mut Budget) -> Result<Self, RecordError> {
        record::read(&lock.folder().join(REPEAT_FILE), REPEAT_LIMITS, budget)
    }

    /// This record only counts copies. A machine stop can remove or damage it.
    /// The next read treats it as empty, so neither the file nor the folder needs a flush.
    fn save(&self, lock: &MailboxLock, deadline: Deadline) -> Result<(), MailboxError> {
        let json = record::to_bytes(self, REPEAT_LIMITS)?;
        deadline.remaining()?;
        durable::replace_with(lock, REPEAT_FILE, &json, Flush::Skip)?;
        Ok(())
    }

    /// Removes the entry of a text.
    fn take(&mut self, fingerprint: &Checksum) -> Option<RepeatEntry> {
        let position = self
            .entries
            .iter()
            .position(|entry| entry.fingerprint == *fingerprint)?;
        Some(self.entries.remove(position))
    }
}

/// Count a new message once. A known ID uses its current copy number.
pub(super) fn count(
    lock: &MailboxLock,
    message: &StoredMessage,
    protection: Protection,
    now: Timestamp,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Count, RecordError> {
    if protection == Protection::Protected {
        return Ok(Count {
            decision: RepeatDecision::Pass,
            change:   Ok(CopyChange::Unchanged),
        });
    }
    let mut record = RepeatRecord::read(lock, budget)?;
    // A missing file skips the deadline check. An empty record gives the first copy,
    // so this check cannot replace a hold decision.
    if record.entries.is_empty() {
        budget.deadline.remaining().map_err(ReadError::Deadline)?;
    }
    record
        .entries
        .retain(|entry| entry.is_recent(now, settings));
    let fingerprint = fingerprint(message);
    let mut entry = record.take(&fingerprint).unwrap_or(RepeatEntry {
        fingerprint,
        count: 0,
        copies: Vec::new(),
    });
    if let Some(number) = entry.number_of(message.id) {
        return Ok(Count {
            decision: decision(number, settings),
            change:   Ok(CopyChange::Unchanged),
        });
    }
    entry.count = entry.count.saturating_add(1);
    entry.copies.push(CountedCopy {
        id: message.id,
        at: now,
    });
    drop_oldest(&mut entry.copies, REPEAT_COPIES);
    let decision = decision(entry.count, settings);
    record.entries.push(entry);
    let keys = usize::try_from(settings.repeats.keys).unwrap_or(usize::MAX);
    drop_oldest(&mut record.entries, keys.min(REPEAT_TEXTS));
    let change = record
        .save(lock, budget.deadline)
        .map(|()| CopyChange::Added);
    Ok(Count { decision, change })
}

/// Removes `id` from the copies of each text after a refusal or a failed commit.
/// A caller with no reads left can refuse the message. The removal therefore has its own read
/// allowance. It keeps the settlement end of the caller.
/// An error or a removal after the settlement end can leave one extra copy until the text window
/// ends.
pub(super) fn take_back(
    lock: &MailboxLock,
    id: MessageId,
    settings: &Settings,
    deadline: Deadline,
) -> Result<(), MailboxError> {
    take_back_all(
        lock,
        &[id],
        &mut settlement::budget_after(deadline, settings),
    )
}

/// Does the same as `take_back` for all of `ids`, with one read and one store of the record.
pub(super) fn take_back_all(
    lock: &MailboxLock,
    ids: &[MessageId],
    budget: &mut Budget,
) -> Result<(), MailboxError> {
    let mut record = RepeatRecord::load(lock, budget).map_err(MailboxError::Repeat)?;
    let mut removed = 0;
    for entry in &mut record.entries {
        let before = entry.copies.len();
        entry.copies.retain(|copy| !ids.contains(&copy.id));
        let taken = before - entry.copies.len();
        entry.count = entry.count.saturating_sub(taken as u64);
        removed += taken;
    }
    if removed == 0 {
        return Ok(());
    }
    record.entries.retain(|entry| !entry.copies.is_empty());
    // The text with the oldest last copy stays the first one.
    record
        .entries
        .sort_by_key(|entry| entry.copies.last().map(|copy| copy.at));
    record.save(lock, budget.deadline)
}

/// The time when the last text leaves its window. It is absent when each text is outside its window
/// at `now`.
pub(super) fn window_end(
    lock: &MailboxLock,
    now: Timestamp,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Option<Timestamp>, RecordError> {
    let record = RepeatRecord::read(lock, budget)?;
    Ok(record
        .entries
        .iter()
        .filter(|entry| entry.is_recent(now, settings))
        .filter_map(|entry| entry.copies.last())
        .map(|last| last.at.plus(settings.repeats.window))
        .max())
}

fn fingerprint(message: &StoredMessage) -> Checksum {
    Checksum::of(format!("{}\n{}", SenderKey::from(message), message.body))
}

/// Keeps the last `limit` items.
fn drop_oldest<T>(items: &mut Vec<T>, limit: usize) {
    let excess = items.len().saturating_sub(limit);
    items.drain(..excess);
}

const fn decision(copy: u64, settings: &Settings) -> RepeatDecision {
    if copy < settings.repeats.count {
        RepeatDecision::Pass
    } else {
        RepeatDecision::Hold { copy }
    }
}
