//! The pages of receipts. One entry is the durable proof of what happened to one message.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::iter;
use std::num::NonZeroU64;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;
use sha2::Digest;
use sha2::Sha256;

use super::constants::RECEIPT_ENTRY_BYTES;
use super::constants::RECEIPT_PAGE_ENTRIES;
use super::constants::RECEIPT_PAGE_LIMITS;
use super::constants::RECORD_SUFFIX;
use super::constants::ROUTINE_RECEIPTS_FOLDER;
use super::constants::URGENT_RECEIPTS_FOLDER;
use super::durable;
use super::durable::DurableError;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::record;
use super::record::RecordError;
use super::reserve;
use super::schedule::Schedule;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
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

impl ReceiptError {
    /// Whether the page exists and its content gives no entries, or whether a folder of its path is
    /// no folder.
    pub(super) fn is_damaged(&self) -> bool {
        match self {
            Self::Read(_, RecordError::Open(error)) => error.kind() == ErrorKind::NotADirectory,
            Self::Read(_, error) => error.is_damaged(),
            Self::PageFull(_) | Self::Form(_) | Self::Durable(_) => false,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    entries: Vec<ReceiptEntry>,
}

impl ReceiptEntry {
    /// The receipt of the message that `message` names in the index of `recipient`.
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
            // A message can have a time a little after the clock. The receipt must stay as long as
            // the mailbox accepts the message, or a repeat stores a second copy.
            expires: at.max(message.sent_at).plus(settings.receipts.keep),
        }
    }

    /// This receipt gives the result if it is `Confirmed` or the same delivery claims `entry`.
    /// A retry keeps the old failure until the new delivery ends.
    pub(super) fn applies_to(&self, entry: &IndexEntry) -> bool {
        self.result == ReceiptResult::Confirmed || entry.state == EntryState::Claimed(self.delivery)
    }
}

impl Page {
    /// Reads the page `file` of the mailbox `folder`.
    fn read(folder: &Path, file: &str, budget: &mut Budget) -> Result<Self, ReceiptError> {
        let path = folder.join(file);
        match record::read(&path, RECEIPT_PAGE_LIMITS, budget) {
            Err(RecordError::Missing) => Ok(Self::default()),
            page => page.map_err(|error| ReceiptError::Read(path, error)),
        }
    }

    fn to_json(&self) -> Result<Vec<u8>, Error> { serde_json::to_vec(self) }
}

/// The page of `id` in a mailbox with `pages` pages. The schedule of the mailbox holds this number.
pub(super) fn page_of(id: MessageId, pages: NonZeroU64) -> PageNumber {
    let number = Sha256::digest(id.to_string())
        .into_iter()
        .take(size_of::<u64>())
        .fold(0, |number, byte| (number << u8::BITS) | u64::from(byte));
    PageNumber(number % pages)
}

/// Whether the page of `id` has a place for its receipt. Each stored message and each reservation
/// of that page keeps one place, because its receipt comes later. A message that has its receipt
/// uses no second place. Only this check applies the settings of a page, so a smaller setting stops
/// no delivery that has its place.
pub(super) fn has_room(
    lock: &MailboxLock,
    (schedule, index): (&Schedule, &Index),
    id: MessageId,
    priority: Priority,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Room, ReceiptError> {
    let number = page_of(id, schedule.receipt_pages);
    let reserved = schedule
        .reservations
        .iter()
        .filter(|held| held.priority == priority && held.receipt_page == number)
        .map(|held| held.id);
    let stored = index
        .entries
        .iter()
        .filter(|entry| {
            entry.priority == priority && page_of(entry.id, schedule.receipt_pages) == number
        })
        .map(|entry| entry.id);
    let mut open: BTreeSet<_> = reserved.chain(stored).chain(iter::once(id)).collect();

    let page = Page::read(lock.folder(), &file_name(number, priority), budget)?;
    for entry in &page.entries {
        open.remove(&entry.id);
    }
    let entries = page.entries.len() + open.len();
    let bytes = page.to_json()?.len() + open.len() * RECEIPT_ENTRY_BYTES;
    if entries <= RECEIPT_PAGE_ENTRIES
        && entries as u64 <= settings.receipts.page_entries
        && bytes as u64 <= settings.receipts.page_bytes
    {
        Ok(Room::Fits)
    } else {
        Ok(Room::Full)
    }
}

/// Stores each entry in place of the entry with the same ID, and gives the number of new IDs. The
/// last one of several entries with one ID stays. It writes each page one time, and no page when
/// one of them would pass `RECEIPT_PAGE_ENTRIES` with a new ID.
pub(super) fn record(
    lock: &MailboxLock,
    entries: &[ReceiptEntry],
    pages: NonZeroU64,
    budget: &mut Budget,
) -> Result<usize, ReceiptError> {
    let mut batches: BTreeMap<String, Vec<&ReceiptEntry>> = BTreeMap::new();
    for entry in entries {
        let page = page_of(entry.id, pages);
        let batch = batches.entry(file_name(page, entry.priority)).or_default();
        batch.retain(|earlier| earlier.id != entry.id);
        batch.push(entry);
    }
    let mut added = 0;
    let mut files = Vec::with_capacity(batches.len());
    for (file, batch) in batches {
        let mut page = Page::read(lock.folder(), &file, budget)?;
        let new = batch
            .iter()
            .filter(|entry| page.entries.iter().all(|stored| stored.id != entry.id))
            .count();
        added += new;
        page.entries
            .retain(|stored| batch.iter().all(|entry| entry.id != stored.id));
        page.entries.extend(batch.into_iter().cloned());
        if new > 0 && page.entries.len() > RECEIPT_PAGE_ENTRIES {
            return Err(ReceiptError::PageFull(lock.folder().join(file)));
        }
        files.push((file, page.to_json()?));
    }
    for (file, json) in files {
        durable::replace(lock, &file, &json)?;
    }
    Ok(added)
}

/// A retry by the owner already removed these failures from the count. A move must also
/// remove them from their pages before their index entries disappear.
pub(super) fn remove_failures<'a>(
    lock: &MailboxLock,
    messages: impl Iterator<Item = &'a IndexEntry>,
    pages: NonZeroU64,
    budget: &mut Budget,
) -> Result<(), ReceiptError> {
    let mut batches: BTreeMap<String, BTreeSet<MessageId>> = BTreeMap::new();
    for message in messages {
        let file = file_name(page_of(message.id, pages), message.priority);
        batches.entry(file).or_default().insert(message.id);
    }
    for (file, ids) in batches {
        // A damaged page still prevents admission of the same ID.
        let mut page = match Page::read(lock.folder(), &file, budget) {
            Err(error) if error.is_damaged() => continue,
            page => page?,
        };
        let before = page.entries.len();
        page.entries
            .retain(|entry| !ids.contains(&entry.id) || entry.result == ReceiptResult::Confirmed);
        if page.entries.len() != before {
            durable::replace(lock, &file, &page.to_json()?)?;
        }
    }
    Ok(())
}

/// The budget for the pages of one claim with `messages` messages.
pub(super) const fn claim_budget(messages: usize, deadline: Deadline) -> Budget {
    // A read needs one more byte to find the end of a file.
    let allowance = messages * (RECEIPT_PAGE_LIMITS.bytes + 1);
    Budget {
        reads: ReadAllowance::new(allowance as u64),
        deadline,
    }
}

/// The bytes of the different pages that hold the receipts of `messages`.
pub(super) fn page_bytes(
    folder: &Path,
    messages: &[MessageId],
    priority: Priority,
    pages: NonZeroU64,
) -> Result<u64, DurableError> {
    let files: BTreeSet<_> = messages
        .iter()
        .map(|id| file_name(page_of(*id, pages), priority))
        .collect();
    files
        .iter()
        .map(|file| reserve::length(&folder.join(file)))
        .sum()
}

/// The receipt of `id`. It reads the page of each priority and needs no lock.
pub(super) fn find(
    folder: &Path,
    id: MessageId,
    pages: NonZeroU64,
    budget: &mut Budget,
) -> Result<Option<ReceiptEntry>, ReceiptError> {
    for priority in [Priority::Routine, Priority::Urgent] {
        let file = file_name(page_of(id, pages), priority);
        let page = Page::read(folder, &file, budget)?;
        if let Some(entry) = page.entries.into_iter().find(|entry| entry.id == id) {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// Removes each entry of a page that expired and is not in `referenced`, and gives their number.
pub(super) fn expire(
    lock: &MailboxLock,
    page: PageNumber,
    priority: Priority,
    now: Timestamp,
    referenced: &[MessageId],
    budget: &mut Budget,
) -> Result<usize, ReceiptError> {
    let file = file_name(page, priority);
    let mut page = Page::read(lock.folder(), &file, budget)?;
    let before = page.entries.len();
    page.entries
        .retain(|entry| now < entry.expires || referenced.contains(&entry.id));
    let removed = before - page.entries.len();
    if removed > 0 {
        durable::replace(lock, &file, &page.to_json()?)?;
    }
    Ok(removed)
}

/// Each page of one priority in a mailbox with `pages` pages.
pub(super) fn pages(pages: NonZeroU64) -> impl Iterator<Item = PageNumber> {
    (0..pages.get()).map(PageNumber)
}

/// The ID and the end of each entry of a page.
pub(super) fn expiries(
    folder: &Path,
    page: PageNumber,
    priority: Priority,
    budget: &mut Budget,
) -> Result<Vec<(MessageId, Timestamp)>, ReceiptError> {
    let page = Page::read(folder, &file_name(page, priority), budget)?;
    Ok(page
        .entries
        .into_iter()
        .map(|entry| (entry.id, entry.expires))
        .collect())
}

/// Whether `file` in the folder of the mailbox has the name of a page. The number of the page can
/// be above the pages that the mailbox has now.
pub(super) fn is_page(file: &Path) -> bool {
    let page = file
        .file_name()
        .and_then(OsStr::to_str)
        .and_then(|name| name.strip_suffix(RECORD_SUFFIX))
        .and_then(|number| number.parse().ok())
        .map(PageNumber);
    // Another text can have the same number, for example `0001`.
    page.is_some_and(|page| {
        [Priority::Routine, Priority::Urgent]
            .into_iter()
            .any(|priority| file == Path::new(&file_name(page, priority)))
    })
}

/// The file of a page in the folder of the mailbox.
pub(super) fn file_name(PageNumber(page): PageNumber, priority: Priority) -> String {
    let area = match priority {
        Priority::Routine => ROUTINE_RECEIPTS_FOLDER,
        Priority::Urgent => URGENT_RECEIPTS_FOLDER,
    };
    format!("{area}/{page:03}{RECORD_SUFFIX}")
}
