//! The record limits and cursor rules for each receipt check.

use super::ReceiptCheck;
use super::StopReason;
use super::constants::ALLOWANCE_BESIDE_RECORD;
use crate::bounded::file_tail;
use crate::bounded::file_tail::Cursor;
use crate::bounded::file_tail::RecordLimits;
use crate::bounded::file_tail::TailStop;
use crate::bounded::file_tail::Visit;
use crate::budget::Budget;

/// What one record shows about an input.
pub(super) enum Trace {
    Read,
    Queued,
    Absent,
}

/// Moves the cursor past unrelated records and queue entries. The cursor stays before a proof.
/// `smallest_check` must cover the largest possible record for this input and the extra bytes of
/// the read. Only a check with that allowance can skip an oversized record. A smaller check keeps
/// the cursor before that record. A stop after a queue entry gives `QueuedThenStopped`.
pub(super) fn check(
    cursor: &mut Cursor,
    smallest_check: u64,
    budget: &mut Budget,
    trace: impl Fn(&[u8]) -> Trace,
) -> ReceiptCheck {
    let readable = budget.reads.remaining();
    let record_bytes = smallest_check
        .min(readable)
        .saturating_sub(ALLOWANCE_BESIDE_RECORD);
    let limits = RecordLimits {
        record_bytes: usize::try_from(record_bytes).unwrap_or(usize::MAX),
    };
    let mut found = ReceiptCheck::NotFound;
    loop {
        let result = file_tail::read_records(cursor, limits, budget, |record| {
            match trace(record) {
                Trace::Read => {
                    found = ReceiptCheck::Confirmed;
                    return Visit::Stop;
                },
                Trace::Queued => found = ReceiptCheck::Queued,
                Trace::Absent => {},
            }
            Visit::Continue
        });
        let reason = match result {
            Ok(_) if found == ReceiptCheck::Confirmed => return found,
            Ok(next) => {
                *cursor = next;
                return found;
            },
            // The record is too large for the input, so the input can only be after it.
            Err(TailStop::OversizedRecord(next)) if readable >= smallest_check => {
                *cursor = next;
                continue;
            },
            Err(TailStop::Allowance(next)) => {
                *cursor = next;
                StopReason::Allowance
            },
            Err(TailStop::Deadline(next)) => {
                *cursor = next;
                StopReason::Deadline
            },
            // The record can be the input. The cursor stays before it for a check that can read it.
            Err(TailStop::OversizedRecord(_)) => StopReason::OversizedRecord,
            Err(TailStop::Replaced) => StopReason::Replaced,
            Err(TailStop::Truncated) => StopReason::Truncated,
            Err(TailStop::PositionLost) => StopReason::PositionLost,
            Err(TailStop::Compressed) => StopReason::Compressed,
            Err(TailStop::Io(_)) => StopReason::Unreadable,
        };
        return stopped(found, reason);
    }
}

/// The answer of a check that found `found` and then stopped for `reason`.
pub(super) const fn stopped(found: ReceiptCheck, reason: StopReason) -> ReceiptCheck {
    match found {
        ReceiptCheck::Queued => ReceiptCheck::QueuedThenStopped(reason),
        _ => ReceiptCheck::Stopped(reason),
    }
}
