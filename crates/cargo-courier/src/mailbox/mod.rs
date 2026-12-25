//! The files of a mailbox.

mod admission;
#[cfg(test)]
#[allow(
    clippy::panic,
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod admission_tests;
pub(crate) mod arming;
mod capacity;
mod claim;
mod constants;
pub(crate) mod delivery;
#[cfg(test)]
#[allow(
    clippy::panic,
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) mod delivery_tests;
pub(crate) mod durable;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) mod fixture;
mod immediate;
pub(crate) mod index;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod layout_tests;
pub(crate) mod lock;
mod pending;
mod prompt;
mod receipts;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod receipts_tests;
pub(crate) mod record;
pub(crate) mod recovery;
#[cfg(test)]
#[allow(
    clippy::panic,
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod recovery_tests;
mod repeat;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod repeat_tests;
mod result;
pub(crate) mod review;
pub(crate) mod schedule;
pub(crate) mod settlement;

use std::path::Path;
use std::path::PathBuf;

pub(crate) use admission::AdmitRefusal;
pub(crate) use admission::AdmitRequest;
pub(crate) use admission::Admitted;
pub(crate) use immediate::deliver_now;
pub(crate) use immediate::wake_next;
pub(crate) use prompt::record_prompt;
pub(crate) use result::ResultError;
pub(crate) use result::ResultQuery;
pub(crate) use result::StoredResult;
use serde_json::Error;

use self::capacity::CapacityError;
use self::claim::ClaimError;
use self::constants::DELIVERY_FOLDER;
use self::constants::INDEX_FILE;
use self::constants::MAILBOXES_FOLDER;
use self::constants::PENDING_FOLDER;
use self::constants::ROUTINE_RECEIPTS_FOLDER;
use self::constants::TEMPORARY_FOLDER;
use self::constants::URGENT_RECEIPTS_FOLDER;
use self::durable::DurableError;
use self::index::Index;
use self::lock::LockError;
use self::lock::MailboxLock;
use self::pending::PendingError;
use self::receipts::ReceiptError;
use self::record::RecordError;
use self::repeat::RepeatError;
use self::schedule::Schedule;
use self::schedule::ScheduleError;
use crate::budget::Budget;
use crate::budget::DeadlineError;
use crate::config::Settings;
use crate::constants::HomeError;
use crate::constants::state_root;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::message::Timestamp;
use crate::process::ProcessError;
use crate::wake::timer::TimerError;
use crate::wake::timer::Timers;

/// The folder of one mailbox, with its schedule and its index.
#[derive(Debug)]
pub(crate) struct Mailbox {
    id:      MailboxId,
    folder:  PathBuf,
    /// The largest number of messages that the settings permit.
    entries: usize,
}

/// Why the mailbox cannot be used.
#[derive(Debug, thiserror::Error)]
pub(crate) enum MailboxError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error("the mailbox has layout {0}, which is newer than this program")]
    NewerLayout(u64),
    #[error("the index holds mail and the schedule does not exist")]
    ScheduleMissing,
    #[error("the schedule belongs to index version {schedule}, and the index has version {index}")]
    Inconsistent { schedule: u64, index: u64 },
    #[error("the index cannot be read")]
    Index(#[source] RecordError),
    #[error(transparent)]
    Schedule(ScheduleError),
    #[error(transparent)]
    Receipt(#[from] ReceiptError),
    #[error(transparent)]
    Repeat(#[from] RepeatError),
    #[error(transparent)]
    Pending(#[from] PendingError),
    #[error(transparent)]
    Claim(#[from] ClaimError),
    #[error(transparent)]
    Capacity(#[from] CapacityError),
    #[error("the writer of a record is not known")]
    Process(#[from] ProcessError),
    #[error("the reservation of message {0} does not exist")]
    ReservationLost(MessageId),
    #[error("no wake is confirmed")]
    Wake(#[from] TimerError),
    #[error("the index has no JSON form")]
    Form(#[from] Error),
    #[error(transparent)]
    Durable(#[from] DurableError),
}

impl From<ScheduleError> for MailboxError {
    fn from(error: ScheduleError) -> Self {
        match error {
            ScheduleError::NewerLayout(layout) => Self::NewerLayout(layout),
            error => Self::Schedule(error),
        }
    }
}

/// Stores one message in the mailbox of its recipient on this machine.
pub(crate) fn admit(
    request: &AdmitRequest,
    now: Timestamp,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Admitted, AdmitRefusal> {
    // The programs come first, so a machine without them gets no folder.
    let timers = Timers::from_path().map_err(AdmitRefusal::WakeFailed)?;
    let mailbox = Mailbox::open(&request.message.mailbox(), settings, budget)?;
    admission::admit(&mailbox, request, now, &timers, settings, budget)
}

/// Reads the stored result of one message on this machine. It creates nothing and takes no lock.
pub(crate) fn stored_result(
    query: &ResultQuery,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<StoredResult, ResultError> {
    let mailbox = Mailbox::at(&root()?, &query.recipient, settings);
    match result::lookup(&mailbox, query, settings, budget) {
        Err(ResultError::Index(RecordError::Missing)) => Ok(StoredResult::Unknown),
        result => result,
    }
}

/// The folder of the mailboxes of this machine.
pub(crate) fn root() -> Result<PathBuf, HomeError> { Ok(state_root()?.join(MAILBOXES_FOLDER)) }

impl Mailbox {
    /// Opens the mailbox `id` and creates its files when they are absent.
    fn open(
        id: &MailboxId,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<Self, MailboxError> {
        Self::open_in(&root()?, id, settings, budget)
    }

    /// Opens the mailbox `id` in the folder `root`. A mailbox that never had a message is absent,
    /// and this creates nothing.
    pub(crate) fn existing(
        root: &Path,
        id: &MailboxId,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<Option<Self>, MailboxError> {
        if !root.join(id.to_string()).is_dir() {
            return Ok(None);
        }
        Self::open_in(root, id, settings, budget).map(Some)
    }

    fn open_in(
        root: &Path,
        id: &MailboxId,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<Self, MailboxError> {
        let mailbox = Self::at(root, id, settings);
        durable::create_folder(&mailbox.folder)?;
        let lock = mailbox.lock(budget)?;
        match Schedule::read(&mailbox.folder, budget) {
            Err(ScheduleError::Record(RecordError::Missing)) => mailbox.create(&lock, budget)?,
            schedule => {
                schedule?;
            },
        }
        Ok(mailbox)
    }

    /// The mailbox `id` as it is. Its files can be absent.
    fn at(root: &Path, id: &MailboxId, settings: &Settings) -> Self {
        let entries = settings
            .mailbox
            .routine
            .messages
            .saturating_add(settings.mailbox.urgent.messages);
        Self {
            id:      id.clone(),
            folder:  root.join(id.to_string()),
            entries: usize::try_from(entries).unwrap_or(usize::MAX),
        }
    }

    /// Takes the lock inside the time of `budget`.
    pub(crate) fn lock(&self, budget: &Budget) -> Result<MailboxLock, MailboxError> {
        let wait = budget.deadline.remaining()?;
        Ok(MailboxLock::acquire(&self.folder, wait)?)
    }

    /// Reads the schedule and the index that belongs to it.
    fn read(
        &self,
        _: &MailboxLock,
        budget: &mut Budget,
    ) -> Result<(Schedule, Index), MailboxError> {
        let schedule = Schedule::read(&self.folder, budget)?;
        let index = self.index(budget).map_err(MailboxError::Index)?;
        if schedule.index_version != index.version {
            return Err(MailboxError::Inconsistent {
                schedule: schedule.index_version,
                index:    index.version,
            });
        }
        Ok((schedule, index))
    }

    fn index(&self, budget: &mut Budget) -> Result<Index, RecordError> {
        Index::read(&self.folder, self.entries, budget)
    }

    /// The index of a mailbox with no schedule, or `None` when the index is absent too. Such an
    /// index must hold no mail.
    fn index_without_schedule(&self, budget: &mut Budget) -> Result<Option<Index>, MailboxError> {
        match self.index(budget) {
            Ok(index) if index.entries.is_empty() => Ok(Some(index)),
            Ok(_) => Err(MailboxError::ScheduleMissing),
            Err(RecordError::Missing) => Ok(None),
            Err(error) => Err(MailboxError::Index(error)),
        }
    }

    /// Creates the folders and the first two files. The schedule is the last one, so an interrupted
    /// call starts again.
    fn create(&self, lock: &MailboxLock, budget: &mut Budget) -> Result<(), MailboxError> {
        for folder in [
            DELIVERY_FOLDER,
            PENDING_FOLDER,
            ROUTINE_RECEIPTS_FOLDER,
            TEMPORARY_FOLDER,
            URGENT_RECEIPTS_FOLDER,
        ] {
            durable::create_folder(&self.folder.join(folder))?;
        }
        let index = if let Some(index) = self.index_without_schedule(budget)? {
            index
        } else {
            let index = Index::first();
            durable::replace(
                lock,
                &self.folder.join(INDEX_FILE),
                &serde_json::to_vec(&index)?,
            )?;
            index
        };
        Schedule::first(index.version).store(lock, index.version)?;
        Ok(())
    }
}
