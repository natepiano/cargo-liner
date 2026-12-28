//! The limit on the deliveries that run at the same time, and the mailboxes that wait for a place.

use std::io::Error as IoError;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;

use super::constants::ROUTINE_SLOT;
use super::constants::SLOT_SUFFIX;
use super::constants::SLOTS_FOLDER;
use super::constants::URGENT_SLOT;
use super::constants::WAITING_ENTRIES;
use super::constants::WAITING_ENTRY_BYTES;
use super::constants::WAITING_ENTRY_VALUES;
use super::constants::WAITING_FILE;
use crate::budget::Budget;
use crate::budget::DeadlineError;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::identity::MailboxId;
use crate::identity::Priority;
use crate::mailbox::durable;
use crate::mailbox::durable::DurableError;
use crate::mailbox::lock::LockError;
use crate::mailbox::lock::LockedFile;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::record;
use crate::mailbox::record::RecordError;

/// The folder of the slots of this machine.
#[derive(Debug)]
pub(crate) struct Slots {
    folder: PathBuf,
}

/// Why no slot was taken, or the waiting list was not changed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SlotError {
    #[error("each slot is in use")]
    Busy,
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("the slot `{path}` cannot be used")]
    Io { path: PathBuf, source: IoError },
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
    #[error("the list of the waiting mailboxes cannot be read")]
    Record(#[from] RecordError),
    #[error("the list of the waiting mailboxes has no JSON form")]
    Form(#[from] Error),
    #[error(transparent)]
    Durable(#[from] DurableError),
}

/// The mailboxes that found no slot. The first one waits longest.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitingRecord {
    entries: Vec<WaitingEntry>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitingEntry {
    mailbox:  MailboxId,
    priority: Priority,
}

impl Slots {
    /// Opens the slots of the state root.
    pub(crate) fn open() -> Result<Self, SlotError> { Self::open_in(&constants::state_root()?) }

    /// Creates the folder of the slots below `root`. A link in its place is an error.
    pub(crate) fn open_in(root: &Path) -> Result<Self, SlotError> {
        let folder = root.join(SLOTS_FOLDER);
        durable::create_record_folder_below(root, &folder)?;
        Ok(Self { folder })
    }

    /// Takes a free slot of `priority`, or gives `SlotError::Busy` at once. The slot is free again
    /// when the locked file or its process ends.
    pub(crate) fn take(
        &self,
        priority: Priority,
        settings: &Settings,
    ) -> Result<LockedFile, SlotError> {
        let (name, count) = match priority {
            Priority::Routine => (ROUTINE_SLOT, settings.slots.routine),
            Priority::Urgent => (URGENT_SLOT, settings.slots.urgent),
        };
        for number in 1..=count {
            let file = format!("{name}-{number}{SLOT_SUFFIX}");
            match LockedFile::acquire(&self.folder, &file, Duration::ZERO) {
                Ok(slot) => return Ok(slot),
                Err(LockError::Busy) => {},
                Err(LockError::Io(source)) => {
                    let path = self.folder.join(file);
                    return Err(SlotError::Io { path, source });
                },
            }
        }
        Err(SlotError::Busy)
    }

    /// Adds a mailbox that found no slot. A full list stays as it is, because the mailbox also has
    /// its own next wake.
    pub(crate) fn add_waiting(
        &self,
        mailbox: &MailboxId,
        priority: Priority,
        budget: &mut Budget,
    ) -> Result<(), SlotError> {
        let entry = WaitingEntry {
            mailbox: mailbox.clone(),
            priority,
        };
        let lock = self.lock(budget)?;
        let mut waiting = self.waiting(budget)?;
        if waiting.entries.len() < WAITING_ENTRIES && !waiting.entries.contains(&entry) {
            waiting.entries.push(entry);
            Self::store(&lock, &waiting)?;
        }
        Ok(())
    }

    /// Takes a mailbox that has a slot of `priority` out of the list.
    pub(crate) fn remove_waiting(
        &self,
        mailbox: &MailboxId,
        priority: Priority,
        budget: &mut Budget,
    ) -> Result<(), SlotError> {
        self.take_waiting(
            |entry| entry.mailbox == *mailbox && entry.priority == priority,
            budget,
        )
        .map(drop)
    }

    /// Takes the mailbox that waits longest for a slot of `priority` out of the list.
    pub(crate) fn oldest_waiting(
        &self,
        priority: Priority,
        budget: &mut Budget,
    ) -> Result<Option<MailboxId>, SlotError> {
        self.take_waiting(|entry| entry.priority == priority, budget)
    }

    /// Takes the first entry that `matches` finds out of the list.
    fn take_waiting(
        &self,
        matches: impl FnMut(&WaitingEntry) -> bool,
        budget: &mut Budget,
    ) -> Result<Option<MailboxId>, SlotError> {
        let lock = self.lock(budget)?;
        let mut waiting = self.waiting(budget)?;
        let Some(position) = waiting.entries.iter().position(matches) else {
            return Ok(None);
        };
        let entry = waiting.entries.remove(position);
        Self::store(&lock, &waiting)?;
        Ok(Some(entry.mailbox))
    }

    fn lock(&self, budget: &Budget) -> Result<MailboxLock, SlotError> {
        Ok(MailboxLock::with_clock(
            &self.folder,
            budget.deadline.remaining()?,
            budget.deadline.clock,
        )?)
    }

    /// A damaged list is an empty one, because each mailbox also has its own next wake.
    fn waiting(&self, budget: &mut Budget) -> Result<WaitingRecord, SlotError> {
        let limits =
            record::list_limits(WAITING_ENTRIES, WAITING_ENTRY_BYTES, WAITING_ENTRY_VALUES);
        match record::read(&self.folder.join(WAITING_FILE), limits, budget) {
            Err(error) if error.is_lost() => Ok(WaitingRecord::default()),
            waiting => Ok(waiting?),
        }
    }

    fn store(lock: &MailboxLock, waiting: &WaitingRecord) -> Result<(), SlotError> {
        Ok(durable::replace(
            lock,
            WAITING_FILE,
            &serde_json::to_vec(waiting)?,
        )?)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::os::unix;

    use super::DurableError;
    use super::SLOTS_FOLDER;
    use super::SlotError;
    use super::Slots;
    use super::WAITING_ENTRIES;
    use super::WAITING_ENTRY_BYTES;
    use super::WAITING_ENTRY_VALUES;
    use super::WAITING_FILE;
    use super::WaitingEntry;
    use super::WaitingRecord;
    use super::record;
    use crate::budget::tests;
    use crate::config::Settings;
    use crate::identity::MailboxId;
    use crate::identity::Priority;
    use crate::mailbox::fixture;

    fn mailbox(number: usize) -> MailboxId {
        MailboxId::try_from(format!("session-c-{number}").as_str()).unwrap()
    }

    #[test]
    fn each_priority_has_its_own_slots() {
        let root = fixture::folder();
        let slots = Slots::open_in(root.path()).unwrap();
        let settings = Settings::load(root.path());
        let first = slots.take(Priority::Routine, &settings).unwrap();
        let _second = slots.take(Priority::Routine, &settings).unwrap();
        assert!(matches!(
            slots.take(Priority::Routine, &settings),
            Err(SlotError::Busy)
        ));
        let _urgent = slots.take(Priority::Urgent, &settings).unwrap();
        assert!(matches!(
            slots.take(Priority::Urgent, &settings),
            Err(SlotError::Busy)
        ));

        drop(first);
        slots.take(Priority::Routine, &settings).map(drop).unwrap();
    }

    #[test]
    fn a_link_in_the_place_of_the_folder_is_not_followed() {
        let root = fixture::folder();
        let outside = fixture::folder();
        let folder = root.path().join(SLOTS_FOLDER);
        unix::fs::symlink(outside.path(), &folder).unwrap();
        assert!(matches!(
            Slots::open_in(root.path()),
            Err(SlotError::Durable(DurableError::NoFolder(link))) if link == folder
        ));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_mailbox_that_waits_longest_comes_first() {
        let root = fixture::folder();
        let slots = Slots::open_in(root.path()).unwrap();
        let budget = &mut tests::ample();
        for (number, priority) in [
            (1, Priority::Urgent),
            (2, Priority::Routine),
            (3, Priority::Routine),
            (2, Priority::Routine),
        ] {
            slots
                .add_waiting(&mailbox(number), priority, budget)
                .unwrap();
        }
        for expected in [Some(mailbox(2)), Some(mailbox(3)), None] {
            assert_eq!(
                slots.oldest_waiting(Priority::Routine, budget).unwrap(),
                expected
            );
        }
        assert_eq!(
            slots.oldest_waiting(Priority::Urgent, budget).unwrap(),
            Some(mailbox(1))
        );
    }

    #[test]
    fn the_waiting_list_is_bounded_and_survives_damage() {
        let root = fixture::folder();
        let slots = Slots::open_in(root.path()).unwrap();
        let budget = &mut tests::ample();
        let file = root.path().join(SLOTS_FOLDER).join(WAITING_FILE);
        let last = WAITING_ENTRIES - 1;
        // One plain write makes the list, because each `add_waiting` waits for the disk.
        let entries = (0..last)
            .map(|number| WaitingEntry {
                mailbox:  mailbox(number),
                priority: Priority::Routine,
            })
            .collect();
        let waiting = WaitingRecord { entries };
        fs::write(&file, serde_json::to_vec(&waiting).unwrap()).unwrap();
        for number in [last, WAITING_ENTRIES] {
            slots
                .add_waiting(&mailbox(number), Priority::Routine, budget)
                .unwrap();
            let entries = slots.waiting(budget).unwrap().entries;
            assert_eq!(entries.len(), WAITING_ENTRIES);
            assert!(
                entries
                    .last()
                    .is_some_and(|entry| entry.mailbox == mailbox(last))
            );
        }

        fs::write(file, "{").unwrap();
        assert_eq!(
            slots.oldest_waiting(Priority::Routine, budget).unwrap(),
            None
        );
    }

    #[test]
    fn a_waiting_list_above_its_size_is_empty() {
        let root = fixture::folder();
        let slots = Slots::open_in(root.path()).unwrap();
        let budget = &mut tests::ample();
        let limits =
            record::list_limits(WAITING_ENTRIES, WAITING_ENTRY_BYTES, WAITING_ENTRY_VALUES);
        let file = root.path().join(SLOTS_FOLDER).join(WAITING_FILE);
        fs::write(file, " ".repeat(limits.bytes + 1)).unwrap();
        slots
            .add_waiting(&mailbox(1), Priority::Routine, budget)
            .unwrap();
        assert_eq!(
            slots.oldest_waiting(Priority::Routine, budget).unwrap(),
            Some(mailbox(1))
        );
    }
}
