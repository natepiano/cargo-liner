//! The restart of a failed delivery.

use std::time::Duration;

use super::Refusal;
use super::ReviewError;
use crate::budget::Budget;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::mailbox::Mailbox;
use crate::mailbox::arming::PreparedWake;
use crate::mailbox::claim::ClaimContent;
use crate::mailbox::claim::ClaimFacts;
use crate::mailbox::claim::NextAttempt;
use crate::mailbox::claim::RejectedClaim;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::schedule::DeliveryCondition;
use crate::mailbox::schedule::ScheduleHead;
use crate::mailbox::schedule::WriterState;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::Terms;
use crate::message::Timestamp;
use crate::wake::timer::Timers;

/// Check before the timer search and again under the lock before the restart.
pub(super) fn require_taking(mailbox: &Mailbox, budget: &mut Budget) -> Result<(), ReviewError> {
    let head = ScheduleHead::read(&mailbox.folder, budget)?;
    if WriterState::of(head.writer_generation) == WriterState::Stopped {
        return Err(Refusal::Stopped.into());
    }
    Ok(())
}

/// Gives the messages of `delivery`, which was rejected after its last attempt, to a new delivery
/// with a first attempt, and gives these messages. The next pass makes the new delivery. Their
/// `failed` receipts stay until a later end replaces them.
pub(super) fn restart(
    mailbox: &Mailbox,
    delivery: DeliveryId,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Vec<MessageId>, ReviewError> {
    let (messages, wake) = {
        let lock = mailbox.lock(budget)?;
        require_taking(mailbox, budget)?;
        let facts = failed_facts(delivery, super::read_claim(mailbox, delivery, budget)?)?;
        let terms = Terms {
            settings,
            now,
            // The next pass uses the quiet period of the recipient.
            quiet: Duration::ZERO,
        };
        let mut books = Books::open(mailbox, &lock, terms, budget)?;
        let failed = DeliveryCondition::Failed { delivery };
        if !books.schedule.has_notice(failed) {
            // The recovery of the next pass stores the end of this claim first.
            return Err(Refusal::NotOver(delivery).into());
        }
        let released = books.release(&facts);
        books.forget_failure(failed, released);
        let wake = PreparedWake::store_in(&mut books.schedule, mailbox, now, settings)?;
        books.commit(budget)?;
        (facts.messages, wake)
    };
    wake.start(mailbox, timers, settings, budget)
        .map_err(ReviewError::Wake)?;
    Ok(messages)
}

/// The facts of a claim that no attempt follows and that the recipient does not have.
fn failed_facts(delivery: DeliveryId, content: ClaimContent) -> Result<ClaimFacts, Refusal> {
    let ClaimContent::Readable(claim) = content else {
        return Err(Refusal::Unproved(delivery));
    };
    match *claim {
        StoredClaim::Rejected(RejectedClaim {
            facts,
            next_attempt: NextAttempt::Never,
            ..
        }) => Ok(facts),
        StoredClaim::Uncertain(_) => Err(Refusal::Unproved(delivery)),
        StoredClaim::Direct(_) => Err(Refusal::Direct(delivery)),
        StoredClaim::Prepared(_)
        | StoredClaim::Submitting(_)
        | StoredClaim::Rejected(_)
        | StoredClaim::Confirmed(_) => Err(Refusal::NotOver(delivery)),
    }
}
