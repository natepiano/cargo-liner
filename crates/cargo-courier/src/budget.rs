//! The read allowance and the deadline of one attempt.

use std::time::Duration;
use std::time::Instant;

use serde::Deserialize;
use serde::Serialize;

use crate::config::Settings;
use crate::constants::LONGEST_DEADLINE;
use crate::constants::SHUTDOWN_HEADROOM;

/// What one attempt can still use.
#[derive(Debug)]
pub(crate) struct Budget {
    pub(crate) reads:    ReadAllowance,
    pub(crate) deadline: Deadline,
}

impl Budget {
    /// The budget of one attempt. Each process reads the settings files before its attempt, so
    /// `Settings::bytes_read` counts in the allowance of `limits`.
    pub(crate) fn for_attempt(settings: &Settings, limits: RemainingBudget) -> Self {
        let limit = limits.read_bytes;
        Self {
            reads:    ReadAllowance {
                limit,
                remaining: limit.saturating_sub(settings.bytes_read),
            },
            deadline: Deadline::after(Duration::from_millis(limits.milliseconds)),
        }
    }

    /// Gives `work` at most `bytes` and `time` of this budget, and debits what it reads.
    pub(crate) fn with_part<T>(
        &mut self,
        bytes: u64,
        time: Duration,
        work: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let mut part = Self {
            reads:    ReadAllowance::new(self.reads.remaining().min(bytes)),
            deadline: self.deadline.within(time),
        };
        let result = work(&mut part);
        self.reads.debit(part.reads.used());
        result
    }
}

/// The bytes that one attempt can read. Each read reserves its bytes first.
#[derive(Debug)]
pub(crate) struct ReadAllowance {
    limit:     u64,
    remaining: u64,
}

impl ReadAllowance {
    pub(crate) const fn new(bytes: u64) -> Self {
        Self {
            limit:     bytes,
            remaining: bytes,
        }
    }

    /// Debits `bytes` before a read.
    pub(crate) fn reserve(&mut self, bytes: u64) -> Result<Reservation, AllowanceError> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or(AllowanceError::Exhausted {
                requested: bytes,
                remaining: self.remaining,
            })?;
        Ok(Reservation(bytes))
    }

    /// Returns the part of the reservation that the read did not use.
    pub(crate) fn settle(&mut self, reservation: Reservation, used: u64) {
        let unused = u64::from(reservation).saturating_sub(used);
        self.remaining = self.remaining.saturating_add(unused).min(self.limit);
    }

    /// Debits `bytes` that another process read for this attempt.
    pub(crate) const fn debit(&mut self, bytes: u64) {
        self.remaining = self.remaining.saturating_sub(bytes);
    }

    pub(crate) const fn remaining(&self) -> u64 { self.remaining }

    pub(crate) const fn used(&self) -> u64 { self.limit - self.remaining }
}

/// Bytes that `ReadAllowance::reserve` debited. `ReadAllowance::settle` consumes them.
#[derive(Debug)]
#[must_use = "settle the reservation after the read"]
pub(crate) struct Reservation(u64);

impl From<Reservation> for u64 {
    fn from(reservation: Reservation) -> Self { reservation.0 }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AllowanceError {
    #[error("the read needs {requested} bytes and {remaining} bytes are left")]
    Exhausted { requested: u64, remaining: u64 },
}

/// The latest end of the work that stores the result of an attempt after its deadline.
#[derive(Clone, Copy, Debug)]
enum SettlementEnd {
    /// Each such work has its complete time.
    Open,
    /// The caller of the command waits, so all such work ends at this time.
    At(Instant),
}

/// The monotonic end time of an attempt.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deadline {
    end:            Instant,
    settlement_end: SettlementEnd,
}

impl Deadline {
    pub(crate) fn after(limit: Duration) -> Self {
        Self {
            end:            Instant::now() + limit.min(LONGEST_DEADLINE),
            settlement_end: SettlementEnd::Open,
        }
    }

    /// The same deadline. All settlements after it end at most `limit` later.
    pub(crate) fn settled_within(self, limit: Duration) -> Self {
        Self {
            settlement_end: SettlementEnd::At(self.end + limit),
            ..self
        }
    }

    /// The deadline of a settlement with the time `limit` from now. It can be later than this
    /// deadline, and never later than the end of `settled_within`.
    pub(crate) fn for_settlement(self, limit: Duration) -> Self {
        let end = Self::after(limit).end;
        Self {
            end: match self.settlement_end {
                SettlementEnd::Open => end,
                SettlementEnd::At(latest) => end.min(latest),
            },
            ..self
        }
    }

    /// The deadline of the work after the result of the attempt. It ends `time` after now, or
    /// `time` after this deadline when that is earlier. No settlement of this work ends later.
    pub(crate) fn after_result(self, time: Duration) -> Self {
        let end = self.within(Duration::ZERO).end + time;
        Self {
            end,
            settlement_end: SettlementEnd::At(end),
        }
    }

    /// The time left without `SHUTDOWN_HEADROOM`.
    pub(crate) fn remaining(&self) -> Result<Duration, DeadlineError> {
        self.end
            .saturating_duration_since(Instant::now())
            .checked_sub(SHUTDOWN_HEADROOM)
            .filter(|remaining| !remaining.is_zero())
            .ok_or(DeadlineError::Passed)
    }

    /// A deadline after `limit` that is never later than this one.
    pub(crate) fn within(&self, limit: Duration) -> Self {
        Self {
            end: self.end.min(Self::after(limit).end),
            ..*self
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum DeadlineError {
    #[error("the deadline passed")]
    Passed,
}

/// The form of a `Budget` that a claim, a child process and a remote request carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemainingBudget {
    read_bytes:   u64,
    milliseconds: u64,
}

impl RemainingBudget {
    pub(crate) fn new(read_bytes: u64, time: Duration) -> Self {
        Self {
            read_bytes,
            milliseconds: u64::try_from(time.as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// The smaller value of each limit.
    pub(crate) fn within(self, limits: Self) -> Self {
        Self {
            read_bytes:   self.read_bytes.min(limits.read_bytes),
            milliseconds: self.milliseconds.min(limits.milliseconds),
        }
    }
}

impl From<&Budget> for RemainingBudget {
    fn from(budget: &Budget) -> Self {
        Self::new(
            budget.reads.remaining(),
            budget.deadline.remaining().unwrap_or(Duration::ZERO),
        )
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) mod tests {
    use std::time::Duration;
    use std::time::Instant;

    use tempfile::TempDir;

    use super::AllowanceError;
    use super::Budget;
    use super::Deadline;
    use super::DeadlineError;
    use super::ReadAllowance;
    use super::RemainingBudget;
    use crate::config::Settings;
    use crate::constants::SHUTDOWN_HEADROOM;

    /// A budget that no test uses up.
    pub(crate) fn ample() -> Budget {
        Budget {
            reads:    ReadAllowance::new(u64::MAX),
            deadline: Deadline::after(Duration::from_secs(60)),
        }
    }

    /// The end of a deadline, so that a test can compare it with no measured time.
    pub(crate) const fn end(deadline: Deadline) -> Instant { deadline.end }

    #[test]
    fn a_reservation_returns_its_unused_bytes() {
        let mut reads = ReadAllowance::new(100);
        let reservation = reads.reserve(80).unwrap();
        assert_eq!(reads.remaining(), 20);
        assert_eq!(
            reads.reserve(21).unwrap_err(),
            AllowanceError::Exhausted {
                requested: 21,
                remaining: 20,
            }
        );
        assert_eq!(reads.remaining(), 20);

        reads.settle(reservation, 30);
        assert_eq!((reads.remaining(), reads.used()), (70, 30));

        reads.debit(20);
        assert_eq!(reads.used(), 50);
        reads.debit(u64::MAX);
        assert_eq!((reads.remaining(), reads.used()), (0, 100));
    }

    #[test]
    fn a_part_has_its_own_limits_and_the_budget_pays_for_it() {
        let mut budget = ample();
        budget.reads = ReadAllowance::new(100);
        let end = budget.deadline.end;
        let part = budget.with_part(30, Duration::ZERO, |part| {
            part.reads.debit(20);
            (part.reads.remaining(), part.deadline.remaining())
        });
        assert_eq!(part, (10, Err(DeadlineError::Passed)));
        assert_eq!((budget.reads.remaining(), budget.deadline.end), (80, end));
        assert_eq!(
            budget.with_part(200, Duration::MAX, |part| part.reads.remaining()),
            80
        );
    }

    #[test]
    fn a_child_deadline_never_extends_its_parent() {
        let limit = Duration::from_secs(10);
        let parent = Deadline::after(limit);
        assert_eq!(parent.within(Duration::MAX).end, parent.end);
        assert!(parent.within(Duration::from_secs(1)).end < parent.end);
        assert!(parent.remaining().unwrap() + SHUTDOWN_HEADROOM <= limit);
    }

    #[test]
    fn all_settlements_of_one_deadline_have_one_end() {
        let time = Duration::from_secs(5);
        let passed = Deadline::after(Duration::ZERO);
        assert!(passed.for_settlement(time).end >= passed.end + time);

        let limit = Duration::from_secs(3);
        let limited = passed.settled_within(limit);
        assert_eq!(limited.end, passed.end);
        let first = limited.for_settlement(time);
        assert_eq!(first.end, passed.end + limit);
        assert_eq!(first.for_settlement(time).end, first.end);
        assert_eq!(
            first.within(Duration::ZERO).for_settlement(time).end,
            first.end
        );
        assert!(limited.for_settlement(Duration::from_secs(1)).end < first.end);
    }

    #[test]
    fn the_headroom_is_not_available() {
        let deadline = Deadline::after(SHUTDOWN_HEADROOM);
        assert_eq!(deadline.remaining(), Err(DeadlineError::Passed));
    }

    #[test]
    fn an_attempt_debits_the_settings_bytes_and_never_grows() {
        let folder = TempDir::new().unwrap();
        let mut settings = Settings::load(folder.path());
        settings.bytes_read = 3;
        let time = Duration::from_secs(5);
        let first = Budget::for_attempt(&settings, RemainingBudget::new(10, time));
        assert_eq!((first.reads.remaining(), first.reads.used()), (7, 3));

        let carried = RemainingBudget::from(&first);
        assert_eq!(carried.read_bytes, 7);
        assert_ne!(carried.milliseconds, 0);
        assert!(Duration::from_millis(carried.milliseconds) + SHUTDOWN_HEADROOM <= time);
        let next = Budget::for_attempt(&settings, carried);
        assert_eq!(next.reads.remaining(), 4);

        settings.bytes_read = 11;
        assert_eq!(Budget::for_attempt(&settings, carried).reads.remaining(), 0);
    }
}
