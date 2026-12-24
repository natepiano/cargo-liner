//! The delivery of one claim, from the slot to the receipt.
//!
//! The claim says `submitting` on the disk before the first byte can leave. After that only the
//! receipt checks continue, so a stop at any point gives at most one copy at the recipient.

use std::cell::RefCell;
use std::iter;
use std::num::NonZeroU32;
use std::time::Duration;

use super::Mailbox;
use super::MailboxError;
use super::claim::ClaimError;
use super::claim::ClaimFacts;
use super::claim::PreparedClaim;
use super::claim::RejectedClaim;
use super::claim::Sent;
use super::claim::StoredClaim;
use super::claim::SubmittingClaim;
use super::claim::UncertainClaim;
use super::constants::SETTLEMENT_TIME;
use super::lock::MailboxLock;
use super::pending;
use super::record::RecordError;
use super::schedule::Schedule;
use super::schedule::Writer;
use super::settlement::Books;
use super::settlement::Terms;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::budget::RemainingBudget;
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
use crate::routing::RoutingError;
use crate::transport::Destination;
use crate::transport::PreWrite;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RouteError;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::transport::Transport;
use crate::wake::slots::Slot;
use crate::wake::slots::SlotError;
use crate::wake::slots::Slots;

/// What each step of a delivery uses.
pub(super) struct DeliveryContext<'a> {
    pub(super) mailbox:   &'a Mailbox,
    pub(super) transport: &'a dyn Transport,
    /// Reads the facts about the recipient again at each call.
    pub(super) recipient: &'a dyn Fn(&mut Budget) -> Result<RecipientFacts, RoutingError>,
    pub(super) slots:     &'a Slots,
    pub(super) settings:  &'a Settings,
    pub(super) now:       Timestamp,
}

/// The facts about the recipient that can stop a delivery.
#[derive(Clone, Debug)]
pub(super) struct RecipientFacts {
    pub(super) hold:        Hold,
    pub(super) quiet:       QuietPeriod,
    /// The current conversation. A staff member can have none.
    pub(super) destination: Option<Destination>,
}

/// The messages of one new claim in arrival order.
#[derive(Clone, Debug)]
pub(super) struct Selection {
    pub(super) oldest:   MessageId,
    pub(super) later:    Vec<MessageId>,
    pub(super) priority: Priority,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
#[derive(Debug)]
pub(super) enum Delivered {
    Confirmed,
    /// The recipient can have the messages. A later check looks for the proof.
    Submitted,
    /// The mail waits as before, and no attempt was used.
    Postponed {
        due: Timestamp,
    },
    /// Nothing reached the recipient. With no `retry_at`, no attempt remains.
    Rejected {
        retry_at: Option<Timestamp>,
    },
    /// The checks ended with no proof.
    Uncertain,
    RouteRefused(RouteError),
    SlotBusy,
}

/// Why a delivery stopped before its end.
#[derive(Debug, thiserror::Error)]
pub(super) enum DeliveryError {
    #[error("the recipient cannot be read")]
    Recipient(#[source] RoutingError),
    #[error(transparent)]
    Slot(SlotError),
    #[error(transparent)]
    Mailbox(MailboxError),
}

impl<E: Into<MailboxError>> From<E> for DeliveryError {
    fn from(error: E) -> Self { Self::Mailbox(error.into()) }
}

/// A claim of this process, with what `before_write` compares.
struct Attempt {
    claim:      PreparedClaim,
    quiet:      Duration,
    /// The writer generation of the schedule at the claim.
    generation: u64,
}

/// An attempt whose text and route are ready.
struct Ready {
    attempt:    Attempt,
    submission: Submission,
    route:      ProvenRoute,
}

/// How far the attempt came inside `Transport::submit`.
enum Stage {
    /// The transport did not ask to write.
    Waiting(Ready),
    /// The claim is stored as `submitting`.
    Begun(SubmittingClaim),
    /// The mail is not due for this conversation now, and its claim is given back.
    Held(Timestamp),
    Failed(DeliveryError),
    /// `before_write` runs.
    Running,
}

/// A submission that can have reached the recipient, with the text to look for.
struct Awaited {
    facts:      ClaimFacts,
    sent:       Sent,
    submission: Submission,
}

impl Selection {
    pub(super) fn messages(&self) -> Vec<MessageId> {
        iter::once(self.oldest)
            .chain(self.later.iter().copied())
            .collect()
    }
}

/// Claims the selected messages and submits them one time.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
pub(super) fn deliver(
    context: &DeliveryContext<'_>,
    selection: &Selection,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    let Some(slot) = context.take_slot(selection.priority, budget)? else {
        return Ok(Delivered::SlotBusy);
    };
    let recipient = context.recipient(budget)?;
    let Some(destination) = recipient.destination else {
        return Ok(Delivered::RouteRefused(RouteError::NotLive));
    };
    let quiet = recipient.quiet.into();
    let attempt = {
        let lock = context.mailbox.lock(budget)?;
        let mut books = context.books(&lock, quiet, budget)?;
        let generation = books.schedule.writer_generation;
        let claim = books.claim(selection, destination, budget)?;
        books.commit(budget)?;
        Attempt {
            claim,
            quiet,
            generation,
        }
    };
    let delivered = context.submit(attempt, budget);
    drop(slot);
    delivered
}

/// Submits a rejected claim again when its time came.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
pub(super) fn retry(
    context: &DeliveryContext<'_>,
    delivery: DeliveryId,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    let StoredClaim::Rejected(rejected) = StoredClaim::read(context.mailbox, delivery, budget)?
    else {
        return Err(ClaimError::NotReady(delivery).into());
    };
    if rejected.retry_at.is_none_or(|at| at > context.now) {
        return Ok(Delivered::Rejected {
            retry_at: rejected.retry_at,
        });
    }
    let Some(slot) = context.take_slot(rejected.facts.priority, budget)? else {
        return Ok(Delivered::SlotBusy);
    };
    let recipient = context.recipient(budget)?;
    let quiet = recipient.quiet.into();
    let attempt = {
        let lock = context.mailbox.lock(budget)?;
        let books = context.books(&lock, quiet, budget)?;
        // Another process can have made this attempt before the lock.
        if StoredClaim::read(context.mailbox, delivery, budget)? != rejected.clone().into() {
            return Err(ClaimError::NotReady(delivery).into());
        }
        let Some(destination) = recipient.destination else {
            let retry_at = books.retry_time(rejected.facts.attempt);
            books.save(RejectedClaim {
                retry_at: retry_at.or(rejected.retry_at),
                ..rejected
            })?;
            books.commit_schedule(budget)?;
            return Ok(Delivered::RouteRefused(RouteError::NotLive));
        };
        let claim = rejected.retry(destination, Writer::current(budget)?);
        books.save(claim.clone())?;
        Attempt {
            claim,
            quiet,
            generation: books.schedule.writer_generation,
        }
    };
    let delivered = context.submit(attempt, budget);
    drop(slot);
    delivered
}

/// Looks one time for the proof of a submission. It never submits.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `wake` command")
)]
pub(super) fn check(
    context: &DeliveryContext<'_>,
    delivery: DeliveryId,
) -> Result<Delivered, DeliveryError> {
    let budget = &mut context.settlement_budget();
    let (facts, sent) = match StoredClaim::read(context.mailbox, delivery, budget)? {
        StoredClaim::Submitting(claim) => {
            if claim.sent.next_check(context.settings) > context.now {
                return Ok(Delivered::Submitted);
            }
            (claim.facts, claim.sent)
        },
        StoredClaim::Uncertain(claim) => (claim.facts, claim.sent),
        StoredClaim::Confirmed(claim) => return context.complete(claim.facts, budget),
        StoredClaim::Prepared(_) | StoredClaim::Rejected(_) => {
            return Err(ClaimError::NotReady(delivery).into());
        },
    };
    let messages = context.bodies(&facts, budget)?;
    let submission = Submission {
        delivery,
        text: context.text(&messages, delivery),
        checksum: sent.text_checksum.clone(),
    };
    let limits = RemainingBudget::new(
        sent.remaining.read_bytes,
        context.settings.receipts.check_timeout,
    );
    let awaited = Awaited {
        facts,
        sent,
        submission,
    };
    context.look_for_proof(awaited, &mut Budget::for_attempt(context.settings, limits))
}

impl DeliveryContext<'_> {
    /// Takes a slot. With no free slot, the mailbox goes on the waiting list.
    fn take_slot(
        &self,
        priority: Priority,
        budget: &mut Budget,
    ) -> Result<Option<Slot>, DeliveryError> {
        match self.slots.take(priority, self.settings) {
            Ok(slot) => Ok(Some(slot)),
            Err(SlotError::Busy) => self
                .slots
                .add_waiting(&self.mailbox.id, priority, budget)
                .map(|()| None)
                .map_err(DeliveryError::Slot),
            Err(error) => Err(DeliveryError::Slot(error)),
        }
    }

    fn recipient(&self, budget: &mut Budget) -> Result<RecipientFacts, DeliveryError> {
        (self.recipient)(budget).map_err(DeliveryError::Recipient)
    }

    fn books<'b>(
        &'b self,
        lock: &'b MailboxLock,
        quiet: Duration,
        budget: &mut Budget,
    ) -> Result<Books<'b>, MailboxError> {
        let terms = Terms {
            settings: self.settings,
            now: self.now,
            quiet,
        };
        Books::open(self.mailbox, lock, terms, budget)
    }

    /// The budget for the records of the mailbox. A transport that used the whole attempt does not
    /// take it away.
    fn settlement_budget(&self) -> Budget { self.record_budget(Deadline::after(SETTLEMENT_TIME)) }

    const fn record_budget(&self, deadline: Deadline) -> Budget {
        Budget {
            reads: ReadAllowance::new(self.settings.delivery.read_bytes),
            deadline,
        }
    }

    /// Prepares the attempt and submits it one time.
    fn submit(&self, attempt: Attempt, budget: &mut Budget) -> Result<Delivered, DeliveryError> {
        let delivery = attempt.claim.facts.delivery;
        let (quiet, generation) = (attempt.quiet, attempt.generation);
        let ready = match self.prepare(attempt, budget) {
            Ok(Ok(ready)) => ready,
            Ok(Err(refusal)) => {
                self.give_back(delivery, quiet, generation)?;
                return Ok(Delivered::RouteRefused(refusal));
            },
            Err(error) => {
                // A claim that stays is the claim of a process that stopped.
                let _ = self.give_back(delivery, quiet, generation);
                return Err(error);
            },
        };
        let (route, submission) = (ready.route.clone(), ready.submission.clone());
        let (remaining, deadline) = (RemainingBudget::from(&*budget), budget.deadline);
        let stage = RefCell::new(Stage::Waiting(ready));
        let before_write = || self.before_write(&stage, remaining, deadline);
        let result = self
            .transport
            .submit(&route, &submission, &before_write, budget);
        match (stage.into_inner(), result) {
            (Stage::Held(due), _) => Ok(Delivered::Postponed { due }),
            (Stage::Failed(error), _) => {
                let _ = self.give_back(delivery, quiet, generation);
                Err(error)
            },
            (Stage::Waiting(ready), SubmitResult::Rejected(_)) => {
                self.reject(ready.attempt.claim.facts, quiet)
            },
            (Stage::Begun(claim), SubmitResult::Rejected(_)) => self.reject(claim.facts, quiet),
            (Stage::Begun(claim), SubmitResult::Submitted | SubmitResult::Uncertain(_)) => {
                let awaited = Awaited {
                    facts: claim.facts,
                    sent: claim.sent,
                    submission,
                };
                self.look_for_proof(awaited, budget)
            },
            // The transport wrote and did not ask before. The claim is never submitted again.
            (Stage::Waiting(ready), SubmitResult::Submitted | SubmitResult::Uncertain(_)) => {
                let budget = &mut self.settlement_budget();
                let lock = self.mailbox.lock(budget)?;
                let books = self.books(&lock, quiet, budget)?;
                books.begin(
                    ready.attempt.claim,
                    self.sent(&submission, route, remaining),
                    budget,
                )?;
                Ok(Delivered::Submitted)
            },
            (Stage::Running, _) => Err(ClaimError::NotReady(delivery).into()),
        }
    }

    /// Builds the text and proves the route. A batch that is too large loses its newest messages.
    fn prepare(
        &self,
        mut attempt: Attempt,
        budget: &mut Budget,
    ) -> Result<Result<Ready, RouteError>, DeliveryError> {
        let settings = self.settings;
        let mut messages = self.bodies(&attempt.claim.facts, budget)?;
        let mut kept = messages.len();
        // The text of a retry had its size at the first attempt.
        while kept > 1
            && attempt.claim.facts.attempt == NonZeroU32::MIN
            && notice::grouped_bytes(&messages[..kept], &settings.zone) > settings.batch.bytes
        {
            kept -= 1;
        }
        if kept < messages.len() {
            messages.truncate(kept);
            let lock = self.mailbox.lock(budget)?;
            let mut books = self.books(&lock, attempt.quiet, budget)?;
            books.schedule.require_generation(attempt.generation)?;
            attempt.claim = books.shrink(attempt.claim, kept)?;
            books.commit(budget)?;
        }
        let delivery = attempt.claim.facts.delivery;
        let text = self.text(&messages, delivery);
        let route = match self
            .transport
            .prove(&attempt.claim.facts.destination, budget)
        {
            Ok(route) => route,
            Err(refusal) => return Ok(Err(refusal)),
        };
        Ok(Ok(Ready {
            attempt,
            submission: Submission {
                delivery,
                checksum: Checksum::of(&text),
                text,
            },
            route,
        }))
    }

    fn bodies(
        &self,
        facts: &ClaimFacts,
        budget: &mut Budget,
    ) -> Result<Vec<StoredMessage>, DeliveryError> {
        facts
            .messages
            .iter()
            .map(|id| Ok(pending::read(&self.mailbox.folder, *id, budget)?))
            .collect()
    }

    fn text(&self, messages: &[StoredMessage], delivery: DeliveryId) -> String {
        let zone = &self.settings.zone;
        match messages {
            [message] => notice::single(message, delivery, zone),
            messages => notice::grouped(messages, delivery, zone),
        }
    }

    fn sent(
        &self,
        submission: &Submission,
        route: ProvenRoute,
        remaining: RemainingBudget,
    ) -> Sent {
        Sent {
            text_checksum: submission.checksum.clone(),
            route,
            submitted_at: self.now,
            checks_done: 0,
            remaining,
        }
    }

    /// Permits the first byte only after the claim says `submitting` on the disk.
    fn before_write(
        &self,
        stage: &RefCell<Stage>,
        remaining: RemainingBudget,
        deadline: Deadline,
    ) -> PreWrite {
        let next = match stage.replace(Stage::Running) {
            Stage::Waiting(ready) => self
                .begin(ready, remaining, deadline)
                .unwrap_or_else(Stage::Failed),
            // A second question gets no second permission.
            other => {
                stage.replace(other);
                return PreWrite::Stop;
            },
        };
        let answer = match next {
            Stage::Begun(_) => PreWrite::Proceed,
            _ => PreWrite::Stop,
        };
        stage.replace(next);
        answer
    }

    /// Checks the recipient again under the lock, and stores the claim as `submitting`.
    fn begin(
        &self,
        ready: Ready,
        remaining: RemainingBudget,
        deadline: Deadline,
    ) -> Result<Stage, DeliveryError> {
        let Ready {
            attempt: Attempt {
                claim, generation, ..
            },
            submission,
            route,
        } = ready;
        // The transport holds the budget of the attempt.
        let budget = &mut self.record_budget(deadline);
        let lock = self.mailbox.lock(budget)?;
        let recipient = self.recipient(budget)?;
        let quiet = recipient.quiet.into();
        let books = self.books(&lock, quiet, budget)?;
        books.schedule.require_generation(generation)?;
        let facts = &claim.facts;
        let held = if recipient.destination.as_ref() == Some(&facts.destination) {
            self.held_until(&books.schedule, facts, recipient.hold, quiet)
        } else {
            // The next pass finds the new conversation.
            Some(self.now)
        };
        if let Some(due) = held {
            return Ok(Stage::Held(books.give_back(facts.delivery, due, budget)?));
        }
        let sent = self.sent(&submission, route, remaining);
        Ok(Stage::Begun(books.begin(claim, sent, budget)?))
    }

    /// The due time of mail that cannot go now. Urgent mail does not wait.
    fn held_until(
        &self,
        schedule: &Schedule,
        facts: &ClaimFacts,
        hold: Hold,
        quiet: Duration,
    ) -> Option<Timestamp> {
        if facts.priority == Priority::Urgent {
            return None;
        }
        let after_prompt = schedule.last_user_prompt.map(|prompt| prompt.plus(quiet));
        // A retry had its batch interval before the first attempt.
        let due = if facts.attempt == NonZeroU32::MIN {
            schedule.delivery_due(quiet).or(after_prompt)
        } else {
            after_prompt
        }
        .unwrap_or(self.now);
        (hold != Hold::Active || due > self.now).then_some(due)
    }

    /// Gives back a claim whose submission did not begin.
    fn give_back(
        &self,
        delivery: DeliveryId,
        quiet: Duration,
        generation: u64,
    ) -> Result<(), DeliveryError> {
        let budget = &mut self.settlement_budget();
        let lock = self.mailbox.lock(budget)?;
        let books = self.books(&lock, quiet, budget)?;
        books.schedule.require_generation(generation)?;
        books.give_back(delivery, self.now, budget)?;
        Ok(())
    }

    fn reject(&self, facts: ClaimFacts, quiet: Duration) -> Result<Delivered, DeliveryError> {
        let budget = &mut self.settlement_budget();
        let lock = self.mailbox.lock(budget)?;
        let mut books = self.books(&lock, quiet, budget)?;
        let retry_at = books.reject(facts, budget)?;
        books.commit_schedule(budget)?;
        Ok(Delivered::Rejected { retry_at })
    }

    /// Does one receipt check inside `budget` and stores what it found.
    fn look_for_proof(
        &self,
        awaited: Awaited,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        let Awaited {
            facts,
            mut sent,
            submission,
        } = awaited;
        let found = self.check_receipt(&sent.route, &submission, budget);
        sent.remaining = RemainingBudget::from(&*budget);

        let budget = &mut self.settlement_budget();
        let lock = self.mailbox.lock(budget)?;
        let stored = match StoredClaim::read(self.mailbox, facts.delivery, budget) {
            // Another check completed the delivery and removed the claim.
            Err(ClaimError::Record(_, RecordError::Missing)) => return Ok(Delivered::Confirmed),
            stored => stored?,
        };
        // The end of the claim does not use the quiet period.
        let mut books = self.books(&lock, Duration::ZERO, budget)?;
        if found == ReceiptCheck::Confirmed || matches!(stored, StoredClaim::Confirmed(_)) {
            books.complete(facts, budget)?;
            books.commit(budget)?;
            return Ok(Delivered::Confirmed);
        }
        let offsets = &self.settings.receipts.check_offsets;
        let elapsed = self.now.since(sent.submitted_at);
        let passed = offsets.iter().filter(|offset| **offset <= elapsed).count();
        sent.checks_done = passed.max(sent.checks_done.saturating_add(1));
        let delivered =
            if matches!(stored, StoredClaim::Uncertain(_)) || sent.checks_done >= offsets.len() {
                books.doubt(UncertainClaim { facts, sent })?;
                Delivered::Uncertain
            } else {
                books.save(SubmittingClaim { facts, sent })?;
                Delivered::Submitted
            };
        books.commit_schedule(budget)?;
        Ok(delivered)
    }

    /// Reads at most the bytes of one check, and debits them from `budget`. An empty budget reads
    /// nothing.
    fn check_receipt(
        &self,
        route: &ProvenRoute,
        submission: &Submission,
        budget: &mut Budget,
    ) -> ReceiptCheck {
        let receipts = &self.settings.receipts;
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
        let found = self.transport.check(route, submission, &mut limits);
        budget.reads.settle(reservation, limits.reads.used());
        found
    }

    fn complete(&self, facts: ClaimFacts, budget: &mut Budget) -> Result<Delivered, DeliveryError> {
        let lock = self.mailbox.lock(budget)?;
        let mut books = self.books(&lock, Duration::ZERO, budget)?;
        books.complete(facts, budget)?;
        books.commit(budget)?;
        Ok(Delivered::Confirmed)
    }
}
