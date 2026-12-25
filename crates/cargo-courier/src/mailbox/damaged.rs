//! The items of `pending/` that gave no message. No step of the program deletes one. The owner of
//! the mailbox removes it by hand.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::constants::DAMAGED_FOLDER;
use super::constants::DAMAGED_ITEMS;
use super::constants::RECORD_SUFFIX;
use super::durable;
use super::durable::DurableError;
use super::lock::MailboxLock;
use super::pending;
use super::schedule::NoticeCondition;
use super::schedule::NoticeState;
use super::schedule::Schedule;
use crate::identity::MessageId;

/// Where the item of a damaged message is. An item is a file, a folder or a pipe.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ItemPlace {
    /// It is in `damaged/`, and its message left the mailbox.
    Damaged,
    /// It is in `pending/`, because `damaged/` has no place for it. Its reservation stays.
    Pending,
    /// The read of the message found no item.
    Absent,
}

impl ItemPlace {
    /// Whether the item of message `id` is at this place. It looks only at the name.
    pub(super) fn has_item(self, folder: &Path, id: MessageId) -> Result<bool, DurableError> {
        let path = match self {
            Self::Damaged => path(folder, id),
            Self::Pending => pending::path(folder, id),
            Self::Absent => return Ok(false),
        };
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            metadata => {
                metadata.map_err(DurableError::at(&path))?;
                Ok(true)
            },
        }
    }
}

impl Schedule {
    /// Forgets each sent notice about an item that is absent now. An open notice stays, because no
    /// person knows the loss yet.
    pub(super) fn forget_removed_items(&mut self, folder: &Path) -> Result<(), DurableError> {
        let sent: Vec<_> = self
            .notices
            .iter()
            .filter(|notice| notice.state == NoticeState::Sent)
            .map(|notice| notice.condition)
            .collect();
        for condition in sent {
            if let NoticeCondition::Damaged { message, place } = condition
                && !place.has_item(folder, message)?
            {
                self.clear_notice(condition);
            }
        }
        Ok(())
    }
}

/// Moves the item of message `id` from `pending/` to `damaged/` with its content, and gives the
/// place that it has after that. It stays where it is when `damaged/` is full or has the same name.
pub(super) fn keep(lock: &MailboxLock, id: MessageId) -> Result<ItemPlace, DurableError> {
    let mailbox = lock.folder();
    if !ItemPlace::Pending.has_item(mailbox, id)? {
        return Ok(ItemPlace::Absent);
    }
    let folder = mailbox.join(DAMAGED_FOLDER);
    durable::create_folder_below(mailbox, &folder)?;
    let items = fs::read_dir(&folder)
        .map_err(DurableError::at(&folder))?
        .take(DAMAGED_ITEMS)
        .count();
    if items == DAMAGED_ITEMS || ItemPlace::Damaged.has_item(mailbox, id)? {
        return Ok(ItemPlace::Pending);
    }
    let item = pending::path(mailbox, id);
    durable::publish(lock, &item, &file_name(id))?;
    durable::flush_parent(&item)?;
    Ok(ItemPlace::Damaged)
}

/// The path of the kept item of message `id`.
pub(super) fn path(folder: &Path, id: MessageId) -> PathBuf { folder.join(file_name(id)) }

/// The kept item of message `id` in the folder of the mailbox.
fn file_name(id: MessageId) -> String { format!("{DAMAGED_FOLDER}/{id}{RECORD_SUFFIX}") }
