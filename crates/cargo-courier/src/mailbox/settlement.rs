//! The changes that keep the schedule, the index, the claims and the receipts of a mailbox
//! together.
//!
//! Each change stores its files in an order that a later recovery can finish. The commit is after
//! the claim and the receipts, and the file of an ended claim goes last.

use std::num::NonZeroU32;
use std::time::Duration;

use super::Mailbox;
use super::MailboxError;
use super::capacity;
use super::capacity::Admission;
use super::claim;
use super::claim::Cause;
use super::claim::ClaimContent;
use super::claim::ClaimError;
use super::claim::ClaimFacts;
use super::claim::EarlierAttempt;
use super::claim::NextAttempt;
use super::claim::PreparedClaim;
use super::claim::RejectedClaim;
use super::claim::Sent;
use super::claim::StoredClaim;
use super::claim::SubmittingClaim;
use super::constants::DELAY_NOTICE;
use super::constants::SETTLEMENT_TIME;
use super::delivery::Selection;
use super::direct::DirectStage;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::pending;
use super::pending::PendingError;
use super::receipts;
use super::receipts::ReceiptEntry;
use super::receipts::ReceiptResult;
use super::repeat;
use super::schedule;
use super::schedule::Deadlines;
use super::schedule::DeliveryCondition;
use super::schedule::MailboxCondition;
use super::schedule::Schedule;
use super::schedule::WriterState;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::process::ProcessIdentity;
use crate::transport::Destination;

/// What decides the times of a change.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Terms<'a> {
    pub(crate) settings: &'a Settings,
    pub(crate) now:      Timestamp,
    /// The quiet period of the recipient.
    pub(crate) quiet:    Duration,
}

impl Terms<'_> {
    /// A pass can last longer than a retry delay. Tests supply the clock time.
    pub(super) fn current_time(&self) -> Timestamp {
        if cfg!(test) {
            self.now
        } else {
            Timestamp::now()
        }
    }

    /// Even the longest pause must leave time for the delay notice.
    pub(super) fn pause_limit(&self, now: Timestamp) -> Timestamp {
        let longest = self
            .settings
            .delivery
            .retry_delays
            .iter()
            .copied()
            .max()
            .unwrap_or_default();
        now.plus(longest.min(DELAY_NOTICE))
    }

    /// Ignore an expired pause or a time beyond the longest delay after a clock change.
    pub(crate) fn refusal_pause(&self, schedule: &Schedule) -> Option<Timestamp> {
        let until = schedule.refused_until?;
        let now = self.current_time();
        (until > now && until <= self.pause_limit(now)).then_some(until)
    }

    /// When the attempt after `attempt` comes.
    pub(super) fn next_attempt(&self, attempt: NonZeroU32) -> NextAttempt {
        usize::try_from(attempt.get() - 1)
            .ok()
            .and_then(|position| self.settings.delivery.retry_delays.get(position))
            .map_or(NextAttempt::Never, |delay| {
                NextAttempt::At(self.now.plus(*delay))
            })
    }

    /// The next time for work that no route takes now.
    pub(super) fn repair_time(&self) -> Timestamp { self.now.plus(self.settings.repair_interval) }
}

/// What a claim waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaimWork {
    Check,
    /// The next check of a direct message, or its notice.
    Direct,
    /// The next attempt of the mail with this priority.
    Retry(Priority),
    /// The time when an attempt that is not submitted must be over. The recovery finds out whether
    /// its process stopped.
    Attempt,
    /// The recovery finishes the end of the claim.
    End,
}

/// The time when a claim needs a pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClaimTime {
    pub(crate) delivery: DeliveryId,
    pub(crate) work:     ClaimWork,
    pub(crate) at:       Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AttemptKind {
    First,
    Later,
}

impl From<&ClaimFacts> for AttemptKind {
    fn from(facts: &ClaimFacts) -> Self {
        earlier_attempt(facts).map_or(Self::First, |_| Self::Later)
    }
}

/// When the mail of a claim that was not submitted can go again.
#[derive(Clone, Copy, Debug)]
pub(super) enum GiveBack {
    /// The mail cannot go now. A retry goes at this time. The mail of a first attempt keeps no
    /// time, so the caller gives it to the next wake.
    At(Timestamp),
    /// An error stopped the attempt. A retry waits again for the delay of the attempt before it.
    Failed,
    /// No route takes the mail. A retry waits for the repair interval.
    RouteRefused,
}

/// What the file of a published message gave to its repair.
#[derive(Debug)]
pub(super) enum PublishedFile {
    /// The index has the message now.
    Complete,
    /// The file gave no message. The file and the reservation are still there, and the caller
    /// keeps the file or replaces it.
    Lost(PendingError),
}

/// The records of a mailbox under its lock. A commit stores them.
pub(crate) struct Books<'a> {
    pub(super) mailbox:  &'a Mailbox,
    pub(super) lock:     &'a MailboxLock,
    pub(crate) terms:    Terms<'a>,
    /// The version of the stored schedule.
    version:             u64,
    pub(crate) schedule: Schedule,
    pub(crate) index:    Index,
    /// The claims that end with the commit.
    ended:               Vec<DeliveryId>,
}

impl<'a> Books<'a> {
    pub(crate) fn open(
        mailbox: &'a Mailbox,
        lock: &'a MailboxLock,
        terms: Terms<'a>,
        budget: &mut Budget,
    ) -> Result<Self, MailboxError> {
        Ok(Self::new(
            mailbox,
            lock,
            terms,
            Mailbox::read(lock, budget)?,
        ))
    }

    pub(super) fn new(
        mailbox: &'a Mailbox,
        lock: &'a MailboxLock,
        terms: Terms<'a>,
        (schedule, index): (Schedule, Index),
    ) -> Self {
        Self {
            mailbox,
            lock,
            terms,
            version: schedule.version,
            schedule,
            index,
            ended: Vec::new(),
        }
    }

    /// Stores the schedule and the index, and then removes the file of each ended claim.
    pub(super) fn commit(mut self, budget: &mut Budget) -> Result<(), MailboxError> {
        if !self.ended.is_empty() {
            self.forget_claim_times(None)?;
        }
        self.schedule
            .commit_with_index(self.index, self.lock, self.version, budget)?;
        Ok(claim::remove(self.lock, &self.ended)?)
    }

    /// Stores a change that did not reach the index, and gives the stored schedule.
    pub(crate) fn commit_schedule(self, budget: &mut Budget) -> Result<Schedule, MailboxError> {
        Ok(self.schedule.commit(self.lock, self.version, budget)?)
    }

    /// Ends the record of a direct message. It writes no receipt. The mailbox can exist only for
    /// this record, so its cleanup is due now.
    pub(super) fn end_direct(
        mut self,
        delivery: DeliveryId,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        self.ended.push(delivery);
        self.forget_claim_times(None)?;
        schedule::keep_earliest(&mut self.schedule.deadlines.cleanup, self.terms.now);
        let lock = self.lock;
        self.commit_schedule(budget)?;
        Ok(claim::remove(lock, &[delivery])?)
    }

    /// Keeps the stored wake for all work that these records have. The wake gets the version of the
    /// next commit, so a wake of an earlier version cannot replace it.
    pub(crate) fn keep_wake(&mut self) -> Result<(), MailboxError> {
        if let Some(wake) = &mut self.schedule.wake {
            wake.version = schedule::next_version(self.version)?;
        }
        Ok(())
    }

    /// Puts the selected messages in one new claim of this process.
    pub(super) fn claim(
        &mut self,
        selection: &Selection,
        destination: Destination,
        budget: &mut Budget,
    ) -> Result<PreparedClaim, MailboxError> {
        let facts = ClaimFacts {
            delivery: DeliveryId::new(),
            messages: selection.messages.clone(),
            priority: selection.priority,
            destination,
            attempt: NonZeroU32::MIN,
            owner: ProcessIdentity::current(budget)?,
        };
        for id in &facts.messages {
            self.index
                .entries
                .iter_mut()
                .find(|entry| {
                    entry.id == *id
                        && entry.priority == facts.priority
                        && entry.state == EntryState::Pending
                })
                .ok_or(ClaimError::NotWaiting(*id))?
                .state = EntryState::Claimed(facts.delivery);
        }
        let claim = PreparedClaim {
            facts,
            earlier: EarlierAttempt::NoAttempt,
        };
        self.save(claim.clone())?;
        Ok(claim)
    }

    /// Keeps the first `count` messages of a claim. The others wait again.
    pub(super) fn shrink(
        &mut self,
        claim: PreparedClaim,
        count: usize,
        budget: &mut Budget,
    ) -> Result<PreparedClaim, MailboxError> {
        claim.require_owner(self.mailbox, budget)?;
        let PreparedClaim { mut facts, earlier } = claim;
        let released = facts.messages.split_off(count);
        for entry in &mut self.index.entries {
            if released.contains(&entry.id) {
                entry.state = EntryState::Pending;
            }
        }
        let claim = PreparedClaim { facts, earlier };
        self.save(claim.clone())?;
        Ok(claim)
    }

    /// Takes the messages `lost`, whose files give no message, out of a claim. Each one gets a
    /// rejected claim of its own and stays for a person. It is no copy of its text, so a new send
    /// of the text is not a repeat of it. It gives no claim when no message is left.
    pub(super) fn set_aside(
        &mut self,
        claim: PreparedClaim,
        lost: &[(MessageId, PendingError)],
        budget: &mut Budget,
    ) -> Result<Option<PreparedClaim>, MailboxError> {
        claim.require_owner(self.mailbox, budget)?;
        let PreparedClaim { mut facts, earlier } = claim;
        let delivery = facts.delivery;
        facts
            .messages
            .retain(|id| lost.iter().all(|(other, _)| other != id));
        // After a stop, a claim can still name a message that has its own claim already.
        let held: Vec<_> = lost
            .iter()
            .filter(|(id, _)| {
                self.index
                    .find(*id)
                    .is_some_and(|entry| entry.state == EntryState::Claimed(delivery))
            })
            .collect();
        if !held.is_empty() {
            let ids: Vec<_> = held.iter().map(|(id, _)| *id).collect();
            // After a stop, the next attempt finds the same messages and does this again.
            let _ = repeat::take_back_all(self.lock, &ids, budget);
        }
        for (id, error) in held {
            let rejected = RejectedClaim {
                facts:        ClaimFacts {
                    delivery: DeliveryId::new(),
                    messages: vec![*id],
                    ..facts.clone()
                },
                next_attempt: NextAttempt::Never,
                cause:        Cause::new(error.cause_text()),
            };
            StoredClaim::from(rejected.clone()).save(self.lock)?;
            self.settle_rejection(&rejected, budget)?;
        }
        if facts.messages.is_empty() {
            self.schedule
                .restore_delivery(&self.index, self.terms.quiet);
            self.ended.push(delivery);
            return Ok(None);
        }
        let claim = PreparedClaim { facts, earlier };
        self.save(claim.clone())?;
        Ok(Some(claim))
    }

    /// Gives back the mail of a claim that this process did not submit.
    pub(super) fn give_back(
        mut self,
        delivery: DeliveryId,
        give_back: GiveBack,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let StoredClaim::Prepared(claim) = StoredClaim::read(self.mailbox, delivery, budget)?
        else {
            return Err(ClaimError::NotReady(delivery).into());
        };
        if claim.facts.owner != ProcessIdentity::current(budget)? {
            return Err(ClaimError::NotOwner(delivery).into());
        }
        let due = match give_back {
            GiveBack::At(due) => due,
            GiveBack::Failed => {
                match earlier_attempt(&claim.facts).map(|attempt| self.terms.next_attempt(attempt))
                {
                    Some(NextAttempt::At(retry_at)) => retry_at,
                    Some(NextAttempt::Never) | None => self.terms.now,
                }
            },
            GiveBack::RouteRefused => self.repair_time(),
        };
        self.undo(claim, due)?;
        self.commit(budget)
    }

    /// Makes the mail of a first attempt wait again. A later attempt is rejected again with the
    /// cause of the attempt before it, and its next time is `retry_at`.
    pub(super) fn undo(
        &mut self,
        claim: PreparedClaim,
        retry_at: Timestamp,
    ) -> Result<(), MailboxError> {
        let PreparedClaim { facts, earlier } = claim;
        // Recovery can give the last damaged message its own failed claim.
        if self.index.claimed(facts.delivery).next().is_none() {
            self.schedule.clear_delivery(&self.index);
            self.ended.push(facts.delivery);
            return Ok(());
        }
        match (earlier_attempt(&facts), earlier) {
            (Some(attempt), EarlierAttempt::Failed(cause)) => self.save(RejectedClaim {
                facts: ClaimFacts { attempt, ..facts },
                next_attempt: NextAttempt::At(retry_at),
                cause,
            }),
            (None, _) | (_, EarlierAttempt::NoAttempt) => {
                self.release(&facts);
                Ok(())
            },
        }
    }

    /// The mail of a claim waits again. The index names it, because the list of a claim can be
    /// shorter than its mail after a stop. It gives the number of these messages.
    pub(super) fn release(&mut self, facts: &ClaimFacts) -> u64 {
        let mut oldest = None;
        let mut released = 0;
        for entry in &mut self.index.entries {
            if entry.state == EntryState::Claimed(facts.delivery) {
                entry.state = EntryState::Pending;
                oldest.get_or_insert(entry.sent_at);
                released += 1;
            }
        }
        self.wait_again(facts.priority, oldest);
        self.ended.push(facts.delivery);
        released
    }

    /// Sets the delivery deadline for released mail of `priority`, whose first message was sent at
    /// `oldest`.
    fn wait_again(&mut self, priority: Priority, oldest: Option<Timestamp>) {
        if let Some(oldest) = oldest {
            match priority {
                Priority::Routine => {
                    // The submission that did not come can have moved the start.
                    schedule::keep_earliest(&mut self.schedule.batch_start, oldest);
                },
                Priority::Urgent => {
                    schedule::keep_earliest(&mut self.schedule.deadlines.delivery, self.terms.now);
                },
            }
        }
        self.schedule
            .restore_delivery(&self.index, self.terms.quiet);
    }

    /// Ends a rejected claim whose messages `release` gave back, or `move_out` took, in a change
    /// that stopped before its last step. When its notice is there, the schedule of that change was
    /// not stored: its `failed` receipts are in the count, and its messages have no deadline of
    /// their own.
    pub(super) fn end_released(&mut self, facts: &ClaimFacts) {
        let failed = DeliveryCondition::Failed {
            delivery: facts.delivery,
        };
        if self.schedule.has_notice(failed) {
            self.forget_failure(failed, facts.messages.len() as u64);
            let released = facts.messages.iter().filter_map(|id| self.index.find(*id));
            let oldest = released.map(|entry| entry.sent_at).min();
            self.wait_again(facts.priority, oldest);
        }
        self.schedule.clear_notice(DeliveryCondition::Uncertain {
            delivery: facts.delivery,
        });
        self.ended.push(facts.delivery);
    }

    /// Takes back what the end of a rejected claim added for `messages` messages. Their receipts
    /// stay until a later end replaces them and counts them again. The cleanup finds the time when
    /// the first one expires.
    pub(super) fn forget_failure(&mut self, failed: DeliveryCondition, messages: u64) {
        self.schedule.clear_notice(failed);
        let receipts = &mut self.schedule.counts.receipts.entries;
        *receipts = receipts.saturating_sub(messages);
        schedule::keep_earliest(&mut self.schedule.deadlines.cleanup, self.terms.now);
    }

    /// Ends the doubt about a rejected attempt. When no attempt remains, the claim and the bodies
    /// stay for a person.
    pub(super) fn settle_rejection(
        &mut self,
        claim: &RejectedClaim,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let delivery = claim.facts.delivery;
        self.schedule
            .clear_notice(DeliveryCondition::Uncertain { delivery });
        if claim.next_attempt == NextAttempt::Never {
            // The messages can come from an earlier claim. After a stop, the index names that one.
            for entry in &mut self.index.entries {
                if claim.facts.messages.contains(&entry.id) {
                    entry.state = EntryState::Claimed(delivery);
                }
            }
            self.record_receipts(
                delivery,
                &claim.facts.messages,
                ReceiptResult::Failed,
                budget,
            )?;
            self.request_delivery_notice(DeliveryCondition::Failed { delivery });
        }
        Ok(())
    }

    /// Asks for one notice about a stored claim whose checks found no proof.
    pub(super) fn settle_doubt(&mut self, delivery: DeliveryId) {
        self.request_delivery_notice(DeliveryCondition::Uncertain { delivery });
    }

    /// Ends the delivery of `messages`, which the recipient has. Each step can run again after a
    /// stop.
    pub(super) fn complete(
        &mut self,
        delivery: DeliveryId,
        messages: &[MessageId],
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        self.record_receipts(delivery, messages, ReceiptResult::Confirmed, budget)?;
        let freed = pending::remove(self.lock, messages)?;
        self.leave_markers(delivery, messages);

        self.leave_index(messages, freed);
        let schedule = &mut self.schedule;
        schedule.clear_notice(DeliveryCondition::Uncertain { delivery });
        // A claim that is damaged now can have failed before.
        schedule.clear_notice(DeliveryCondition::Failed { delivery });
        schedule.clear_delivery(&self.index);
        self.ended.push(delivery);
        Ok(())
    }

    fn leave_index(&mut self, messages: &[MessageId], freed: u64) {
        let schedule = &mut self.schedule;
        self.index.entries.retain(|entry| {
            let ended = messages.contains(&entry.id);
            if ended {
                schedule.usage(entry.priority).remove(entry.bytes);
            }
            !ended
        });
        let allocated = &mut schedule.counts.allocated_bytes;
        *allocated = allocated.saturating_sub(freed);
        let settings = self.terms.settings;
        if capacity::admission(schedule, Priority::Routine, settings.body_bytes, settings)
            == Admission::Fits
        {
            schedule.clear_notice(MailboxCondition::Full);
        }
    }

    /// Keep the files until the new index and generation reach the disk.
    pub(super) fn move_out(
        &mut self,
        messages: &[MessageId],
        deadline: Deadline,
    ) -> Result<(), MailboxError> {
        let mut deliveries = Vec::new();
        let mut freed = 0_u64;
        for id in messages {
            freed = freed.saturating_add(pending::allocated_bytes(self.lock.folder(), *id)?);
            if let Some(IndexEntry {
                state: EntryState::Claimed(delivery),
                ..
            }) = self.index.find(*id)
                && !deliveries.contains(delivery)
            {
                deliveries.push(*delivery);
            }
        }
        receipts::remove_failures(
            self.lock,
            messages.iter().filter_map(|id| self.index.find(*id)),
            self.schedule.receipt_pages,
            &mut receipts::claim_budget(messages.len(), deadline),
        )?;
        self.leave_index(messages, freed);
        for delivery in deliveries {
            let ClaimContent::Readable(claim) =
                StoredClaim::read_content(self.mailbox, delivery, deadline)?
            else {
                return Err(ClaimError::NotReady(delivery).into());
            };
            self.release(claim.facts());
        }
        self.schedule.clear_delivery(&self.index);
        self.set_claim_deadlines(deadline)?;
        Ok(())
    }

    /// Gives a published message its index entry. Its reservation has its room already. When the
    /// file gives no message, nothing changes, and no later pass can deliver it. Its sender got
    /// `Unsettled` or no result, so the caller must tell the loss or store the message again.
    pub(super) fn complete_publication(
        &mut self,
        id: MessageId,
        budget: &mut Budget,
    ) -> Result<PublishedFile, MailboxError> {
        let folder = &self.mailbox.folder;
        let message = match pending::read(folder, id, budget) {
            Err(error) if error.is_lost() => return Ok(PublishedFile::Lost(error)),
            message => message?,
        };
        let reservation = self
            .schedule
            .take_reservation(id)
            .ok_or(MailboxError::ReservationLost(id))?;
        let allocated = &mut self.schedule.counts.allocated_bytes;
        *allocated = allocated.saturating_add(pending::allocated_bytes(folder, id)?);
        self.index
            .entries
            .push(IndexEntry::pending(&message, reservation.bytes));
        Ok(PublishedFile::Complete)
    }

    /// Adds the receipts of the messages that the index still has.
    fn record_receipts(
        &mut self,
        delivery: DeliveryId,
        messages: &[MessageId],
        result: ReceiptResult,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let Terms { settings, now, .. } = self.terms;
        let entries: Vec<_> = messages
            .iter()
            .filter_map(|id| self.index.find(*id))
            .map(|entry| {
                let recipient = &self.mailbox.id;
                ReceiptEntry::new(entry, recipient, delivery, result, now, settings)
            })
            .collect();
        let pages = self.schedule.receipt_pages;
        receipts::record(self.lock, &entries, pages, budget)?;
        // A stop before the commit leaves receipts that no count has, so the number of new IDs is
        // not the change of the count.
        self.count_receipts(entries.len() as u64);
        if let Some(expires) = entries.iter().map(|entry| entry.expires).min() {
            schedule::keep_earliest(&mut self.schedule.deadlines.cleanup, expires);
        }
        Ok(())
    }

    pub(super) const fn count_receipts(&mut self, added: u64) {
        let entries = &mut self.schedule.counts.receipts.entries;
        *entries = entries.saturating_add(added);
    }

    /// Sets the receipt deadline and the retry deadline to the earliest ones of all claims, and
    /// gives the time of each claim.
    pub(crate) fn set_claim_deadlines(
        &mut self,
        deadline: Deadline,
    ) -> Result<Vec<ClaimTime>, MailboxError> {
        let times = self.claim_times(deadline)?;
        let deadlines = &mut self.schedule.deadlines;
        deadlines.receipt_check = None;
        deadlines.retry = None;
        for time in &times {
            time.keep_in(deadlines);
        }
        Ok(times)
    }

    /// The time of each claim that has work.
    pub(crate) fn claim_times(&self, deadline: Deadline) -> Result<Vec<ClaimTime>, MailboxError> {
        let mut times = Vec::new();
        for delivery in claim::list(&self.mailbox.folder)? {
            // A claim that failed has no more work, so its file stays unread.
            let idle = self.ended.contains(&delivery)
                || self
                    .schedule
                    .has_notice(DeliveryCondition::Failed { delivery });
            if idle {
                continue;
            }
            times.extend(
                match StoredClaim::read_content(self.mailbox, delivery, deadline)? {
                    ClaimContent::Damaged => self.doubt_time(delivery),
                    ClaimContent::Readable(claim) => self.claim_time(&claim),
                },
            );
        }
        Ok(times)
    }

    /// The time of a delivery whose result nobody knows. A pass asks for its notice, and after that
    /// it has no work.
    fn doubt_time(&self, delivery: DeliveryId) -> Option<ClaimTime> {
        let has_notice = self
            .schedule
            .has_notice(DeliveryCondition::Uncertain { delivery });
        (!has_notice).then_some(ClaimTime {
            delivery,
            work: ClaimWork::End,
            at: self.terms.now,
        })
    }

    /// The time of `claim`, when it has work.
    fn claim_time(&self, claim: &StoredClaim) -> Option<ClaimTime> {
        let Terms { settings, now, .. } = self.terms;
        let facts = claim.facts();
        let delivery = facts.delivery;
        let (work, at) = match claim {
            StoredClaim::Submitting(claim) => (ClaimWork::Check, claim.sent.next_check(settings)),
            StoredClaim::Rejected(RejectedClaim {
                next_attempt: NextAttempt::At(retry_at),
                ..
            }) => {
                if self.schedule.writer_state() == WriterState::Stopped {
                    return None;
                }
                (ClaimWork::Retry(facts.priority), *retry_at)
            },
            StoredClaim::Prepared(_) => (ClaimWork::Attempt, now.plus(settings.delivery.timeout)),
            StoredClaim::Confirmed(_) => (ClaimWork::End, now),
            StoredClaim::Uncertain(_) => return self.doubt_time(delivery),
            StoredClaim::Rejected(_)
                if !self
                    .schedule
                    .has_notice(DeliveryCondition::Failed { delivery }) =>
            {
                (ClaimWork::End, now)
            },
            StoredClaim::Rejected(_) => return None,
            StoredClaim::Direct(claim) => {
                let at = match &claim.direct.stage {
                    DirectStage::Checking => claim.sent.next_check(settings),
                    DirectStage::Ended { checked_at, .. } => *checked_at,
                };
                (ClaimWork::Direct, at)
            },
        };
        Some(ClaimTime { delivery, work, at })
    }

    /// Stores a claim before the commit that belongs to it, and keeps its time.
    pub(super) fn save(&mut self, claim: impl Into<StoredClaim>) -> Result<(), MailboxError> {
        let claim = claim.into();
        if self.schedule.writer_state() == WriterState::Stopped
            && matches!(claim, StoredClaim::Direct(_) | StoredClaim::Prepared(_))
        {
            return Err(MailboxError::Stopped);
        }
        self.keep_claim_time(&claim)?;
        Ok(claim.save(self.lock)?)
    }

    /// Keeps the time of `claim` when it is the earliest one. It reads no other claim, so a time
    /// that another claim had can stay until the next pass.
    pub(super) fn keep_claim_time(&mut self, claim: &StoredClaim) -> Result<(), MailboxError> {
        self.forget_claim_times(Some(claim.facts().delivery))?;
        if let Some(time) = self.claim_time(claim) {
            time.keep_in(&mut self.schedule.deadlines);
        }
        Ok(())
    }

    /// Removes the times of the claims when no claim other than `current` can have work. The names
    /// of the files and the notices show that.
    fn forget_claim_times(&mut self, current: Option<DeliveryId>) -> Result<(), MailboxError> {
        let others_wait = claim::list(&self.mailbox.folder)?
            .into_iter()
            .any(|delivery| {
                Some(delivery) != current
                    && !self.ended.contains(&delivery)
                    && !self
                        .schedule
                        .has_notice(DeliveryCondition::Uncertain { delivery })
                    && !self
                        .schedule
                        .has_notice(DeliveryCondition::Failed { delivery })
            });
        if !others_wait {
            self.schedule.deadlines.receipt_check = None;
            self.schedule.deadlines.retry = None;
        }
        Ok(())
    }

    /// The next time for work that no route takes now.
    pub(crate) fn repair_time(&self) -> Timestamp { self.terms.repair_time() }
}

impl ClaimTime {
    /// Keeps this time in `deadlines` when it is the earliest one of its kind.
    fn keep_in(&self, deadlines: &mut Deadlines) {
        let deadline = match self.work {
            ClaimWork::Check | ClaimWork::Direct | ClaimWork::Attempt | ClaimWork::End => {
                &mut deadlines.receipt_check
            },
            ClaimWork::Retry(_) => &mut deadlines.retry,
        };
        schedule::keep_earliest(deadline, self.at);
    }
}

impl Sent {
    /// The time of the next receipt check. Before the first check, the process of the submission
    /// has the whole time of a delivery.
    pub(super) fn next_check(&self, settings: &Settings) -> Timestamp {
        let ages = &settings.receipts.check_ages;
        let wait = match self.checks_done {
            0 => settings.delivery.timeout,
            done => ages.get(done).copied().unwrap_or_default(),
        };
        self.submitted_at.plus(wait)
    }
}

/// Stores that a write is possible, as the last step. The caller compared `claim` with its file
/// under `lock`. An error before that step leaves a prepared claim, which can be given back.
pub(super) fn begin(
    mut schedule: Schedule,
    claim: PreparedClaim,
    sent: Sent,
    lock: &MailboxLock,
    terms: Terms<'_>,
    budget: &mut Budget,
) -> Result<SubmittingClaim, MailboxError> {
    let version = schedule.version;
    start_submission(&mut schedule, &claim.facts, terms);
    schedule.commit(lock, version, budget)?;
    Ok(claim.begin_submission(lock, sent)?)
}

/// Sets the times of a mailbox whose claim `facts` is submitted now. It uses no index, so it keeps
/// the delivery deadline while urgent mail can wait.
pub(super) fn start_submission(schedule: &mut Schedule, facts: &ClaimFacts, terms: Terms<'_>) {
    let Terms {
        settings,
        now,
        quiet,
    } = terms;
    let claimed_urgent = match facts.priority {
        Priority::Routine => {
            // The mail that still waits collects for one more quiet period.
            schedule.batch_start = Some(now);
            0
        },
        Priority::Urgent => facts.messages.len() as u64,
    };
    if schedule.counts.urgent.messages <= claimed_urgent {
        schedule.deadlines.delivery = schedule.delivery_due(quiet);
    }
    schedule::keep_earliest(
        &mut schedule.deadlines.receipt_check,
        now.plus(settings.delivery.timeout),
    );
}

/// The budget for work after an attempt that is no part of the attempt. An attempt that used its
/// own budget does not take this one away.
pub(super) fn budget(settings: &Settings) -> Budget { end_budget(settings.delivery.read_bytes) }

/// As `budget`, after an attempt with the deadline `deadline`. A command whose caller waits has one
/// end for all such work.
pub(super) fn budget_after(deadline: Deadline, settings: &Settings) -> Budget {
    Budget {
        deadline: deadline.for_settlement(SETTLEMENT_TIME),
        ..budget(settings)
    }
}

/// The budget for the end of an attempt that has `bytes` left. Only its time is new.
pub(super) fn end_budget(bytes: u64) -> Budget {
    Budget {
        reads:    ReadAllowance::new(bytes),
        deadline: Deadline::after(SETTLEMENT_TIME),
    }
}

/// The attempt before the one of `facts`. A first attempt has none.
const fn earlier_attempt(facts: &ClaimFacts) -> Option<NonZeroU32> {
    NonZeroU32::new(facts.attempt.get() - 1)
}
