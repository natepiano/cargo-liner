//! The delivery of one claim, from the slot to the receipt.
//!
//! The claim says `submitting` on the disk before the first byte can leave. After that only the
//! receipt checks continue, so a stop at any point gives at most one copy at the recipient.

use std::cell::Cell;
use std::cell::RefCell;
use std::iter;
use std::num::NonZeroU32;
use std::time::Duration;

use super::Mailbox;
use super::MailboxError;
use super::claim::ClaimError;
use super::claim::ClaimFacts;
use super::claim::ConfirmedClaim;
use super::claim::NextAttempt;
use super::claim::PreparedClaim;
use super::claim::RejectedClaim;
use super::claim::Sent;
use super::claim::StoredClaim;
use super::claim::SubmittingClaim;
use super::claim::UncertainClaim;
use super::lock::LockedFile;
use super::lock::MailboxLock;
use super::pending;
use super::pending::PendingError;
use super::record::RecordError;
use super::schedule::Schedule;
use super::schedule::Writer;
use super::settlement;
use super::settlement::AttemptKind;
use super::settlement::Books;
use super::settlement::GiveBack;
use super::settlement::Terms;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::budget::RemainingBudget;
use crate::cli;
use crate::config::Settings;
use crate::constants::PROGRAM;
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
use crate::transport::PreWrite;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::Submission;
use crate::transport::SubmitResult;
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

/// The messages of one new claim in arrival order.
#[derive(Clone, Debug)]
pub(crate) struct Selection {
    pub(crate) oldest:   MessageId,
    pub(crate) later:    Vec<MessageId>,
    pub(crate) priority: Priority,
}

/// What a delivery did.
#[derive(Debug)]
pub(crate) enum Delivered {
    Confirmed,
    /// The recipient can have the messages. A later check looks for the proof.
    Submitted,
    /// The mail waits as before, and no attempt was used.
    Postponed,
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

/// What came before the submission of an attempt.
enum Preparation {
    Ready(Box<Ready>),
    Refused(RouteError),
    /// No file of the claim gives a message, so the claim ended as failed.
    Unreadable,
}

/// How far the attempt came inside `Transport::submit`.
enum Stage {
    /// The transport did not ask to write.
    Waiting(Ready),
    /// The claim is stored as `submitting`.
    Begun(SubmittingClaim),
    /// The mail is not due for this conversation now, and its claim is given back.
    Held,
    Failed(DeliveryError),
    /// `before_write` runs.
    Running,
}

/// The text of a submission that can have reached the recipient.
enum SubmittedText {
    /// Its messages are absent or damaged, so a check finds nothing and counts.
    Lost,
    Found(String),
}

/// A submission that can have reached the recipient, with the text to look for.
struct Awaited {
    facts:      ClaimFacts,
    sent:       Sent,
    text:       SubmittedText,
    /// The writer generation of the schedule before the check.
    generation: u64,
}

impl Selection {
    pub(super) fn messages(&self) -> Vec<MessageId> {
        iter::once(self.oldest)
            .chain(self.later.iter().copied())
            .collect()
    }
}

impl DeliveryContext<'_> {
    /// Checks a claim that was read without the lock, after the writer generation `generation`.
    pub(super) fn check_claim(
        &self,
        claim: StoredClaim,
        generation: u64,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        let delivery = claim.facts().delivery;
        let (facts, sent) = match claim {
            StoredClaim::Submitting(claim) => {
                if claim.sent.next_check(self.settings) > self.now {
                    return Ok(Delivered::Submitted);
                }
                (claim.facts, claim.sent)
            },
            StoredClaim::Uncertain(claim) => (claim.facts, claim.sent),
            StoredClaim::Confirmed(_) => return self.finish(delivery, generation, budget),
            StoredClaim::Prepared(_) | StoredClaim::Rejected(_) => {
                return Err(ClaimError::NotReady(delivery).into());
            },
        };
        let text = match self.bodies(&facts, budget) {
            Ok(messages) => SubmittedText::Found(self.text(&messages, delivery)),
            // Another process can complete the claim, which removes the messages first.
            Err(error) => match StoredClaim::read(self.mailbox, delivery, budget)? {
                StoredClaim::Confirmed(_) => return self.finish(delivery, generation, budget),
                _ if error.is_lost() => SubmittedText::Lost,
                _ => return Err(error.into()),
            },
        };
        let limits = RemainingBudget::new(
            sent.remaining.read_bytes,
            self.settings.receipts.check_timeout,
        );
        let awaited = Awaited {
            facts,
            sent,
            text,
            generation,
        };
        self.look_for_proof(awaited, &mut Budget::for_attempt(self.settings, limits))
    }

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
        let terms = Terms {
            settings: self.settings,
            now: self.now,
            quiet,
        };
        Books::open(self.mailbox, lock, terms, budget)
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

    /// The claim as its file has it now. A completed delivery has no claim.
    fn stored_claim(
        &self,
        delivery: DeliveryId,
        budget: &mut Budget,
    ) -> Result<Option<StoredClaim>, ClaimError> {
        match StoredClaim::read(self.mailbox, delivery, budget) {
            Err(ClaimError::Record(_, RecordError::Missing)) => Ok(None),
            stored => stored.map(Some),
        }
    }

    /// The budget for the records of the mailbox until `deadline`.
    fn record_budget(&self, deadline: Deadline) -> Budget {
        Budget {
            deadline,
            ..settlement::budget(self.settings)
        }
    }

    /// Prepares the attempt and submits it one time.
    fn submit(&self, attempt: Attempt, budget: &mut Budget) -> Result<Delivered, DeliveryError> {
        let delivery = attempt.claim.facts.delivery;
        let (quiet, generation) = (attempt.quiet, attempt.generation);
        let ready = match self.prepare(attempt, budget) {
            Ok(Preparation::Ready(ready)) => *ready,
            Ok(Preparation::Refused(refusal)) => {
                self.give_back(delivery, GiveBack::RouteRefused, quiet, generation)?;
                return Ok(Delivered::RouteRefused(refusal));
            },
            Ok(Preparation::Unreadable) => return Ok(Delivered::Lost),
            Err(error) => {
                // A claim that stays is the claim of a process that stopped.
                let _ = self.give_back(delivery, GiveBack::Failed, quiet, generation);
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
            (Stage::Held, _) => Ok(Delivered::Postponed),
            (Stage::Failed(error), _) => {
                let _ = self.give_back(delivery, GiveBack::Failed, quiet, generation);
                Err(error)
            },
            (Stage::Waiting(ready), SubmitResult::Rejected(reason)) => {
                self.reject(ready.attempt.claim.facts, &reason, quiet, generation)
            },
            (Stage::Begun(claim), SubmitResult::Rejected(reason)) => {
                self.reject(claim.facts, &reason, quiet, generation)
            },
            (Stage::Begun(claim), SubmitResult::Submitted | SubmitResult::Uncertain(_)) => {
                let awaited = Awaited {
                    facts: claim.facts,
                    sent: claim.sent,
                    text: SubmittedText::Found(submission.text),
                    generation,
                };
                self.look_for_proof(awaited, budget)
            },
            // The transport wrote and did not ask before. The claim is never submitted again.
            (Stage::Waiting(ready), SubmitResult::Submitted | SubmitResult::Uncertain(_)) => {
                let budget = &mut settlement::budget(self.settings);
                let lock = self.mailbox.lock(budget)?;
                let books = self.held_books(&lock, quiet, generation, budget)?;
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

    /// Builds the text and proves the route. A message whose file gives nothing leaves the claim,
    /// and a batch that is too large loses its newest messages.
    fn prepare(
        &self,
        mut attempt: Attempt,
        budget: &mut Budget,
    ) -> Result<Preparation, DeliveryError> {
        let settings = self.settings;
        let mut messages = Vec::new();
        let mut lost = Vec::new();
        let mut causes = Vec::new();
        for id in &attempt.claim.facts.messages {
            match pending::read(&self.mailbox.folder, *id, budget) {
                Err(error) if error.is_lost() => {
                    lost.push(*id);
                    causes.push(error);
                },
                message => messages.push(message?),
            }
        }
        let mut kept = messages.len();
        // The text of a retry had its size at the first attempt.
        while kept > 1
            && attempt.claim.facts.attempt == NonZeroU32::MIN
            && notice::grouped_bytes(&messages[..kept], &settings.zone) > settings.batch.bytes
        {
            kept -= 1;
        }
        if kept < messages.len() || !lost.is_empty() {
            // The transport needs the reads of the attempt.
            let budget = &mut self.record_budget(budget.deadline);
            let lock = self.mailbox.lock(budget)?;
            let mut books = self.held_books(&lock, attempt.quiet, attempt.generation, budget)?;
            if !lost.is_empty() {
                let Some(claim) = books.set_aside(attempt.claim, &lost, budget)? else {
                    books.commit(budget)?;
                    drop(lock);
                    print_losses(causes);
                    return Ok(Preparation::Unreadable);
                };
                attempt.claim = claim;
            }
            if kept < messages.len() {
                messages.truncate(kept);
                attempt.claim = books.shrink(attempt.claim, kept, budget)?;
            }
            books.commit(budget)?;
        }
        // The commit ended each lost message, so no later attempt prints its cause again.
        print_losses(causes);
        let delivery = attempt.claim.facts.delivery;
        let text = self.text(&messages, delivery);
        let route = match self
            .transport
            .prove(&attempt.claim.facts.destination, budget)
        {
            Ok(route) => route,
            Err(refusal) => return Ok(Preparation::Refused(refusal)),
        };
        Ok(Preparation::Ready(Box::new(Ready {
            attempt,
            submission: Submission {
                delivery,
                checksum: Checksum::of(&text),
                text,
            },
            route,
        })))
    }

    fn bodies(
        &self,
        facts: &ClaimFacts,
        budget: &mut Budget,
    ) -> Result<Vec<StoredMessage>, PendingError> {
        facts
            .messages
            .iter()
            .map(|id| pending::read(&self.mailbox.folder, *id, budget))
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

    /// Checks the recipient again under the lock, and stores the claim as `submitting`. Each
    /// admission waits for this lock, so the check builds no staff index.
    fn begin(
        &self,
        ready: Ready,
        remaining: RemainingBudget,
        deadline: Deadline,
    ) -> Result<Stage, DeliveryError> {
        let Ready {
            attempt:
                Attempt {
                    claim,
                    quiet,
                    generation,
                },
            submission,
            route,
        } = ready;
        // The transport holds the budget of the attempt.
        let budget = &mut self.record_budget(deadline);
        let lock = self.mailbox.lock(budget)?;
        let recipient = match self.recipient(IndexBuild::Forbidden, budget) {
            Err(DeliveryError::Recipient(RoutingError::NoIndex | RoutingError::StaleIndex)) => {
                let books = self.held_books(&lock, quiet, generation, budget)?;
                // The next pass builds the index.
                books.give_back(claim.facts.delivery, GiveBack::At(self.now), budget)?;
                return Ok(Stage::Held);
            },
            recipient => recipient?,
        };
        let quiet = recipient.quiet.into();
        let books = self.held_books(&lock, quiet, generation, budget)?;
        let facts = &claim.facts;
        let work = (facts.priority, facts.into());
        let held_until = self.held_until(&books.schedule, work, recipient.hold, quiet);
        let give_back = match (held_until, recipient.destination) {
            (Some(due), _) => Some(GiveBack::At(due)),
            (None, CurrentDestination::None) => Some(GiveBack::RouteRefused),
            (None, CurrentDestination::Known(destination)) => {
                // The next pass uses the new conversation.
                (destination != facts.destination).then_some(GiveBack::At(self.now))
            },
        };
        if let Some(give_back) = give_back {
            books.give_back(facts.delivery, give_back, budget)?;
            return Ok(Stage::Held);
        }
        let sent = self.sent(&submission, route, remaining);
        Ok(Stage::Begun(books.begin(claim, sent, budget)?))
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

    /// Gives back a claim whose submission did not begin.
    fn give_back(
        &self,
        delivery: DeliveryId,
        give_back: GiveBack,
        quiet: Duration,
        generation: u64,
    ) -> Result<(), DeliveryError> {
        let budget = &mut settlement::budget(self.settings);
        let lock = self.mailbox.lock(budget)?;
        let books = self.held_books(&lock, quiet, generation, budget)?;
        books.give_back(delivery, give_back, budget)?;
        Ok(())
    }

    /// Prints `reason` and records the rejection of the attempt that `facts` names. A claim that
    /// has another attempt or another end stays.
    fn reject(
        &self,
        facts: ClaimFacts,
        reason: &RejectionReason,
        quiet: Duration,
        generation: u64,
    ) -> Result<Delivered, DeliveryError> {
        cli::print_error(format_args!("{PROGRAM}: {reason}"));
        let budget = &mut settlement::budget(self.settings);
        let lock = self.mailbox.lock(budget)?;
        let mut books = self.held_books(&lock, quiet, generation, budget)?;
        match self.stored_claim(facts.delivery, budget)? {
            Some(
                StoredClaim::Prepared(PreparedClaim { facts: stored })
                | StoredClaim::Submitting(SubmittingClaim { facts: stored, .. })
                | StoredClaim::Uncertain(UncertainClaim { facts: stored, .. }),
            ) if stored == facts => {
                books.reject(facts, budget)?;
                books.commit_schedule(budget)?;
                Ok(Delivered::Rejected)
            },
            stored => answer(books, stored, budget),
        }
    }

    /// Does one receipt check inside `budget` and stores what it found, with the position where the
    /// next check starts.
    fn look_for_proof(
        &self,
        awaited: Awaited,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        let Awaited {
            facts,
            mut sent,
            text,
            generation,
        } = awaited;
        let first_route = sent.route.clone();
        let found = match text {
            SubmittedText::Lost => ReceiptCheck::NotFound,
            SubmittedText::Found(text) => {
                let submission = Submission {
                    delivery: facts.delivery,
                    text,
                    checksum: sent.text_checksum.clone(),
                };
                check_receipt(
                    self.transport,
                    &mut sent.route,
                    &submission,
                    self.settings,
                    budget,
                )
            },
        };
        sent.remaining = RemainingBudget::from(&*budget);

        let budget = &mut settlement::budget(self.settings);
        let lock = self.mailbox.lock(budget)?;
        // The end of the claim does not use the quiet period.
        let mut books = self.held_books(&lock, Duration::ZERO, generation, budget)?;
        let stored = self.stored_claim(facts.delivery, budget)?;
        let (stored, in_doubt) = match stored {
            Some(StoredClaim::Submitting(claim)) if claim.facts == facts => (claim.sent, false),
            Some(StoredClaim::Uncertain(claim)) if claim.facts == facts => (claim.sent, true),
            // Another process changed the claim during the check.
            stored => return answer(books, stored, budget),
        };
        if found == ReceiptCheck::Confirmed {
            return answer(books, Some(ConfirmedClaim { facts }.into()), budget);
        }
        if sent.route == first_route {
            // Another process can have stored a later position.
            sent.route = stored.route;
        }
        let offsets = &self.settings.receipts.check_offsets;
        let elapsed = self.now.since(sent.submitted_at);
        let passed = offsets.iter().filter(|offset| **offset <= elapsed).count();
        // Another process can have stored a later check, which also used bytes.
        sent.checks_done = passed
            .max(sent.checks_done.saturating_add(1))
            .max(stored.checks_done);
        let bytes = &mut sent.remaining.read_bytes;
        *bytes = stored.remaining.read_bytes.min(*bytes);
        let delivered = if in_doubt || sent.checks_done >= offsets.len() {
            books.doubt(UncertainClaim { facts, sent })?;
            Delivered::Uncertain
        } else {
            books.save(SubmittingClaim { facts, sent })?;
            Delivered::Submitted
        };
        books.commit_schedule(budget)?;
        Ok(delivered)
    }

    /// Ends a claim that was confirmed, if its file still says so.
    fn finish(
        &self,
        delivery: DeliveryId,
        generation: u64,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        let lock = self.mailbox.lock(budget)?;
        let books = self.held_books(&lock, Duration::ZERO, generation, budget)?;
        let stored = self.stored_claim(delivery, budget)?;
        answer(books, stored, budget)
    }
}

/// Prints one line for each lost message.
fn print_losses(causes: Vec<PendingError>) {
    for cause in causes {
        cli::print_error(format_args!("{PROGRAM}: {}", cause.into_loss_text()));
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

/// Claims the selected messages and submits them one time.
pub(crate) fn deliver(
    context: &DeliveryContext<'_>,
    selection: &Selection,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    let Some(slot) = context.take_slot(selection.priority, budget)? else {
        return Ok(Delivered::SlotBusy);
    };
    let recipient = context.recipient(IndexBuild::Allowed, budget)?;
    let quiet = recipient.quiet.into();
    let attempt = {
        let lock = context.mailbox.lock(budget)?;
        let mut books = context.books(&lock, quiet, budget)?;
        let work = (selection.priority, AttemptKind::First);
        if context
            .held_until(&books.schedule, work, recipient.hold, quiet)
            .is_some()
        {
            return Ok(Delivered::Postponed);
        }
        let CurrentDestination::Known(destination) = recipient.destination else {
            return Ok(Delivered::RouteRefused(RouteError::NotLive));
        };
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
pub(crate) fn retry(
    context: &DeliveryContext<'_>,
    delivery: DeliveryId,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    let StoredClaim::Rejected(rejected) = StoredClaim::read(context.mailbox, delivery, budget)?
    else {
        return Err(ClaimError::NotReady(delivery).into());
    };
    if !matches!(rejected.next_attempt, NextAttempt::At(at) if at <= context.now) {
        return Ok(Delivered::Rejected);
    }
    let Some(slot) = context.take_slot(rejected.facts.priority, budget)? else {
        return Ok(Delivered::SlotBusy);
    };
    let recipient = context.recipient(IndexBuild::Allowed, budget)?;
    let quiet = recipient.quiet.into();
    let attempt = {
        let lock = context.mailbox.lock(budget)?;
        let books = context.books(&lock, quiet, budget)?;
        // Another process can have made this attempt before the lock.
        if StoredClaim::read(context.mailbox, delivery, budget)? != rejected.clone().into() {
            return Err(ClaimError::NotReady(delivery).into());
        }
        let work = (rejected.facts.priority, AttemptKind::Later);
        let postponed =
            if let Some(due) = context.held_until(&books.schedule, work, recipient.hold, quiet) {
                Err((due, Delivered::Postponed))
            } else {
                match recipient.destination {
                    CurrentDestination::Known(destination) => Ok(destination),
                    CurrentDestination::None => {
                        let refused = Delivered::RouteRefused(RouteError::NotLive);
                        Err((books.repair_time(), refused))
                    },
                }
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
pub(crate) fn check(
    context: &DeliveryContext<'_>,
    delivery: DeliveryId,
) -> Result<Delivered, DeliveryError> {
    let budget = &mut settlement::budget(context.settings);
    // A transfer after this read refuses the change of the claim.
    let generation = Schedule::read(&context.mailbox.folder, budget)?.writer_generation;
    let claim = StoredClaim::read(context.mailbox, delivery, budget)?;
    context.check_claim(claim, generation, budget)
}

/// What a stored claim says about its delivery. A confirmed claim ends here, and a claim that does
/// not exist ended before.
fn answer(
    mut books: Books<'_>,
    stored: Option<StoredClaim>,
    budget: &mut Budget,
) -> Result<Delivered, DeliveryError> {
    Ok(match stored {
        None => Delivered::Confirmed,
        Some(StoredClaim::Confirmed(claim)) => {
            books.complete(claim.facts, budget)?;
            books.commit(budget)?;
            Delivered::Confirmed
        },
        Some(StoredClaim::Submitting(_)) => Delivered::Submitted,
        Some(StoredClaim::Uncertain(_)) => Delivered::Uncertain,
        Some(StoredClaim::Rejected(_)) => Delivered::Rejected,
        Some(StoredClaim::Prepared(claim)) => {
            return Err(ClaimError::NotReady(claim.facts.delivery).into());
        },
    })
}
