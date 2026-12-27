//! The change of writer and the inspection of the mailbox.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::Error;

use super::list;
use super::list::MailList;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::capacity;
use crate::mailbox::capacity::CapacityError;
use crate::mailbox::claim;
use crate::mailbox::claim::ClaimContent;
use crate::mailbox::claim::ClaimError;
use crate::mailbox::claim::NextAttempt;
use crate::mailbox::claim::RejectedClaim;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::constants::DELIVERY_FOLDER;
use crate::mailbox::constants::MAILBOX_MESSAGES;
use crate::mailbox::constants::MESSAGE_LIMITS;
use crate::mailbox::constants::MOVED_FOLDER;
use crate::mailbox::constants::PENDING_FOLDER;
use crate::mailbox::constants::RECORD_SUFFIX;
use crate::mailbox::constants::SCHEDULE_FILE;
use crate::mailbox::damaged;
use crate::mailbox::durable;
use crate::mailbox::durable::DurableError;
use crate::mailbox::index::EntryState;
use crate::mailbox::index::Index;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::pending;
use crate::mailbox::recovery;
use crate::mailbox::recovery::RecoveryStep;
use crate::mailbox::schedule;
use crate::mailbox::schedule::Schedule;
use crate::mailbox::schedule::ScheduleError;
use crate::mailbox::schedule::StoredSchedule;
use crate::mailbox::schedule::WriterState;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::Terms;
use crate::message::Timestamp;
use crate::routing::MailService;
use crate::routing::RoutingError;

/// Reads which service has the mail of a mailbox.
pub(in crate::mailbox) type FindService<'a> =
    dyn Fn(&MailboxId, &Settings, &mut Budget) -> Result<MailService, RoutingError> + 'a;

/// Why the mailbox did not stop or start.
#[derive(Debug, thiserror::Error)]
pub(in crate::mailbox) enum MoveError {
    #[error(transparent)]
    Mailbox(#[from] MailboxError),
    #[error("the staff record cannot be read")]
    Staff(#[source] RoutingError),
    #[error("the list of the mail has no JSON form")]
    Form(#[from] Error),
}

/// What `move stop` did.
#[derive(Debug)]
pub(in crate::mailbox) enum Stopped {
    /// The mailbox takes no mail, and this is the list of its mail.
    Listed(MailList),
    /// The mailbox takes no mail, but the process of this delivery still runs. It cannot write any
    /// more. A later call gives the list.
    Attempt(DeliveryId),
    /// The mailbox does not exist, and the staff record does not have its recipient.
    NotRecorded,
}

/// What `move start` did.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::mailbox) enum Started {
    TakingMail {
        moved: usize,
    },
    /// Nothing changed, because the process of this delivery still runs.
    Attempt(DeliveryId),
}

/// What the claim of a message says about it.
#[derive(Clone, Copy)]
pub(super) enum ClaimState {
    Waiting,
    Uncertain,
    Failed,
    /// The recipient has the message. A recovery ends the claim.
    Received,
}

/// The waiting, uncertain, failed and received claims, or the active attempt that prevents a move.
enum Inspection {
    Ready(BTreeMap<DeliveryId, ClaimState>),
    Attempt(DeliveryId),
}

/// The move of one mailbox at one time.
pub(in crate::mailbox) struct Transfer<'a> {
    /// The folder of the mailboxes.
    pub(in crate::mailbox) root:         &'a Path,
    pub(in crate::mailbox) mailbox:      &'a MailboxId,
    pub(in crate::mailbox) find_service: &'a FindService<'a>,
    pub(in crate::mailbox) settings:     &'a Settings,
    pub(in crate::mailbox) now:          Timestamp,
    pub(in crate::mailbox) deadline:     Deadline,
}

impl Transfer<'_> {
    /// Stops the mailbox and gives the list of its mail. A mailbox that does not exist becomes a
    /// stopped one, so no send can fill it after this.
    pub(in crate::mailbox) fn stop(&self) -> Result<Stopped, MoveError> {
        let budget = &mut self.budget();
        let mailbox = Mailbox::at(self.root, self.mailbox);
        let schedule = mailbox.stored_schedule(budget)?;
        if matches!(schedule, StoredSchedule::Absent) {
            let service = (self.find_service)(self.mailbox, self.settings, budget)
                .map_err(MoveError::Staff)?;
            if service == MailService::NotRecorded {
                return Ok(Stopped::NotRecorded);
            }
            durable::create_folder_below(mailbox.state_root(), &mailbox.folder)
                .map_err(MailboxError::from)?;
        }
        let lock = mailbox.lock(budget)?;
        match mailbox.stored_schedule(budget)? {
            StoredSchedule::Absent => mailbox.create_stopped(&lock, self.terms(), budget)?,
            StoredSchedule::Present(schedule) if schedule.writer_generation == u64::MAX => {
                return Err(MailboxError::from(ScheduleError::LastGeneration).into());
            },
            StoredSchedule::Present(_) => {},
        }
        self.recover(&mailbox, &lock)?;
        let mut books = Books::open(&mailbox, &lock, self.terms(), budget)?;
        if books.schedule.writer_state() == WriterState::Taking {
            books
                .schedule
                .change_writer_state()
                .map_err(MailboxError::from)?;
            books.schedule.clear_delivery(&books.index);
            books.schedule.deadlines.retry = None;
            books.schedule.end_delay();
            let cleanup = books.repair_time();
            schedule::keep_earliest(&mut books.schedule.deadlines.cleanup, cleanup);
            books.commit_schedule(budget)?;
            books = Books::open(&mailbox, &lock, self.terms(), budget)?;
        }
        // An earlier stop can leave the new name on disk before it flushes the folder.
        flush_schedule(&lock)?;
        Ok(match inspect(&books, budget)? {
            Inspection::Attempt(delivery) => Stopped::Attempt(delivery),
            Inspection::Ready(claims) => Stopped::Listed(MailList {
                mailbox:    self.mailbox.clone(),
                generation: books.schedule.writer_generation,
                mail:       list::list_mail(&books, &claims, budget)?,
            }),
        })
    }

    /// A previous list can have given a waiting message to the other service,
    /// even if this process cannot read the text now.
    pub(in crate::mailbox) fn start(&self) -> Result<Started, MoveError> {
        let budget = &mut self.budget();
        let mailbox = Mailbox::at(self.root, self.mailbox);
        if matches!(mailbox.stored_schedule(budget)?, StoredSchedule::Absent) {
            return Ok(Started::TakingMail { moved: 0 });
        }
        let lock = mailbox.lock(budget)?;
        match mailbox.stored_schedule(budget)? {
            StoredSchedule::Present(schedule)
                if schedule.writer_state() == WriterState::Stopped => {},
            StoredSchedule::Present(schedule) => {
                flush_schedule(&lock)?;
                let mut linked = linked_texts(&lock, &budget.deadline)?;
                if !linked.is_empty() {
                    let index = Index::read(lock.folder(), budget).map_err(MailboxError::Index)?;
                    exclude_protected(&mut linked, &index, &schedule);
                }
                // A commit here could replace the wake of a sender that waits for the lock.
                return Ok(finish_move(&lock, &linked, &budget.deadline)?);
            },
            StoredSchedule::Absent => return Ok(Started::TakingMail { moved: 0 }),
        }
        self.recover(&mailbox, &lock)?;
        let mut books = Books::open(&mailbox, &lock, self.terms(), budget)?;
        let claims = match inspect(&books, budget)? {
            Inspection::Attempt(delivery) => return Ok(Started::Attempt(delivery)),
            Inspection::Ready(claims) => claims,
        };
        let mut earlier = linked_texts(&lock, &budget.deadline)?;
        exclude_protected(&mut earlier, &books.index, &books.schedule);
        let mut moved = Vec::new();
        for entry in &books.index.entries {
            if matches!(state_of(entry.state, &claims), ClaimState::Waiting)
                && damaged::is_present(&pending::path(lock.folder(), entry.id))
                    .map_err(MailboxError::from)?
            {
                moved.push(entry.id);
            }
        }
        self.deadline.remaining().map_err(MailboxError::from)?;
        keep_texts(&lock, &moved)?;
        books
            .schedule
            .change_writer_state()
            .map_err(MailboxError::from)?;
        books.move_out(&moved, budget.deadline)?;
        books.commit(budget)?;
        moved.extend(earlier);
        Ok(finish_move(&lock, &moved, &budget.deadline)?)
    }

    /// Ends the changes of stopped processes. The mailbox can take no pass before that.
    fn recover(&self, mailbox: &Mailbox, lock: &MailboxLock) -> Result<(), MailboxError> {
        for name in [PENDING_FOLDER, DELIVERY_FOLDER] {
            durable::require_folders(lock.folder(), &lock.folder().join(name))?;
        }
        let limit = usize::try_from(self.settings.wake.cleanup_entries).unwrap_or(usize::MAX);
        loop {
            let mut budget = self.budget();
            budget.deadline.remaining()?;
            if recovery::recover_locked(mailbox, lock, self.terms(), limit, &mut budget)?
                == RecoveryStep::Clean
            {
                return Ok(());
            }
        }
    }

    /// The quiet period has no effect, because no waiting mail stays in the mailbox.
    const fn terms(&self) -> Terms<'_> {
        Terms {
            settings: self.settings,
            now:      self.now,
            quiet:    Duration::ZERO,
        }
    }

    /// The budget of one step. It pays for the largest text of each message that a mailbox can
    /// hold, so no change of a setting makes a list too large.
    const fn budget(&self) -> Budget {
        let texts = MAILBOX_MESSAGES * (MESSAGE_LIMITS.bytes + 1);
        Budget {
            reads:    ReadAllowance::new(
                self.settings
                    .delivery
                    .read_bytes
                    .saturating_add(texts as u64),
            ),
            deadline: self.deadline,
        }
    }
}

/// The mailbox still needs the texts of indexed and reserved messages.
fn exclude_protected(linked: &mut Vec<MessageId>, index: &Index, schedule: &Schedule) {
    if linked.is_empty() {
        return;
    }
    let protected: BTreeSet<_> = index
        .entries
        .iter()
        .map(|entry| entry.id)
        .chain(schedule.reservations.iter().map(|held| held.id))
        .collect();
    linked.retain(|id| !protected.contains(id));
}

/// A previous start can leave both names after it writes the index or the schedule.
fn linked_texts(lock: &MailboxLock, deadline: &Deadline) -> Result<Vec<MessageId>, MailboxError> {
    deadline.remaining()?;
    let folder = lock.folder();
    let pending = folder.join(PENDING_FOLDER);
    let moved = folder.join(MOVED_FOLDER);
    durable::require_folders(folder, &pending)?;
    durable::require_folders(folder, &moved)?;
    let mut linked = Vec::new();
    if !damaged::is_present(&moved)? || !damaged::is_present(&pending)? {
        return Ok(linked);
    }
    for entry in fs::read_dir(&pending).map_err(CapacityError::List)? {
        deadline.remaining()?;
        let entry = entry.map_err(CapacityError::List)?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(capacity::record_id::<MessageId>) else {
            continue;
        };
        let saved = moved.join(name);
        if entry.file_type().map_err(CapacityError::List)?.is_file()
            && damaged::is_present(&saved)?
            && durable::is_same_file(&entry.path(), &saved)?
        {
            linked.push(id);
        }
    }
    Ok(linked)
}

/// If recovery counted an old name, the disk count can stay high until the next recount.
/// No decision depends on the disk count.
fn finish_move(
    lock: &MailboxLock,
    messages: &[MessageId],
    deadline: &Deadline,
) -> Result<Started, MailboxError> {
    if !messages.is_empty() {
        deadline.remaining()?;
        pending::remove(lock, messages)?;
    }
    Ok(Started::TakingMail {
        moved: messages.len(),
    })
}

fn flush_schedule(lock: &MailboxLock) -> Result<(), MailboxError> {
    Ok(durable::flush_parent(&lock.folder().join(SCHEDULE_FILE))?)
}

fn inspect(books: &Books<'_>, budget: &Budget) -> Result<Inspection, MailboxError> {
    let mut claims = BTreeMap::new();
    // A process can stop after it saves a claim but before it commits the index.
    for delivery in claim::list(books.lock.folder())? {
        let state = match StoredClaim::read_content(books.mailbox, delivery, budget.deadline) {
            Ok(ClaimContent::Readable(claim)) => match *claim {
                StoredClaim::Prepared(_) => return Ok(Inspection::Attempt(delivery)),
                StoredClaim::Rejected(RejectedClaim {
                    next_attempt: NextAttempt::At(_),
                    ..
                }) => ClaimState::Waiting,
                StoredClaim::Rejected(_) => ClaimState::Failed,
                StoredClaim::Confirmed(_) => ClaimState::Received,
                StoredClaim::Submitting(_) | StoredClaim::Uncertain(_) | StoredClaim::Direct(_) => {
                    ClaimState::Uncertain
                },
            },
            Ok(ClaimContent::Damaged) => ClaimState::Uncertain,
            Err(ClaimError::Record(_, error)) if error.is_lost() => ClaimState::Uncertain,
            Err(error) => return Err(error.into()),
        };
        claims.insert(delivery, state);
    }
    Ok(Inspection::Ready(claims))
}

pub(super) fn state_of(entry: EntryState, claims: &BTreeMap<DeliveryId, ClaimState>) -> ClaimState {
    match entry {
        EntryState::Pending => ClaimState::Waiting,
        EntryState::Claimed(delivery) => claims
            .get(&delivery)
            .copied()
            .unwrap_or(ClaimState::Uncertain),
    }
}

/// Gives the text of each of the `messages` a second name in `moved/`. A name that an earlier call
/// made is correct.
fn keep_texts(lock: &MailboxLock, messages: &[MessageId]) -> Result<(), MailboxError> {
    if messages.is_empty() {
        return Ok(());
    }
    let folder = lock.folder();
    let moved = folder.join(MOVED_FOLDER);
    durable::create_folder_below(folder, &moved)?;
    // A previous process can stop before the parent flush.
    durable::flush_parent(&moved)?;
    let names: Vec<_> = messages
        .iter()
        .map(|id| (pending::path(folder, *id), folder.join(moved_name(*id))))
        .collect();
    Ok(durable::link(lock, &names)?)
}

/// Whether `moved/` has the text of message `id`.
pub(in crate::mailbox) fn is_moved(folder: &Path, id: MessageId) -> Result<bool, DurableError> {
    durable::require_folders(folder, &folder.join(MOVED_FOLDER))?;
    damaged::is_present(&folder.join(moved_name(id)))
}

/// The second name of the text of message `id` in the folder of the mailbox.
fn moved_name(id: MessageId) -> String { format!("{MOVED_FOLDER}/{id}{RECORD_SUFFIX}") }
