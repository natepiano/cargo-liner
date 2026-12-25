//! The limit on the deliveries that run at the same time, and the mailboxes that wait for a place.

use std::fs::File;
use std::fs::TryLockError;
use std::io::Error as IoError;
use std::path::Path;
use std::path::PathBuf;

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
use crate::mailbox::lock;
use crate::mailbox::lock::LockError;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::record;
use crate::mailbox::record::RecordError;

/// The folder of the slots of this machine.
#[derive(Debug)]
pub(crate) struct Slots {
    folder: PathBuf,
}

/// The place of one delivery. It is free again when this value or its process ends.
#[derive(Debug)]
#[must_use = "the slot is free when this value ends"]
pub(crate) struct Slot {
    file: File,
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
    #[expect(dead_code, reason = "first user: the `wake` command")]
    fn open() -> Result<Self, SlotError> { Self::open_in(&constants::state_root()?) }

    pub(crate) fn open_in(root: &Path) -> Result<Self, SlotError> {
        let folder = root.join(SLOTS_FOLDER);
        durable::create_record_folder(&folder)?;
        Ok(Self { folder })
    }

    /// Takes a free slot of `priority`, or gives `SlotError::Busy` at once.
    pub(crate) fn take(&self, priority: Priority, settings: &Settings) -> Result<Slot, SlotError> {
        let (name, count) = match priority {
            Priority::Routine => (ROUTINE_SLOT, settings.slots.routine),
            Priority::Urgent => (URGENT_SLOT, settings.slots.urgent),
        };
        for number in 1..=count {
            let path = self.folder.join(format!("{name}-{number}{SLOT_SUFFIX}"));
            let locked = lock::open_lock_file(&path)
                .map_err(TryLockError::Error)
                .and_then(|file| file.try_lock().map(|()| file));
            match locked {
                Ok(file) => return Ok(Slot { file }),
                Err(TryLockError::WouldBlock) => {},
                Err(TryLockError::Error(source)) => return Err(SlotError::Io { path, source }),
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
            self.store(&lock, &waiting)?;
        }
        Ok(())
    }

    /// Takes the mailbox that waits longest for a slot of `priority` out of the list.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "first user: the `wake` command")
    )]
    pub(crate) fn oldest_waiting(
        &self,
        priority: Priority,
        budget: &mut Budget,
    ) -> Result<Option<MailboxId>, SlotError> {
        let lock = self.lock(budget)?;
        let mut waiting = self.waiting(budget)?;
        let Some(position) = waiting
            .entries
            .iter()
            .position(|entry| entry.priority == priority)
        else {
            return Ok(None);
        };
        let oldest = waiting.entries.remove(position);
        self.store(&lock, &waiting)?;
        Ok(Some(oldest.mailbox))
    }

    fn lock(&self, budget: &Budget) -> Result<MailboxLock, SlotError> {
        Ok(MailboxLock::acquire(
            &self.folder,
            budget.deadline.remaining()?,
        )?)
    }

    /// A damaged list is an empty one, because each mailbox also has its own next wake.
    fn waiting(&self, budget: &mut Budget) -> Result<WaitingRecord, SlotError> {
        let limits =
            record::list_limits(WAITING_ENTRIES, WAITING_ENTRY_BYTES, WAITING_ENTRY_VALUES);
        match record::read(&self.folder.join(WAITING_FILE), limits, budget) {
            Err(RecordError::Missing | RecordError::Json(_)) => Ok(WaitingRecord::default()),
            waiting => Ok(waiting?),
        }
    }

    fn store(&self, lock: &MailboxLock, waiting: &WaitingRecord) -> Result<(), SlotError> {
        let path = self.folder.join(WAITING_FILE);
        Ok(durable::replace(
            lock,
            &path,
            &serde_json::to_vec(waiting)?,
        )?)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // A child process that starts now can have a copy of the file, and the unlock covers it.
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::SLOTS_FOLDER;
    use super::SlotError;
    use super::Slots;
    use super::WAITING_ENTRIES;
    use super::WAITING_FILE;
    use crate::budget::tests;
    use crate::config::Settings;
    use crate::identity::MailboxId;
    use crate::identity::Priority;

    fn mailbox(number: usize) -> MailboxId {
        MailboxId::try_from(format!("session-c-{number}").as_str()).unwrap()
    }

    #[test]
    fn each_priority_has_its_own_slots() {
        let root = TempDir::new().unwrap();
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
    fn the_mailbox_that_waits_longest_comes_first() {
        let root = TempDir::new().unwrap();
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
        let root = TempDir::new().unwrap();
        let slots = Slots::open_in(root.path()).unwrap();
        let budget = &mut tests::ample();
        for number in 0..=WAITING_ENTRIES {
            slots
                .add_waiting(&mailbox(number), Priority::Routine, budget)
                .unwrap();
        }
        assert_eq!(
            slots.waiting(budget).unwrap().entries.len(),
            WAITING_ENTRIES
        );

        let file = root.path().join(SLOTS_FOLDER).join(WAITING_FILE);
        fs::write(file, "{").unwrap();
        assert_eq!(
            slots.oldest_waiting(Priority::Routine, budget).unwrap(),
            None
        );
    }
}
