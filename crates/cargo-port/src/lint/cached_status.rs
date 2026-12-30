use std::collections::HashMap;
use std::path::Path;

use chrono::DateTime;
use chrono::FixedOffset;
use tui_pane::parse_rfc3339_timestamp;

use super::history_file;
use super::latest_lint_record;
use super::latest_lint_record::LatestLintRecord;
use super::paths;
use super::run::LintRun;
use super::run::LintRunFinishTime;
use super::run::LintRunStatus;
use super::run_lock;
use super::status::LintStatus;
use crate::constants::LINTS_HISTORY_JSONL;
use crate::constants::LINTS_LATEST_JSON;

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

/// Read the most recent terminal lint status from disk.
/// `read_status_from_disk` tries `latest.json` first.
/// For a missing, unreadable, or `Running` record, it uses the newest terminal record in
/// `history.jsonl`.
/// If `run_lock::is_held` returns false, `read_status_from_disk` calls `clear_latest_under`.
/// This cleanup prevents the status display from showing an abandoned `Running` record.
/// A held lock identifies a run in another cargo-port instance, so the `Running` record stays.
pub(crate) fn read_status_from_disk(cache_root: &Path, project_root: &Path) -> CachedLintStatus {
    let project_dir = paths::project_dir_under(cache_root, project_root);
    let terminal_latest =
        match latest_lint_record::read_latest_file(&project_dir.join(LINTS_LATEST_JSON)) {
            LatestLintRecord::Readable(run) if matches!(run.status, LintRunStatus::Running) => {
                if !run_lock::is_held(cache_root, project_root) {
                    let _ = latest_lint_record::clear_latest_under(cache_root, project_root);
                }
                None
            },
            LatestLintRecord::Readable(run) => Some(run),
            LatestLintRecord::Unavailable => None,
        };
    let run = terminal_latest.or_else(|| {
        history_file::read_history_file(&project_dir.join(LINTS_HISTORY_JSONL))
            .into_iter()
            .rev()
            .find(|r| !matches!(r.status, LintRunStatus::Running))
    });
    run.and_then(|run| CachedLintStatus::try_from(&run).ok())
        .unwrap_or_default()
}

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
    use std::fs::File;

    use anyhow::Context;

    use super::*;
    use crate::constants::LINTS_RUN_LOCK;
    use crate::lint::CacheRetentionLimit;
    use crate::lint::history;
    use crate::lint::run;
    use crate::lint::status::parse_run;

    #[test]
    fn terminal_status_preserves_start_and_finish_times() {
        for outcome in [
            LintRunStatus::Passed,
            LintRunStatus::Failed,
            LintRunStatus::EnvUnavailable,
        ] {
            let record = run::lint_run_fixture(outcome);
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
                let mut record = run::lint_run_fixture(outcome.clone());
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

    #[test]
    fn hydration_keeps_the_running_marker_of_a_held_run() -> anyhow::Result<()> {
        let cache_dir = tempfile::tempdir()?;
        let project_dir = tempfile::tempdir()?;
        let lock_path =
            paths::project_dir_under(cache_dir.path(), project_dir.path()).join(LINTS_RUN_LOCK);
        let lock_dir = lock_path.parent().context("project cache path")?;
        std::fs::create_dir_all(lock_dir)?;
        let foreign_lock = File::create(lock_path)?;
        foreign_lock.try_lock()?;
        let json = serde_json::to_vec_pretty(&run::lint_run_fixture(LintRunStatus::Running))?;
        latest_lint_record::write_latest_bytes_under(cache_dir.path(), project_dir.path(), &json)?;

        let _ = read_status_from_disk(cache_dir.path(), project_dir.path());

        assert!(
            paths::latest_path_under(cache_dir.path(), project_dir.path()).exists(),
            "Keep the Running record while another instance holds the lock."
        );
        Ok(())
    }

    #[test]
    fn hydration_clears_stranded_running_and_falls_back_to_history() -> anyhow::Result<()> {
        let cache_dir = tempfile::tempdir()?;
        let project_dir = tempfile::tempdir()?;
        history::append_history_under(
            cache_dir.path(),
            project_dir.path(),
            &run::lint_run_fixture(LintRunStatus::Failed),
            CacheRetentionLimit::Unlimited,
        )?;
        let json = serde_json::to_vec_pretty(&run::lint_run_fixture(LintRunStatus::Running))?;
        latest_lint_record::write_latest_bytes_under(cache_dir.path(), project_dir.path(), &json)?;

        let status = read_status_from_disk(cache_dir.path(), project_dir.path());

        assert!(matches!(status.into_lint_status(), LintStatus::Failed(_)));
        assert!(
            !paths::latest_path_under(cache_dir.path(), project_dir.path()).exists(),
            "Remove the Running record when no instance holds the lock."
        );
        Ok(())
    }
}
