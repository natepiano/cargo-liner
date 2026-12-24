//! The pages of receipts. One entry is the durable proof of what happened to one message.

use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;
use sha2::Digest;
use sha2::Sha256;

use super::constants::RECEIPT_ENTRY_BYTES;
use super::constants::RECEIPT_ENTRY_VALUES;
use super::constants::RECORD_SUFFIX;
use super::constants::ROUTINE_RECEIPTS_FOLDER;
use super::constants::URGENT_RECEIPTS_FOLDER;
use super::durable;
use super::durable::DurableError;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::record;
use super::record::RecordError;
use super::schedule::Schedule;
use crate::budget::Budget;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::SenderKey;
use crate::message::Timestamp;

/// One page of a priority. The ID of a message selects it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct PageNumber(u64);

/// How the delivery of a message ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReceiptResult {
    Confirmed,
    Failed,
    Rejected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReceiptEntry {
    pub(super) id:        MessageId,
    pub(super) sender:    SenderKey,
    pub(super) recipient: MailboxId,
    pub(super) priority:  Priority,
    /// The checksum of the body.
    pub(super) checksum:  Checksum,
    pub(super) sent_at:   Timestamp,
    pub(super) delivery:  DeliveryId,
    pub(super) result:    ReceiptResult,
    pub(super) at:        Timestamp,
    /// From this time the cleanup can remove the entry.
    pub(super) expires:   Timestamp,
}

/// Whether a page can take the receipt of one more message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Room {
    Fits,
    Full,
}

/// Why a page was not read or not changed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReceiptError {
    #[error("the receipt page `{0}` cannot be read")]
    Read(PathBuf, #[source] RecordError),
    #[error("the receipt page `{0}` has no room for its new entries")]
    PageFull(PathBuf),
    #[error("a receipt page has no JSON form")]
    Form(#[from] Error),
    #[error(transparent)]
    Durable(#[from] DurableError),
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    entries: Vec<ReceiptEntry>,
}

impl ReceiptEntry {
    /// The receipt of the message that `message` names in the index of `recipient`.
    #[cfg_attr(not(test), expect(dead_code, reason = "first user: the deliveries"))]
    pub(super) fn new(
        message: &IndexEntry,
        recipient: &MailboxId,
        delivery: DeliveryId,
        result: ReceiptResult,
        at: Timestamp,
        settings: &Settings,
    ) -> Self {
        Self {
            id: message.id,
            sender: message.sender.clone(),
            recipient: recipient.clone(),
            priority: message.priority,
            checksum: message.checksum.clone(),
            sent_at: message.sent_at,
            delivery,
            result,
            at,
            expires: at.plus(settings.receipts.keep),
        }
    }
}

impl Page {
    fn read(path: &Path, settings: &Settings, budget: &mut Budget) -> Result<Self, ReceiptError> {
        let entries = usize::try_from(settings.receipts.page_entries).unwrap_or(usize::MAX);
        let limits = record::list_limits(entries, RECEIPT_ENTRY_BYTES, RECEIPT_ENTRY_VALUES);
        match record::read(path, limits, budget) {
            Err(RecordError::Missing) => Ok(Self::default()),
            page => page.map_err(|error| ReceiptError::Read(path.to_owned(), error)),
        }
    }

    fn to_json(&self) -> Result<Vec<u8>, Error> { serde_json::to_vec(self) }
}

pub(super) fn page_of(id: MessageId, settings: &Settings) -> PageNumber {
    let number = Sha256::digest(id.to_string())
        .into_iter()
        .take(size_of::<u64>())
        .fold(0, |number, byte| (number << u8::BITS) | u64::from(byte));
    PageNumber(number % settings.receipts.pages)
}

/// Whether the page of `id` has a place for its receipt. Each stored message and each reservation
/// of that page keeps one place, because its receipt comes later.
pub(super) fn has_room(
    lock: &MailboxLock,
    (schedule, index): (&Schedule, &Index),
    id: MessageId,
    priority: Priority,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Room, ReceiptError> {
    let page = page_of(id, settings);
    let reserved = schedule
        .reservations
        .iter()
        .filter(|reservation| reservation.priority == priority && reservation.receipt_page == page);
    let stored = index
        .entries
        .iter()
        .filter(|entry| entry.priority == priority && page_of(entry.id, settings) == page);
    let places = reserved.count() + stored.count() + 1;

    let page = Page::read(&path(lock.folder(), page, priority), settings, budget)?;
    let bytes = page.to_json()?.len() + places * RECEIPT_ENTRY_BYTES;
    if fits(page.entries.len() + places, bytes, settings) {
        Ok(Room::Fits)
    } else {
        Ok(Room::Full)
    }
}

/// Stores each entry in place of the entry with the same ID, and gives the number of new IDs. The
/// last one of several entries with one ID stays. It writes each page one time, and no page when
/// one of them has no room.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the deliveries"))]
pub(super) fn record(
    lock: &MailboxLock,
    entries: &[ReceiptEntry],
    settings: &Settings,
    budget: &mut Budget,
) -> Result<usize, ReceiptError> {
    let mut batches: BTreeMap<PathBuf, Vec<&ReceiptEntry>> = BTreeMap::new();
    for entry in entries {
        let page = page_of(entry.id, settings);
        let batch = batches
            .entry(path(lock.folder(), page, entry.priority))
            .or_default();
        batch.retain(|earlier| earlier.id != entry.id);
        batch.push(entry);
    }
    let mut added = 0;
    let mut files = Vec::with_capacity(batches.len());
    for (path, batch) in batches {
        let mut page = Page::read(&path, settings, budget)?;
        added += batch
            .iter()
            .filter(|entry| page.entries.iter().all(|stored| stored.id != entry.id))
            .count();
        page.entries
            .retain(|stored| batch.iter().all(|entry| entry.id != stored.id));
        page.entries.extend(batch.into_iter().cloned());
        let json = page.to_json()?;
        if !fits(page.entries.len(), json.len(), settings) {
            return Err(ReceiptError::PageFull(path));
        }
        files.push((path, json));
    }
    for (path, json) in files {
        durable::replace(lock, &path, &json)?;
    }
    Ok(added)
}

/// The receipt of `id`. It reads the page of each priority and needs no lock.
pub(super) fn find(
    folder: &Path,
    id: MessageId,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Option<ReceiptEntry>, ReceiptError> {
    for priority in [Priority::Routine, Priority::Urgent] {
        let path = path(folder, page_of(id, settings), priority);
        let page = Page::read(&path, settings, budget)?;
        if let Some(entry) = page.entries.into_iter().find(|entry| entry.id == id) {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// Removes each entry of a page that expired and is not in `referenced`, and gives their number.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the cleanup"))]
pub(super) fn expire(
    lock: &MailboxLock,
    page: PageNumber,
    priority: Priority,
    now: Timestamp,
    referenced: &[MessageId],
    settings: &Settings,
    budget: &mut Budget,
) -> Result<usize, ReceiptError> {
    let path = path(lock.folder(), page, priority);
    let mut page = Page::read(&path, settings, budget)?;
    let before = page.entries.len();
    page.entries
        .retain(|entry| now < entry.expires || referenced.contains(&entry.id));
    let removed = before - page.entries.len();
    if removed > 0 {
        durable::replace(lock, &path, &page.to_json()?)?;
    }
    Ok(removed)
}

const fn fits(entries: usize, bytes: usize, settings: &Settings) -> bool {
    entries as u64 <= settings.receipts.page_entries && bytes as u64 <= settings.receipts.page_bytes
}

fn path(folder: &Path, PageNumber(page): PageNumber, priority: Priority) -> PathBuf {
    let area = match priority {
        Priority::Routine => ROUTINE_RECEIPTS_FOLDER,
        Priority::Urgent => URGENT_RECEIPTS_FOLDER,
    };
    folder.join(area).join(format!("{page:03}{RECORD_SUFFIX}"))
}
