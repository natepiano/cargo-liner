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
use super::claim::ClaimError;
use super::claim::ClaimFacts;
use super::claim::ConfirmedClaim;
use super::claim::PreparedClaim;
use super::claim::RejectedClaim;
use super::claim::Sent;
use super::claim::StoredClaim;
use super::claim::SubmittingClaim;
use super::claim::UncertainClaim;
use super::delivery::Selection;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::pending;
use super::receipts;
use super::receipts::ReceiptEntry;
use super::receipts::ReceiptResult;
use super::schedule;
use super::schedule::NoticeCondition;
use super::schedule::Schedule;
use super::schedule::Writer;
use crate::budget::Budget;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::transport::Destination;

/// What decides the times of a change.
#[derive(Clone, Copy, Debug)]
pub(super) struct Terms<'a> {
    pub(super) settings: &'a Settings,
    pub(super) now:      Timestamp,
    /// The quiet period of the recipient.
    pub(super) quiet:    Duration,
}

/// The records of a mailbox under its lock. A commit stores them.
pub(super) struct Books<'a> {
    pub(super) mailbox:  &'a Mailbox,
    lock:                &'a MailboxLock,
    pub(super) terms:    Terms<'a>,
    /// The version of the stored schedule.
    version:             u64,
    pub(super) schedule: Schedule,
    pub(super) index:    Index,
    /// The claims that end with the commit.
    ended:               Vec<DeliveryId>,
}

impl<'a> Books<'a> {
    pub(super) fn open(
        mailbox: &'a Mailbox,
        lock: &'a MailboxLock,
        terms: Terms<'a>,
        budget: &mut Budget,
    ) -> Result<Self, MailboxError> {
        Ok(Self::new(mailbox, lock, terms, mailbox.read(lock, budget)?))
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
        self.set_claim_deadlines(budget)?;
        self.schedule
            .commit_with_index(self.index, self.lock, self.version, budget)?;
        Ok(claim::remove(self.lock, &self.ended)?)
    }

    /// Stores a change that did not reach the index.
    pub(super) fn commit_schedule(mut self, budget: &mut Budget) -> Result<(), MailboxError> {
        self.set_claim_deadlines(budget)?;
        self.schedule.commit(self.lock, self.version, budget)?;
        Ok(())
    }

    /// Puts the selected messages in one new claim of this process. The delivery deadline stays, so
    /// a pass comes when this process stops.
    pub(super) fn claim(
        &mut self,
        selection: &Selection,
        destination: Destination,
        budget: &mut Budget,
    ) -> Result<PreparedClaim, MailboxError> {
        let facts = ClaimFacts {
            delivery: DeliveryId::new(),
            messages: selection.messages(),
            priority: selection.priority,
            destination,
            attempt: NonZeroU32::MIN,
            owner: Writer::current(budget)?,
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
        let claim = PreparedClaim { facts };
        self.save(claim.clone())?;
        Ok(claim)
    }

    /// Keeps the first `count` messages of a claim. The others wait again.
    pub(super) fn shrink(
        &mut self,
        claim: PreparedClaim,
        count: usize,
    ) -> Result<PreparedClaim, MailboxError> {
        let mut facts = claim.facts;
        let released = facts.messages.split_off(count);
        for entry in &mut self.index.entries {
            if released.contains(&entry.id) {
                entry.state = EntryState::Pending;
            }
        }
        let claim = PreparedClaim { facts };
        self.save(claim.clone())?;
        Ok(claim)
    }

    /// Gives back the mail of a claim that this process did not submit. A retry waits for the delay
    /// of the attempt before it. The result is the new due time, which is not before `due`.
    pub(super) fn give_back(
        mut self,
        delivery: DeliveryId,
        due: Timestamp,
        budget: &mut Budget,
    ) -> Result<Timestamp, MailboxError> {
        let StoredClaim::Prepared(claim) = StoredClaim::read(self.mailbox, delivery, budget)?
        else {
            return Err(ClaimError::NotReady(delivery).into());
        };
        if claim.facts.owner != Writer::current(budget)? {
            return Err(ClaimError::NotOwner(delivery).into());
        }
        let due = earlier_attempt(&claim.facts)
            .and_then(|attempt| self.retry_time(attempt))
            .map_or(due, |retry_at| retry_at.max(due));
        self.undo(claim, due)?;
        self.commit(budget)?;
        Ok(due)
    }

    /// Makes the mail of a first attempt wait again. A later attempt is rejected again, and its
    /// next time is `retry_at`.
    pub(super) fn undo(
        &mut self,
        claim: PreparedClaim,
        retry_at: Timestamp,
    ) -> Result<(), MailboxError> {
        if let Some(attempt) = earlier_attempt(&claim.facts) {
            let facts = ClaimFacts {
                attempt,
                ..claim.facts
            };
            self.save(RejectedClaim {
                facts,
                retry_at: Some(retry_at),
            })
        } else {
            self.release(&claim.facts);
            Ok(())
        }
    }

    /// The mail of a claim waits again. The index names it, because the list of a claim can be
    /// shorter than its mail after a stop.
    fn release(&mut self, facts: &ClaimFacts) {
        let mut oldest = None;
        for entry in &mut self.index.entries {
            if entry.state == EntryState::Claimed(facts.delivery) {
                entry.state = EntryState::Pending;
                oldest.get_or_insert(entry.sent_at);
            }
        }
        if let Some(oldest) = oldest {
            match facts.priority {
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
        self.ended.push(facts.delivery);
    }

    /// Stores that a write is possible, as the last step. An error before that step leaves a
    /// prepared claim, which can be given back.
    pub(super) fn begin(
        mut self,
        claim: PreparedClaim,
        sent: Sent,
        budget: &mut Budget,
    ) -> Result<SubmittingClaim, MailboxError> {
        claim.require_owner(self.mailbox, budget)?;
        self.set_claim_deadlines(budget)?;
        let Terms {
            settings,
            now,
            quiet,
        } = self.terms;
        if claim.facts.priority == Priority::Routine {
            // The mail that still waits collects for one more quiet period.
            self.schedule.batch_start = Some(now);
        }
        self.schedule.restore_delivery(&self.index, quiet);
        schedule::keep_earliest(
            &mut self.schedule.deadlines.receipt_check,
            now.plus(settings.delivery.timeout),
        );
        self.schedule.commit(self.lock, self.version, budget)?;
        Ok(claim.begin_submission(self.mailbox, self.lock, sent, budget)?)
    }

    /// Records an attempt that did not reach the recipient, and gives the time of the next one.
    pub(super) fn reject(
        &mut self,
        facts: ClaimFacts,
        budget: &mut Budget,
    ) -> Result<Option<Timestamp>, MailboxError> {
        let claim = RejectedClaim {
            retry_at: self.retry_time(facts.attempt),
            facts,
        };
        let retry_at = claim.retry_at;
        self.save(claim.clone())?;
        if retry_at.is_none() {
            self.fail(&claim.facts, budget)?;
        }
        Ok(retry_at)
    }

    /// Records that no attempt remains. The claim and the bodies stay for a person.
    pub(super) fn fail(
        &mut self,
        facts: &ClaimFacts,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        self.record_receipts(facts, ReceiptResult::Failed, budget)?;
        self.schedule.request_notice(
            NoticeCondition::Failed {
                delivery: facts.delivery,
            },
            self.terms.now,
        );
        Ok(())
    }

    /// Stores a claim whose checks found no proof, and asks for one notice.
    pub(super) fn doubt(&mut self, claim: UncertainClaim) -> Result<(), MailboxError> {
        let condition = NoticeCondition::Uncertain {
            delivery: claim.facts.delivery,
        };
        self.save(claim)?;
        self.schedule.request_notice(condition, self.terms.now);
        Ok(())
    }

    /// Ends a claim whose messages the recipient has. Each step can run again after a stop.
    pub(super) fn complete(
        &mut self,
        facts: ClaimFacts,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let claim = ConfirmedClaim { facts };
        self.save(claim.clone())?;
        let facts = claim.facts;
        self.record_receipts(&facts, ReceiptResult::Confirmed, budget)?;
        let freed = pending::remove(self.lock, &facts.messages)?;

        let schedule = &mut self.schedule;
        self.index.entries.retain(|entry| {
            let ended = facts.messages.contains(&entry.id);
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
            schedule.clear_notice(NoticeCondition::Full);
        }
        schedule.clear_notice(NoticeCondition::Uncertain {
            delivery: facts.delivery,
        });
        self.ended.push(facts.delivery);
        Ok(())
    }

    /// Gives a published message its index entry. Its reservation has its room already.
    pub(super) fn complete_publication(
        &mut self,
        id: MessageId,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let folder = &self.mailbox.folder;
        let message = pending::read(folder, id, budget)?;
        let reservation = self
            .schedule
            .take_reservation(id)
            .ok_or(MailboxError::ReservationLost(id))?;
        let allocated = &mut self.schedule.counts.allocated_bytes;
        *allocated = allocated.saturating_add(pending::allocated_bytes(folder, id)?);
        self.index
            .entries
            .push(IndexEntry::pending(&message, reservation.bytes));
        Ok(())
    }

    /// Adds the receipts of the messages that the index still has.
    fn record_receipts(
        &mut self,
        facts: &ClaimFacts,
        result: ReceiptResult,
        budget: &mut Budget,
    ) -> Result<(), MailboxError> {
        let Terms { settings, now, .. } = self.terms;
        let entries: Vec<_> = facts
            .messages
            .iter()
            .filter_map(|id| self.index.find(*id))
            .map(|entry| {
                let recipient = &self.mailbox.id;
                ReceiptEntry::new(entry, recipient, facts.delivery, result, now, settings)
            })
            .collect();
        receipts::record(self.lock, &entries, settings, budget)?;
        // A stop before the commit leaves receipts that no count has, so the number of new IDs is
        // not the change of the count.
        self.count_receipts(entries.len());
        if let Some(expires) = entries.iter().map(|entry| entry.expires).min() {
            schedule::keep_earliest(&mut self.schedule.deadlines.cleanup, expires);
        }
        Ok(())
    }

    pub(super) const fn count_receipts(&mut self, added: usize) {
        let entries = &mut self.schedule.counts.receipts.entries;
        *entries = entries.saturating_add(added as u64);
    }

    /// Sets the receipt deadline and the retry deadline to the earliest ones of all claims.
    pub(super) fn set_claim_deadlines(&mut self, budget: &mut Budget) -> Result<(), MailboxError> {
        let (mut receipt_check, mut retry) = (None, None);
        for delivery in claim::list(&self.mailbox.folder)? {
            // A claim with a notice has no more work, so its file stays unread.
            let idle = self.ended.contains(&delivery)
                || self
                    .schedule
                    .has_notice(NoticeCondition::Uncertain { delivery })
                || self
                    .schedule
                    .has_notice(NoticeCondition::Failed { delivery });
            if idle {
                continue;
            }
            match StoredClaim::read(self.mailbox, delivery, budget)? {
                StoredClaim::Submitting(claim) => schedule::keep_earliest(
                    &mut receipt_check,
                    claim.sent.next_check(self.terms.settings),
                ),
                StoredClaim::Rejected(RejectedClaim {
                    retry_at: Some(retry_at),
                    ..
                }) => schedule::keep_earliest(&mut retry, retry_at),
                // The deadline of a running retry stays, so a pass comes when its process stops.
                StoredClaim::Prepared(claim) if earlier_attempt(&claim.facts).is_some() => {
                    if let Some(retry_at) = self.schedule.deadlines.retry {
                        schedule::keep_earliest(&mut retry, retry_at);
                    }
                },
                _ => {},
            }
        }
        self.schedule.deadlines.receipt_check = receipt_check;
        self.schedule.deadlines.retry = retry;
        Ok(())
    }

    /// Stores a claim before the commit that belongs to it.
    pub(super) fn save(&self, claim: impl Into<StoredClaim>) -> Result<(), MailboxError> {
        Ok(claim.into().save(self.lock)?)
    }

    /// The time of the attempt after `attempt`. It is absent after the last one.
    pub(super) fn retry_time(&self, attempt: NonZeroU32) -> Option<Timestamp> {
        let position = usize::try_from(attempt.get() - 1).ok()?;
        let Terms { settings, now, .. } = self.terms;
        let delay = settings.delivery.retry_delays.get(position)?;
        Some(now.plus(*delay))
    }
}

impl Sent {
    /// The time of the next receipt check. Before the first check, the process of the submission
    /// has the whole time of a delivery.
    pub(super) fn next_check(&self, settings: &Settings) -> Timestamp {
        let offsets = &settings.receipts.check_offsets;
        let wait = match self.checks_done {
            0 => settings.delivery.timeout,
            done => offsets.get(done).copied().unwrap_or_default(),
        };
        self.submitted_at.plus(wait)
    }
}

/// The attempt before the one of `facts`. A first attempt has none.
const fn earlier_attempt(facts: &ClaimFacts) -> Option<NonZeroU32> {
    NonZeroU32::new(facts.attempt.get() - 1)
}
