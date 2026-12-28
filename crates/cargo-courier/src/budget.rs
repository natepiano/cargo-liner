//! The read allowance and the deadline of one attempt.

#[cfg(all(debug_assertions, not(test)))]
use std::env;
#[cfg(test)]
use std::sync::Mutex;
#[cfg(test)]
use std::sync::PoisonError;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::Ordering;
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

#[cfg(all(debug_assertions, not(test)))]
pub(crate) enum TestClock {
    Machine,
    /// Only the commands of a measurement use the still clock.
    Measure,
    Still,
    StillWithoutFlush,
}

#[cfg(all(debug_assertions, not(test)))]
impl TestClock {
    pub(crate) fn selected() -> Self {
        match env::var("COURIER_TEST_CLOCK").as_deref() {
            Ok("measure") => Self::Measure,
            Ok("still") => Self::Still,
            Ok("still-no-flush") => Self::StillWithoutFlush,
            _ => Self::Machine,
        }
    }
}

/// Each deadline keeps the clock that gave its start time.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Clock {
    #[cfg(not(test))]
    Machine,
    #[cfg(any(test, debug_assertions))]
    Still(Instant),
    #[cfg(test)]
    Controlled {
        now:     &'static Mutex<Instant>,
        waiting: &'static AtomicBool,
    },
}

impl Clock {
    #[cfg(test)]
    pub(crate) fn current() -> Self { Self::Still(Instant::now()) }

    #[cfg(all(not(test), debug_assertions))]
    pub(crate) fn current() -> Self {
        match TestClock::selected() {
            TestClock::Machine | TestClock::Measure => Self::Machine,
            TestClock::Still | TestClock::StillWithoutFlush => Self::Still(Instant::now()),
        }
    }

    #[cfg(not(any(test, debug_assertions)))]
    pub(crate) const fn current() -> Self { Self::Machine }

    pub(crate) fn now(self) -> Instant {
        match self {
            #[cfg(not(test))]
            Self::Machine => Instant::now(),
            #[cfg(any(test, debug_assertions))]
            Self::Still(now) => now,
            #[cfg(test)]
            Self::Controlled { now, .. } => *now.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }

    #[cfg(test)]
    pub(crate) fn signal_wait(self) {
        if let Self::Controlled { waiting, .. } = self {
            waiting.store(true, Ordering::Release);
        }
    }

    #[cfg(test)]
    pub(crate) fn advance(self, time: Duration) {
        if let Self::Controlled { now, .. } = self {
            *now.lock().unwrap_or_else(PoisonError::into_inner) += time;
        }
    }
}

/// The monotonic end time of an attempt.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deadline {
    pub(crate) clock: Clock,
    end:              Instant,
    settlement_end:   SettlementEnd,
}

impl Deadline {
    pub(crate) fn after(limit: Duration) -> Self { Self::on(Clock::current(), limit) }

    fn on(clock: Clock, limit: Duration) -> Self {
        Self {
            clock,
            end: clock.now() + limit.min(LONGEST_DEADLINE),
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
        let end = self.clock.now() + limit.min(LONGEST_DEADLINE);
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
            ..self
        }
    }

    /// The time left without `SHUTDOWN_HEADROOM`.
    pub(crate) fn remaining(&self) -> Result<Duration, DeadlineError> {
        self.end
            .saturating_duration_since(self.clock.now())
            .checked_sub(SHUTDOWN_HEADROOM)
            .filter(|remaining| !remaining.is_zero())
            .ok_or(DeadlineError::Passed)
    }

    /// Leave half the available time for delivery. Both deadlines reserve the same headroom.
    pub(crate) fn first_half(self) -> Result<Self, DeadlineError> {
        Ok(self.within(self.remaining()? / 2 + SHUTDOWN_HEADROOM))
    }

    /// A deadline after `limit` that is never later than this one.
    pub(crate) fn within(&self, limit: Duration) -> Self {
        Self {
            end: self.end.min(self.clock.now() + limit.min(LONGEST_DEADLINE)),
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
    use std::fs;
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;

    use tempfile::TempDir;

    use super::AllowanceError;
    use super::Budget;
    use super::Clock;
    use super::Deadline;
    use super::DeadlineError;
    use super::ReadAllowance;
    use super::RemainingBudget;
    use crate::config::Settings;
    use crate::constants::SHUTDOWN_HEADROOM;

    /// The clock belongs to one test. Copies of its deadlines can cross thread boundaries.
    pub(crate) fn controlled(limit: Duration) -> Deadline {
        let clock = Clock::Controlled {
            now:     Box::leak(Box::new(Mutex::new(Instant::now()))),
            waiting: Box::leak(Box::new(AtomicBool::new(false))),
        };
        Deadline::on(clock, limit)
    }

    /// The child stops after it signals. The command must still stop and reap it.
    pub(crate) const STOP: &str = r#": > "${0%/*}/waiting"
kill -STOP $$"#;

    /// The child writes this file after it reaches the step that must time out.
    pub(crate) fn after_signal<T: Send>(
        folder: &Path,
        deadline: Deadline,
        advance: Duration,
        work: impl FnOnce() -> T + Send,
    ) -> T {
        let signal = folder.join("waiting");
        let result = advance_when(deadline, advance, || signal.exists(), work);
        fs::remove_file(signal).unwrap();
        result
    }

    /// Advance only after the worker encounters the held lock or waits for input.
    pub(crate) fn after_wait<T: Send>(
        deadline: Deadline,
        advance: Duration,
        work: impl FnOnce() -> T + Send,
    ) -> T {
        let ready = || matches!(deadline.clock, Clock::Controlled { waiting, .. } if waiting.load(Ordering::Acquire));
        advance_when(deadline, advance, ready, work)
    }

    fn advance_when<T: Send>(
        deadline: Deadline,
        advance: Duration,
        ready: impl Fn() -> bool,
        work: impl FnOnce() -> T + Send,
    ) -> T {
        thread::scope(|scope| {
            let worker = scope.spawn(work);
            while !ready() {
                assert!(!worker.is_finished(), "the worker did not signal");
                thread::sleep(Duration::from_millis(1));
            }
            deadline.clock.advance(advance);
            worker.join().unwrap()
        })
    }

    /// A budget that no test uses up.
    pub(crate) fn ample() -> Budget {
        Budget {
            reads:    ReadAllowance::new(u64::MAX),
            deadline: Deadline::after(Duration::MAX),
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
    fn a_still_clock_keeps_the_whole_allowance_except_the_headroom() {
        let time = Duration::from_secs(1);
        let deadline = Deadline::after(time);
        let left = deadline.remaining().unwrap();
        assert_eq!(left + SHUTDOWN_HEADROOM, time);
        assert_eq!(deadline.remaining(), Ok(left));
        assert_eq!(
            Deadline::after(Duration::ZERO).remaining(),
            Err(DeadlineError::Passed)
        );
    }

    #[test]
    fn a_child_deadline_never_extends_its_parent() {
        let limit = Duration::from_secs(10);
        let parent = Deadline::after(limit);
        assert_eq!(parent.within(Duration::MAX).end, parent.end);
        assert!(parent.within(Duration::from_secs(1)).end < parent.end);
        assert!(parent.remaining().unwrap() + SHUTDOWN_HEADROOM <= limit);

        let parent = controlled(limit);
        let step = Duration::from_secs(1);
        let first = parent.within(step);
        thread::spawn(move || parent.clock.advance(step))
            .join()
            .unwrap();
        assert_eq!(first.remaining(), Err(DeadlineError::Passed));
        let next = parent.within(step).settled_within(step);
        assert_eq!(next.remaining().unwrap() + SHUTDOWN_HEADROOM, step);
        let settlement = next.for_settlement(step);
        let result = next.after_result(step);
        parent.clock.advance(step);
        for child in [next, settlement, result] {
            assert_eq!(child.remaining(), Err(DeadlineError::Passed));
        }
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
