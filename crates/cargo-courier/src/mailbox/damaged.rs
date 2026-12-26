//! The items of `pending/` that gave no message, and the damaged claims that no stored message
//! belongs to. No step of the program deletes one. The owner of the mailbox removes it by hand.

use std::fmt::Display;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::capacity;
use super::claim;
use super::constants::DAMAGED_FOLDER;
use super::constants::DAMAGED_ITEMS;
use super::constants::DAMAGED_NOTICES;
use super::constants::RECORD_SUFFIX;
use super::durable;
use super::durable::DurableError;
use super::lock::MailboxLock;
use super::pending;
use super::schedule::MailboxCondition;
use super::schedule::NoticeCondition;
use super::schedule::NoticeRecord;
use super::schedule::RequestedNotice;
use super::schedule::Schedule;
use super::support;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::message::Timestamp;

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
        Ok(self.item(folder, id)?.is_some())
    }

    /// The path of the item of message `id` when it is at this place.
    pub(super) fn item(
        self,
        folder: &Path,
        id: MessageId,
    ) -> Result<Option<PathBuf>, DurableError> {
        let path = match self {
            Self::Damaged => path(folder, id),
            Self::Pending => pending::path(folder, id),
            Self::Absent => return Ok(None),
        };
        Ok(is_present(&path)?.then_some(path))
    }
}

impl Schedule {
    /// Asks for one notice about the damaged message `message`. When the schedule has no room for
    /// it, it takes the place of the oldest notice whose item is absent, also when that one is
    /// open.
    pub(super) fn request_damaged_notice(
        &mut self,
        folder: &Path,
        (message, place): (MessageId, ItemPlace),
        now: Timestamp,
    ) -> Result<(), DurableError> {
        let condition = MailboxCondition::Damaged { message, place };
        let mut stored: Vec<_> = self
            .requested_notices()
            .filter_map(|notice| match notice {
                RequestedNotice::Mailbox(NoticeRecord {
                    condition: MailboxCondition::Damaged { message, place },
                    since,
                    ..
                }) => Some((*since, *message, *place)),
                _ => None,
            })
            .collect();
        if stored.len() >= DAMAGED_NOTICES && !self.has_notice(condition) {
            // A pass changes the order of the list when a notice fails.
            stored.sort_by_key(|&(since, ..)| since);
            for (_, message, place) in stored {
                if !place.has_item(folder, message)? {
                    self.clear_notice(MailboxCondition::Damaged { message, place });
                    break;
                }
            }
        }
        self.request_notice(condition, now);
        Ok(())
    }

    /// Forgets each sent notice about an item that is absent now. An open notice stays, because no
    /// person knows the loss yet.
    pub(super) fn forget_removed_items(&mut self, folder: &Path) -> Result<(), DurableError> {
        let sent: Vec<_> = self
            .requested_notices()
            .filter(|notice| !notice.is_open())
            .map(RequestedNotice::condition)
            .collect();
        for condition in sent {
            if let NoticeCondition::Mailbox(MailboxCondition::Damaged { message, place }) =
                condition
                && !place.has_item(folder, message)?
            {
                self.clear_notice(condition);
            }
        }
        Ok(())
    }
}

/// An item that gave no message and waits for the owner.
pub(super) struct KeptItem {
    pub(super) message: MessageId,
    pub(super) path:    PathBuf,
    /// The length of the item itself, also of a link.
    pub(super) bytes:   u64,
}

impl KeptItem {
    /// The item of `message` at `place`. It opens no item.
    fn find(
        folder: &Path,
        message: MessageId,
        place: ItemPlace,
    ) -> Result<Option<Self>, DurableError> {
        let Some(path) = place.item(folder, message)? else {
            return Ok(None);
        };
        let metadata = fs::symlink_metadata(&path).map_err(DurableError::at(&path))?;
        Ok(Some(Self {
            message,
            path,
            bytes: metadata.len(),
        }))
    }
}

/// The items in `damaged/` in the order of their IDs, and then each item that stays in `pending/`
/// and has a notice.
pub(super) fn items(folder: &Path, schedule: &Schedule) -> Result<Vec<KeptItem>, DurableError> {
    let mut items = Vec::new();
    for message in moved(folder)? {
        items.extend(KeptItem::find(folder, message, ItemPlace::Damaged)?);
    }
    for notice in schedule.requested_notices() {
        if let NoticeCondition::Mailbox(MailboxCondition::Damaged {
            message,
            place: place @ ItemPlace::Pending,
        }) = notice.condition()
        {
            items.extend(KeptItem::find(folder, message, place)?);
        }
    }
    Ok(items)
}

/// The messages that have an item in `damaged/`, in the order of their IDs. The folder is absent
/// before the first one.
fn moved(folder: &Path) -> Result<Vec<MessageId>, DurableError> {
    let folder = folder.join(DAMAGED_FOLDER);
    match fs::read_dir(&folder).and_then(capacity::record_ids) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        messages => messages.map_err(DurableError::at(&folder)),
    }
}

/// Moves the item of message `id` from `pending/` to `damaged/` with its content, and gives the
/// place that it has after that. It stays where it is when `damaged/` is full or has the same name.
pub(super) fn keep(lock: &MailboxLock, id: MessageId) -> Result<ItemPlace, DurableError> {
    let mailbox = lock.folder();
    if !ItemPlace::Pending.has_item(mailbox, id)? {
        return Ok(ItemPlace::Absent);
    }
    move_item(lock, &pending::path(mailbox, id), id)?;
    Ok(if ItemPlace::Pending.has_item(mailbox, id)? {
        ItemPlace::Pending
    } else {
        ItemPlace::Damaged
    })
}

/// Moves the damaged claim `delivery` from `delivery/` to `damaged/` with its content, and gives
/// the path that it has after that. It stays where it is as an item of `pending/` does, and also
/// when the move fails. A second call finds the item of the first one.
pub(super) fn keep_claim(
    lock: &MailboxLock,
    delivery: DeliveryId,
) -> Result<PathBuf, DurableError> {
    let claim = lock.folder().join(claim::file_name(delivery));
    if is_present(&claim)?
        && let Err(error) = move_item(lock, &claim, delivery)
    {
        support::print_with_causes(error);
    }
    let kept = path(lock.folder(), delivery);
    Ok(if !is_present(&claim)? && is_present(&kept)? {
        kept
    } else {
        claim
    })
}

/// Moves `item` to the item `id` of `damaged/` when that folder has a place for it.
fn move_item(lock: &MailboxLock, item: &Path, id: impl Copy + Display) -> Result<(), DurableError> {
    let mailbox = lock.folder();
    let folder = mailbox.join(DAMAGED_FOLDER);
    durable::create_folder_below(mailbox, &folder)?;
    let items = fs::read_dir(&folder)
        .map_err(DurableError::at(&folder))?
        .take(DAMAGED_ITEMS)
        .count();
    if items == DAMAGED_ITEMS || is_present(&path(mailbox, id))? {
        return Ok(());
    }
    durable::publish(lock, item, &file_name(id))?;
    durable::flush_parent(item)
}

/// Whether `path` has an entry. It looks only at the name, so a link needs no target.
pub(super) fn is_present(path: &Path) -> Result<bool, DurableError> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        metadata => {
            metadata.map_err(DurableError::at(path))?;
            Ok(true)
        },
    }
}

/// The path of the kept item `id`.
pub(super) fn path(folder: &Path, id: impl Copy + Display) -> PathBuf { folder.join(file_name(id)) }

/// The kept item `id` in the folder of the mailbox.
fn file_name(id: impl Copy + Display) -> String { format!("{DAMAGED_FOLDER}/{id}{RECORD_SUFFIX}") }

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;

    use super::DAMAGED_NOTICES;
    use super::ItemPlace;
    use super::MailboxCondition;
    use super::NoticeCondition;
    use super::RequestedNotice;
    use crate::identity::MessageId;
    use crate::mailbox::delivery_tests;
    use crate::mailbox::delivery_tests::Scene;
    use crate::mailbox::fixture::Fixture;

    #[test]
    fn a_full_list_of_damaged_messages_loses_only_the_oldest_one() {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let folder = &scene.mailbox.folder;
        let notices: Vec<_> = (0..=DAMAGED_NOTICES)
            .map(|_| (MessageId::new(), ItemPlace::Damaged))
            .collect();
        // No file of these messages is in `damaged/`. The commit refuses a schedule above its
        // limits.
        scene.change(|schedule| {
            let mut now = delivery_tests::due();
            for notice in &notices {
                if schedule.notices.len() == DAMAGED_NOTICES {
                    // A pass moves a notice that it could not send behind the others.
                    schedule.notices.rotate_left(1);
                }
                schedule
                    .request_damaged_notice(folder, *notice, now)
                    .unwrap();
                now = now.plus(Duration::from_secs(1));
            }
        });
        let conditions: Vec<_> = scene
            .state()
            .0
            .requested_notices()
            .map(RequestedNotice::condition)
            .collect();
        let newest: Vec<NoticeCondition> = notices[1..]
            .iter()
            .map(|&(message, place)| MailboxCondition::Damaged { message, place }.into())
            .collect();
        assert_eq!(conditions, newest);
    }
}
