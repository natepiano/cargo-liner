use std::time::SystemTime;

use chrono::DateTime;
use chrono::FixedOffset;
use tui_pane::parse_rfc3339_timestamp;

use super::run::LintRun;
use super::run::LintRunFinishTime;
use super::run::LintRunStatus;
use super::status::LintStatus;
use crate::config::DiscoveryLint;

/// Outcome of a terminal lint run, independent of its timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachedLintOutcome {
    Passed,
    Failed,
    EnvUnavailable,
}

impl CachedLintOutcome {
    const fn into_lint_status(self, timestamp: DateTime<FixedOffset>) -> LintStatus {
        match self {
            Self::Passed => LintStatus::Passed(timestamp),
            Self::Failed => LintStatus::Failed(timestamp),
            Self::EnvUnavailable => LintStatus::EnvUnavailable(timestamp),
        }
    }
}

/// Availability of the display timestamp for a cached lint result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CachedDisplayTimestamp {
    Available(DateTime<FixedOffset>),
    Unavailable,
}

/// The source modification time available to the startup lint check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupSourceFreshness {
    Unobserved,
    NewestSourceAt(SystemTime),
}

/// The effect of a live status update on the historical cache.
pub(super) enum CachedLintUpdate {
    PreserveHistorical,
    ReplaceHistory(CachedLintStatus),
}

/// Lint status from a historical run during startup or sync.
///
/// `Terminal` stores the validated start, outcome, and display timestamp from the same run.
/// `StartTimeUnavailable` stores the outcome when the record has a missing or invalid start.
/// `CachedDisplayTimestamp` records whether the finish time is available for display.
/// `CachedLintStatus::without_start_time` also uses this state for display updates.
/// `super::runs::LintRuns::set_hydrated_runs` supplies the full record.
/// Live workers report `LintStatus::Running` through `LintStatus`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CachedLintStatus {
    Terminal {
        outcome:    CachedLintOutcome,
        timestamp:  DateTime<FixedOffset>,
        started_at: DateTime<FixedOffset>,
    },
    StartTimeUnavailable {
        outcome:   CachedLintOutcome,
        timestamp: CachedDisplayTimestamp,
    },
    #[default]
    NoLog,
}

impl CachedLintStatus {
    /// Pair a terminal run's outcome with its validated start time.
    /// Return a cached status for `Passed`, `Failed`, and `EnvUnavailable`.
    pub fn from_run(run: &LintRun) -> Option<Self> {
        let outcome = match run.status {
            LintRunStatus::Passed => CachedLintOutcome::Passed,
            LintRunStatus::Failed => CachedLintOutcome::Failed,
            LintRunStatus::EnvUnavailable => CachedLintOutcome::EnvUnavailable,
            LintRunStatus::Running => return None,
        };
        let finished_at = match &run.finished_at {
            LintRunFinishTime::Recorded(value) => parse_rfc3339_timestamp(value).ok(),
            LintRunFinishTime::NotRecorded => None,
        };
        Some(parse_rfc3339_timestamp(&run.started_at).ok().map_or_else(
            || Self::StartTimeUnavailable {
                outcome,
                timestamp: finished_at.map_or(
                    CachedDisplayTimestamp::Unavailable,
                    CachedDisplayTimestamp::Available,
                ),
            },
            |started_at| Self::Terminal {
                outcome,
                timestamp: finished_at.unwrap_or(started_at),
                started_at,
            },
        ))
    }

    /// An update can supply a display result before hydration supplies its start time.
    pub(super) const fn without_start_time(status: &LintStatus) -> CachedLintUpdate {
        let (outcome, timestamp) = match status {
            LintStatus::Passed(timestamp) => (CachedLintOutcome::Passed, *timestamp),
            LintStatus::Failed(timestamp) => (CachedLintOutcome::Failed, *timestamp),
            LintStatus::EnvUnavailable(timestamp) => {
                (CachedLintOutcome::EnvUnavailable, *timestamp)
            },
            LintStatus::NoLog => return CachedLintUpdate::ReplaceHistory(Self::NoLog),
            LintStatus::Running(..) | LintStatus::Stale | LintStatus::Waiting => {
                return CachedLintUpdate::PreserveHistorical;
            },
        };
        CachedLintUpdate::ReplaceHistory(Self::StartTimeUnavailable {
            outcome,
            timestamp: CachedDisplayTimestamp::Available(timestamp),
        })
    }

    pub const fn into_lint_status(self) -> LintStatus {
        match self {
            Self::Terminal {
                outcome, timestamp, ..
            }
            | Self::StartTimeUnavailable {
                outcome,
                timestamp: CachedDisplayTimestamp::Available(timestamp),
            } => outcome.into_lint_status(timestamp),
            Self::StartTimeUnavailable {
                timestamp: CachedDisplayTimestamp::Unavailable,
                ..
            }
            | Self::NoLog => LintStatus::NoLog,
        }
    }

    /// Decide whether to lint the project at the end of startup.
    ///
    /// `NoLog` uses `on_discovery` to prevent a first launch from linting every project.
    /// `Terminal` schedules a lint when the newest source time is later than `started_at`.
    /// The `Terminal` check applies independently of `on_discovery`.
    /// `Unobserved` and `StartTimeUnavailable` give insufficient evidence
    /// to schedule a lint for a terminal result.
    pub fn should_lint_on_startup(
        &self,
        source_freshness: StartupSourceFreshness,
        on_discovery: DiscoveryLint,
    ) -> bool {
        match self {
            Self::NoLog => on_discovery == DiscoveryLint::Immediate,
            Self::Terminal { started_at, .. } => match source_freshness {
                StartupSourceFreshness::NewestSourceAt(mtime) => {
                    source_is_newer(mtime, *started_at)
                },
                StartupSourceFreshness::Unobserved => false,
            },
            Self::StartTimeUnavailable { .. } => false,
        }
    }
}

/// Compare `mtime` and `last_started_at` in whole seconds.
/// The comparison prevents RFC3339 rounding from triggering a second run for a change the first run
/// covered.
fn source_is_newer(mtime: SystemTime, last_started_at: DateTime<FixedOffset>) -> bool {
    let Ok(since_epoch) = mtime.duration_since(SystemTime::UNIX_EPOCH) else {
        return false;
    };
    let mtime_secs = i64::try_from(since_epoch.as_secs()).unwrap_or(i64::MAX);
    mtime_secs > last_started_at.timestamp()
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "Tests must panic when a value is incorrect."
)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::lint::run::LintRunDuration;
    use crate::lint::status::parse_run;

    fn run(status: LintRunStatus) -> LintRun {
        LintRun {
            run_id: "run-1".to_string(),
            started_at: "2026-03-30T14:22:01-05:00".to_string(),
            finished_at: LintRunFinishTime::Recorded("2026-03-30T14:22:18-05:00".to_string()),
            duration_ms: LintRunDuration::MeasuredMilliseconds(17_000),
            status,
            commands: Vec::new(),
            archive_bytes: 0,
        }
    }

    #[test]
    fn hydrated_terminal_uses_its_start_instead_of_its_finish_for_staleness() {
        for outcome in [
            LintRunStatus::Passed,
            LintRunStatus::Failed,
            LintRunStatus::EnvUnavailable,
        ] {
            let record = run(outcome);
            let started = parse_rfc3339_timestamp(&record.started_at).expect("start");
            let LintRunFinishTime::Recorded(finish_text) = &record.finished_at else {
                panic!("finish text");
            };
            let finished = parse_rfc3339_timestamp(finish_text).expect("finish");
            let source_mtime = SystemTime::UNIX_EPOCH
                + Duration::from_secs(u64::try_from(started.timestamp() + 5).expect("epoch"));
            let cached = CachedLintStatus::from_run(&record).expect("terminal run");
            assert!(
                matches!(cached, CachedLintStatus::Terminal { started_at, timestamp, .. }
                if started_at == started && timestamp == finished)
            );
            assert!(cached.should_lint_on_startup(
                StartupSourceFreshness::NewestSourceAt(source_mtime),
                DiscoveryLint::Deferred
            ));
            assert_eq!(cached.into_lint_status(), parse_run(&record));
        }
    }

    #[test]
    fn unavailable_start_is_named_and_skips_startup_lint_without_losing_the_display_result() {
        for outcome in [
            LintRunStatus::Passed,
            LintRunStatus::Failed,
            LintRunStatus::EnvUnavailable,
        ] {
            for started_at in ["", "not a timestamp"] {
                let mut record = run(outcome.clone());
                record.started_at = started_at.to_string();
                let cached = CachedLintStatus::from_run(&record).expect("terminal run");
                assert!(matches!(
                    cached,
                    CachedLintStatus::StartTimeUnavailable { .. }
                ));
                assert!(!cached.should_lint_on_startup(
                    StartupSourceFreshness::NewestSourceAt(SystemTime::now()),
                    DiscoveryLint::Immediate
                ));
                assert_eq!(cached.into_lint_status(), parse_run(&record));

                record.finished_at = LintRunFinishTime::NotRecorded;
                let cached = CachedLintStatus::from_run(&record).expect("terminal run");
                assert!(matches!(
                    cached,
                    CachedLintStatus::StartTimeUnavailable {
                        timestamp: CachedDisplayTimestamp::Unavailable,
                        ..
                    }
                ));
                assert!(!cached.should_lint_on_startup(
                    StartupSourceFreshness::NewestSourceAt(SystemTime::now()),
                    DiscoveryLint::Immediate
                ));
                assert_eq!(cached.into_lint_status(), LintStatus::NoLog);
            }
        }
    }

    #[test]
    fn should_lint_on_startup_gates_nolog_by_discovery_and_relints_stale_terminal() {
        // `CachedLintStatus::NoLog` uses `DiscoveryLint` independently of the source time.
        assert!(
            CachedLintStatus::NoLog.should_lint_on_startup(
                StartupSourceFreshness::Unobserved,
                DiscoveryLint::Immediate
            )
        );
        assert!(
            !CachedLintStatus::NoLog.should_lint_on_startup(
                StartupSourceFreshness::Unobserved,
                DiscoveryLint::Deferred
            )
        );

        // `should_lint_on_startup` compares the source time with `started` independently of
        // `DiscoveryLint`.
        let started: DateTime<FixedOffset> =
            DateTime::parse_from_rfc3339("2026-03-30T14:22:01-05:00").expect("parse start");
        let run_epoch = SystemTime::UNIX_EPOCH
            + Duration::from_secs(u64::try_from(started.timestamp()).expect("non-negative epoch"));
        let passed = CachedLintStatus::from_run(&run(LintRunStatus::Passed)).expect("terminal run");

        assert!(passed.should_lint_on_startup(
            StartupSourceFreshness::NewestSourceAt(run_epoch + Duration::from_secs(5)),
            DiscoveryLint::Deferred,
        ));
        assert!(!passed.should_lint_on_startup(
            StartupSourceFreshness::NewestSourceAt(run_epoch - Duration::from_secs(5)),
            DiscoveryLint::Deferred,
        ));
        // `source_is_newer` guards against rounding by rejecting a timestamp in the same second.
        assert!(!passed.should_lint_on_startup(
            StartupSourceFreshness::NewestSourceAt(run_epoch),
            DiscoveryLint::Immediate,
        ));
        // `should_lint_on_startup` skips terminal results when the source time is `Unobserved`.
        assert!(
            !passed.should_lint_on_startup(
                StartupSourceFreshness::Unobserved,
                DiscoveryLint::Immediate
            )
        );
    }
}
