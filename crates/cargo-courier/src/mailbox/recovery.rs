//! The repair of what a stopped process left in a mailbox.

use super::Mailbox;
use super::MailboxError;
use super::capacity;
use super::capacity::RebuildNext;
use super::claim;
use super::claim::ClaimContent;
use super::claim::ClaimFacts;
use super::claim::NextAttempt;
use super::claim::RejectedClaim;
use super::claim::StoredClaim;
use super::constants::RECOUNT_FILES;
use super::damaged;
use super::damaged::ItemPlace;
use super::index::EntryState;
use super::index::Index;
use super::lock::MailboxLock;
use super::log;
use super::log::LogCommand;
use super::log::LogEvent;
use super::log::LogOutcome;
use super::log::LogSubject;
use super::log::LossCause;
use super::pending;
use super::receipts;
use super::repeat;
use super::schedule;
use super::schedule::DeliveryCondition;
use super::schedule::Schedule;
use super::schedule::Usage;
use super::settlement::Books;
use super::settlement::PublishedFile;
use super::settlement::Terms;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::cli;
use crate::constants::PROGRAM;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::process::Liveness;

/// Whether a repair can still be open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveryStep {
    Clean,
    /// The call reached its limit. The next call continues.
    More,
}

/// Whether the process of a claim stopped inside a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClaimChange {
    Finished,
    Stopped,
}

/// The repairs of one call.
struct Repairs {
    done:  usize,
    limit: usize,
}

impl Repairs {
    /// Counts one more repair, or gives `RecoveryStep::More` at the limit.
    const fn next(&mut self) -> RecoveryStep {
        if self.done == self.limit {
            return RecoveryStep::More;
        }
        self.done += 1;
        RecoveryStep::Clean
    }
}

/// Finishes or takes back at most `limit` changes of stopped processes. A mailbox with no such
/// change stays as it is.
pub(crate) fn recover(
    mailbox: &Mailbox,
    terms: Terms<'_>,
    limit: usize,
    budget: &mut Budget,
) -> Result<RecoveryStep, MailboxError> {
    let lock = mailbox.lock(budget)?;
    recover_locked(mailbox, &lock, terms, limit, budget)
}

/// A move must keep the lock from recovery through the change of generation.
pub(super) fn recover_locked(
    mailbox: &Mailbox,
    lock: &MailboxLock,
    terms: Terms<'_>,
    limit: usize,
    budget: &mut Budget,
) -> Result<RecoveryStep, MailboxError> {
    let schedule = Schedule::read(&mailbox.folder, budget)?;
    let index = Index::read(&mailbox.folder, budget).map_err(MailboxError::Index)?;
    if index.version < schedule.index_version {
        // The index is always the first file of a change, so no stopped writer leaves this state.
        return Err(MailboxError::Inconsistent {
            schedule: schedule.index_version,
            index:    index.version,
        });
    }
    let index_is_newer = index.version > schedule.index_version;
    let before = schedule.clone();
    let mut books = Books::new(mailbox, lock, terms, (schedule, index));
    if index_is_newer {
        books.adopt_index(budget.deadline)?;
    }
    books.schedule.forget_removed_items(&mailbox.folder)?;
    let mut repairs = Repairs { done: 0, limit };
    let mut step = books.repair_reservations(&mut repairs, budget)?;
    if step == RecoveryStep::Clean {
        step = books.repair_claims(&mut repairs, budget)?;
    }
    if repairs.done > 0 || index_is_newer {
        books.recount(budget)?;
        books.set_claim_deadlines(budget.deadline)?;
        books.commit(budget)?;
    } else {
        books.set_claim_deadlines(budget.deadline)?;
        if books.schedule != before {
            books.commit_schedule(budget)?;
        }
    }
    Ok(step)
}

impl Books<'_> {
    /// Takes the index of a change that stopped before its schedule. The index is complete, because
    /// a reader never sees a part of a file.
    fn adopt_index(&mut self, deadline: Deadline) -> Result<(), MailboxError> {
        for entry in &self.index.entries {
            self.schedule.take_reservation(entry.id);
        }
        for entry in &self.index.entries {
            if entry.state == EntryState::Pending {
                match entry.priority {
                    Priority::Routine => {
                        self.schedule.batch_start.get_or_insert(entry.sent_at);
                    },
                    Priority::Urgent => {
                        schedule::keep_earliest(
                            &mut self.schedule.deadlines.delivery,
                            self.terms.now,
                        );
                    },
                }
            }
        }
        self.schedule
            .restore_delivery(&self.index, self.terms.quiet);
        self.adopt_receipts(deadline)
    }

    /// A delivery that removed its entries had its receipts. When the stop was before the schedule,
    /// their count and their deadline are absent.
    fn adopt_receipts(&mut self, deadline: Deadline) -> Result<(), MailboxError> {
        let mut receipts = 0_u64;
        for delivery in claim::list(&self.mailbox.folder)? {
            if let ClaimContent::Readable(claim) =
                StoredClaim::read_content(self.mailbox, delivery, deadline)?
                && let StoredClaim::Confirmed(claim) = *claim
            {
                let messages = &claim.facts.messages;
                let gone = messages.iter().filter(|id| self.index.find(**id).is_none());
                receipts += gone.count() as u64;
            }
        }
        if receipts == 0 {
            return Ok(());
        }
        // The counts still have the mail that the change removed. A claim of an earlier change has
        // its receipts in the count already.
        let Schedule {
            counts,
            reservations,
            ..
        } = &self.schedule;
        let held = self.index.entries.len() + reservations.len();
        let removed = counts
            .routine
            .plus(counts.urgent)
            .messages
            .saturating_sub(held as u64);
        self.count_receipts(receipts.min(removed));
        let Terms { settings, now, .. } = self.terms;
        schedule::keep_earliest(
            &mut self.schedule.deadlines.cleanup,
            now.plus(settings.receipts.keep),
        );
        Ok(())
    }

    fn repair_reservations(
        &mut self,
        repairs: &mut Repairs,
        budget: &mut Budget,
    ) -> Result<RecoveryStep, MailboxError> {
        let folder = &self.mailbox.folder;
        let reservations: Vec<_> = self.schedule.open_reservations().cloned().collect();
        for reservation in reservations {
            let id = reservation.id;
            let published = pending::is_published(folder, id)?;
            if !published && reservation.writer.liveness(budget)? == Liveness::Alive {
                continue;
            }
            if repairs.next() == RecoveryStep::More {
                return Ok(RecoveryStep::More);
            }
            if published {
                match self.complete_publication(id, budget)? {
                    PublishedFile::Complete => continue,
                    PublishedFile::Lost(cause) => {
                        let subject = LogSubject::lost(self.mailbox, id);
                        let place = damaged::keep(self.lock, id)?;
                        let event = LogEvent {
                            at: self.terms.now,
                            command: LogCommand::Recovery,
                            mailbox: self.mailbox.id.clone(),
                            subject,
                            outcome: LogOutcome::Lost {
                                cause: LossCause::from(&cause),
                                place,
                            },
                        };
                        log::append(self.mailbox.state_root(), &event, self.terms.settings);
                        cli::print_error(format_args!("{PROGRAM}: {}", cause.into_loss_text()));
                        self.settle_damaged(id, place)?;
                    },
                }
            } else {
                if ItemPlace::Damaged.has_item(folder, id)? {
                    // An earlier repair stopped after it moved the item.
                    self.settle_damaged(id, ItemPlace::Damaged)?;
                } else {
                    self.schedule
                        .release_reservation(id, &self.index, self.terms.quiet);
                }
                // The writer can have left a temporary file.
                schedule::keep_earliest(&mut self.schedule.deadlines.cleanup, reservation.expires);
            }
            // A stopped writer leaves no record of who added the count.
            let _ = repeat::take_back(self.lock, id, self.terms.settings, budget.deadline);
        }
        Ok(RecoveryStep::Clean)
    }

    /// Asks for one notice about a message whose item is at `place`. The message leaves the
    /// mailbox, but an item in `pending/` keeps its reservation.
    fn settle_damaged(&mut self, message: MessageId, place: ItemPlace) -> Result<(), MailboxError> {
        let Terms { now, quiet, .. } = self.terms;
        self.schedule
            .request_damaged_notice(self.lock.folder(), (message, place), now)?;
        match place {
            ItemPlace::Damaged | ItemPlace::Absent => {
                self.schedule
                    .release_reservation(message, &self.index, quiet);
            },
            ItemPlace::Pending => self.schedule.restore_delivery(&self.index, quiet),
        }
        Ok(())
    }

    fn repair_claims(
        &mut self,
        repairs: &mut Repairs,
        budget: &mut Budget,
    ) -> Result<RecoveryStep, MailboxError> {
        // A damaged message can have a new rejection while the index still names its prepared
        // claim. Settle the rejection first. Otherwise undo makes the message look ready for retry.
        let mut prepared = Vec::new();
        for delivery in claim::list(&self.mailbox.folder)? {
            let content = StoredClaim::read_content(self.mailbox, delivery, budget.deadline)?;
            if self.claim_change(delivery, &content, budget)? == ClaimChange::Finished {
                continue;
            }
            let prepared_claim = matches!(&content, ClaimContent::Readable(claim)
                if matches!(claim.as_ref(), StoredClaim::Prepared(_)));
            if !prepared_claim && repairs.next() == RecoveryStep::More {
                return Ok(RecoveryStep::More);
            }
            match content {
                ClaimContent::Damaged => self.settle_doubt(delivery),
                ClaimContent::Readable(claim) => {
                    // The pages of one claim must not use the bytes of the next one.
                    let messages = claim.facts().messages.len();
                    let pages = &mut receipts::claim_budget(messages, budget.deadline);
                    match *claim {
                        StoredClaim::Prepared(claim) => {
                            // One extra claim tells the caller that another pass must continue.
                            if prepared.len() <= repairs.limit {
                                prepared.push(claim);
                            }
                        },
                        StoredClaim::Rejected(claim) if self.was_released(&claim) => {
                            self.end_released(&claim.facts);
                        },
                        StoredClaim::Rejected(claim) => self.settle_rejection(&claim, pages)?,
                        StoredClaim::Uncertain(claim) => self.settle_doubt(claim.facts.delivery),
                        StoredClaim::Confirmed(claim) => {
                            let facts = &claim.facts;
                            self.complete(facts.delivery, &facts.messages, pages)?;
                        },
                        StoredClaim::Submitting(_) | StoredClaim::Direct(_) => {},
                    }
                },
            }
        }
        for claim in prepared {
            if repairs.next() == RecoveryStep::More {
                return Ok(RecoveryStep::More);
            }
            self.undo(claim, self.terms.now)?;
        }
        Ok(RecoveryStep::Clean)
    }

    /// Finds a claim whose process stopped inside a change. A claim that can have reached the
    /// recipient stays, and its receipt checks continue. The file and the mail of a claim with
    /// damaged content stay for a person, who gets one notice.
    fn claim_change(
        &self,
        delivery: DeliveryId,
        content: &ClaimContent,
        budget: &mut Budget,
    ) -> Result<ClaimChange, MailboxError> {
        let doubted = self
            .schedule
            .has_notice(DeliveryCondition::Uncertain { delivery });
        let failed = self
            .schedule
            .has_notice(DeliveryCondition::Failed { delivery });
        let stopped = match content {
            ClaimContent::Damaged => !doubted,
            ClaimContent::Readable(claim) => match claim.as_ref() {
                StoredClaim::Prepared(claim) => {
                    claim.facts.owner.liveness(budget)? != Liveness::Alive
                },
                StoredClaim::Rejected(claim) => {
                    doubted
                        || (claim.next_attempt == NextAttempt::Never && !failed)
                        || self.was_released(claim)
                },
                StoredClaim::Uncertain(_) => !doubted,
                StoredClaim::Confirmed(_) => true,
                StoredClaim::Submitting(_) | StoredClaim::Direct(_) => false,
            },
        };
        Ok(if stopped {
            ClaimChange::Stopped
        } else {
            ClaimChange::Finished
        })
    }

    /// Whether a restart gave the messages of `claim` back, or a move took them out of the mailbox.
    /// The index has the messages of a claim with a next attempt until one of these changes.
    ///
    /// A stop can leave a claim with no next attempt without its messages in another way:
    /// `Books::set_aside` stores a claim before the index names it. The messages then have the
    /// claim before it, and this claim has no notice. No later claim can have them, because each
    /// pass does this recovery before it makes a delivery.
    fn was_released(&self, claim: &RejectedClaim) -> bool {
        let RejectedClaim {
            facts: ClaimFacts {
                delivery, messages, ..
            },
            next_attempt,
            ..
        } = claim;
        let delivery = *delivery;
        self.index.claimed(delivery).next().is_none()
            && (*next_attempt != NextAttempt::Never
                || self
                    .schedule
                    .has_notice(DeliveryCondition::Failed { delivery })
                || messages
                    .iter()
                    .filter_map(|id| self.index.find(*id))
                    .all(|entry| entry.state == EntryState::Pending))
    }

    /// Counts the files again, because the counts of a stopped change can differ from them.
    fn recount(&mut self, budget: &Budget) -> Result<(), MailboxError> {
        let (mut routine, mut urgent) = (Usage::default(), Usage::default());
        let mut allocated_bytes = 0_u64;
        let mut after = None;
        loop {
            let step = capacity::rebuild(
                self.lock,
                &self.schedule,
                &self.index,
                RECOUNT_FILES,
                after.as_deref(),
                &budget.deadline,
            )?;
            routine = routine.plus(step.routine);
            urgent = urgent.plus(step.urgent);
            allocated_bytes = allocated_bytes.saturating_add(step.allocated_bytes);
            match step.next {
                RebuildNext::After(file) => after = Some(file),
                RebuildNext::Done => break,
            }
        }
        let counts = &mut self.schedule.counts;
        counts.routine = routine;
        counts.urgent = urgent;
        counts.allocated_bytes = allocated_bytes;
        Ok(())
    }
}
