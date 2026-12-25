//! The check for the proof of a submission.

use std::time::Duration;

use super::Delivered;
use super::DeliveryContext;
use super::DeliveryError;
use crate::budget::Budget;
use crate::budget::RemainingBudget;
use crate::identity::DeliveryId;
use crate::mailbox::claim::ClaimError;
use crate::mailbox::claim::ClaimFacts;
use crate::mailbox::claim::ConfirmedClaim;
use crate::mailbox::claim::Sent;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::claim::SubmittingClaim;
use crate::mailbox::claim::UncertainClaim;
use crate::mailbox::pending;
use crate::mailbox::pending::PendingError;
use crate::mailbox::settlement;
use crate::message::StoredMessage;
use crate::transport::ReceiptCheck;
use crate::transport::Submission;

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

impl DeliveryContext<'_> {
    /// Checks a claim that was read without the lock, after the writer generation `generation`.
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

    /// Does one receipt check inside `budget` and stores what it found, with the position where the
    /// next check starts.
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
        let found = match text {
            SubmittedText::Lost => ReceiptCheck::NotFound,
            SubmittedText::Found(text) => {
                let submission = Submission {
                    delivery: facts.delivery,
                    text,
                    checksum: sent.text_checksum.clone(),
                };
                super::check_receipt(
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
            stored => return super::answer(books, stored, budget),
        };
        // `ReceiptCheck::Queued` changes nothing here, because an input can leave the queue without
        // an arrival.
        if found == ReceiptCheck::Confirmed {
            return super::answer(books, Some(ConfirmedClaim { facts }.into()), budget);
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
        super::answer(books, stored, budget)
    }
}
