//! One attempt to submit a claim.

use std::cell::RefCell;
use std::num::NonZeroU32;
use std::time::Duration;

use super::Delivered;
use super::DeliveryContext;
use super::DeliveryError;
use super::IndexBuild;
use super::awaited::Awaited;
use super::awaited::SubmittedText;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::RemainingBudget;
use crate::cli;
use crate::constants::PROGRAM;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::mailbox::claim::ClaimError;
use crate::mailbox::claim::ClaimFacts;
use crate::mailbox::claim::PreparedClaim;
use crate::mailbox::claim::Sent;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::claim::SubmittingClaim;
use crate::mailbox::claim::UncertainClaim;
use crate::mailbox::log::LogSubject;
use crate::mailbox::pending;
use crate::mailbox::pending::PendingError;
use crate::mailbox::settlement;
use crate::mailbox::settlement::GiveBack;
use crate::message::notice;
use crate::routing::CurrentDestination;
use crate::routing::RoutingError;
use crate::transport::PreWrite;
use crate::transport::ProvenRoute;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::Submission;
use crate::transport::SubmitResult;

/// A claim of this process, with what `before_write` compares.
pub(super) struct Attempt {
    pub(super) claim:      PreparedClaim,
    pub(super) quiet:      Duration,
    /// The writer generation of the schedule at the claim.
    pub(super) generation: u64,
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

impl DeliveryContext<'_> {
    /// The budget for the records of the mailbox until `deadline`.
    fn record_budget(&self, deadline: Deadline) -> Budget {
        Budget {
            deadline,
            ..settlement::budget(self.settings)
        }
    }

    /// Prepares the attempt and submits it one time. When the claim loses messages before that, the
    /// claim that stays is in `subject`.
    pub(super) fn submit(
        &self,
        attempt: Attempt,
        subject: &mut LogSubject,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        let delivery = attempt.claim.facts.delivery;
        let (quiet, generation) = (attempt.quiet, attempt.generation);
        let ready = match self.prepare(attempt, subject, budget) {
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
            // The records can grow after the proof of the route. The result is the same as there.
            (
                Stage::Waiting(_),
                SubmitResult::Rejected(RejectionReason::SessionRecordsTooLarge(limit)),
            ) => {
                self.give_back(delivery, GiveBack::RouteRefused, quiet, generation)?;
                let refusal = RouteError::SessionRecordsTooLarge(limit);
                Ok(Delivered::RouteRefused(refusal))
            },
            (Stage::Waiting(ready), SubmitResult::Rejected(reason)) => {
                self.reject(ready.attempt.claim.facts, &reason, quiet, generation)
            },
            (Stage::Begun(claim), SubmitResult::Rejected(reason)) => {
                self.reject(claim.facts, &reason, quiet, generation)
            },
            (Stage::Waiting(_), SubmitResult::Later(at)) => {
                self.give_back(delivery, GiveBack::At(at), quiet, generation)?;
                Ok(Delivered::Later(at))
            },
            // The permission to write came before `SubmitResult::Later`, so only a check can show
            // what the recipient has.
            (
                Stage::Begun(claim),
                SubmitResult::Submitted | SubmitResult::Uncertain(_) | SubmitResult::Later(_),
            ) => {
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
        subject: &mut LogSubject,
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
            *subject = LogSubject::claimed(self.mailbox, &attempt.claim.facts);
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
            stored => super::answer(books, stored, budget),
        }
    }
}

/// Prints one line for each lost message.
fn print_losses(causes: Vec<PendingError>) {
    for cause in causes {
        cli::print_error(format_args!("{PROGRAM}: {}", cause.into_loss_text()));
    }
}
