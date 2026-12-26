//! The check for the proof of a submission.

use super::Delivered;
use super::DeliveryContext;
use super::DeliveryError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::mailbox::claim::Cause;
use crate::mailbox::claim::ClaimError;
use crate::mailbox::claim::ClaimFacts;
use crate::mailbox::claim::ConfirmedClaim;
use crate::mailbox::claim::LastCheck;
use crate::mailbox::claim::Sent;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::claim::SubmittingClaim;
use crate::mailbox::claim::UncertainClaim;
use crate::mailbox::constants::SETTLEMENT_TIME;
use crate::mailbox::log::LogSubject;
use crate::mailbox::pending;
use crate::mailbox::pending::PendingError;
use crate::mailbox::record::RecordError;
use crate::mailbox::settlement;
use crate::message::StoredMessage;
use crate::transport::ReceiptCheck;

/// The text of a submission that can have reached the recipient.
pub(super) enum SubmittedText {
    /// Its messages are absent or damaged, so a check finds nothing and counts.
    Lost,
    Found(String),
}

/// A submission that can have reached the recipient, with the text to look for.
pub(super) struct Awaited {
    pub(super) facts:      ClaimFacts,
    pub(super) sent:       Sent,
    pub(super) text:       SubmittedText,
    /// The writer generation of the schedule before the check.
    pub(super) generation: u64,
}

/// Whether a claim that can have reached the recipient has more checks to come.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Checks {
    Open,
    Ended(LastCheck),
}

impl Checks {
    fn claim(self, facts: ClaimFacts, sent: Sent) -> StoredClaim {
        match self {
            Self::Open => SubmittingClaim { facts, sent }.into(),
            Self::Ended(last_check) => UncertainClaim {
                facts,
                sent,
                last_check,
            }
            .into(),
        }
    }
}

impl DeliveryContext<'_> {
    /// Checks the claim `delivery` with the bytes that its attempt has left. The claim counts the
    /// bytes of the check before it starts, so a stop gives none of them back. It puts the messages
    /// of the claim in `subject`.
    pub(super) fn check_stored(
        &self,
        delivery: DeliveryId,
        subject: &mut LogSubject,
    ) -> Result<Delivered, DeliveryError> {
        // Only the claim says how many bytes are left.
        let budget = &mut settlement::end_budget(u64::MAX);
        let lock = self.mailbox.lock(budget)?;
        let (head, stored) = self.stored_state(&lock, delivery, budget)?;
        let claim = stored.ok_or(ClaimError::Record(delivery, RecordError::Missing))?;
        *subject = LogSubject::claimed(self.mailbox, claim.facts());
        let (facts, mut sent, checks) = match claim {
            StoredClaim::Submitting(claim) if claim.sent.next_check(self.settings) <= self.now => {
                (claim.facts, claim.sent, Checks::Open)
            },
            StoredClaim::Uncertain(claim) => {
                (claim.facts, claim.sent, Checks::Ended(claim.last_check))
            },
            // No check follows, so no byte of the attempt is necessary.
            claim => {
                drop(lock);
                let budget = &mut settlement::end_budget(0);
                return self.check_claim(claim, head.writer_generation, budget);
            },
        };
        let left = sent
            .read_bytes_left
            .saturating_sub(budget.reads.used())
            .saturating_sub(self.settings.bytes_read);
        let reserve = self.claim_reserve(&facts)?;
        let bodies = reserve.bodies();
        let free = left.saturating_sub(reserve.hard());
        if free <= bodies {
            sent.read_bytes_left = left;
            let ended = match checks {
                Checks::Open => Checks::Ended(LastCheck::NoStop),
                ended @ Checks::Ended(_) => ended,
            };
            let claim = ended.claim(facts, sent);
            claim.save(&lock)?;
            budget
                .reads
                .debit(budget.reads.remaining().saturating_sub(left));
            self.end(&lock, head, &claim, budget)?;
            return Ok(Delivered::Uncertain);
        }
        let receipts = &self.settings.receipts;
        sent.read_bytes_left = left - bodies - receipts.check_bytes.min(free - bodies);
        let claim = checks.claim(facts, sent);
        claim.save(&lock)?;
        drop(lock);
        let budget = &mut Budget {
            reads:    ReadAllowance::new(left),
            deadline: Deadline::after(receipts.check_timeout),
        };
        self.check_claim(claim, head.writer_generation, budget)
    }

    /// Checks a claim that was read at the writer generation `generation`. `budget` has all bytes
    /// that its attempt has left.
    pub(in crate::mailbox) fn check_claim(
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
            StoredClaim::Prepared(_) | StoredClaim::Rejected(_) | StoredClaim::Direct(_) => {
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
        let awaited = Awaited {
            facts,
            sent,
            text,
            generation,
        };
        self.look_for_proof(awaited, budget)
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

    /// Does one receipt check and stores what it found, with the position where the next check
    /// starts. `budget` has all bytes that the attempt has left. The check leaves the bytes for the
    /// store of its result.
    pub(super) fn look_for_proof(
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
        let reserve = self.claim_reserve(&facts)?;
        let found = match text {
            // A text that is not the submitted one is never looked for.
            SubmittedText::Found(text) if Checksum::of(&text) == sent.text_checksum => {
                let expected = sent.route.expected_text(&text);
                let spare = budget.reads.remaining().saturating_sub(reserve.hard());
                let mut check_budget = Budget {
                    reads:    ReadAllowance::new(spare),
                    deadline: budget.deadline,
                };
                let found = super::check_receipt(
                    self.transport,
                    &mut sent.route,
                    &expected,
                    self.settings,
                    &mut check_budget,
                );
                budget.reads.debit(check_budget.reads.used());
                found
            },
            SubmittedText::Lost | SubmittedText::Found(_) => ReceiptCheck::NotFound,
        };

        // The claim counted the bytes of the check before it started.
        let unused = budget
            .reads
            .remaining()
            .saturating_sub(sent.read_bytes_left);
        let used = budget.reads.used();
        budget.deadline = budget.deadline.for_settlement(SETTLEMENT_TIME);
        let lock = self.mailbox.lock(budget)?;
        let (head, stored) = self.stored_state(&lock, facts.delivery, budget)?;
        head.require_generation(generation)?;
        let state_bytes = budget.reads.used() - used;
        let (stored, checks) = match stored {
            Some(StoredClaim::Submitting(claim)) if claim.facts == facts => {
                (claim.sent, Checks::Open)
            },
            Some(StoredClaim::Uncertain(claim)) if claim.facts == facts => {
                (claim.sent, Checks::Ended(claim.last_check))
            },
            // Another process changed the claim during the check.
            stored => return self.answer(&lock, head, stored, budget),
        };
        // Another process can have stored a later check, which also used bytes.
        let left = stored
            .read_bytes_left
            .saturating_add(unused)
            .saturating_sub(state_bytes);
        budget
            .reads
            .debit(budget.reads.remaining().saturating_sub(left));
        // `ReceiptCheck::Queued` changes nothing here, because an input can leave the queue without
        // an arrival.
        if found == ReceiptCheck::Confirmed {
            let claim = StoredClaim::from(ConfirmedClaim { facts });
            claim.save(&lock)?;
            return self.answer(&lock, head, Some(claim), budget);
        }
        if sent.route == first_route {
            // Another process can have stored a later position.
            sent.route = stored.route;
        }
        let offsets = &self.settings.receipts.check_offsets;
        let elapsed = self.now.since(sent.submitted_at);
        let passed = offsets.iter().filter(|offset| **offset <= elapsed).count();
        sent.checks_done = passed
            .max(sent.checks_done.saturating_add(1))
            .max(stored.checks_done);
        sent.read_bytes_left = left;
        let next_check_fits = left.saturating_sub(reserve.hard()) > reserve.start();
        if checks == Checks::Open && sent.checks_done < offsets.len() && next_check_fits {
            Checks::Open.claim(facts, sent).save(&lock)?;
            return Ok(Delivered::Submitted);
        }
        let last_check = match found {
            ReceiptCheck::Stopped(reason) | ReceiptCheck::QueuedThenStopped(reason) => {
                LastCheck::Stopped(Cause::new(reason))
            },
            ReceiptCheck::Confirmed | ReceiptCheck::Queued | ReceiptCheck::NotFound => {
                LastCheck::NoStop
            },
        };
        let claim = Checks::Ended(last_check).claim(facts, sent);
        claim.save(&lock)?;
        self.end(&lock, head, &claim, budget)?;
        Ok(Delivered::Uncertain)
    }

    /// Ends a claim that was confirmed, if its file still says so.
    fn finish(
        &self,
        delivery: DeliveryId,
        generation: u64,
        budget: &mut Budget,
    ) -> Result<Delivered, DeliveryError> {
        budget.deadline = budget.deadline.for_settlement(SETTLEMENT_TIME);
        let lock = self.mailbox.lock(budget)?;
        let (head, stored) = self.stored_state(&lock, delivery, budget)?;
        head.require_generation(generation)?;
        self.answer(&lock, head, stored, budget)
    }
}
