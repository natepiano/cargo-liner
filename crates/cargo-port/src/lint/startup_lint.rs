use std::time::SystemTime;

use chrono::DateTime;
use chrono::FixedOffset;

use super::cached_status::CachedLintStatus;
use crate::config::DiscoveryLint;

/// The source modification time available to the startup lint check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupSourceFreshness {
    Unobserved,
    NewestSourceAt(SystemTime),
}

/// The decision to schedule a lint during startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupLintDecision {
    Required,
    Skipped,
}

impl CachedLintStatus {
    /// Return the decision to lint the project at the end of startup.
    ///
    /// `NoLog` uses `on_discovery` to prevent a first launch from linting every project.
    /// `Terminal` schedules a lint when the newest source time is later than `started_at`.
    /// The `Terminal` check applies independently of `on_discovery`.
    /// `Unobserved` and `StartTimeUnavailable` give insufficient evidence
    /// to schedule a lint for a terminal result.
    pub fn startup_lint_decision(
        &self,
        source_freshness: StartupSourceFreshness,
        on_discovery: DiscoveryLint,
    ) -> StartupLintDecision {
        match self {
            Self::NoLog => match on_discovery {
                DiscoveryLint::Immediate => StartupLintDecision::Required,
                DiscoveryLint::Deferred => StartupLintDecision::Skipped,
            },
            Self::Terminal { started_at, .. } => match source_freshness {
                StartupSourceFreshness::NewestSourceAt(mtime) => {
                    match compare_source_freshness(mtime, *started_at) {
                        SourceFreshness::Newer => StartupLintDecision::Required,
                        SourceFreshness::Covered | SourceFreshness::BeforeUnixEpoch => {
                            StartupLintDecision::Skipped
                        },
                    }
                },
                StartupSourceFreshness::Unobserved => StartupLintDecision::Skipped,
            },
            Self::StartTimeUnavailable { .. } => StartupLintDecision::Skipped,
        }
    }
}

enum SourceFreshness {
    Newer,
    Covered,
    BeforeUnixEpoch,
}

/// Compare `mtime` and `last_started_at` in whole seconds.
/// The comparison prevents RFC3339 rounding from triggering a second run for a change the first run
/// covered.
fn compare_source_freshness(
    mtime: SystemTime,
    last_started_at: DateTime<FixedOffset>,
) -> SourceFreshness {
    let Ok(since_epoch) = mtime.duration_since(SystemTime::UNIX_EPOCH) else {
        return SourceFreshness::BeforeUnixEpoch;
    };
    let mtime_secs = i64::try_from(since_epoch.as_secs()).unwrap_or(i64::MAX);
    if mtime_secs > last_started_at.timestamp() {
        SourceFreshness::Newer
    } else {
        SourceFreshness::Covered
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use std::time::SystemTime;

    use anyhow::Context;
    use chrono::DateTime;
    use chrono::FixedOffset;

    use super::StartupLintDecision;
    use super::StartupSourceFreshness;
    use crate::config::DiscoveryLint;
    use crate::lint::cached_status;
    use crate::lint::cached_status::CachedDisplayTimestamp;
    use crate::lint::cached_status::CachedLintOutcome;
    use crate::lint::cached_status::CachedLintStatus;
    use crate::lint::run::LintRunStatus;

    #[test]
    fn startup_lint_decision_gates_nolog_by_discovery_and_relints_stale_terminal()
    -> anyhow::Result<()> {
        // `CachedLintStatus::NoLog` uses `DiscoveryLint` independently of the source time.
        assert_eq!(
            CachedLintStatus::NoLog.startup_lint_decision(
                StartupSourceFreshness::Unobserved,
                DiscoveryLint::Immediate,
            ),
            StartupLintDecision::Required,
        );
        assert_eq!(
            CachedLintStatus::NoLog.startup_lint_decision(
                StartupSourceFreshness::Unobserved,
                DiscoveryLint::Deferred,
            ),
            StartupLintDecision::Skipped,
        );

        // `startup_lint_decision` compares the source time with `started` independently of
        // `DiscoveryLint`.
        let started: DateTime<FixedOffset> =
            DateTime::parse_from_rfc3339("2026-03-30T14:22:01-05:00")?;
        let run_epoch =
            SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(started.timestamp())?);
        let passed = CachedLintStatus::Terminal {
            outcome:    CachedLintOutcome::Passed,
            timestamp:  started,
            started_at: started,
        };

        assert_eq!(
            passed.startup_lint_decision(
                StartupSourceFreshness::NewestSourceAt(run_epoch + Duration::from_secs(5)),
                DiscoveryLint::Deferred,
            ),
            StartupLintDecision::Required,
        );
        assert_eq!(
            passed.startup_lint_decision(
                StartupSourceFreshness::NewestSourceAt(run_epoch - Duration::from_secs(5)),
                DiscoveryLint::Deferred,
            ),
            StartupLintDecision::Skipped,
        );
        // `compare_source_freshness` compares whole seconds to account for RFC3339 rounding.
        assert_eq!(
            passed.startup_lint_decision(
                StartupSourceFreshness::NewestSourceAt(run_epoch),
                DiscoveryLint::Immediate,
            ),
            StartupLintDecision::Skipped,
        );
        // `startup_lint_decision` skips terminal results when the source time is `Unobserved`.
        assert_eq!(
            passed.startup_lint_decision(
                StartupSourceFreshness::Unobserved,
                DiscoveryLint::Immediate,
            ),
            StartupLintDecision::Skipped,
        );
        Ok(())
    }

    #[test]
    fn startup_lint_decision_skips_source_times_before_unix_epoch() -> anyhow::Result<()> {
        let started_at = DateTime::from_timestamp(-2, 0)
            .context("create the start time")?
            .fixed_offset();
        let cached = CachedLintStatus::Terminal {
            outcome: CachedLintOutcome::Passed,
            timestamp: started_at,
            started_at,
        };
        let source_mtime = SystemTime::UNIX_EPOCH - Duration::from_secs(1);

        assert_eq!(
            cached.startup_lint_decision(
                StartupSourceFreshness::NewestSourceAt(source_mtime),
                DiscoveryLint::Immediate,
            ),
            StartupLintDecision::Skipped,
        );
        Ok(())
    }

    #[test]
    fn startup_lint_decision_requires_lint_for_changes_during_a_terminal_run() -> anyhow::Result<()>
    {
        for outcome in [
            LintRunStatus::Passed,
            LintRunStatus::Failed,
            LintRunStatus::EnvUnavailable,
        ] {
            let record = cached_status::lint_run_fixture(outcome);
            let cached = CachedLintStatus::try_from(&record)
                .ok()
                .context("terminal run")?;
            let CachedLintStatus::Terminal {
                started_at,
                timestamp,
                ..
            } = cached
            else {
                anyhow::bail!("Expected start and finish times for the terminal run.");
            };
            let source_change = started_at + chrono::Duration::seconds(5);
            assert!(source_change < timestamp);
            let source_mtime = SystemTime::UNIX_EPOCH
                + Duration::from_secs(u64::try_from(source_change.timestamp())?);
            assert_eq!(
                cached.startup_lint_decision(
                    StartupSourceFreshness::NewestSourceAt(source_mtime),
                    DiscoveryLint::Deferred,
                ),
                StartupLintDecision::Required,
            );
        }
        Ok(())
    }

    #[test]
    fn startup_lint_decision_skips_outcomes_with_an_unavailable_start() -> anyhow::Result<()> {
        let finish = DateTime::parse_from_rfc3339("2026-03-30T14:22:18-05:00")?;
        let source_freshness = StartupSourceFreshness::NewestSourceAt(SystemTime::now());
        for outcome in [
            CachedLintOutcome::Passed,
            CachedLintOutcome::Failed,
            CachedLintOutcome::EnvUnavailable,
        ] {
            for timestamp in [
                CachedDisplayTimestamp::Available(finish),
                CachedDisplayTimestamp::Unavailable,
            ] {
                let cached = CachedLintStatus::StartTimeUnavailable { outcome, timestamp };
                assert_eq!(
                    cached.startup_lint_decision(source_freshness, DiscoveryLint::Immediate),
                    StartupLintDecision::Skipped,
                );
            }
        }
        Ok(())
    }
}
