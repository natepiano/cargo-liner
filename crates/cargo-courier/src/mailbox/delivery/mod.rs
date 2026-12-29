//! The delivery of one claim, from the slot to the receipt.
//!
//! The claim says `submitting` on the disk before the first byte can leave. After that only the
//! receipt checks continue, so a stop at any point gives at most one copy at the recipient.

mod attempt;
mod awaited;
mod batch;
mod records;

use std::cell::Cell;
use std::time::Duration;

use self::attempt::Attempt;
pub(crate) use self::attempt::proof_refusal;
pub(crate) use self::attempt::read_limit_of_submission;
pub(crate) use self::batch::Mail;
pub(super) use self::batch::Selection;
use super::Mailbox;
use super::MailboxError;
use super::claim::ClaimError;
use super::claim::NextAttempt;
use super::claim::RejectedClaim;
use super::claim::StoredClaim;
use super::claim::SubmittingClaim;
use super::claim::UncertainClaim;
use super::lock::LockedFile;
use super::lock::MailboxLock;
use super::log;
use super::log::LogCommand;
use super::log::LogSubject;
use super::record::RecordError;
use super::reserve::Reserve;
use super::schedule::Schedule;
use super::schedule::WriterState;
use super::settlement::AttemptKind;
use super::settlement::Books;
use super::settlement::Terms;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::Family;
use crate::identity::Priority;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::message::notice;
use crate::process::ProcessIdentity;
use crate::routing::CurrentDestination;
use crate::routing::IndexBuild;
use crate::routing::Recipient;
use crate::routing::RoutingError;
use crate::transport::ExpectedText;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RouteError;
use crate::transport::Transport;
use crate::wake::slots::SlotError;
use crate::wake::slots::Slots;
use crate::zone::Zone;

/// The facts about the recipient that can stop a delivery.
#[derive(Clone, Debug)]
pub(crate) struct RecipientFacts {
    pub(crate) hold:        Hold,
    pub(crate) quiet:       QuietPeriod,
    pub(crate) destination: CurrentDestination,
}

impl RecipientFacts {
    /// Reads the facts about the recipient `address` of this machine.
    pub(crate) fn read(
        address: &Address,
        index_build: IndexBuild,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<Self, RoutingError> {
        index_build
            .resolve_here(address, settings, budget)
            .map(Self::from)
    }

    /// The facts about a staff member that is not in the staff record. Its mail has no
    /// conversation, and no hold keeps it.
    pub(crate) const fn removed() -> Self {
        Self {
            hold:        Hold::Active,
            quiet:       QuietPeriod::None,
            destination: CurrentDestination::None,
        }
    }
}

impl From<Recipient> for RecipientFacts {
    fn from(recipient: Recipient) -> Self {
        Self {
            hold:        recipient.hold,
            quiet:       recipient.quiet_period,
            destination: recipient.destination(),
        }
    }
}

/// Reads the facts about the recipient again at each call.
pub(crate) type ReadRecipient<'a> =
    dyn Fn(IndexBuild, &mut Budget) -> Result<RecipientFacts, RoutingError> + 'a;

/// Whether a delivery held a slot. When it did, a waiting mailbox can use that slot after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SlotUse {
    #[default]
    NotHeld,
    Held,
}

/// What each step of a delivery uses.
pub(crate) struct DeliveryContext<'a> {
    pub(crate) mailbox:        &'a Mailbox,
    pub(crate) transport:      &'a dyn Transport,
    pub(crate) read_recipient: &'a ReadRecipient<'a>,
    pub(crate) slots:          &'a Slots,
    /// The delivery sets it when it takes a slot, also when it then ends with an error.
    pub(crate) slot_use:       &'a Cell<SlotUse>,
    pub(crate) settings:       &'a Settings,
    pub(crate) now:            Timestamp,
}

/// Who decides whether a rejected delivery goes again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Retry {
    Automatic,
    OwnerReview,
    /// The server refused the attempt. Other mail waits until this time.
    AfterRefusal(Timestamp),
    /// The server refused the last attempt. Other mail waits until this time.
    ReviewAfterRefusal(Timestamp),
}

impl Retry {
    pub(crate) const fn pause_end(self) -> Option<Timestamp> {
        match self {
            Self::AfterRefusal(until) | Self::ReviewAfterRefusal(until) => Some(until),
            Self::Automatic | Self::OwnerReview => None,
        }
    }
}

impl From<NextAttempt> for Retry {
    fn from(next: NextAttempt) -> Self {
        match next {
            NextAttempt::At(_) => Self::Automatic,
            NextAttempt::Never => Self::OwnerReview,
        }
    }
}

/// What a delivery did.
#[derive(Debug)]
pub(crate) enum Delivered {
    Confirmed,
    /// The recipient has the messages. The attempt had too few bytes for the receipts, so the
    /// recovery of the next pass stores them.
    ConfirmedOpen,
    /// The recipient can have the messages. A later check looks for the proof.
    Submitted,
    /// The mail waits as before, and no attempt was used.
    Postponed,
    /// The route takes the mail from this time. Nothing went out, and no attempt was used.
    Later(Timestamp),
    /// The last attempt did not reach the recipient, and the process of that attempt printed the
    /// cause. `RejectedClaim::next_attempt` says whether another attempt follows.
    Rejected(Retry),
    /// An earlier refusal kept this mail. It used no attempt.
    Paused(Timestamp),
    /// No file of the claim gives a message, so nothing went to the recipient. The delivery printed
    /// each cause. The messages ended as failed, and no attempt follows.
    Lost,
    /// The checks ended with no proof.
    Uncertain,
    RouteRefused(RouteError),
    SlotBusy,
}

/// Why the mailbox kept the mail before a write.
enum DeliveryHold {
    Postponed(Timestamp),
    Paused(Timestamp),
}

impl DeliveryHold {
    const fn until(&self) -> Timestamp {
        match self {
            Self::Postponed(at) | Self::Paused(at) => *at,
        }
    }
}

impl From<DeliveryHold> for Delivered {
    fn from(hold: DeliveryHold) -> Self {
        match hold {
            DeliveryHold::Postponed(_) => Self::Postponed,
            DeliveryHold::Paused(at) => Self::Paused(at),
        }
    }
}

/// Why a delivery stopped before its end.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DeliveryError {
    #[error("the recipient refused the message and the mailbox could not record the refusal")]
    AfterRefusal(#[source] Box<Self>),
    #[error("the recipient cannot be read")]
    Recipient(#[source] RoutingError),
    #[error(transparent)]
    Slot(SlotError),
    #[error(transparent)]
    Mailbox(MailboxError),
}

impl DeliveryError {
    /// Whether another process has the same work or ended it.
    pub(crate) const fn is_done_elsewhere(&self) -> bool {
        match self {
            Self::AfterRefusal(error) => error.is_done_elsewhere(),
            Self::Mailbox(MailboxError::Claim(
                ClaimError::NotReady(_)
                | ClaimError::NotWaiting(_)
                | ClaimError::Record(_, RecordError::Missing),
            )) => true,
            _ => false,
        }
    }
}

impl<E: Into<MailboxError>> From<E> for DeliveryError {
    fn from(error: E) -> Self { Self::Mailbox(error.into()) }
}

impl DeliveryContext<'_> {
    /// Takes a slot. A mailbox is on the waiting list only while it has no slot.
    fn take_slot(
        &self,
        priority: Priority,
        budget: &mut Budget,
    ) -> Result<Option<LockedFile>, DeliveryError> {
        let taken = match self.slots.take(priority, self.settings) {
            Err(SlotError::Busy) => {
                self.slots
                    .add_waiting(&self.mailbox.id, priority, budget)
                    .map_err(DeliveryError::Slot)?;
                // A slot that became free before the entry was in the list wakes nobody.
                self.slots.take(priority, self.settings)
            },
            taken => taken,
        };
        match taken {
            Ok(slot) => {
                self.slot_use.set(SlotUse::Held);
                // An entry that stays starts one pass that can have no work.
                let _ = self
                    .slots
                    .remove_waiting(&self.mailbox.id, priority, budget);
                Ok(Some(slot))
            },
            Err(SlotError::Busy) => Ok(None),
            Err(error) => Err(DeliveryError::Slot(error)),
        }
    }

    fn recipient(
        &self,
        index_build: IndexBuild,
        budget: &mut Budget,
    ) -> Result<RecipientFacts, DeliveryError> {
        (self.read_recipient)(index_build, budget).map_err(DeliveryError::Recipient)
    }

    fn books<'b>(
        &'b self,
        lock: &'b MailboxLock,
        quiet: Duration,
        budget: &mut Budget,
    ) -> Result<Books<'b>, MailboxError> {
        Books::open(self.mailbox, lock, self.terms(quiet), budget)
    }

    /// The records for a change that began at the writer generation `generation`.
    fn held_books<'b>(
        &'b self,
        lock: &'b MailboxLock,
        quiet: Duration,
        generation: u64,
        budget: &mut Budget,
    ) -> Result<Books<'b>, MailboxError> {
        let books = self.books(lock, quiet, budget)?;
        books.schedule.require_generation(generation)?;
        Ok(books)
    }

    const fn terms(&self, quiet: Duration) -> Terms<'_> {
        Terms {
            settings: self.settings,
            now: self.now,
            quiet,
        }
    }

    /// The due time of mail that cannot go now. Only a refusal keeps urgent mail.
    fn held_until(
        &self,
        schedule: &Schedule,
        (priority, attempt_kind): (Priority, AttemptKind),
        hold: Hold,
        quiet: Duration,
    ) -> Option<DeliveryHold> {
        if let Some(until) = self.terms(quiet).refusal_pause(schedule) {
            return Some(DeliveryHold::Paused(until));
        }
        if priority == Priority::Urgent {
            return None;
        }
        let due = schedule
            .routine_due(attempt_kind, quiet)
            .unwrap_or(self.now);
        (hold != Hold::Active || due > self.now).then_some(DeliveryHold::Postponed(due))
    }
}

/// The text of the submission of `messages` as `delivery`. It is the same for each attempt.
pub(super) fn submission_text(
    messages: &[StoredMessage],
    delivery: DeliveryId,
    zone: &Zone,
) -> String {
    match messages {
        [message] => notice::single(message, delivery, zone),
        messages => notice::grouped(messages, delivery, zone),
    }
}

/// Reads at most the bytes of one check, and debits them from `budget`. An empty budget reads
/// nothing.
pub(crate) fn check_receipt(
    transport: &dyn Transport,
    route: &mut ProvenRoute,
    expected: &ExpectedText,
    settings: &Settings,
    budget: &mut Budget,
) -> ReceiptCheck {
    let receipts = &settings.receipts;
    let bytes = receipts.check_bytes.min(budget.reads.remaining());
    if bytes == 0 {
        return ReceiptCheck::NotFound;
    }
    let Ok(reservation) = budget.reads.reserve(bytes) else {
        return ReceiptCheck::NotFound;
    };
    let mut limits = Budget {
        reads:    ReadAllowance::new(bytes),
        deadline: budget.deadline.within(receipts.check_timeout),
    };
    let found = transport.check(route, expected, &mut limits);
    budget.reads.settle(reservation, limits.reads.used());
    found
}

/// Claims the messages of `mail` and submits them one time. With no such mail it does nothing and
/// writes no line in the log.
pub(crate) fn deliver(
    context: &DeliveryContext<'_>,
    mail: Mail,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    let mut subject = LogSubject::selection(context.mailbox, mail.messages());
    let Some(delivered) = submit_mail(context, mail, &mut subject, budget).transpose() else {
        return Ok(Delivered::Postponed);
    };
    log::append_delivery(context, LogCommand::Delivery, subject, &delivered);
    delivered
}

/// Puts the selected messages in `subject`, or their claim when they have one. It gives `None` when
/// no mail waits.
fn submit_mail(
    context: &DeliveryContext<'_>,
    mail: Mail,
    subject: &mut LogSubject,
    budget: &mut Budget,
) -> Result<Option<Delivered>, DeliveryError> {
    let Some(slot) = context.take_slot(mail.priority(), budget)? else {
        return Ok(Some(Delivered::SlotBusy));
    };
    let recipient = context.recipient(IndexBuild::Allowed, budget)?;
    let quiet = recipient.quiet.into();
    let (attempt, kept) = {
        let lock = context.mailbox.lock(budget)?;
        if let Some(refusal) = context.refuse_large_records(1, budget)? {
            return Ok(Some(Delivered::RouteRefused(refusal)));
        }
        let mut books = context.books(&lock, quiet, budget)?;
        if books.schedule.writer_state() == WriterState::Stopped {
            return Ok(Some(Delivered::Postponed));
        }
        let selected = Selection::of(mail, &books.index, recipient.quiet, context.settings);
        let Some(mut selection) = selected else {
            return Ok(None);
        };
        *subject = LogSubject::selection(context.mailbox, selection.messages.clone());
        let work = (selection.priority, AttemptKind::First);
        if let Some(held) = context.held_until(&books.schedule, work, recipient.hold, quiet) {
            return Ok(Some(held.into()));
        }
        let CurrentDestination::Known(destination) = recipient.destination else {
            return Ok(Some(Delivered::RouteRefused(RouteError::NotLive)));
        };
        let reserve = context.reserve(selection.messages.len(), selection.bytes())?;
        let left = budget.reads.remaining();
        let Some(count) = reserve.largest_group(&selection.sizes, left, Reserve::at_claim) else {
            return Ok(Some(Delivered::RouteRefused(RouteError::ReadsTooLarge {
                allowance: left,
                required:  reserve.smallest_group(&selection.sizes).at_claim(),
            })));
        };
        selection.truncate(count);
        // An error after the claim is stored would leave the claim to the recovery.
        let kept = reserve.group(&selection.sizes).before_write();
        let generation = books.schedule.writer_generation;
        let claim = books.claim(&selection, destination, budget)?;
        books.commit(budget)?;
        *subject = LogSubject::claimed(context.mailbox, &claim.facts);
        let attempt = Attempt {
            claim,
            quiet,
            generation,
        };
        (attempt, kept)
    };
    let delivered = context.submit(attempt, kept, subject, budget);
    drop(slot);
    delivered.map(Some)
}

/// Submits a rejected claim again when its time came.
pub(crate) fn retry(
    context: &DeliveryContext<'_>,
    delivery: DeliveryId,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    let mut subject = LogSubject::Claim { delivery };
    let delivered = submit_again(context, delivery, &mut subject, budget);
    log::append_delivery(context, LogCommand::Retry, subject, &delivered);
    delivered
}

/// Puts the messages of the claim in `subject`.
fn submit_again(
    context: &DeliveryContext<'_>,
    delivery: DeliveryId,
    subject: &mut LogSubject,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    let StoredClaim::Rejected(mut rejected) = StoredClaim::read(context.mailbox, delivery, budget)?
    else {
        return Err(ClaimError::NotReady(delivery).into());
    };
    *subject = LogSubject::claimed(context.mailbox, &rejected.facts);
    if !matches!(rejected.next_attempt, NextAttempt::At(at) if at <= context.now) {
        return Ok(Delivered::Rejected(rejected.next_attempt.into()));
    }
    let Some(slot) = context.take_slot(rejected.facts.priority, budget)? else {
        return Ok(Delivered::SlotBusy);
    };
    let recipient = context.recipient(IndexBuild::Allowed, budget)?;
    let quiet = recipient.quiet.into();
    let (attempt, kept) = {
        let lock = context.mailbox.lock(budget)?;
        let messages = rejected.facts.messages.len();
        if let Some(refusal) = context.refuse_large_records(messages, budget)? {
            let (head, stored) = context.stored_state(&lock, delivery, budget)?;
            if WriterState::of(head.writer_generation) == WriterState::Stopped {
                return Ok(Delivered::Postponed);
            }
            if stored != Some(rejected.clone().into()) {
                return Err(ClaimError::NotReady(delivery).into());
            }
            // The schedule does not fit, so the end of the pass corrects its retry time.
            let waiting = StoredClaim::from(RejectedClaim {
                next_attempt: NextAttempt::At(context.terms(quiet).repair_time()),
                ..rejected
            });
            waiting.save(&lock)?;
            return Ok(Delivered::RouteRefused(refusal));
        }
        let mut books = context.books(&lock, quiet, budget)?;
        if books.schedule.writer_state() == WriterState::Stopped {
            return Ok(Delivered::Postponed);
        }
        // Another process can have made this attempt before the lock.
        if StoredClaim::read(context.mailbox, delivery, budget)? != rejected.clone().into() {
            return Err(ClaimError::NotReady(delivery).into());
        }
        let work = (rejected.facts.priority, AttemptKind::Later);
        let bytes = attempt::retry_bytes(&books.index, &mut rejected)?;
        *subject = LogSubject::claimed(context.mailbox, &rejected.facts);
        let reserve = context.reserve(rejected.facts.messages.len(), bytes)?;
        let required = reserve.at_claim();
        let left = budget.reads.remaining();
        let postponed =
            if let Some(held) = context.held_until(&books.schedule, work, recipient.hold, quiet) {
                Err((held.until(), held.into()))
            } else {
                let refused = match recipient.destination {
                    CurrentDestination::Known(destination) if required <= left => Ok(destination),
                    CurrentDestination::Known(_) => Err(RouteError::ReadsTooLarge {
                        allowance: left,
                        required,
                    }),
                    CurrentDestination::None => Err(RouteError::NotLive),
                };
                refused.map_err(|refusal| (books.repair_time(), Delivered::RouteRefused(refusal)))
            };
        let destination = match postponed {
            Ok(destination) => destination,
            Err((retry_at, delivered)) => {
                books.save(RejectedClaim {
                    next_attempt: NextAttempt::At(retry_at),
                    ..rejected
                })?;
                books.commit_schedule(budget)?;
                return Ok(delivered);
            },
        };
        let claim = rejected.retry(destination, ProcessIdentity::current(budget)?);
        books.save(claim.clone())?;
        let attempt = Attempt {
            claim,
            quiet,
            generation: books.schedule.writer_generation,
        };
        (attempt, reserve.before_write())
    };
    let delivered = context.submit(attempt, kept, subject, budget);
    drop(slot);
    delivered
}

/// The agent family of the route that the submission `delivery` used.
pub(crate) fn submitted_family(
    mailbox: &Mailbox,
    delivery: DeliveryId,
    budget: &mut Budget,
) -> Result<Family, DeliveryError> {
    match StoredClaim::read(mailbox, delivery, budget)? {
        StoredClaim::Submitting(SubmittingClaim { sent, .. })
        | StoredClaim::Uncertain(UncertainClaim { sent, .. }) => Ok(sent.family()),
        StoredClaim::Prepared(_)
        | StoredClaim::Rejected(_)
        | StoredClaim::Confirmed(_)
        | StoredClaim::Direct(_) => Err(ClaimError::NotReady(delivery).into()),
    }
}

/// Looks one time for the proof of a submission. It never submits.
pub(crate) fn check(
    context: &DeliveryContext<'_>,
    delivery: DeliveryId,
) -> Result<Delivered, DeliveryError> {
    let mut subject = LogSubject::Claim { delivery };
    let delivered = context.check_stored(delivery, &mut subject);
    log::append_delivery(context, LogCommand::Check, subject, &delivered);
    delivered
}
