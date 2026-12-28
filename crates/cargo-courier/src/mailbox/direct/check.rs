//! One later check of a direct message, and the end of its record.

use std::time::Duration;

use super::DirectClaim;
use super::DirectMail;
use super::DirectResult;
use super::DirectStage;
use super::QueueRow;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::identity::DeliveryId;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::claim::Cause;
use crate::mailbox::claim::ClaimError;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::delivery;
use crate::mailbox::notices::MailOrigin;
use crate::mailbox::notices::NoticedMail;
use crate::mailbox::record::RecordError;
use crate::mailbox::settlement;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::Terms;
use crate::message::Timestamp;
use crate::process::Liveness;
use crate::transport::FindRoute;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::StopReason;

/// What the checks of direct mail use.
pub(crate) struct DirectContext<'a> {
    pub(crate) mailbox:    &'a Mailbox,
    pub(crate) find_route: &'a FindRoute<'a>,
    pub(crate) terms:      Terms<'a>,
}

/// What one check of a direct message did.
#[derive(Debug)]
pub(crate) enum DirectCheck {
    Blocked,
    /// The time of the record did not come, or another process has the record.
    Waits,
    /// The record has its next position, or the proof ended it.
    Moved,
    /// No check follows, and the record waits for this notice.
    Ended(Box<DirectNotice>),
}

/// The notice that a direct message needs after its last check.
#[derive(Debug)]
pub(crate) struct DirectNotice {
    /// The record at the last check. Only this record ends after the notice.
    claim:                   DirectClaim,
    pub(crate) mail:         NoticedMail,
    pub(crate) result:       DirectResult,
    pub(crate) submitted_at: Timestamp,
    pub(crate) checked_at:   Timestamp,
}

impl DirectNotice {
    fn new(claim: DirectClaim, result: DirectResult, checked_at: Timestamp) -> Self {
        let DirectMail {
            sender,
            to,
            reply_route,
        } = claim.direct.mail.clone();
        Self {
            mail: NoticedMail {
                // A claim has at least one message.
                id:     claim.facts.messages[0],
                origin: MailOrigin::Known {
                    sender,
                    to,
                    reply_route,
                },
            },
            result,
            submitted_at: claim.sent.submitted_at,
            checked_at,
            claim,
        }
    }
}

/// What the record says about its next check.
enum Start {
    Blocked,
    Waits,
    Notice(Box<DirectNotice>),
    Look(Box<Look>),
}

/// A check whose bytes the stored record counts already.
struct Look {
    check_time:     Duration,
    claim:          DirectClaim,
    /// The bytes that this check can read.
    bytes:          u64,
    checks_done:    usize,
    check_position: CheckPosition,
}

#[derive(Clone, Copy)]
enum CheckPosition {
    Earlier,
    Last,
}

/// What the look at the recipient gave.
struct Seen {
    route:      ProvenRoute,
    receipt:    Receipt,
    process:    RecipientProcess,
    bytes_used: u64,
}

enum Receipt {
    Checked(ReceiptCheck),
    /// No check ran, for this cause.
    NotChecked(Cause),
}

/// The process that had the conversation at the submission.
enum RecipientProcess {
    Runs,
    Ended,
    Unknown(Cause),
    /// The Codex queue keeps the message after the process ends.
    NotUsed,
    /// A later check follows, and only the last one reads the state of the process.
    NotRead,
}

impl DirectContext<'_> {
    /// Does the due check of the record `delivery`. The record counts the bytes of the check before
    /// it starts, so a stop gives none of them back.
    pub(crate) fn check(&self, delivery: DeliveryId) -> Result<DirectCheck, MailboxError> {
        match self.start(delivery)? {
            Start::Blocked => Ok(DirectCheck::Blocked),
            Start::Waits => Ok(DirectCheck::Waits),
            Start::Notice(notice) => Ok(DirectCheck::Ended(notice)),
            Start::Look(look) => {
                let seen = self.look(&look);
                self.settle(*look, seen)
            },
        }
    }

    /// Ends the record after its notice. A record that another process changed stays.
    pub(crate) fn end(&self, notice: &DirectNotice) -> Result<(), MailboxError> {
        let budget = &mut settlement::budget(self.terms.settings);
        let lock = self.mailbox.lock(budget)?;
        let delivery = notice.claim.facts.delivery;
        if self.stored(delivery, budget)?.as_ref() == Some(&notice.claim) {
            Books::open(self.mailbox, &lock, self.terms, budget)?.end_direct(delivery, budget)?;
        }
        Ok(())
    }

    fn start(&self, delivery: DeliveryId) -> Result<Start, MailboxError> {
        let Terms { settings, now, .. } = self.terms;
        // Only the record says how many bytes are left.
        let budget = &mut settlement::end_budget(u64::MAX);
        let lock = self.mailbox.lock(budget)?;
        let Some(mut claim) = self.stored(delivery, budget)? else {
            return Ok(Start::Waits);
        };
        if let DirectStage::Ended { result, checked_at } = claim.direct.stage.clone() {
            let notice = DirectNotice::new(claim, result, checked_at);
            return Ok(Start::Notice(Box::new(notice)));
        }
        if claim.sent.next_check(settings) > now {
            return Ok(Start::Waits);
        }
        let Ok(check_time) = settings.waits.fast else {
            return Ok(Start::Blocked);
        };
        let left = claim
            .sent
            .read_bytes_left
            .saturating_sub(budget.reads.used())
            .saturating_sub(settings.bytes_read);
        let bytes = settings.receipts.check_bytes.min(left);
        let ages = &settings.receipts.check_ages;
        let elapsed = now.since(claim.sent.submitted_at);
        let passed = ages.iter().filter(|age| **age <= elapsed).count();
        let checks_done = passed.max(claim.sent.checks_done.saturating_add(1));
        // A check with no bytes finds nothing, and no later check has more.
        let check_position = if bytes == 0 || checks_done >= ages.len() {
            CheckPosition::Last
        } else {
            CheckPosition::Earlier
        };
        claim.sent.read_bytes_left = left - bytes;
        StoredClaim::from(claim.clone()).save(&lock)?;
        Ok(Start::Look(Box::new(Look {
            check_time,
            claim,
            bytes,
            checks_done,
            check_position,
        })))
    }

    /// Reads the state of the process first and its transcript second, so the transcript has all
    /// that a process wrote before its end.
    fn look(&self, look: &Look) -> Seen {
        let Look {
            claim,
            bytes,
            check_position,
            ..
        } = look;
        let settings = self.terms.settings;
        let mut route = claim.sent.route.clone();
        let budget = &mut Budget {
            reads:    ReadAllowance::new(*bytes),
            deadline: Deadline::after(look.check_time),
        };
        let process = match check_position {
            CheckPosition::Earlier => RecipientProcess::NotRead,
            CheckPosition::Last => RecipientProcess::of(&route, budget),
        };
        let receipt = if budget.reads.remaining() == 0 {
            Receipt::NotChecked(Cause::new(StopReason::Allowance))
        } else {
            match (self.find_route)(claim.sent.family(), settings) {
                Ok(transport) => Receipt::Checked(delivery::check_receipt(
                    transport.as_ref(),
                    &mut route,
                    &claim.direct.expected_text,
                    look.check_time,
                    settings,
                    budget,
                )),
                Err(error) => Receipt::NotChecked(Cause::new(error)),
            }
        };
        Seen {
            route,
            receipt,
            process,
            bytes_used: budget.reads.used(),
        }
    }

    /// Stores what the look gave. A record that another process changed during the look stays.
    fn settle(&self, started: Look, seen: Seen) -> Result<DirectCheck, MailboxError> {
        let Look {
            mut claim,
            bytes,
            checks_done,
            ..
        } = started;
        let budget = &mut settlement::budget(self.terms.settings);
        let lock = self.mailbox.lock(budget)?;
        let delivery = claim.facts.delivery;
        if self.stored(delivery, budget)?.as_ref() != Some(&claim) {
            return Ok(DirectCheck::Waits);
        }
        let stop = match seen.receipt {
            Receipt::Checked(ReceiptCheck::Confirmed) => {
                Books::open(self.mailbox, &lock, self.terms, budget)?
                    .end_direct(delivery, budget)?;
                return Ok(DirectCheck::Moved);
            },
            Receipt::Checked(ReceiptCheck::Queued) => {
                claim.direct.queue_row = QueueRow::Seen;
                None
            },
            Receipt::Checked(ReceiptCheck::QueuedThenStopped(reason)) => {
                claim.direct.queue_row = QueueRow::Seen;
                Some(Cause::new(reason))
            },
            Receipt::Checked(ReceiptCheck::Stopped(reason)) => Some(Cause::new(reason)),
            Receipt::Checked(ReceiptCheck::NotFound) => None,
            Receipt::NotChecked(cause) => Some(cause),
        };
        claim.sent.route = seen.route;
        claim.sent.checks_done = checks_done;
        claim.sent.read_bytes_left = claim
            .sent
            .read_bytes_left
            .saturating_add(bytes.saturating_sub(seen.bytes_used))
            .saturating_sub(budget.reads.used());
        let result = match (stop, seen.process, claim.direct.queue_row) {
            (_, RecipientProcess::NotRead, _) => {
                StoredClaim::from(claim).save(&lock)?;
                return Ok(DirectCheck::Moved);
            },
            (Some(cause), ..) | (None, RecipientProcess::Unknown(cause), _) => {
                DirectResult::CheckStopped(cause)
            },
            (None, RecipientProcess::NotUsed, QueueRow::Seen) => DirectResult::KeptInCodexQueue,
            (None, RecipientProcess::NotUsed, QueueRow::NotSeen) => DirectResult::CodexQueueUnknown,
            (None, RecipientProcess::Ended, _) => DirectResult::ProcessEnded,
            (None, RecipientProcess::Runs, QueueRow::Seen) => DirectResult::Queued,
            (None, RecipientProcess::Runs, QueueRow::NotSeen) => DirectResult::NoRecord,
        };
        let checked_at = self.terms.now;
        claim.direct.stage = DirectStage::Ended {
            result: result.clone(),
            checked_at,
        };
        StoredClaim::from(claim.clone()).save(&lock)?;
        let notice = DirectNotice::new(claim, result, checked_at);
        Ok(DirectCheck::Ended(Box::new(notice)))
    }

    /// The record `delivery`, or `None` when it ended.
    fn stored(
        &self,
        delivery: DeliveryId,
        budget: &mut Budget,
    ) -> Result<Option<DirectClaim>, MailboxError> {
        match StoredClaim::read(self.mailbox, delivery, budget) {
            Ok(StoredClaim::Direct(claim)) => Ok(Some(*claim)),
            Ok(_) | Err(ClaimError::Record(_, RecordError::Missing)) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

impl RecipientProcess {
    fn of(route: &ProvenRoute, budget: &mut Budget) -> Self {
        let Some(process) = route.process() else {
            return Self::NotUsed;
        };
        match process.liveness(budget) {
            Ok(Liveness::Alive) => Self::Runs,
            Ok(Liveness::Gone | Liveness::Replaced) => Self::Ended,
            Err(error) => Self::Unknown(Cause::new(error)),
        }
    }
}
