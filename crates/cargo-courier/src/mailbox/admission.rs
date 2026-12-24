//! The way of a message into a mailbox.
//!
//! The message has its room and a confirmed wake before its file has the final name. A writer that
//! stops leaves a reservation. It can also leave a temporary file, or the final file.

use std::time::Duration;

use super::Mailbox;
use super::MailboxError;
use super::capacity;
use super::capacity::Admission;
use super::index::Index;
use super::index::IndexEntry;
use super::pending;
use super::receipts;
use super::receipts::Room;
use super::repeat;
use super::repeat::RepeatDecision;
use super::result;
use super::result::MessageFacts;
use super::result::Sameness;
use super::result::StoredResult;
use super::schedule::NoticeCondition;
use super::schedule::NoticeRequest;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::ScheduleError;
use super::schedule::Writer;
use super::settlement::Books;
use super::settlement::Terms;
use crate::budget::Budget;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Hold;
use crate::message::Protection;
use crate::message::QuietPeriod;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome::HandoffWait;
use crate::process::Liveness;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::TimerError;
use crate::wake::timer::Timers;
use crate::wake::timer::WakeRequest;

/// A message with the facts about its recipient that decide when it is due.
#[derive(Clone, Debug)]
pub(super) struct AdmitRequest {
    pub(super) message:    StoredMessage,
    pub(super) quiet:      QuietPeriod,
    pub(super) hold:       Hold,
    pub(super) protection: Protection,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Admitted {
    Stored {
        due:  Timestamp,
        /// What the message waits for. It is absent for a message that goes at once.
        wait: Option<HandoffWait>,
    },
    /// The mailbox has this message from an earlier call.
    AlreadyStored(StoredResult),
}

/// Why the message did not enter.
#[derive(Debug, thiserror::Error)]
pub(super) enum AdmitRefusal {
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
    #[error("the message is copy {copy} of one text")]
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
    entry:    IndexEntry,
    /// The content of the message file.
    bytes:    Vec<u8>,
    due:      Timestamp,
    /// The schedule with the reservation.
    schedule: Schedule,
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

/// Stores one message, or refuses it and leaves the mailbox without it. After
/// `AdmitRefusal::Unsettled` the mailbox has the message.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `send` command")
)]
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
            retire(unused, timers, budget);
            Ok(Admitted::Stored {
                due:  place.due,
                wait: wait(request, place.due, now),
            })
        },
        Err(refusal) => {
            let withdrawn = withdraw(mailbox, &place, request.quiet.into(), budget);
            match (withdrawn, progress.publication) {
                (Ok(Withdrawn::Removed), _) => {
                    retire(progress.armed, timers, budget);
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
    let (mut schedule, index) = mailbox.read(&lock, budget)?;
    let version = schedule.version;
    if now.since(message.sent_at) > settings.receipts.keep {
        return Err(AdmitRefusal::Expired);
    }
    if message.sent_at.since(now) > settings.clock_skew {
        return Err(AdmitRefusal::ClockSkew);
    }
    if let Some(result) = stored_result(mailbox, &index, message, settings, budget)? {
        return Ok(Reserved::AlreadyStored(result));
    }
    match earlier_writer(mailbox, &schedule, message.id, budget)? {
        EarlierWriter::Absent => {},
        EarlierWriter::Stopped => schedule.release_reservation(message.id),
        EarlierWriter::Published => {
            let terms = Terms {
                settings,
                now,
                quiet: (*quiet).into(),
            };
            let books = Books::new(mailbox, &lock, terms, (schedule, index));
            return complete_publication(books, message, budget).map(Reserved::AlreadyStored);
        },
    }
    if let RepeatDecision::Hold { copy } =
        repeat::count(&lock, message, *protection, now, settings, budget)?
    {
        return Err(AdmitRefusal::RepeatHeld { copy });
    }
    match capacity::admission(&schedule, entry.priority, entry.bytes, settings) {
        Admission::Fits => {},
        Admission::UrgentReserveFull => return Err(AdmitRefusal::UrgentReserveFull),
        Admission::RoutineFull => {
            if schedule.request_notice(NoticeCondition::Full, now) == NoticeRequest::New {
                let schedule = schedule.commit(&lock, version, budget)?;
                drop(lock);
                // The refusal is the result. A later pass sends the notice after an error here.
                let _ = wake_for_notice(mailbox, &schedule, now, timers, settings, budget);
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
        receipt_page: receipts::page_of(entry.id, settings),
        expires:      now.plus(settings.temporary_expiry),
        writer:       Writer::current(budget)?,
    };
    let due = schedule.reserve(reservation, (*quiet).into(), now);
    let schedule = schedule.commit(&lock, version, budget)?;
    Ok(Reserved::Place(Box::new(Place {
        entry,
        bytes,
        due,
        schedule,
    })))
}

/// The result of the message from an earlier call. A delivery stores the receipt before it removes
/// the index entry, so the receipt comes first.
fn stored_result(
    mailbox: &Mailbox,
    index: &Index,
    message: &StoredMessage,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Option<StoredResult>, AdmitRefusal> {
    let receipt = receipts::find(&mailbox.folder, message.id, settings, budget)?;
    let (stored, facts) = if let Some(receipt) = receipt {
        (StoredResult::from(&receipt), MessageFacts::from(receipt))
    } else if let Some(entry) = index.find(message.id) {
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

/// Completes the message that a stopped writer published, and gives its result.
fn complete_publication(
    mut books: Books<'_>,
    message: &StoredMessage,
    budget: &mut Budget,
) -> Result<StoredResult, AdmitRefusal> {
    let settings = books.terms.settings;
    let complete = move || {
        books.complete_publication(message.id, budget)?;
        let result = stored_result(books.mailbox, &books.index, message, settings, budget);
        books.commit(budget)?;
        result
    };
    match complete() {
        Ok(Some(result)) => Ok(result),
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
    if !place.schedule.has_wake_for(reserved, place.due) {
        *armed = Some(arm(
            mailbox,
            &place.schedule,
            now,
            timers,
            settings,
            budget,
        )?);
    }
    let temporary = pending::write_temporary(&mailbox.folder, id, &place.bytes)?;
    loop {
        let lock = mailbox.lock(budget)?;
        let (mut schedule, mut index) = mailbox.read(&lock, budget)?;
        let version = schedule.version;
        schedule.require_generation(place.schedule.writer_generation)?;
        if armed.is_none() && !schedule.has_wake_for(reserved, place.due) {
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
    budget: &Budget,
) -> Result<ArmedWake, AdmitRefusal> {
    let request = WakeRequest {
        mailbox: mailbox.id.clone(),
        version: schedule.version,
        at:      schedule.earliest_deadline().map_or(now, |at| at.max(now)),
    };
    timers
        .arm(&request, settings, &budget.deadline)
        .map_err(AdmitRefusal::WakeFailed)
}

/// Confirms a wake for a notice that is due now.
fn wake_for_notice(
    mailbox: &Mailbox,
    schedule: &Schedule,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<(), AdmitRefusal> {
    if schedule.has_wake_for(schedule.version, now) {
        return Ok(());
    }
    let armed = arm(mailbox, schedule, now, timers, settings, budget)?;
    let lock = mailbox.lock(budget)?;
    let (mut schedule, _) = mailbox.read(&lock, budget)?;
    let version = schedule.version;
    let unused = schedule.keep_later_wake(armed);
    schedule.commit(&lock, version, budget)?;
    drop(lock);
    retire(unused, timers, budget);
    Ok(())
}

/// Stops a timer that has no use. A timer that stays starts one pass that finds no work.
fn retire(wake: Option<ArmedWake>, timers: &Timers, budget: &Budget) {
    if let Some(wake) = wake {
        let _ = timers.retire(&wake.unit, &budget.deadline);
    }
}

/// Whether a message that did not enter left its reservation.
enum Withdrawn {
    Removed,
    /// The message has its final file, so its reservation stays for the repair.
    Published,
}

/// Removes the reservation of a message that did not enter. A mailbox of another writer stays as it
/// is.
fn withdraw(
    mailbox: &Mailbox,
    place: &Place,
    quiet: Duration,
    budget: &mut Budget,
) -> Result<Withdrawn, MailboxError> {
    let id = place.entry.id;
    let lock = mailbox.lock(budget)?;
    let (mut schedule, index) = mailbox.read(&lock, budget)?;
    schedule.require_generation(place.schedule.writer_generation)?;
    if pending::is_published(&mailbox.folder, id)? {
        return Ok(Withdrawn::Published);
    }
    let version = schedule.version;
    schedule.release_reservation(id);
    schedule.restore_delivery(&index, quiet);
    schedule.commit(&lock, version, budget)?;
    Ok(Withdrawn::Removed)
}

fn wait(request: &AdmitRequest, due: Timestamp, now: Timestamp) -> Option<HandoffWait> {
    match (request.message.priority, request.hold) {
        (Priority::Urgent, _) => None,
        (Priority::Routine, Hold::Paused | Hold::Exited) => Some(HandoffWait::Resume),
        (Priority::Routine, Hold::Active) => (due > now).then_some(HandoffWait::Batch),
    }
}
