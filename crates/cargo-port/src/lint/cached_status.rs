use std::path::Path;
use std::time::SystemTime;

use chrono::DateTime;
use chrono::FixedOffset;
use tui_pane::parse_rfc3339_timestamp;

use super::artifacts;
use super::artifacts::LatestLintRecord;
use super::paths;
use super::run::LintRun;
use super::run::LintRunFinishTime;
use super::run::LintRunStatus;
use super::runtime;
use super::status::LintStatus;
use crate::config::DiscoveryLint;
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

/// A `Running` lint run has no terminal outcome to cache.
#[derive(Debug)]
pub struct NotTerminalLintRun;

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

impl CachedLintStatus {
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

/// Read a project's most recent terminal lint status from disk. Tries
/// `latest.json` first, then falls back to the newest non-`Running` line
/// from `history.jsonl`. A `Running` `latest.json` never counts as a terminal
/// status, so the history fallback fires. When no process holds the project's
/// run lock the marker belongs to a dead app and is cleared from disk, which
/// lets cargo-port's own status read and displayed lint status discard a run
/// that will never finish. A held lock means another cargo-port instance is
/// running that lint now, so its marker stays.
pub(crate) fn read_status_from_disk(cache_root: &Path, project_root: &Path) -> CachedLintStatus {
    let project_dir = paths::project_dir_under(cache_root, project_root);
    let terminal_latest = match artifacts::read_latest_file(&project_dir.join(LINTS_LATEST_JSON)) {
        LatestLintRecord::Readable(run) if matches!(run.status, LintRunStatus::Running) => {
            if !runtime::run_lock_is_held(cache_root, project_root) {
                let _ = artifacts::clear_latest_under(cache_root, project_root);
            }
            None
        },
        LatestLintRecord::Readable(run) => Some(run),
        LatestLintRecord::Unavailable => None,
    };
    let run = terminal_latest.or_else(|| {
        artifacts::read_history_file(&project_dir.join(LINTS_HISTORY_JSONL))
            .into_iter()
            .rev()
            .find(|r| !matches!(r.status, LintRunStatus::Running))
    });
    run.and_then(|run| CachedLintStatus::try_from(&run).ok())
        .unwrap_or_default()
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "Tests must panic when a value is incorrect."
)]
mod tests {
    use std::fs::File;
    use std::time::Duration;

    use super::*;
    use crate::constants::LINTS_RUN_LOCK;
    use crate::lint::history;
    use crate::lint::history::CacheRetentionPolicy;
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
    fn hydration_keeps_the_running_marker_of_a_held_run() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let lock_path =
            paths::project_dir_under(cache_dir.path(), project_dir.path()).join(LINTS_RUN_LOCK);
        let lock_dir = lock_path.parent().expect("project cache path");
        std::fs::create_dir_all(lock_dir).expect("create project cache");
        let foreign_lock = File::create(lock_path).expect("create lock file");
        foreign_lock.try_lock().expect("hold the run lock");
        runtime::write_latest_under(
            cache_dir.path(),
            project_dir.path(),
            &run(LintRunStatus::Running),
        )
        .expect("write latest");

        let _ = read_status_from_disk(cache_dir.path(), project_dir.path());

        assert!(
            paths::latest_path_under(cache_dir.path(), project_dir.path()).exists(),
            "another instance's in-flight marker must survive hydration"
        );
    }

    #[test]
    fn hydration_clears_stranded_running_and_falls_back_to_history() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        history::append_history_under(
            cache_dir.path(),
            project_dir.path(),
            &run(LintRunStatus::Failed),
            CacheRetentionPolicy::Unlimited,
        )
        .expect("append history");
        runtime::write_latest_under(
            cache_dir.path(),
            project_dir.path(),
            &run(LintRunStatus::Running),
        )
        .expect("write latest");

        let status = read_status_from_disk(cache_dir.path(), project_dir.path());

        assert!(
            matches!(status.into_lint_status(), LintStatus::Failed(_)),
            "history fallback"
        );
        assert!(
            !paths::latest_path_under(cache_dir.path(), project_dir.path()).exists(),
            "a dead app's running marker should be cleared from disk on hydration"
        );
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
            let cached = CachedLintStatus::try_from(&record).expect("terminal run");
            assert!(
                matches!(cached, CachedLintStatus::Terminal { started_at, timestamp, .. }
                if started_at == started && timestamp == finished)
            );
            assert_eq!(
                cached.startup_lint_decision(
                    StartupSourceFreshness::NewestSourceAt(source_mtime),
                    DiscoveryLint::Deferred,
                ),
                StartupLintDecision::Required,
            );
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
                let cached = CachedLintStatus::try_from(&record).expect("terminal run");
                assert!(matches!(
                    cached,
                    CachedLintStatus::StartTimeUnavailable { .. }
                ));
                assert_eq!(
                    cached.startup_lint_decision(
                        StartupSourceFreshness::NewestSourceAt(SystemTime::now()),
                        DiscoveryLint::Immediate,
                    ),
                    StartupLintDecision::Skipped,
                );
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
                assert_eq!(
                    cached.startup_lint_decision(
                        StartupSourceFreshness::NewestSourceAt(SystemTime::now()),
                        DiscoveryLint::Immediate,
                    ),
                    StartupLintDecision::Skipped,
                );
                assert_eq!(cached.into_lint_status(), LintStatus::NoLog);
            }
        }
    }

    #[test]
    fn startup_lint_decision_gates_nolog_by_discovery_and_relints_stale_terminal() {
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
            DateTime::parse_from_rfc3339("2026-03-30T14:22:01-05:00").expect("parse start");
        let run_epoch = SystemTime::UNIX_EPOCH
            + Duration::from_secs(u64::try_from(started.timestamp()).expect("non-negative epoch"));
        let passed = CachedLintStatus::try_from(&run(LintRunStatus::Passed)).expect("terminal run");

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
    }

    #[test]
    fn startup_lint_decision_skips_source_times_before_unix_epoch() {
        let started_at = DateTime::from_timestamp(-2, 0)
            .expect("start")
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
    }
}
