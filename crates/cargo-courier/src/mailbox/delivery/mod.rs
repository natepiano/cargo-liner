//! The delivery of one claim, from the slot to the receipt.
//!
//! The claim says `submitting` on the disk before the first byte can leave. After that only the
//! receipt checks continue, so a stop at any point gives at most one copy at the recipient.

mod attempt;
mod awaited;
mod batch;

use std::cell::Cell;
use std::time::Duration;

use self::attempt::Attempt;
pub(super) use self::batch::Selection;
use super::Mailbox;
use super::MailboxError;
use super::claim::ClaimError;
use super::claim::ClaimFacts;
use super::claim::NextAttempt;
use super::claim::RejectedClaim;
use super::claim::StoredClaim;
use super::constants::STATE_BYTES;
use super::lock::LockedFile;
use super::lock::MailboxLock;
use super::log;
use super::log::LogCommand;
use super::log::LogSubject;
use super::pending;
use super::receipts;
use super::record::RecordError;
use super::reserve;
use super::reserve::Reserve;
use super::schedule::Schedule;
use super::schedule::ScheduleHead;
use super::schedule::Writer;
use super::settlement::AttemptKind;
use super::settlement::Books;
use super::settlement::Terms;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::message::notice;
use crate::routing;
use crate::routing::CurrentDestination;
use crate::routing::Recipient;
use crate::routing::RoutingError;
use crate::routing::Scope;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RouteError;
use crate::transport::Submission;
use crate::transport::Transport;
use crate::wake::slots::SlotError;
use crate::wake::slots::Slots;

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
        let recipient = match index_build {
            IndexBuild::Allowed => routing::resolve_here(address, settings, budget),
            IndexBuild::Forbidden => {
                routing::resolve_recipient(address, &Scope::Here, settings, budget)
            },
        };
        recipient.map(Self::from)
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

/// Whether a read of the recipient can build a staff index that is absent or stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexBuild {
    /// The build can wait for the build of another process, so the caller holds no lock.
    Allowed,
    /// The read gives `RoutingError::NoIndex` or `RoutingError::StaleIndex`.
    Forbidden,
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

/// The mail that a delivery takes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Mail {
    Message {
        id:       MessageId,
        priority: Priority,
    },
    /// The oldest messages of a priority that go together.
    Oldest(Priority),
}

impl Mail {
    const fn priority(self) -> Priority {
        match self {
            Self::Message { priority, .. } | Self::Oldest(priority) => priority,
        }
    }

    /// The messages that are known before the selection.
    fn messages(self) -> Vec<MessageId> {
        match self {
            Self::Message { id, .. } => vec![id],
            Self::Oldest(_) => Vec::new(),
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
    Rejected,
    /// No file of the claim gives a message, so nothing went to the recipient. The delivery printed
    /// each cause. The messages ended as failed, and no attempt follows.
    Lost,
    /// The checks ended with no proof.
    Uncertain,
    RouteRefused(RouteError),
    SlotBusy,
}

/// Whether the records have the end of a claim.
enum End {
    Done,
    Open,
}

/// Why a delivery stopped before its end.
#[derive(Debug, thiserror::Error)]
pub(crate) enum DeliveryError {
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
        matches!(
            self,
            Self::Mailbox(MailboxError::Claim(
                ClaimError::NotReady(_)
                    | ClaimError::NotWaiting(_)
                    | ClaimError::Record(_, RecordError::Missing)
            ))
        )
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

    /// The bytes that an attempt with `messages` messages keeps for its later steps.
    fn reserve(&self, messages: usize, bodies: u64) -> Result<Reserve, MailboxError> {
        Ok(Reserve::of(
            &self.mailbox.folder,
            messages,
            bodies,
            self.settings,
        )?)
    }

    /// The refusal of a delivery of `messages` messages when the bytes that are left cannot hold
    /// the schedule and the index. It reads only the lengths of the files.
    fn refuse_large_records(
        &self,
        messages: usize,
        budget: &Budget,
    ) -> Result<Option<RouteError>, MailboxError> {
        let reserve = self.reserve(messages, 0)?;
        let left = budget.reads.remaining();
        Ok(
            (reserve.records() > left).then(|| RouteError::ReadsTooLarge {
                allowance: left,
                required:  reserve.records().saturating_add(reserve.at_claim()),
            }),
        )
    }

    /// The reserve of the claim `facts` with the lengths that its files have now.
    fn claim_reserve(&self, facts: &ClaimFacts) -> Result<Reserve, MailboxError> {
        let bodies = facts
            .messages
            .iter()
            .map(|id| reserve::length(&pending::path(&self.mailbox.folder, *id)))
            .sum::<Result<u64, _>>()?;
        self.reserve(facts.messages.len(), bodies)
    }

    /// The start of the schedule and the claim as their files have them now. A completed delivery
    /// has no claim. This read comes before each store of a result, so it always gets its bytes.
    /// They count in `budget`, which stops at 0.
    fn stored_state(
        &self,
        lock: &MailboxLock,
        delivery: DeliveryId,
        budget: &mut Budget,
    ) -> Result<(ScheduleHead, Option<StoredClaim>), MailboxError> {
        let mut state_budget = Budget {
            reads:    ReadAllowance::new(STATE_BYTES),
            deadline: budget.deadline,
        };
        let head = ScheduleHead::read(lock.folder(), &mut state_budget)?;
        let stored = match StoredClaim::read(self.mailbox, delivery, &mut state_budget) {
            Err(ClaimError::Record(_, RecordError::Missing)) => None,
            stored => Some(stored?),
        };
        budget.reads.debit(state_budget.reads.used());
        Ok((head, stored))
    }

    /// Does the other changes of a claim whose last state is stored. When they do not fit in
    /// `budget`, the recovery of the next pass does them.
    fn end(
        &self,
        lock: &MailboxLock,
        head: ScheduleHead,
        claim: &StoredClaim,
        budget: &mut Budget,
    ) -> Result<End, MailboxError> {
        let facts = claim.facts();
        let pages = match claim {
            StoredClaim::Confirmed(_)
            | StoredClaim::Rejected(RejectedClaim {
                next_attempt: NextAttempt::Never,
                ..
            }) => receipts::page_bytes(
                lock.folder(),
                &facts.messages,
                facts.priority,
                head.receipt_pages,
            )?,
            _ => 0,
        };
        if self.reserve(facts.messages.len(), 0)?.end(pages) > budget.reads.remaining() {
            return Ok(End::Open);
        }
        // The end of a claim does not use the quiet period.
        let mut books = self.books(lock, Duration::ZERO, budget)?;
        match claim {
            StoredClaim::Confirmed(claim) => {
                books.complete(claim, budget)?;
                books.commit(budget)?;
                return Ok(End::Done);
            },
            StoredClaim::Rejected(claim) => books.settle_rejection(claim, budget)?,
            StoredClaim::Uncertain(_) => books.settle_doubt(facts.delivery),
            StoredClaim::Prepared(_) | StoredClaim::Submitting(_) => {},
        }
        books.keep_claim_time(claim)?;
        books.commit_schedule(budget)?;
        Ok(End::Done)
    }

    /// What a stored claim says about its delivery. A confirmed claim ends here, and a claim that
    /// does not exist ended before.
    fn answer(
        &self,
        lock: &MailboxLock,
        head: ScheduleHead,
        stored: Option<StoredClaim>,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        Ok(match stored {
            None => Delivered::Confirmed,
            Some(claim @ StoredClaim::Confirmed(_)) => {
                match self.end(lock, head, &claim, budget)? {
                    End::Done => Delivered::Confirmed,
                    End::Open => Delivered::ConfirmedOpen,
                }
            },
            Some(StoredClaim::Submitting(_)) => Delivered::Submitted,
            Some(StoredClaim::Uncertain(_)) => Delivered::Uncertain,
            Some(StoredClaim::Rejected(_)) => Delivered::Rejected,
            Some(StoredClaim::Prepared(claim)) => {
                return Err(ClaimError::NotReady(claim.facts.delivery).into());
            },
        })
    }

    fn text(&self, messages: &[StoredMessage], delivery: DeliveryId) -> String {
        let zone = &self.settings.zone;
        match messages {
            [message] => notice::single(message, delivery, zone),
            messages => notice::grouped(messages, delivery, zone),
        }
    }

    /// The due time of mail that cannot go now. Urgent mail does not wait.
    fn held_until(
        &self,
        schedule: &Schedule,
        (priority, attempt_kind): (Priority, AttemptKind),
        hold: Hold,
        quiet: Duration,
    ) -> Option<Timestamp> {
        if priority == Priority::Urgent {
            return None;
        }
        let after_prompt = schedule.last_user_prompt.map(|prompt| prompt.plus(quiet));
        let due = match attempt_kind {
            AttemptKind::First => schedule.delivery_due(quiet).or(after_prompt),
            // A retry had its batch interval before the first attempt.
            AttemptKind::Later => after_prompt,
        }
        .unwrap_or(self.now);
        (hold != Hold::Active || due > self.now).then_some(due)
    }
}

/// Reads at most the bytes of one check, and debits them from `budget`. An empty budget reads
/// nothing, and a text that is not the submitted one is never looked for.
pub(crate) fn check_receipt(
    transport: &dyn Transport,
    route: &mut ProvenRoute,
    submission: &Submission,
    settings: &Settings,
    budget: &mut Budget,
) -> ReceiptCheck {
    if Checksum::of(&submission.text) != submission.checksum {
        return ReceiptCheck::NotFound;
    }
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
    let found = transport.check(route, submission, &mut limits);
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
        let selected = Selection::of(mail, &books.index, recipient.quiet, context.settings);
        let Some(mut selection) = selected else {
            return Ok(None);
        };
        *subject = LogSubject::selection(context.mailbox, selection.messages.clone());
        let work = (selection.priority, AttemptKind::First);
        if context
            .held_until(&books.schedule, work, recipient.hold, quiet)
            .is_some()
        {
            return Ok(Some(Delivered::Postponed));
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
    let StoredClaim::Rejected(rejected) = StoredClaim::read(context.mailbox, delivery, budget)?
    else {
        return Err(ClaimError::NotReady(delivery).into());
    };
    *subject = LogSubject::claimed(context.mailbox, &rejected.facts);
    if !matches!(rejected.next_attempt, NextAttempt::At(at) if at <= context.now) {
        return Ok(Delivered::Rejected);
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
            let (_, stored) = context.stored_state(&lock, delivery, budget)?;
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
        // Another process can have made this attempt before the lock.
        if StoredClaim::read(context.mailbox, delivery, budget)? != rejected.clone().into() {
            return Err(ClaimError::NotReady(delivery).into());
        }
        let work = (rejected.facts.priority, AttemptKind::Later);
        let messages = &rejected.facts.messages;
        let bytes = messages
            .iter()
            .filter_map(|id| books.index.find(*id))
            .map(|entry| entry.bytes)
            .sum();
        // The text of a retry stays the same, so its group does not become smaller.
        let reserve = context.reserve(messages.len(), bytes)?;
        let required = reserve.at_claim();
        let left = budget.reads.remaining();
        let postponed =
            if let Some(due) = context.held_until(&books.schedule, work, recipient.hold, quiet) {
                Err((due, Delivered::Postponed))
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
        let claim = rejected.retry(destination, Writer::current(budget)?);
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
