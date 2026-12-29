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
pub(crate) mod cleanup;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod cleanup_tests;
mod constants;
mod damaged;
pub(crate) mod delay;
pub(crate) mod delivery;
#[cfg(test)]
#[allow(
    clippy::panic,
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) mod delivery_tests;
pub(crate) mod direct;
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
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod link_tests;
pub(crate) mod lock;
pub(crate) mod log;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod log_tests;
pub(crate) mod notices;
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
mod reserve;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod reserve_tests;
mod result;
pub(crate) mod review;
pub(crate) mod schedule;
pub(crate) mod settlement;
mod support;
pub(crate) mod transfer;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) mod transfer_tests;

use std::num::NonZeroU64;
use std::path::Path;
use std::path::PathBuf;

pub(crate) use admission::AdmitRefusal;
pub(crate) use admission::AdmitRequest;
pub(crate) use admission::Admitted;
pub(crate) use admission::admit_with;
pub(crate) use admission::check_direct_id;
pub(crate) use admission::check_time;
#[cfg(test)]
pub(crate) use admission_tests::assert_received_withdrawals;
#[cfg(test)]
pub(crate) use constants::DAMAGED_ITEMS;
pub(crate) use constants::DELAY_MINUTES;
pub(crate) use constants::DELIVERY_FOLDER;
pub(crate) use constants::DIRECT_CLAIMS;
#[cfg(test)]
pub(crate) use constants::LAST_READ_BYTES;
pub(crate) use constants::MAILBOX_MESSAGES;
pub(crate) use constants::MAILBOXES_FOLDER;
pub(crate) use constants::NOTICE_MESSAGES;
pub(crate) use constants::RECEIPT_PAGE_ENTRIES;
pub(crate) use constants::RECORD_SUFFIX;
pub(crate) use constants::REPEAT_TEXTS;
#[cfg(test)]
pub(crate) use constants::ROUTE_BYTES;
pub(crate) use constants::ROUTINE_RECEIPTS_FOLDER;
pub(crate) use constants::SCHEDULE_FILE;
pub(crate) use constants::SETTLEMENT_TIME;
pub(crate) use constants::TEMPORARY_FOLDER;
pub(crate) use constants::TEMPORARY_SUFFIX;
pub(crate) use constants::TURN_BYTES;
#[cfg(test)]
pub(crate) use constants::WRITE_BYTES;
pub(crate) use immediate::deliver_now;
pub(crate) use immediate::wake_next;
pub(crate) use prompt::record_prompt;
pub(crate) use result::ResultError;
pub(crate) use result::ResultQuery;
pub(crate) use result::StoredResult;
use settlement::Terms;
pub(crate) use support::text_with_causes;

use self::capacity::CapacityError;
use self::claim::ClaimError;
use self::constants::INDEX_FILE;
use self::constants::PENDING_FOLDER;
use self::constants::URGENT_RECEIPTS_FOLDER;
use self::durable::DurableError;
use self::index::Index;
use self::lock::LockError;
use self::lock::MailboxLock;
use self::pending::PendingError;
use self::receipts::ReceiptError;
use self::record::RecordError;
use self::schedule::Schedule;
use self::schedule::ScheduleError;
use self::schedule::StoredSchedule;
use crate::bounded::json_shape::JsonError;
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
    id:     MailboxId,
    folder: PathBuf,
}

/// The first cleanup of a new mailbox.
#[derive(Clone, Copy)]
enum FirstCleanup {
    Unscheduled,
    RepeatWindowEnd(Timestamp),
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
    #[error("the repeat record cannot be read")]
    Repeat(#[source] RecordError),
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
    #[error("`{0}` is no part of a mailbox, so the empty mailbox keeps its files")]
    UnknownEntry(PathBuf),
    #[error("no wake is confirmed")]
    Wake(#[from] TimerError),
    #[error("the mailbox has no room for one more record of direct mail")]
    DirectClaimsFull,
    #[error("the mailbox is stopped")]
    Stopped,
    #[error("the index has no JSON form in its limits")]
    Form(#[from] JsonError),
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
    // The timers come first, so a machine without them gets no mailbox.
    let timers =
        Timers::from_path(settings.machines.timer_place()).map_err(AdmitRefusal::WakeFailed);
    match state_root() {
        Ok(state_root) => admission::admit_in(&state_root, request, now, timers, settings, budget),
        // Without a state root the log has no place.
        Err(error) => timers.and_then(|_| Err(error.into())),
    }
}

/// Reads the stored result of one message on this machine. It creates nothing and takes no lock.
pub(crate) fn stored_result(
    query: &ResultQuery,
    budget: &mut Budget,
) -> Result<StoredResult, ResultError> {
    let mailbox = Mailbox::at(&root()?, &query.recipient);
    result::lookup(&mailbox, query, budget)
}

/// Any sender can have used the ID. Only admission decides whether the message matches.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum IdTrace {
    Present,
    Absent,
}

/// Follow the order in which a message moves through the mailbox. Take no lock and create nothing.
pub(crate) fn id_trace(
    mailbox: &Mailbox,
    id: MessageId,
    budget: &mut Budget,
) -> Result<IdTrace, MailboxError> {
    let StoredSchedule::Present(schedule) = StoredSchedule::read(mailbox, budget)? else {
        return Ok(IdTrace::Absent);
    };
    if schedule.reservations.iter().any(|held| held.id == id) {
        return Ok(IdTrace::Present);
    }
    let index = Index::read(&mailbox.folder, budget).map_err(MailboxError::Index)?;
    if index.find(id).is_some() {
        return Ok(IdTrace::Present);
    }
    // A delivery can replace an index entry with a receipt between reads.
    let StoredSchedule::Present(current) = StoredSchedule::read(mailbox, budget)? else {
        return Ok(IdTrace::Absent);
    };
    Ok(
        match receipts::find(&mailbox.folder, id, current.receipt_pages, budget)? {
            Some(_) => IdTrace::Present,
            None => IdTrace::Absent,
        },
    )
}

/// Removes the file `name` of the locked folder. A file that is already gone is no error.
pub(crate) fn remove_record(lock: &MailboxLock, name: &str) -> Result<(), DurableError> {
    durable::remove(lock, &[name.to_owned()])?;
    Ok(())
}

/// The folder of the mailboxes of this machine.
pub(crate) fn root() -> Result<PathBuf, HomeError> { Ok(state_root()?.join(MAILBOXES_FOLDER)) }

impl Mailbox {
    /// Opens the mailbox `id` in the folder `root`. A mailbox with no mail and no schedule is
    /// absent, because it had no message yet or the cleanup removed its files. This creates
    /// nothing.
    pub(crate) fn existing(
        root: &Path,
        id: &MailboxId,
        budget: &mut Budget,
    ) -> Result<Option<Self>, MailboxError> {
        let mailbox = Self::at(root, id);
        Ok(match mailbox.stored_schedule(budget)? {
            StoredSchedule::Absent => None,
            StoredSchedule::Present(_) => Some(mailbox),
        })
    }

    /// Opens the mailbox `id` in the folder `root`, and creates its files when they are absent.
    fn open_in(
        root: &Path,
        id: &MailboxId,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<Self, MailboxError> {
        Self::open_with_cleanup(root, id, settings, budget, FirstCleanup::Unscheduled)
    }

    fn open_with_cleanup(
        root: &Path,
        id: &MailboxId,
        settings: &Settings,
        budget: &mut Budget,
        cleanup: FirstCleanup,
    ) -> Result<Self, MailboxError> {
        let mailbox = Self::at(root, id);
        budget.deadline.remaining()?;
        // `create` flushes the names of the new folders before the index and the schedule.
        durable::create_unflushed_folder_below(mailbox.state_root(), &mailbox.folder)?;
        let lock = mailbox.lock(budget)?;
        budget.deadline.remaining()?;
        match Schedule::read(&mailbox.folder, budget) {
            Err(ScheduleError::Record(RecordError::Missing)) => {
                mailbox.create(&lock, settings, budget, cleanup)?;
            },
            schedule => {
                schedule?;
            },
        }
        Ok(mailbox)
    }

    /// The mailbox `id` as it is. Its files can be absent.
    pub(crate) fn at(root: &Path, id: &MailboxId) -> Self {
        Self {
            id:     id.clone(),
            folder: root.join(id.to_string()),
        }
    }

    pub(crate) const fn id(&self) -> &MailboxId { &self.id }

    /// The state root, which has the folder of the mailboxes.
    fn state_root(&self) -> &Path { self.folder.ancestors().nth(2).unwrap_or(&self.folder) }

    /// Takes the lock inside the time of `budget`. A link in the place of the folder is an error,
    /// so no change of the mailbox leaves the state root.
    pub(crate) fn lock(&self, budget: &Budget) -> Result<MailboxLock, MailboxError> {
        durable::require_folders(self.state_root(), &self.folder)?;
        let wait = budget.deadline.remaining()?;
        Ok(MailboxLock::with_clock(
            &self.folder,
            wait,
            budget.deadline.clock,
        )?)
    }

    /// Reads the schedule and the index that belongs to it.
    fn read(lock: &MailboxLock, budget: &mut Budget) -> Result<(Schedule, Index), MailboxError> {
        let schedule = Schedule::read(lock.folder(), budget)?;
        let index = Index::read(lock.folder(), budget).map_err(MailboxError::Index)?;
        if schedule.index_version != index.version {
            return Err(MailboxError::Inconsistent {
                schedule: schedule.index_version,
                index:    index.version,
            });
        }
        Ok((schedule, index))
    }

    /// The stored schedule. A mailbox with mail and no schedule is an error. This takes no lock and
    /// writes nothing.
    pub(crate) fn stored_schedule(
        &self,
        budget: &mut Budget,
    ) -> Result<StoredSchedule, MailboxError> {
        if let schedule @ StoredSchedule::Present(_) = StoredSchedule::read(self, budget)? {
            return Ok(schedule);
        }
        match self.index_without_schedule(budget) {
            // Another process can store the first schedule and then the first mail after the first
            // read.
            Err(MailboxError::ScheduleMissing) => match StoredSchedule::read(self, budget)? {
                StoredSchedule::Absent => Err(MailboxError::ScheduleMissing),
                schedule @ StoredSchedule::Present(_) => Ok(schedule),
            },
            index => index.map(|_| StoredSchedule::Absent),
        }
    }

    /// The index of a mailbox with no schedule, or `None` when the index is absent too. Such an
    /// index must hold no mail.
    fn index_without_schedule(&self, budget: &mut Budget) -> Result<Option<Index>, MailboxError> {
        match Index::read(&self.folder, budget) {
            Ok(index) if index.entries.is_empty() => Ok(Some(index)),
            Ok(_) => Err(MailboxError::ScheduleMissing),
            Err(RecordError::Missing) => Ok(None),
            Err(error) => Err(MailboxError::Index(error)),
        }
    }

    /// Creates the folders and the first two files. The schedule is the last one, so an interrupted
    /// call starts again.
    fn create(
        &self,
        lock: &MailboxLock,
        settings: &Settings,
        budget: &mut Budget,
        cleanup: FirstCleanup,
    ) -> Result<(), MailboxError> {
        let mut schedule = self.initial_schedule(lock, settings, budget)?;
        if let FirstCleanup::RepeatWindowEnd(end) = cleanup {
            schedule::keep_earliest(&mut schedule.deadlines.cleanup, end);
        }
        let version = schedule.index_version;
        budget.deadline.remaining()?;
        schedule.store(lock, version)?;
        Ok(())
    }

    fn create_stopped(
        &self,
        lock: &MailboxLock,
        terms: Terms<'_>,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let mut schedule = self.initial_schedule(lock, terms.settings, budget)?;
        schedule.change_writer_state()?;
        schedule.deadlines.cleanup = Some(terms.repair_time());
        let version = schedule.index_version;
        schedule.store(lock, version)?;
        Ok(())
    }

    fn initial_schedule(
        &self,
        lock: &MailboxLock,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<Schedule, MailboxError> {
        for folder in [
            DELIVERY_FOLDER,
            PENDING_FOLDER,
            ROUTINE_RECEIPTS_FOLDER,
            TEMPORARY_FOLDER,
            URGENT_RECEIPTS_FOLDER,
        ] {
            budget.deadline.remaining()?;
            durable::create_unflushed_folder_below(&self.folder, &self.folder.join(folder))?;
        }
        // The name of a folder can be not durable before this point, also when an interrupted call
        // left the folder. Another command can also have stopped between the creation of the state
        // root and the flush of its name. So each call flushes each parent one time before the
        // index and the schedule: the parent of the state root, the state root, the folder of all
        // mailboxes, this folder and the folder of the receipts.
        for folder in self.folder.ancestors().take(3) {
            budget.deadline.remaining()?;
            durable::flush_parent(folder)?;
        }
        for folder in [PENDING_FOLDER, ROUTINE_RECEIPTS_FOLDER] {
            budget.deadline.remaining()?;
            durable::flush_parent(&self.folder.join(folder))?;
        }
        let index = if let Some(index) = self.index_without_schedule(budget)? {
            index
        } else {
            let index = Index::first();
            budget.deadline.remaining()?;
            durable::replace(lock, INDEX_FILE, &index.to_bytes()?)?;
            index
        };
        let receipt_pages = NonZeroU64::new(settings.receipts.pages).unwrap_or(NonZeroU64::MIN);
        Ok(Schedule::first(index.version, receipt_pages))
    }
}
