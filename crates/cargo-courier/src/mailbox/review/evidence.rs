//! The end of a delivery that native evidence of its owner proves.

use std::path::Path;
use std::time::Duration;

use super::Refusal;
use super::ReviewError;
use crate::address::Address;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::mailbox::Mailbox;
use crate::mailbox::claim::ClaimContent;
use crate::mailbox::claim::ClaimFacts;
use crate::mailbox::claim::ConfirmedClaim;
use crate::mailbox::claim::NextAttempt;
use crate::mailbox::claim::RejectedClaim;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::constants::MESSAGE_LIMITS;
use crate::mailbox::delivery;
use crate::mailbox::delivery::IndexBuild;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::pending;
use crate::mailbox::receipts;
use crate::mailbox::receipts::ReceiptResult;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::Terms;
use crate::message::Timestamp;
use crate::outcome::Outcome;
use crate::routing::CurrentDestination;
use crate::support::regular_file;
use crate::transport::Destination;

/// A delivery that can have reached the recipient.
enum Unproved {
    /// The content of its file gives no claim, so its messages come from the index.
    Damaged(Vec<MessageId>),
    Uncertain(ClaimFacts),
}

impl Unproved {
    fn messages(&self) -> &[MessageId] {
        match self {
            Self::Damaged(messages) => messages,
            Self::Uncertain(facts) => &facts.messages,
        }
    }
}

/// Ends `delivery` as confirmed when `evidence` proves that the recipient read its messages, and
/// gives these messages. Without proof it changes no file.
pub(super) fn close(
    mailbox: &Mailbox,
    delivery: DeliveryId,
    evidence: &Path,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Vec<MessageId>, ReviewError> {
    let record = read_evidence(evidence, settings, budget).map_err(Refusal::Evidence)?;
    // A read of the recipient can build the staff index, so it comes before the lock.
    let conversation = conversation(mailbox, delivery, settings, budget)?;
    let lock = mailbox.lock(budget)?;
    let terms = Terms {
        settings,
        now: Timestamp::now(),
        // The end of a claim does not use the quiet period.
        quiet: Duration::ZERO,
    };
    let mut books = Books::open(mailbox, &lock, terms, budget)?;
    // Another process can have changed the claim before the lock.
    let unproved = match super::read_claim(mailbox, delivery, budget)? {
        ClaimContent::Damaged => Unproved::Damaged(
            books
                .index
                .claimed(delivery)
                .map(|entry| entry.id)
                .collect(),
        ),
        ClaimContent::Readable(claim) => Unproved::Uncertain(uncertain_facts(delivery, *claim)?),
    };
    let messages = unproved.messages().to_vec();
    if messages.is_empty() {
        return Err(Refusal::NoMessages(delivery).into());
    }
    // An earlier call can have had the proof and stopped after it removed a body.
    if !has_receipts(&books, delivery, &messages, budget)? {
        let text = submitted_text(mailbox, delivery, &messages, settings, budget)?;
        if !conversation.proves_read(&record, &text) {
            return Err(Refusal::NoProof.into());
        }
    }
    if let Unproved::Uncertain(facts) = unproved {
        // After a stop, the recovery finishes a confirmed claim.
        StoredClaim::from(ConfirmedClaim { facts }).save(&lock)?;
    }
    let pages = &mut receipts::claim_budget(messages.len(), budget.deadline);
    books.complete(delivery, &messages, pages)?;
    books.commit(budget)?;
    Ok(messages)
}

/// Reads one native record. It has the limit of a receipt check.
fn read_evidence(
    evidence: &Path,
    settings: &Settings,
    budget: &Budget,
) -> Result<Vec<u8>, ReadError> {
    let limit = settings.receipts.check_bytes;
    let budget = &mut Budget {
        // The read needs one more byte to find the end of the file.
        reads:    ReadAllowance::new(limit.saturating_add(1)),
        deadline: budget.deadline,
    };
    let file = regular_file::open(evidence)?;
    bounded::read_capped(file, usize::try_from(limit).unwrap_or(usize::MAX), budget)
}

/// The conversation that must have the messages of `delivery`. A damaged claim names none, so it is
/// the current one of the recipient.
fn conversation(
    mailbox: &Mailbox,
    delivery: DeliveryId,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Destination, ReviewError> {
    if let ClaimContent::Readable(claim) = super::read_claim(mailbox, delivery, budget)? {
        return Ok(uncertain_facts(delivery, *claim)?.destination);
    }
    let address = Address::from(&mailbox.id);
    match RecipientFacts::read(&address, IndexBuild::Allowed, settings, budget) {
        Ok(RecipientFacts {
            destination: CurrentDestination::Known(destination),
            ..
        }) => Ok(destination),
        Ok(_) => Err(Refusal::NoConversation.into()),
        Err(error) if error.outcome() == Outcome::Refused => Err(Refusal::Recipient(error).into()),
        Err(error) => Err(ReviewError::Recipient(error)),
    }
}

/// The facts of a claim whose checks ended with no proof.
fn uncertain_facts(delivery: DeliveryId, claim: StoredClaim) -> Result<ClaimFacts, Refusal> {
    match claim {
        StoredClaim::Uncertain(claim) => Ok(claim.facts),
        StoredClaim::Direct(_) => Err(Refusal::Direct(delivery)),
        StoredClaim::Rejected(RejectedClaim {
            next_attempt: NextAttempt::Never,
            ..
        }) => Err(Refusal::Failed(delivery)),
        StoredClaim::Prepared(_)
        | StoredClaim::Submitting(_)
        | StoredClaim::Rejected(_)
        | StoredClaim::Confirmed(_) => Err(Refusal::NotOver(delivery)),
    }
}

/// Whether each of `messages` has the receipt of a confirmed `delivery`.
fn has_receipts(
    books: &Books<'_>,
    delivery: DeliveryId,
    messages: &[MessageId],
    budget: &Budget,
) -> Result<bool, ReviewError> {
    // The search of one message can read the page of each priority.
    let pages = &mut receipts::claim_budget(2 * messages.len(), budget.deadline);
    for id in messages {
        let receipt = receipts::find(
            books.lock.folder(),
            *id,
            books.schedule.receipt_pages,
            pages,
        )?;
        if !receipt.is_some_and(|receipt| {
            receipt.delivery == delivery && receipt.result == ReceiptResult::Confirmed
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The text that `delivery` submitted. The files of `messages` give it again.
fn submitted_text(
    mailbox: &Mailbox,
    delivery: DeliveryId,
    messages: &[MessageId],
    settings: &Settings,
    budget: &Budget,
) -> Result<String, Refusal> {
    let bodies = messages.len() * (MESSAGE_LIMITS.bytes + 1);
    let budget = &mut Budget {
        reads:    ReadAllowance::new(bodies as u64),
        deadline: budget.deadline,
    };
    let stored = pending::read_all(&mailbox.folder, messages, budget)
        .map_err(|error| Refusal::Text(error.cause_text()))?;
    Ok(delivery::submission_text(&stored, delivery, &settings.zone))
}
