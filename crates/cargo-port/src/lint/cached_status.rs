use std::collections::HashMap;
use std::path::Path;

use chrono::DateTime;
use chrono::FixedOffset;
use tui_pane::parse_rfc3339_timestamp;

use super::paths;
use super::run::LintRun;
use super::run::LintRunFinishTime;
use super::run::LintRunStatus;
use super::status::LintStatus;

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
    /// Keep a terminal outcome for display before hydration supplies its start time.
    pub(super) const fn without_start_time(
        outcome: CachedLintOutcome,
        timestamp: DateTime<FixedOffset>,
    ) -> Self {
        Self::StartTimeUnavailable {
            outcome,
            timestamp: CachedDisplayTimestamp::Available(timestamp),
        }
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
}

impl TryFrom<&LintRun> for CachedLintStatus {
    type Error = NotTerminalLintRun;

    /// Pair a terminal run's outcome with its validated start time.
    /// Return a cached status for `Passed`, `Failed`, and `EnvUnavailable`.
    fn try_from(run: &LintRun) -> Result<Self, Self::Error> {
        let outcome = match run.status {
            LintRunStatus::Passed => CachedLintOutcome::Passed,
            LintRunStatus::Failed => CachedLintOutcome::Failed,
            LintRunStatus::EnvUnavailable => CachedLintOutcome::EnvUnavailable,
            LintRunStatus::Running => return Err(NotTerminalLintRun),
        };
        let finished_at = match &run.finished_at {
            LintRunFinishTime::Recorded(value) => parse_rfc3339_timestamp(value).ok(),
            LintRunFinishTime::NotRecorded => None,
        };
        Ok(parse_rfc3339_timestamp(&run.started_at).ok().map_or_else(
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
}

/// A `Running` lint run has no terminal outcome to cache.
#[derive(Debug)]
pub struct NotTerminalLintRun;

pub(super) fn update_published_status(
    statuses: &mut HashMap<String, CachedLintStatus>,
    project_root: &Path,
    status: &LintStatus,
) {
    let key = paths::project_key(project_root);
    match status {
        LintStatus::Passed(_) | LintStatus::Failed(_) | LintStatus::EnvUnavailable(_) => {
            // `Passed`, `Failed` and `EnvUnavailable` lack the start time.
            // Remove the entry from `statuses` so the next read loads the complete
            // `LintRun` from disk without assuming a start time.
            statuses.remove(&key);
        },
        LintStatus::NoLog => {
            statuses.insert(key, CachedLintStatus::NoLog);
        },
        LintStatus::Running(..) | LintStatus::Stale | LintStatus::Waiting => {},
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "Tests must panic when a value is incorrect."
)]
mod tests {
    use super::*;
    use crate::lint::run::lint_run_fixture;
    use crate::lint::status::parse_run;

    #[test]
    fn terminal_status_preserves_start_and_finish_times() {
        for outcome in [
            LintRunStatus::Passed,
            LintRunStatus::Failed,
            LintRunStatus::EnvUnavailable,
        ] {
            let record = lint_run_fixture(outcome);
            let started = parse_rfc3339_timestamp(&record.started_at).expect("start");
            let LintRunFinishTime::Recorded(finish_text) = &record.finished_at else {
                panic!("finish text");
            };
            let finished = parse_rfc3339_timestamp(finish_text).expect("finish");
            let cached = CachedLintStatus::try_from(&record).expect("terminal run");
            assert!(
                matches!(cached, CachedLintStatus::Terminal { started_at, timestamp, .. }
                if started_at == started && timestamp == finished)
            );
            assert_eq!(cached.into_lint_status(), parse_run(&record));
        }
    }

    #[test]
    fn unavailable_start_preserves_the_display_result() {
        for outcome in [
            LintRunStatus::Passed,
            LintRunStatus::Failed,
            LintRunStatus::EnvUnavailable,
        ] {
            for started_at in ["", "not a timestamp"] {
                let mut record = lint_run_fixture(outcome.clone());
                record.started_at = started_at.to_string();
                let cached = CachedLintStatus::try_from(&record).expect("terminal run");
                assert!(matches!(
                    cached,
                    CachedLintStatus::StartTimeUnavailable { .. }
                ));
                assert_eq!(cached.into_lint_status(), parse_run(&record));

                record.finished_at = LintRunFinishTime::NotRecorded;
                let cached = CachedLintStatus::try_from(&record).expect("terminal run");
                assert!(matches!(
                    cached,
                    CachedLintStatus::StartTimeUnavailable {
                        timestamp: CachedDisplayTimestamp::Unavailable,
                        ..
                    }
                ));
                assert_eq!(cached.into_lint_status(), LintStatus::NoLog);
            }
        }
    }
}
