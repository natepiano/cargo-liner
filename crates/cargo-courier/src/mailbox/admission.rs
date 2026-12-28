//! The way of a message into a mailbox.
//!
//! The message has its room and a confirmed wake before its file has the final name. A writer that
//! stops leaves a reservation. It can also leave a temporary file, or the final file.

use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::Mailbox;
use super::MailboxError;
use super::arming;
use super::arming::PreparedWake;
use super::capacity;
use super::capacity::Admission;
use super::constants::FIRST_GENERATION;
use super::constants::MAILBOXES_FOLDER;
use super::damaged::ItemPlace;
use super::index::Index;
use super::index::IndexEntry;
use super::log;
use super::pending;
use super::receipts;
use super::receipts::Room;
use super::record::RecordError;
use super::repeat;
use super::repeat::CopyChange;
use super::repeat::RepeatDecision;
use super::result;
use super::result::MessageFacts;
use super::result::Sameness;
use super::result::StoredResult;
use super::schedule;
use super::schedule::MailboxCondition;
use super::schedule::NoticeRequest;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::ScheduleError;
use super::schedule::StoredSchedule;
use super::schedule::WriterState;
use super::settlement;
use super::settlement::Books;
use super::settlement::PublishedFile;
use super::settlement::Terms;
use super::transfer;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::config::Settings;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Hold;
use crate::message::Protection;
use crate::message::QuietPeriod;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome::HandoffWait;
use crate::process::Liveness;
use crate::process::ProcessIdentity;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::TimerError;
use crate::wake::timer::Timers;
use crate::wake::timer::WakeRequest;

/// A message with the facts about its recipient that decide when it is due.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct AdmitRequest {
    pub(crate) message:    StoredMessage,
    pub(crate) quiet:      QuietPeriod,
    pub(crate) hold:       Hold,
    pub(crate) protection: Protection,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admitted {
    Stored {
        due:  Timestamp,
        /// What the message waits for.
        wait: HandoffWait,
    },
    /// The mailbox has this message from an earlier call.
    AlreadyStored(StoredResult),
}

/// Why the message did not enter.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AdmitRefusal {
    #[error("the mailbox has no room for routine mail")]
    RoutineFull,
    #[error("the mailbox has no room for urgent mail")]
    UrgentReserveFull,
    #[error("the receipt page of the message has no room")]
    ReceiptPageFull,
    #[error("another message has this ID")]
    IdReused,
    /// Another writer stores this message now. Its result is not known.
    #[error("another writer stores this message")]
    InProgress,
    #[error("repeat guard: copy {copy} held")]
    RepeatHeld { copy: u64 },
    #[error("the message is older than its receipt can be")]
    Expired,
    #[error("the message has a time in the future")]
    ClockSkew,
    #[error("the mailbox moved to another writer")]
    StaleGeneration,
    /// The message is in the mailbox. A new send gives two copies, so this is not a failure.
    #[error("the message has its final file, and the mailbox completes it")]
    Unsettled,
    #[error("a writer stopped before the end of its change")]
    Inconsistent,
    #[error("no wake is confirmed")]
    WakeFailed(#[source] TimerError),
    #[error(transparent)]
    Storage(MailboxError),
}

impl<E: Into<MailboxError>> From<E> for AdmitRefusal {
    fn from(error: E) -> Self {
        match error.into() {
            MailboxError::Inconsistent { .. } => Self::Inconsistent,
            MailboxError::Schedule(ScheduleError::Superseded { .. }) => Self::StaleGeneration,
            error => Self::Storage(error),
        }
    }
}

/// What the first lock gives: a place, or the result of an earlier call.
pub(super) enum Reserved {
    Place(Box<Place>),
    AlreadyStored(StoredResult),
}

/// The room that this writer holds for one message.
pub(super) struct Place {
    copy_change: CopyChange,
    entry:       IndexEntry,
    /// The content of the message file.
    bytes:       Vec<u8>,
    due:         Timestamp,
    /// The schedule with the reservation.
    schedule:    Schedule,
}

/// What `store` did before its end.
#[derive(Debug, Default)]
pub(super) struct StoreProgress {
    /// The wake that this writer started.
    armed:       Option<ArmedWake>,
    publication: Publication,
}

/// Whether the message can have its final file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Publication {
    #[default]
    NotStarted,
    Started,
}

/// Stores one message in its mailbox below `state_root`, and writes one line for the result in the
/// log.
pub(super) fn admit_in(
    state_root: &Path,
    request: &AdmitRequest,
    now: Timestamp,
    timers: Result<Timers, AdmitRefusal>,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Admitted, AdmitRefusal> {
    let root = state_root.join(MAILBOXES_FOLDER);
    let admitted =
        timers.and_then(|timers| open_and_admit(&root, request, now, &timers, settings, budget));
    log::append_admission(state_root, request, &admitted, now, settings);
    admitted
}

/// Stores one message in its mailbox in the folder `root` with ready timers, and writes one line
/// for the result in the log.
pub(crate) fn admit_with(
    root: &Path,
    request: &AdmitRequest,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Admitted, AdmitRefusal> {
    let admitted = open_and_admit(root, request, now, timers, settings, budget);
    let mailbox = Mailbox::at(root, &request.message.mailbox());
    log::append_admission(mailbox.state_root(), request, &admitted, now, settings);
    admitted
}

/// Opens the mailbox of the message in the folder `root`, and stores the message there.
fn open_and_admit(
    root: &Path,
    request: &AdmitRequest,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Admitted, AdmitRefusal> {
    let id = request.message.mailbox();
    let mut try_admit = || {
        let mailbox = Mailbox::open_in(root, &id, settings, budget)?;
        admit(&mailbox, request, now, timers, settings, budget)
    };
    match try_admit() {
        // A cleanup removed the files of the empty mailbox before the lock of the admission.
        Err(AdmitRefusal::Storage(MailboxError::Schedule(ScheduleError::Record(
            RecordError::Missing,
        )))) => try_admit(),
        admitted => admitted,
    }
}

/// Stores one message, or refuses it and leaves the mailbox without it. After
/// `AdmitRefusal::Unsettled` the mailbox can have the message.
///
/// Each removal gets up to `SETTLEMENT_TIME` from its start. A caller can limit all removals with
/// `Deadline::settled_within`. A step in progress can delay the refusal past that end.
/// A later pass removes a reservation that a stopped writer left without a message.
pub(super) fn admit(
    mailbox: &Mailbox,
    request: &AdmitRequest,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Admitted, AdmitRefusal> {
    let place = match reserve(mailbox, request, now, timers, settings, budget)? {
        Reserved::Place(place) => place,
        Reserved::AlreadyStored(result) => return Ok(Admitted::AlreadyStored(result)),
    };
    let mut progress = StoreProgress::default();
    match store(
        mailbox,
        &place,
        &mut progress,
        now,
        timers,
        settings,
        budget,
    ) {
        Ok(unused) => {
            arming::retire(unused, timers, budget);
            Ok(Admitted::Stored {
                due:  place.due,
                wait: wait(request, place.due, now),
            })
        },
        Err(refusal) => {
            let withdrawn = withdraw(mailbox, &place, request, settings, budget.deadline);
            match (withdrawn, progress.publication) {
                (Ok(Withdrawn::Removed), _) => {
                    arming::retire(progress.armed, timers, budget);
                    Err(refusal)
                },
                // The state is the state of a writer that stopped. The wake stays, because its pass
                // repairs that state.
                (Ok(Withdrawn::Published), _) | (Err(_), Publication::Started) => {
                    Err(AdmitRefusal::Unsettled)
                },
                (Err(_), Publication::NotStarted) => Err(refusal),
            }
        },
    }
}

/// Direct mail has no reservation. Check a supplied ID without creating a mailbox.
pub(crate) fn check_direct_id(
    recipient: &MailboxId,
    id: MessageId,
    budget: &mut Budget,
) -> Result<(), AdmitRefusal> {
    let mailbox = Mailbox::at(&super::root()?, recipient);
    if let StoredSchedule::Present(schedule) = mailbox.stored_schedule(budget)? {
        check_moved_id(&mailbox.folder, &schedule, id)?;
    }
    Ok(())
}

fn check_moved_id(folder: &Path, schedule: &Schedule, id: MessageId) -> Result<(), AdmitRefusal> {
    if schedule.writer_generation > FIRST_GENERATION && transfer::is_moved(folder, id)? {
        return Err(AdmitRefusal::IdReused);
    }
    Ok(())
}

/// Checks the time of a new message. No receipt can protect a message with a refused time.
pub(crate) fn check_time(
    sent_at: Timestamp,
    now: Timestamp,
    settings: &Settings,
) -> Result<(), AdmitRefusal> {
    // The receipt can be gone at the end of this time, so the end is too late.
    if now.since(sent_at) >= settings.receipts.keep {
        return Err(AdmitRefusal::Expired);
    }
    if sent_at.since(now) > settings.clock_skew {
        return Err(AdmitRefusal::ClockSkew);
    }
    Ok(())
}

/// Checks the message and adds its reservation, all with one lock.
pub(super) fn reserve(
    mailbox: &Mailbox,
    request: &AdmitRequest,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Reserved, AdmitRefusal> {
    let AdmitRequest {
        message,
        quiet,
        protection,
        ..
    } = request;
    let bytes = pending::to_bytes(message)?;
    let entry = IndexEntry::pending(message, bytes.len() as u64);

    let lock = mailbox.lock(budget)?;
    let (mut schedule, mut index) = Mailbox::read(&lock, budget)?;
    let version = schedule.version;
    // A stored message has its result also when its time is too old for a new message.
    if let Some(result) = stored_result(mailbox, (&schedule, &index), message, budget)? {
        return Ok(Reserved::AlreadyStored(result));
    }
    if schedule.writer_state() == WriterState::Stopped {
        return Err(AdmitRefusal::StaleGeneration);
    }
    check_moved_id(lock.folder(), &schedule, message.id)?;
    check_time(message.sent_at, now, settings)?;
    // A retry takes over the count of the reservation it replaces.
    // Without a reservation, an earlier count stays.
    let mut copy_change = match earlier_writer(mailbox, &schedule, message.id, budget)? {
        EarlierWriter::Absent => CopyChange::Unchanged,
        EarlierWriter::Stopped => {
            // The owner of the mailbox can have removed the damaged file of the message.
            schedule.clear_notice(MailboxCondition::Damaged {
                message: message.id,
                place:   ItemPlace::Pending,
            });
            schedule.release_reservation(message.id, &index, (*quiet).into());
            CopyChange::Added
        },
        EarlierWriter::Published => {
            let terms = Terms {
                settings,
                now,
                quiet: (*quiet).into(),
            };
            let books = Books::new(mailbox, &lock, terms, (schedule, index));
            match complete_publication(books, message, budget)? {
                Completed::Stored(result) => return Ok(Reserved::AlreadyStored(result)),
                Completed::Lost(records) => (schedule, index) = *records,
            }
            CopyChange::Added
        },
    };
    match capacity::admission(&schedule, entry.priority, entry.bytes, settings) {
        Admission::Fits => {},
        Admission::UrgentReserveFull => return Err(AdmitRefusal::UrgentReserveFull),
        Admission::RoutineFull => {
            if schedule.request_notice(MailboxCondition::Full, now) == NoticeRequest::New {
                let covered = schedule.has_wake_for(schedule::next_version(version)?, now, now);
                let wake = (!covered)
                    .then(|| PreparedWake::store_in(&mut schedule, mailbox, now, settings))
                    .transpose()?;
                schedule.commit(&lock, version, budget)?;
                // The commit also ends the earlier reservation.
                copy_change.undo(&lock, message.id, settings, budget.deadline);
                drop(lock);
                if let Some(wake) = wake {
                    // The refusal is the result. A later pass sends the notice after an error here.
                    let _ = wake.start(mailbox, timers, settings, budget);
                }
            }
            return Err(AdmitRefusal::RoutineFull);
        },
    }
    let books = (&schedule, &index);
    if receipts::has_room(&lock, books, entry.id, entry.priority, settings, budget)? == Room::Full {
        return Err(AdmitRefusal::ReceiptPageFull);
    }

    let reservation = Reservation {
        id:           entry.id,
        priority:     entry.priority,
        bytes:        entry.bytes,
        receipt_page: receipts::page_of(entry.id, schedule.receipt_pages),
        expires:      now.plus(settings.temporary_expiry),
        writer:       ProcessIdentity::current(budget)?,
    };
    // The count is the last check, so a message that another check refuses is no copy.
    let counted = repeat::count(&lock, message, *protection, now, settings, budget)
        .map_err(MailboxError::Repeat)?;
    if let RepeatDecision::Hold { copy } = counted.decision {
        return Err(AdmitRefusal::RepeatHeld { copy });
    }
    if matches!(counted.change, Ok(CopyChange::Added)) {
        copy_change = CopyChange::Added;
    }
    let due = schedule.reserve(reservation, (*quiet).into(), now);
    let schedule = schedule
        .commit(&lock, version, budget)
        .inspect_err(|_| copy_change.undo(&lock, message.id, settings, budget.deadline))?;
    Ok(Reserved::Place(Box::new(Place {
        copy_change,
        entry,
        bytes,
        due,
        schedule,
    })))
}

/// Checks the message against the record that gives its current result.
/// A delivery stores the receipt before it removes the index entry, so a receipt with no entry
/// counts.
fn stored_result(
    mailbox: &Mailbox,
    (schedule, index): (&Schedule, &Index),
    message: &StoredMessage,
    budget: &mut Budget,
) -> Result<Option<StoredResult>, AdmitRefusal> {
    let pages = schedule.receipt_pages;
    let receipt = receipts::find(&mailbox.folder, message.id, pages, budget)?;
    let entry = index.find(message.id);
    let current = receipt.filter(|record| entry.is_none_or(|entry| record.applies_to(entry)));
    let (stored, facts) = if let Some(receipt) = current {
        (StoredResult::from(&receipt), MessageFacts::from(receipt))
    } else if let Some(entry) = entry {
        (
            StoredResult::from(entry.state),
            MessageFacts::from_index(entry.clone(), mailbox.id.clone()),
        )
    } else {
        return Ok(None);
    };
    match result::same_message(&facts, message) {
        Sameness::Same => Ok(Some(stored)),
        Sameness::Different => Err(AdmitRefusal::IdReused),
    }
}

/// What an earlier writer of the same message left.
enum EarlierWriter {
    Absent,
    /// It stopped before the message had its final file.
    Stopped,
    /// It stopped after the message had its final file.
    Published,
}

fn earlier_writer(
    mailbox: &Mailbox,
    schedule: &Schedule,
    id: MessageId,
    budget: &mut Budget,
) -> Result<EarlierWriter, AdmitRefusal> {
    let Some(held) = schedule.reservations.iter().find(|held| held.id == id) else {
        return Ok(EarlierWriter::Absent);
    };
    if held.writer.liveness(budget)? == Liveness::Alive {
        return Err(AdmitRefusal::InProgress);
    }
    if pending::is_published(&mailbox.folder, id)? {
        Ok(EarlierWriter::Published)
    } else {
        Ok(EarlierWriter::Stopped)
    }
}

/// What the repair of a published message gave.
enum Completed {
    Stored(StoredResult),
    /// Its file gave no message, so this call stores the message again. The records have no
    /// reservation for it.
    Lost(Box<(Schedule, Index)>),
}

/// Completes the message that a stopped writer published, and gives its result.
fn complete_publication(
    mut books: Books<'_>,
    message: &StoredMessage,
    budget: &mut Budget,
) -> Result<Completed, AdmitRefusal> {
    let id = message.id;
    // The message gets its index entry or a new file, so the notice about its damaged file ends.
    let notice = MailboxCondition::Damaged {
        message: id,
        place:   ItemPlace::Pending,
    };
    let was_counted = books.schedule.has_notice(notice);
    books.schedule.clear_notice(notice);
    match books.complete_publication(id, budget) {
        Ok(PublishedFile::Complete) => {},
        Ok(PublishedFile::Lost(_)) => {
            // The new file replaces this one. The repair that left the notice also counted the disk
            // blocks of this file.
            let freed = pending::remove(books.lock, &[id]).map_err(|_| AdmitRefusal::Unsettled)?;
            if was_counted {
                let allocated = &mut books.schedule.counts.allocated_bytes;
                *allocated = allocated.saturating_sub(freed);
            }
            books
                .schedule
                .release_reservation(id, &books.index, books.terms.quiet);
            return Ok(Completed::Lost(Box::new((books.schedule, books.index))));
        },
        Err(_) => return Err(AdmitRefusal::Unsettled),
    }
    let complete = move || {
        let records = (&books.schedule, &books.index);
        let result = stored_result(books.mailbox, records, message, budget);
        books.commit(budget)?;
        result
    };
    match complete() {
        Ok(Some(result)) => Ok(Completed::Stored(result)),
        Err(AdmitRefusal::IdReused) => Err(AdmitRefusal::IdReused),
        Ok(None) | Err(_) => Err(AdmitRefusal::Unsettled),
    }
}

/// Confirms a wake and gives the message its final name, its index entry and its room. It gives the
/// wake that has no use after that.
pub(super) fn store(
    mailbox: &Mailbox,
    place: &Place,
    progress: &mut StoreProgress,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Option<ArmedWake>, AdmitRefusal> {
    let id = place.entry.id;
    let reserved = place.schedule.version;
    let StoreProgress { armed, publication } = progress;
    if !place.schedule.has_wake_for(reserved, place.due, now) {
        *armed = Some(arm(
            mailbox,
            &place.schedule,
            now,
            timers,
            settings,
            budget,
        )?);
    }
    // An earlier wake can cover the message, so no timer checks the time after the reservation.
    budget.deadline.remaining()?;
    let temporary = pending::write_temporary(&mailbox.folder, id, &place.bytes)?;
    loop {
        let lock = mailbox.lock(budget)?;
        let (mut schedule, mut index) = Mailbox::read(&lock, budget)?;
        let version = schedule.version;
        if schedule.writer_state() == WriterState::Stopped {
            return Err(AdmitRefusal::StaleGeneration);
        }
        schedule.require_generation(place.schedule.writer_generation)?;
        if armed.is_none() && !schedule.has_wake_for(reserved, place.due, now) {
            // A pass used the wake. The commit gives a version, and a timer name, to this writer.
            let schedule = schedule.commit(&lock, version, budget)?;
            drop(lock);
            *armed = Some(arm(mailbox, &schedule, now, timers, settings, budget)?);
            continue;
        }
        schedule
            .take_reservation(id)
            .ok_or(MailboxError::ReservationLost(id))?;
        let unused = armed
            .clone()
            .and_then(|armed| schedule.keep_later_wake(armed));
        let allocated = &mut schedule.counts.allocated_bytes;
        *allocated = allocated.saturating_add(temporary.allocated_bytes()?);
        *publication = Publication::Started;
        temporary.publish(&lock)?;
        index.entries.push(place.entry.clone());
        schedule.commit_with_index(index, &lock, version, budget)?;
        return Ok(unused);
    }
}

/// Starts a timer for the first work of `schedule`. The caller holds no lock.
fn arm(
    mailbox: &Mailbox,
    schedule: &Schedule,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<ArmedWake, AdmitRefusal> {
    let at = schedule.earliest_deadline().map_or(now, |at| at.max(now));
    WakeRequest::new(&mailbox.id, schedule.version, at, settings)
        .and_then(|request| timers.arm(&request, settings, budget))
        .map_err(AdmitRefusal::WakeFailed)
}

/// Whether a message that did not enter left its reservation.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Withdrawn {
    Removed,
    /// The message has its final file, so its reservation stays for the repair.
    Published,
}

/// Undo only this admission’s count before releasing its reservation.
pub(super) fn withdraw(
    mailbox: &Mailbox,
    place: &Place,
    request: &AdmitRequest,
    settings: &Settings,
    deadline: Deadline,
) -> Result<Withdrawn, MailboxError> {
    let id = place.entry.id;
    let budget = &mut settlement::budget_after(deadline, settings);
    let lock = mailbox.lock(budget)?;
    if pending::is_published(&mailbox.folder, id)? {
        return Ok(Withdrawn::Published);
    }
    // The steps after this one can fail, and the count needs none of them.
    place.copy_change.undo(&lock, id, settings, budget.deadline);
    let (mut schedule, index) = Mailbox::read(&lock, budget)?;
    schedule.require_generation(place.schedule.writer_generation)?;
    let version = schedule.version;
    schedule.release_reservation(id, &index, request.quiet.into());
    schedule.commit(&lock, version, budget)?;
    Ok(Withdrawn::Removed)
}

fn wait(request: &AdmitRequest, due: Timestamp, now: Timestamp) -> HandoffWait {
    match (request.message.priority, request.hold) {
        (Priority::Routine, Hold::Paused | Hold::Exited) => HandoffWait::Resume,
        (Priority::Routine, Hold::Active) if due > now => HandoffWait::Batch,
        (Priority::Urgent, _) | (Priority::Routine, Hold::Active) => HandoffWait::Nothing,
    }
}
