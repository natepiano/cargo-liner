//! The records of a claim before and after its attempt.

use std::time::Duration;

use super::Delivered;
use super::DeliveryContext;
use super::DeliveryError;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::identity::DeliveryId;
use crate::mailbox::MailboxError;
use crate::mailbox::claim::ClaimError;
use crate::mailbox::claim::ClaimFacts;
use crate::mailbox::claim::NextAttempt;
use crate::mailbox::claim::RejectedClaim;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::constants::STATE_BYTES;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::pending;
use crate::mailbox::receipts;
use crate::mailbox::record::RecordError;
use crate::mailbox::reserve;
use crate::mailbox::reserve::Reserve;
use crate::mailbox::schedule::Schedule;
use crate::mailbox::schedule::ScheduleHead;
use crate::mailbox::settlement::Terms;
use crate::message::Timestamp;
use crate::transport::RouteError;

/// Whether the records have the end of a claim.
pub(super) enum End {
    Done,
    Open,
}

/// The change to the pause under the mailbox lock.
pub(super) enum PauseChange<'a> {
    Keep,
    SetUntil(&'a mut Timestamp),
}

impl PauseChange<'_> {
    /// Give the caller the same deadline as the schedule.
    fn apply(self, schedule: &mut Schedule, terms: Terms<'_>) {
        if let Self::SetUntil(until) = self {
            if let Some(active) = terms.refusal_pause(schedule) {
                *until = active.max(*until);
            }
            schedule.refused_until = Some(*until);
        }
    }
}

impl DeliveryContext<'_> {
    /// The bytes that an attempt with `messages` messages keeps for its later steps.
    pub(super) fn reserve(&self, messages: usize, bodies: u64) -> Result<Reserve, MailboxError> {
        Ok(Reserve::of(
            &self.mailbox.folder,
            messages,
            bodies,
            self.settings,
        )?)
    }

    /// The refusal of a delivery of `messages` messages when the bytes that are left cannot hold
    /// the schedule and the index. It reads only the lengths of the files.
    pub(super) fn refuse_large_records(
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
    pub(super) fn claim_reserve(&self, facts: &ClaimFacts) -> Result<Reserve, MailboxError> {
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
    pub(super) fn stored_state(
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
    pub(super) fn end(
        &self,
        lock: &MailboxLock,
        head: ScheduleHead,
        claim: &StoredClaim,
        budget: &mut Budget,
    ) -> Result<End, MailboxError> {
        self.end_with_pause(lock, head, claim, PauseChange::Keep, budget)
    }

    pub(super) fn end_with_pause(
        &self,
        lock: &MailboxLock,
        head: ScheduleHead,
        claim: &StoredClaim,
        pause: PauseChange<'_>,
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
        let reserve = self.reserve(facts.messages.len(), 0)?;
        if reserve.end(pages) > budget.reads.remaining() {
            if matches!(pause, PauseChange::SetUntil(_))
                && reserve.schedule_change() <= budget.reads.remaining()
            {
                let mut schedule = Schedule::read(lock.folder(), budget)?;
                let version = schedule.version;
                pause.apply(&mut schedule, self.terms(Duration::ZERO));
                schedule.commit(lock, version, budget)?;
            }
            return Ok(End::Open);
        }
        // The end of a claim does not use the quiet period.
        let mut books = self.books(lock, Duration::ZERO, budget)?;
        pause.apply(&mut books.schedule, books.terms);
        match claim {
            StoredClaim::Confirmed(claim) => {
                books.complete(facts.delivery, &claim.facts.messages, budget)?;
                books.commit(budget)?;
                return Ok(End::Done);
            },
            StoredClaim::Rejected(claim) => books.settle_rejection(claim, budget)?,
            StoredClaim::Uncertain(_) => books.settle_doubt(facts.delivery),
            StoredClaim::Prepared(_) | StoredClaim::Submitting(_) | StoredClaim::Direct(_) => {},
        }
        books.keep_claim_time(claim)?;
        books.commit_schedule(budget)?;
        Ok(End::Done)
    }

    /// What a stored claim says about its delivery. A confirmed claim ends here, and a claim that
    /// does not exist ended before.
    pub(super) fn answer(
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
            Some(StoredClaim::Rejected(claim)) => Delivered::Rejected(claim.next_attempt.into()),
            Some(StoredClaim::Prepared(claim)) => {
                return Err(ClaimError::NotReady(claim.facts.delivery).into());
            },
            Some(StoredClaim::Direct(claim)) => {
                return Err(ClaimError::NotReady(claim.facts.delivery).into());
            },
        })
    }
}
