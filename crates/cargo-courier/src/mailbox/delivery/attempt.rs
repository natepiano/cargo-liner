//! One attempt to submit a claim.

use std::cell::Cell;
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::slice;
use std::time::Duration;

use super::Delivered;
use super::DeliveryContext;
use super::DeliveryError;
use super::Retry;
use super::awaited::Awaited;
use super::awaited::SubmittedText;
use super::records::PauseChange;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::cli;
use crate::constants::PROGRAM;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::mailbox::claim::Cause;
use crate::mailbox::claim::ClaimError;
use crate::mailbox::claim::ClaimFacts;
use crate::mailbox::claim::NextAttempt;
use crate::mailbox::claim::PreparedClaim;
use crate::mailbox::claim::RejectedClaim;
use crate::mailbox::claim::Sent;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::claim::SubmittingClaim;
use crate::mailbox::claim::UncertainClaim;
use crate::mailbox::constants::LAST_READ_BYTES;
use crate::mailbox::constants::PROCESS_BYTES;
use crate::mailbox::constants::RECEIPT_ENTRY_BYTES;
use crate::mailbox::constants::REPEAT_FILE;
use crate::mailbox::constants::SCHEDULE_HEAD_BYTES;
use crate::mailbox::constants::SETTLEMENT_TIME;
use crate::mailbox::constants::WRITE_BYTES;
use crate::mailbox::index::EntryState;
use crate::mailbox::index::Index;
use crate::mailbox::log::LogSubject;
use crate::mailbox::pending;
use crate::mailbox::pending::PendingError;
use crate::mailbox::receipts;
use crate::mailbox::reserve;
use crate::mailbox::schedule::Schedule;
use crate::mailbox::schedule::WriterState;
use crate::mailbox::settlement;
use crate::mailbox::settlement::AttemptKind;
use crate::mailbox::settlement::GiveBack;
use crate::mailbox::support;
use crate::message::Timestamp;
use crate::message::notice;
use crate::routing::CurrentDestination;
use crate::routing::IndexBuild;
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
    Stopped(LossStop),
}

/// What a change of the group of a claim left.
enum GroupChange {
    Ready(Attempt),
    Stopped(LossStop),
}

/// Why no submission follows the loss of messages.
enum LossStop {
    /// The budget could not pay for the end of each lost message. The next delivery ends the
    /// others.
    LossesLeft,
    /// No file of the claim gives a message, so the claim ended as failed.
    Unreadable,
}

/// A claim whose submission did not begin, with the result of its delivery.
struct Unsent {
    give_back: GiveBack,
    result:    Result<Delivered, DeliveryError>,
    quiet:     Duration,
}

impl Unsent {
    const fn refused(refusal: RouteError, quiet: Duration) -> Self {
        Self {
            give_back: GiveBack::RouteRefused,
            result: Ok(Delivered::RouteRefused(refusal)),
            quiet,
        }
    }

    const fn postponed(due: Timestamp, quiet: Duration) -> Self {
        Self {
            give_back: GiveBack::At(due),
            result: Ok(Delivered::Postponed),
            quiet,
        }
    }

    /// `error` stopped the attempt, whose transport has `budget` left. The type of an error does
    /// not show whether a read did not fit, so each error near the limit counts as the read limit
    /// and is printed here. In a pass, both results wait at least for the repair interval.
    fn failed(error: DeliveryError, quiet: Duration, budget: &Budget) -> Self {
        if is_used_up(budget) {
            support::print_with_causes(error);
            return Self::refused(read_limit(budget), quiet);
        }
        Self {
            give_back: GiveBack::Failed,
            result: Err(error),
            quiet,
        }
    }
}

/// How far the attempt came inside `Transport::submit`.
enum Stage {
    /// The transport did not ask to write.
    Waiting(Ready),
    /// The claim is stored as `submitting`.
    Begun(SubmittingClaim),
    /// The transport got no permission to write.
    Refused(Unsent),
    /// `before_write` runs.
    Running,
}

/// What the work of the transport left to store.
enum Outcome {
    /// The records have the end of the claim already.
    Ended(Delivered),
    Unsent(Unsent),
    Rejected(ClaimFacts, RejectionReason),
    /// The claim says `submitting`, and a check looks for the proof.
    Begun(Awaited),
    /// The transport wrote and did not ask before.
    Unasked(Ready),
}

impl DeliveryContext<'_> {
    /// Prepares the attempt and submits it one time. No step before the write can use the last
    /// `kept` bytes. When the claim loses messages before that, the claim that stays is in
    /// `subject`.
    pub(super) fn submit(
        &self,
        attempt: Attempt,
        kept: u64,
        subject: &mut LogSubject,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        let facts = &attempt.claim.facts;
        let (delivery, messages) = (facts.delivery, facts.messages.len());
        let generation = attempt.generation;
        let left = budget.reads.remaining();
        let kept = Cell::new(kept.min(left));
        let mut transport_budget = Budget {
            reads:    ReadAllowance::new(left - kept.get()),
            deadline: budget.deadline,
        };
        let outcome = self.use_transport(attempt, subject, &kept, &mut transport_budget);
        let unused = kept.get() + transport_budget.reads.remaining();
        budget.reads.debit(left.saturating_sub(unused));
        match outcome {
            Outcome::Ended(delivered) => Ok(delivered),
            Outcome::Unsent(unsent) => {
                let given_back = self.give_back((delivery, messages), &unsent, generation, budget);
                // After an error, a claim that stays is the claim of a process that stopped.
                let delivered = unsent.result?;
                given_back?;
                Ok(delivered)
            },
            Outcome::Rejected(facts, reason) => {
                let result = self.reject(facts, &reason, generation, budget);
                if let Ok(Delivered::Rejected(retry)) = &result
                    && let Some(until) = retry.pause_end()
                {
                    cli::print_error(format_args!(
                        "{PROGRAM}: {reason}. Stored mail waits until {}",
                        until.to_second(&self.settings.zone)
                    ));
                } else {
                    cli::print_error(format_args!("{PROGRAM}: {reason}"));
                }
                match reason {
                    RejectionReason::Refused => {
                        result.map_err(|error| DeliveryError::AfterRefusal(Box::new(error)))
                    },
                    _ => result,
                }
            },
            Outcome::Begun(awaited) => self.look_for_proof(awaited, budget),
            Outcome::Unasked(ready) => self.store_write(ready, budget),
        }
    }

    /// Does each step that reads for the transport inside `budget`. `kept` has the bytes that the
    /// attempt keeps for the steps after it.
    fn use_transport(
        &self,
        attempt: Attempt,
        subject: &mut LogSubject,
        kept: &Cell<u64>,
        budget: &mut Budget,
    ) -> Outcome {
        let delivery = attempt.claim.facts.delivery;
        let (quiet, generation) = (attempt.quiet, attempt.generation);
        let ready = match self.prepare(attempt, subject, kept.get(), budget) {
            Ok(Preparation::Ready(ready)) => *ready,
            Ok(Preparation::Refused(refusal)) => {
                return Outcome::Unsent(Unsent::refused(refusal, quiet));
            },
            Ok(Preparation::Stopped(LossStop::LossesLeft)) => {
                return Outcome::Unsent(Unsent::postponed(self.now, quiet));
            },
            Ok(Preparation::Stopped(LossStop::Unreadable)) => {
                return Outcome::Ended(Delivered::Lost);
            },
            Err(error) => return Outcome::Unsent(Unsent::failed(error, quiet, budget)),
        };
        let (route, submission) = (ready.route.clone(), ready.submission.clone());
        let stage = RefCell::new(Stage::Waiting(ready));
        let before_write = |budget: &mut Budget| self.before_write(&stage, kept, budget);
        let result = self
            .transport
            .submit(&route, &submission, &before_write, budget);
        match (stage.into_inner(), result) {
            (Stage::Refused(unsent), _) => Outcome::Unsent(unsent),
            // The records can grow after the proof of the route. The result is the same as there.
            (
                Stage::Waiting(_),
                SubmitResult::Rejected(RejectionReason::SessionRecordsTooLarge(limit)),
            ) => {
                let refusal = RouteError::SessionRecordsTooLarge(limit);
                Outcome::Unsent(Unsent::refused(refusal, quiet))
            },
            (Stage::Waiting(ready), SubmitResult::Rejected(reason)) => {
                match read_limit_of_submission(reason, budget) {
                    Ok(refusal) => Outcome::Unsent(Unsent::refused(refusal, quiet)),
                    Err(reason) => Outcome::Rejected(ready.attempt.claim.facts, reason),
                }
            },
            (Stage::Begun(claim), SubmitResult::Rejected(reason)) => {
                Outcome::Rejected(claim.facts, reason)
            },
            (Stage::Waiting(_), SubmitResult::Later(at)) => Outcome::Unsent(Unsent {
                give_back: GiveBack::At(at),
                result: Ok(Delivered::Later(at)),
                quiet,
            }),
            // The permission to write came before `SubmitResult::Later`, so only a check can show
            // what the recipient has.
            (
                Stage::Begun(claim),
                SubmitResult::Submitted | SubmitResult::Uncertain(_) | SubmitResult::Later(_),
            ) => Outcome::Begun(Awaited {
                facts: claim.facts,
                sent: claim.sent,
                text: SubmittedText::Found(submission.text),
                generation,
            }),
            (Stage::Waiting(ready), SubmitResult::Submitted | SubmitResult::Uncertain(_)) => {
                Outcome::Unasked(ready)
            },
            (Stage::Running, _) => Outcome::Unsent(Unsent {
                give_back: GiveBack::Failed,
                result: Err(ClaimError::NotReady(delivery).into()),
                quiet,
            }),
        }
    }

    /// Builds the text and proves the route. A message whose file gives nothing leaves the claim. A
    /// batch that is too large, or that the bytes of the attempt cannot hold, loses its newest
    /// messages.
    fn prepare(
        &self,
        mut attempt: Attempt,
        subject: &mut LogSubject,
        kept: u64,
        budget: &mut Budget,
    ) -> Result<Preparation, DeliveryError> {
        let settings = self.settings;
        let mut messages = Vec::new();
        let mut sizes = Vec::new();
        let mut lost = Vec::new();
        for id in &attempt.claim.facts.messages {
            let used = budget.reads.used();
            match pending::read(&self.mailbox.folder, *id, budget) {
                Err(error) if error.is_lost() => lost.push((*id, error)),
                message => {
                    messages.push(message?);
                    sizes.push(budget.reads.used() - used);
                },
            }
        }
        let mut count = messages.len();
        // The text of a retry had its size at the first attempt.
        let attempt_kind = AttemptKind::from(&attempt.claim.facts);
        while count > 1
            && attempt_kind == AttemptKind::First
            && notice::grouped_bytes(&messages[..count], &settings.zone) > settings.batch.bytes
        {
            count -= 1;
        }
        if count < messages.len() || !lost.is_empty() {
            attempt = match self.change_group(attempt, count, lost, subject, budget)? {
                GroupChange::Ready(attempt) => attempt,
                GroupChange::Stopped(stop) => return Ok(Preparation::Stopped(stop)),
            };
            messages.truncate(count);
            sizes.truncate(count);
        }

        let destination = &attempt.claim.facts.destination;
        let used = budget.reads.used();
        let proven = self.transport.prove(destination, budget);
        let proof = budget.reads.used() - used;
        let route = match proven {
            Ok(route) => route,
            Err(error) => return Ok(Preparation::Refused(proof_refusal(error, budget))),
        };

        let left = kept + budget.reads.remaining();
        let reserve = self.reserve(count, sizes.iter().sum())?;
        let required = reserve.after_proof(proof);
        if required > left {
            let smaller = match attempt_kind {
                AttemptKind::First => reserve.smaller_group(&sizes, left, proof),
                AttemptKind::Later => Err(RouteError::ReadsTooLarge {
                    allowance: left,
                    required,
                }),
            };
            let smaller = match smaller {
                Ok(smaller) => smaller,
                Err(refusal) => return Ok(Preparation::Refused(refusal)),
            };
            attempt = match self.change_group(attempt, smaller, Vec::new(), subject, budget)? {
                GroupChange::Ready(attempt) => attempt,
                GroupChange::Stopped(stop) => return Ok(Preparation::Stopped(stop)),
            };
            messages.truncate(smaller);
        }
        let delivery = attempt.claim.facts.delivery;
        let text = super::submission_text(&messages, delivery, &self.settings.zone);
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

    /// Ends the messages `lost` as failed and keeps the first `count` of the others.
    fn change_group(
        &self,
        attempt: Attempt,
        count: usize,
        mut lost: Vec<(MessageId, PendingError)>,
        subject: &mut LogSubject,
        budget: &mut Budget,
    ) -> Result<GroupChange, DeliveryError> {
        let Attempt {
            mut claim,
            quiet,
            generation,
        } = attempt;
        let lock = self.mailbox.lock(budget)?;
        let mut books = self.held_books(&lock, quiet, generation, budget)?;
        let mut waiting = Vec::new();
        if !lost.is_empty() {
            let pages = books.schedule.receipt_pages;
            let fitting = self.fitting_losses(&claim.facts, &lost, pages, budget)?;
            waiting = lost.split_off(fitting);
            let Some(remaining) = books.set_aside(claim, &lost, budget)? else {
                books.commit(budget)?;
                drop(lock);
                print_losses(lost);
                return Ok(GroupChange::Stopped(LossStop::Unreadable));
            };
            claim = remaining;
        }
        // A claim with lost messages goes back to the mailbox, so its size changes nothing.
        if waiting.is_empty() && count < claim.facts.messages.len() {
            claim = books.shrink(claim, count, budget)?;
        }
        books.commit(budget)?;
        drop(lock);
        *subject = LogSubject::claimed(self.mailbox, &claim.facts);
        // The commit ended each of these messages, so no later attempt prints its cause again.
        print_losses(lost);
        if !waiting.is_empty() {
            return Ok(GroupChange::Stopped(LossStop::LossesLeft));
        }
        Ok(GroupChange::Ready(Attempt {
            claim,
            quiet,
            generation,
        }))
    }

    /// The number of the first messages of `lost` whose end fits in `budget`, and at least one. The
    /// end of each message reads its receipt page again, and each receipt makes a page larger.
    fn fitting_losses(
        &self,
        facts: &ClaimFacts,
        lost: &[(MessageId, PendingError)],
        pages: NonZeroU64,
        budget: &Budget,
    ) -> Result<usize, DeliveryError> {
        let folder = &self.mailbox.folder;
        let claim = self.reserve(facts.messages.len(), 0)?.claim();
        // The two changes of the claim compare it with its file and read the record of the process.
        let mut required = 2 * (claim + PROCESS_BYTES)
            + reserve::length(&folder.join(REPEAT_FILE))?
            + SCHEDULE_HEAD_BYTES;
        for (earlier, (id, _)) in lost.iter().enumerate() {
            required += receipts::page_bytes(folder, slice::from_ref(id), facts.priority, pages)?
                + (earlier * RECEIPT_ENTRY_BYTES) as u64;
            if required > budget.reads.remaining() {
                return Ok(earlier.max(1));
            }
        }
        Ok(lost.len())
    }

    const fn sent(
        &self,
        text_checksum: Checksum,
        route: ProvenRoute,
        read_bytes_left: u64,
    ) -> Sent {
        Sent {
            text_checksum,
            route,
            submitted_at: self.now,
            checks_done: 0,
            read_bytes_left,
        }
    }

    /// Permits the first byte only after the claim says `submitting` on the disk.
    fn before_write(
        &self,
        stage: &RefCell<Stage>,
        kept: &Cell<u64>,
        budget: &mut Budget,
    ) -> PreWrite {
        let next = match stage.replace(Stage::Running) {
            Stage::Waiting(ready) => {
                let quiet = ready.attempt.quiet;
                self.begin(ready, kept, budget)
                    .unwrap_or_else(|error| Stage::Refused(Unsent::failed(error, quiet, budget)))
            },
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

    /// Checks the recipient again under the lock, and stores the claim as `submitting` with the
    /// bytes that stay after the write and the first check. Each admission waits for this lock, so
    /// the check builds no staff index.
    fn begin(
        &self,
        ready: Ready,
        kept: &Cell<u64>,
        budget: &mut Budget,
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
        let lock = self.mailbox.lock(budget)?;
        let recipient = match self.recipient(IndexBuild::Forbidden, budget) {
            Err(DeliveryError::Recipient(RoutingError::NoIndex | RoutingError::StaleIndex)) => {
                // The next pass builds the index.
                return Ok(Stage::Refused(Unsent::postponed(self.now, quiet)));
            },
            recipient => recipient?,
        };
        let quiet = recipient.quiet.into();
        let schedule = Schedule::read(lock.folder(), budget)?;
        schedule.require_generation(generation)?;
        let facts = &claim.facts;
        let work = (facts.priority, facts.into());
        if let Some(held) = self.held_until(&schedule, work, recipient.hold, quiet) {
            return Ok(Stage::Refused(Unsent {
                give_back: GiveBack::At(held.until()),
                result: Ok(held.into()),
                quiet,
            }));
        }
        match recipient.destination {
            CurrentDestination::None => {
                return Ok(Stage::Refused(Unsent {
                    give_back: GiveBack::RouteRefused,
                    result: Ok(Delivered::Postponed),
                    quiet,
                }));
            },
            // The next pass uses the new conversation.
            CurrentDestination::Known(destination) if destination != facts.destination => {
                return Ok(Stage::Refused(Unsent::postponed(self.now, quiet)));
            },
            CurrentDestination::Known(_) => {},
        }
        claim.require_owner(self.mailbox, budget)?;

        let reserve = self.claim_reserve(facts)?;
        // The store of the claim reads the start of the schedule again.
        let left = (kept.get() + budget.reads.remaining()).saturating_sub(SCHEDULE_HEAD_BYTES);
        let required = reserve.at_write();
        if left < required {
            let refusal = RouteError::ReadsTooLarge {
                allowance: left,
                required,
            };
            return Ok(Stage::Refused(Unsent::refused(refusal, quiet)));
        }
        let after_write = left - WRITE_BYTES;
        let first_check = self
            .settings
            .receipts
            .check_bytes
            .min(after_write - reserve.hard());
        let sent = self.sent(submission.checksum, route, after_write - first_check);
        let claim = settlement::begin(schedule, claim, sent, &lock, self.terms(quiet), budget)?;
        let spare = budget.reads.remaining().saturating_sub(WRITE_BYTES);
        budget.reads.debit(spare);
        kept.set(kept.get() + spare);
        Ok(Stage::Begun(claim))
    }

    /// Stores the write of a transport that did not ask before. The claim is never submitted again.
    /// Its state comes first, because the schedule can be too large for `budget`.
    fn store_write(&self, ready: Ready, budget: &mut Budget) -> Result<Delivered, DeliveryError> {
        let Ready {
            attempt: Attempt { claim, quiet, .. },
            submission,
            route,
        } = ready;
        let facts = claim.facts.clone();
        budget.deadline = budget.deadline.for_settlement(SETTLEMENT_TIME);
        let lock = self.mailbox.lock(budget)?;
        let (_, stored) = self.stored_state(&lock, facts.delivery, budget)?;
        if stored != Some(claim.clone().into()) {
            return Err(ClaimError::NotReady(facts.delivery).into());
        }
        let left = budget.reads.remaining();
        let schedule_change = self.reserve(facts.messages.len(), 0)?.schedule_change();
        let after_change = left.checked_sub(schedule_change);
        let sent = self.sent(submission.checksum, route, after_change.unwrap_or(left));
        claim.begin_submission(&lock, sent)?;
        if after_change.is_some() {
            let mut schedule = Schedule::read(lock.folder(), budget)?;
            let version = schedule.version;
            settlement::start_submission(&mut schedule, &facts, self.terms(quiet));
            if schedule.writer_state() == WriterState::Stopped {
                schedule.batch_start = None;
                schedule.deadlines.delivery = None;
            }
            schedule.commit(&lock, version, budget)?;
        }
        Ok(Delivered::Submitted)
    }

    /// Gives back a claim whose submission did not begin. The claim had at most `messages`
    /// messages. When a file grew and the change does not fit in `budget`, the claim stays and the
    /// recovery gives the mail back.
    fn give_back(
        &self,
        (delivery, messages): (DeliveryId, usize),
        unsent: &Unsent,
        generation: u64,
        budget: &mut Budget,
    ) -> Result<(), DeliveryError> {
        budget.deadline = budget.deadline.for_settlement(SETTLEMENT_TIME);
        let lock = self.mailbox.lock(budget)?;
        if self.reserve(messages, 0)?.back() > budget.reads.remaining() {
            return Ok(());
        }
        let books = self.held_books(&lock, unsent.quiet, generation, budget)?;
        books.give_back(delivery, unsent.give_back, budget)?;
        Ok(())
    }

    /// Records the rejection of the attempt that `facts` names. A claim that
    /// has another attempt or another end stays.
    fn reject(
        &self,
        facts: ClaimFacts,
        reason: &RejectionReason,
        generation: u64,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        let mut terms = self.terms(Duration::ZERO);
        let refused = matches!(reason, RejectionReason::Refused);
        if refused {
            terms.now = terms.current_time();
        }
        budget.deadline = budget.deadline.for_settlement(SETTLEMENT_TIME);
        let lock = self.mailbox.lock(budget)?;
        let (head, stored) = self.stored_state(&lock, facts.delivery, budget)?;
        match stored {
            Some(
                StoredClaim::Prepared(PreparedClaim { facts: stored, .. })
                | StoredClaim::Submitting(SubmittingClaim { facts: stored, .. })
                | StoredClaim::Uncertain(UncertainClaim { facts: stored, .. }),
            ) if stored == facts => {
                let taking = generation == head.writer_generation
                    && WriterState::of(generation) == WriterState::Taking;
                let next_attempt = if taking {
                    terms.next_attempt(facts.attempt)
                } else {
                    NextAttempt::Never
                };
                let claim = StoredClaim::from(RejectedClaim {
                    next_attempt,
                    facts,
                    cause: Cause::new(reason),
                });
                claim.save(&lock)?;
                if taking
                    && refused
                    && let Some(first) = self.settings.delivery.retry_delays.first()
                {
                    let mut until = match next_attempt {
                        NextAttempt::At(at) => at,
                        NextAttempt::Never => terms.now.plus(*first),
                    }
                    .min(terms.pause_limit(terms.now));
                    self.end_with_pause(
                        &lock,
                        head,
                        &claim,
                        PauseChange::SetUntil(&mut until),
                        budget,
                    )?;
                    return Ok(Delivered::Rejected(match next_attempt {
                        NextAttempt::At(_) => Retry::AfterRefusal(until),
                        NextAttempt::Never => Retry::ReviewAfterRefusal(until),
                    }));
                }
                self.end(&lock, head, &claim, budget)?;
                Ok(Delivered::Rejected(next_attempt.into()))
            },
            stored => self.answer(&lock, head, stored, budget),
        }
    }
}

/// Recovery can give a damaged message its own claim before it shortens the retry.
pub(super) fn retry_bytes(index: &Index, rejected: &mut RejectedClaim) -> Result<u64, ClaimError> {
    let delivery = rejected.facts.delivery;
    let mut bytes = 0;
    rejected.facts.messages.retain(|id| {
        if let Some(entry) = index.find(*id)
            && entry.state == EntryState::Claimed(delivery)
        {
            bytes += entry.bytes;
            true
        } else {
            false
        }
    });
    if rejected.facts.messages.is_empty() {
        return Err(ClaimError::NotReady(delivery));
    }
    Ok(bytes)
}

/// The refusal of a route whose proof gave `error`. A proof that ended at the limit of `budget`
/// gives `RouteError::ReadLimit`, and stderr has the cause.
pub(crate) fn proof_refusal(error: RouteError, budget: &Budget) -> RouteError {
    let is_read_limit = match error {
        RouteError::Allowance(_) => true,
        RouteError::Read(_) => is_used_up(budget),
        _ => false,
    };
    if !is_read_limit {
        return error;
    }
    support::print_with_causes(error);
    read_limit(budget)
}

/// Gives `RouteError::ReadLimit` when a submission with no written byte ended at the limit of
/// `budget`, and stderr has the cause. Each other `reason` comes back as the error.
pub(crate) fn read_limit_of_submission(
    reason: RejectionReason,
    budget: &Budget,
) -> Result<RouteError, RejectionReason> {
    match reason {
        // The other reasons are answers and no failed reads.
        RejectionReason::NothingWritten(_) | RejectionReason::NoRequest(_)
            if is_used_up(budget) =>
        {
            support::print_with_causes(reason);
            Ok(read_limit(budget))
        },
        reason => Err(reason),
    }
}

/// Whether fewer than `LAST_READ_BYTES` bytes are left. A failure that can come from a read then
/// counts as the read limit, because only its text can say that a read did not fit.
const fn is_used_up(budget: &Budget) -> bool { budget.reads.remaining() < LAST_READ_BYTES }

/// The refusal of an attempt that ended at the limit of `budget`.
const fn read_limit(budget: &Budget) -> RouteError {
    let read = budget.reads.used();
    RouteError::ReadLimit {
        allowance: read + budget.reads.remaining(),
        read,
    }
}

/// Prints one line for each lost message.
fn print_losses(lost: Vec<(MessageId, PendingError)>) {
    for (_, cause) in lost {
        cli::print_error(format_args!("{PROGRAM}: {}", cause.into_loss_text()));
    }
}
