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
use super::claim::ClaimContent;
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
use super::constants::SETTLEMENT_TIME;
use super::delivery::Selection;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::pending;
use super::pending::PendingError;
use super::receipts;
use super::receipts::ReceiptEntry;
use super::receipts::ReceiptResult;
use super::schedule;
use super::schedule::NoticeCondition;
use super::schedule::Schedule;
use super::schedule::Writer;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::transport::Destination;

/// What decides the times of a change.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Terms<'a> {
    pub(crate) settings: &'a Settings,
    pub(crate) now:      Timestamp,
    /// The quiet period of the recipient.
    pub(crate) quiet:    Duration,
}

/// What a claim waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaimWork {
    Check,
    Retry,
    /// The time when an attempt must be over. A pass finds out whether its process stopped.
    Attempt,
}

/// The time when a claim needs a pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClaimTime {
    pub(crate) delivery: DeliveryId,
    pub(crate) priority: Priority,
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
    /// The mail cannot go now. A retry goes at this time.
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
    /// The file gave no message. The message, its file and its reservation are gone. A folder in
    /// the place of the file stays.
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
        self.set_claim_deadlines(budget)?;
        self.schedule
            .commit_with_index(self.index, self.lock, self.version, budget)?;
        Ok(claim::remove(self.lock, &self.ended)?)
    }

    /// Stores a change that did not reach the index, and gives the stored schedule.
    pub(crate) fn commit_schedule(mut self, budget: &mut Budget) -> Result<Schedule, MailboxError> {
        self.set_claim_deadlines(budget)?;
        Ok(self.schedule.commit(self.lock, self.version, budget)?)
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
        // The commit reads the other claims. An error there must come before the new file.
        self.set_claim_deadlines(budget)?;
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
        budget: &mut Budget,
    ) -> Result<PreparedClaim, MailboxError> {
        claim.require_owner(self.mailbox, budget)?;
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

    /// Takes the messages `lost`, whose files give no message, out of a claim. Each one gets a
    /// rejected claim of its own and stays for a person. It gives no claim when no message is left.
    pub(super) fn set_aside(
        &mut self,
        claim: PreparedClaim,
        lost: &[MessageId],
        budget: &mut Budget,
    ) -> Result<Option<PreparedClaim>, MailboxError> {
        claim.require_owner(self.mailbox, budget)?;
        let mut facts = claim.facts;
        let delivery = facts.delivery;
        facts.messages.retain(|id| !lost.contains(id));
        for id in lost {
            // After a stop, a claim can still name a message that has its own claim already.
            let held = self
                .index
                .find(*id)
                .is_some_and(|entry| entry.state == EntryState::Claimed(delivery));
            if held {
                let rejected = RejectedClaim {
                    facts:        ClaimFacts {
                        delivery: DeliveryId::new(),
                        messages: vec![*id],
                        ..facts.clone()
                    },
                    next_attempt: NextAttempt::Never,
                };
                self.save(rejected.clone())?;
                self.settle_rejection(&rejected, budget)?;
            }
        }
        if facts.messages.is_empty() {
            self.schedule
                .restore_delivery(&self.index, self.terms.quiet);
            self.ended.push(delivery);
            return Ok(None);
        }
        let claim = PreparedClaim { facts };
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
        if claim.facts.owner != Writer::current(budget)? {
            return Err(ClaimError::NotOwner(delivery).into());
        }
        let due = match give_back {
            GiveBack::At(due) => due,
            GiveBack::Failed => {
                match earlier_attempt(&claim.facts).map(|attempt| self.next_attempt(attempt)) {
                    Some(NextAttempt::At(retry_at)) => retry_at,
                    Some(NextAttempt::Never) | None => self.terms.now,
                }
            },
            GiveBack::RouteRefused => self.repair_time(),
        };
        self.undo(claim, due)?;
        self.commit(budget)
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
                next_attempt: NextAttempt::At(retry_at),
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

    /// Records an attempt that did not reach the recipient.
    pub(super) fn reject(
        &mut self,
        facts: ClaimFacts,
        budget: &Budget,
    ) -> Result<(), MailboxError> {
        let claim = RejectedClaim {
            next_attempt: self.next_attempt(facts.attempt),
            facts,
        };
        self.save(claim.clone())?;
        self.settle_rejection(&claim, budget)
    }

    /// Ends the doubt about a rejected attempt. When no attempt remains, the claim and the bodies
    /// stay for a person.
    pub(super) fn settle_rejection(
        &mut self,
        claim: &RejectedClaim,
        budget: &Budget,
    ) -> Result<(), MailboxError> {
        let delivery = claim.facts.delivery;
        self.schedule
            .clear_notice(NoticeCondition::Uncertain { delivery });
        if claim.next_attempt == NextAttempt::Never {
            // The messages can come from an earlier claim. After a stop, the index names that one.
            for entry in &mut self.index.entries {
                if claim.facts.messages.contains(&entry.id) {
                    entry.state = EntryState::Claimed(delivery);
                }
            }
            self.record_receipts(&claim.facts, ReceiptResult::Failed, budget)?;
            self.schedule
                .request_notice(NoticeCondition::Failed { delivery }, self.terms.now);
        }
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
        budget: &Budget,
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

    /// Gives a published message its index entry. Its reservation has its room already. A message
    /// whose file gives nothing goes away, because no later pass can deliver it. Its sender got
    /// `Unsettled` or no result, so the caller must tell the loss or store the message again.
    pub(super) fn complete_publication(
        &mut self,
        id: MessageId,
        budget: &mut Budget,
    ) -> Result<PublishedFile, MailboxError> {
        let folder = &self.mailbox.folder;
        let message = match pending::read(folder, id, budget) {
            Err(error) if error.is_lost() => {
                // The counts have no disk blocks of a message that never entered.
                pending::remove(self.lock, &[id])?;
                self.schedule
                    .release_reservation(id, &self.index, self.terms.quiet);
                return Ok(PublishedFile::Lost(error));
            },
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
        facts: &ClaimFacts,
        result: ReceiptResult,
        budget: &Budget,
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
        let pages = self.schedule.receipt_pages;
        receipts::record(self.lock, &entries, pages, budget.deadline)?;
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
        budget: &mut Budget,
    ) -> Result<Vec<ClaimTime>, MailboxError> {
        let times = self.claim_times(budget)?;
        let deadlines = &mut self.schedule.deadlines;
        deadlines.receipt_check = None;
        deadlines.retry = None;
        for time in &times {
            match time.work {
                ClaimWork::Check | ClaimWork::Attempt => {
                    schedule::keep_earliest(&mut deadlines.receipt_check, time.at);
                },
                ClaimWork::Retry => schedule::keep_earliest(&mut deadlines.retry, time.at),
            }
        }
        Ok(times)
    }

    /// The time of each claim that has work.
    pub(crate) fn claim_times(&self, budget: &mut Budget) -> Result<Vec<ClaimTime>, MailboxError> {
        let Terms { settings, now, .. } = self.terms;
        let mut times = Vec::new();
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
            let ClaimContent::Readable(claim) =
                StoredClaim::read_content(self.mailbox, delivery, budget)?
            else {
                continue;
            };
            let (work, at) = match claim.as_ref() {
                StoredClaim::Submitting(claim) => {
                    (ClaimWork::Check, claim.sent.next_check(settings))
                },
                StoredClaim::Rejected(RejectedClaim {
                    next_attempt: NextAttempt::At(retry_at),
                    ..
                }) => (ClaimWork::Retry, *retry_at),
                StoredClaim::Prepared(_) => {
                    (ClaimWork::Attempt, now.plus(settings.delivery.timeout))
                },
                StoredClaim::Rejected(_)
                | StoredClaim::Uncertain(_)
                | StoredClaim::Confirmed(_) => {
                    continue;
                },
            };
            times.push(ClaimTime {
                delivery,
                priority: claim.facts().priority,
                work,
                at,
            });
        }
        Ok(times)
    }

    /// Stores a claim before the commit that belongs to it.
    pub(super) fn save(&self, claim: impl Into<StoredClaim>) -> Result<(), MailboxError> {
        Ok(claim.into().save(self.lock)?)
    }

    /// When the attempt after `attempt` comes.
    fn next_attempt(&self, attempt: NonZeroU32) -> NextAttempt {
        let Terms { settings, now, .. } = self.terms;
        usize::try_from(attempt.get() - 1)
            .ok()
            .and_then(|position| settings.delivery.retry_delays.get(position))
            .map_or(NextAttempt::Never, |delay| {
                NextAttempt::At(now.plus(*delay))
            })
    }

    /// The next time for work that no route takes now.
    pub(crate) fn repair_time(&self) -> Timestamp {
        self.terms.now.plus(self.terms.settings.repair_interval)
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

/// The budget for a change of the records after an attempt. An attempt that used its own budget
/// does not take this one away.
pub(super) fn budget(settings: &Settings) -> Budget {
    Budget {
        reads:    ReadAllowance::new(settings.delivery.read_bytes),
        deadline: Deadline::after(SETTLEMENT_TIME),
    }
}

/// The attempt before the one of `facts`. A first attempt has none.
const fn earlier_attempt(facts: &ClaimFacts) -> Option<NonZeroU32> {
    NonZeroU32::new(facts.attempt.get() - 1)
}
