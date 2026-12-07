use std::cmp::Ordering;
use std::path::Path;

use chrono::DateTime;
use chrono::FixedOffset;
use chrono::Utc;
use tui_pane::parse_rfc3339_timestamp;

use super::artifacts;
use super::artifacts::LatestLintRecord;
use super::paths;
use super::run::LintRun;
#[cfg(test)]
use super::run::LintRunDuration;
use super::run::LintRunFinishTime;
use super::run::LintRunStatus;
use crate::config;

/// Whether a live lint command is making progress or is stopped waiting for a
/// cargo file lock. Detected from command output by
/// `crate::lint::runtime::command`; consumed by the spinner color in
/// `crate::tui::state::lint_cell_for`.
///
/// `Ord` places `Blocked` above `Executing` so [`LintStatus::combine`] makes one
/// blocked worktree turn its whole group's rollup row red.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum LintRunPhase {
    #[default]
    Executing,
    Blocked,
}

/// Display-agnostic discriminant of [`LintStatus`]. The TUI integration
/// layer (`crate::tui::integration::lint_display`) maps this to the
/// concrete `tui_pane::Icon` used at render time, keeping `lint/` free
/// of UI-framework imports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LintStatusKind {
    Running(LintRunPhase),
    Passed,
    Failed,
    EnvUnavailable,
    Stale,
    Waiting,
    NoLog,
}

/// Lint status derived from the latest lint run record.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LintStatus {
    Running(DateTime<FixedOffset>, LintRunPhase),
    Passed(DateTime<FixedOffset>),
    Failed(DateTime<FixedOffset>),
    /// The last run could not load the project's environment, so no lint
    /// command ran. Held apart from `Failed` so a `direnv` problem never
    /// reads as a finding about the code.
    EnvUnavailable(DateTime<FixedOffset>),
    Stale,
    /// A lint command deferred the last run and its retry is pending. The
    /// prior result stays in `latest.json`. Published by the worker only and
    /// never held in [`super::cached_status::CachedLintStatus`].
    Waiting,
    #[default]
    NoLog,
}

impl LintStatus {
    /// Returns the display-agnostic [`LintStatusKind`] discriminant.
    pub const fn kind(&self) -> LintStatusKind {
        match self {
            Self::Running(_, phase) => LintStatusKind::Running(*phase),
            Self::Passed(_) => LintStatusKind::Passed,
            Self::Failed(_) => LintStatusKind::Failed,
            Self::EnvUnavailable(_) => LintStatusKind::EnvUnavailable,
            Self::Stale => LintStatusKind::Stale,
            Self::Waiting => LintStatusKind::Waiting,
            Self::NoLog => LintStatusKind::NoLog,
        }
    }

    /// `EnvUnavailable` outranks `Running` so a group rollup surfaces a
    /// project whose environment is broken instead of hiding it behind a
    /// sibling's spinner, and sits below `Failed` because a finding about the
    /// code is the more specific result of the two. `Waiting` sits below
    /// `Running`, so a sibling's live run shows over a pending retry.
    const fn severity_rank(&self) -> u8 {
        match self {
            Self::NoLog => 0,
            Self::Passed(_) => 1,
            Self::Stale => 2,
            Self::Waiting => 3,
            Self::Running(..) => 4,
            Self::EnvUnavailable(_) => 5,
            Self::Failed(_) => 6,
        }
    }

    pub fn combine(self, other: Self) -> Self {
        match self.severity_rank().cmp(&other.severity_rank()) {
            Ordering::Greater => self,
            Ordering::Less => other,
            Ordering::Equal => match (self, other) {
                (Self::Passed(lhs), Self::Passed(rhs)) => Self::Passed(lhs.max(rhs)),
                (Self::Running(lhs_at, lhs_phase), Self::Running(rhs_at, rhs_phase)) => {
                    Self::Running(lhs_at.max(rhs_at), lhs_phase.max(rhs_phase))
                },
                (Self::Failed(lhs), Self::Failed(rhs)) => Self::Failed(lhs.max(rhs)),
                (Self::EnvUnavailable(lhs), Self::EnvUnavailable(rhs)) => {
                    Self::EnvUnavailable(lhs.max(rhs))
                },
                (Self::Stale, Self::Stale) => Self::Stale,
                (Self::Waiting, Self::Waiting) => Self::Waiting,
                (Self::NoLog, Self::NoLog) => Self::NoLog,
                (lhs, _) => lhs,
            },
        }
    }

    pub fn aggregate<I>(statuses: I) -> Self
    where
        I: IntoIterator<Item = Self>,
    {
        statuses
            .into_iter()
            .reduce(Self::combine)
            .unwrap_or(Self::NoLog)
    }
}

pub fn read_status_under(cache_root: &Path, project_root: &Path) -> LintStatus {
    read_status_from_path(&paths::latest_path_under(cache_root, project_root))
}

fn read_status_from_path(path: &Path) -> LintStatus {
    match artifacts::read_latest_file(path) {
        LatestLintRecord::Readable(run) => parse_run(&run),
        LatestLintRecord::Unavailable => LintStatus::NoLog,
    }
}

pub(super) fn parse_run(run: &LintRun) -> LintStatus {
    let timestamp = match &run.finished_at {
        LintRunFinishTime::Recorded(value) => parse_rfc3339_timestamp(value).ok(),
        LintRunFinishTime::NotRecorded => None,
    }
    .or_else(|| parse_rfc3339_timestamp(&run.started_at).ok());
    let Some(ts) = timestamp else {
        return LintStatus::NoLog;
    };

    match run.status {
        LintRunStatus::Passed => LintStatus::Passed(ts),
        LintRunStatus::Failed => LintStatus::Failed(ts),
        LintRunStatus::EnvUnavailable => LintStatus::EnvUnavailable(ts),
        LintRunStatus::Running => {
            let elapsed = Utc::now().signed_duration_since(ts);
            if elapsed
                .to_std()
                .is_ok_and(|elapsed| elapsed > config::active_config().lint.stale_timeout())
            {
                LintStatus::Stale
            } else {
                // `LintRun` deliberately does not persist `LintRunPhase`; `parse_run`
                // uses `LintRunPhase::Executing` because only the worker's output
                // reader publishes live `LintRunPhase::Blocked` state.
                LintStatus::Running(ts, LintRunPhase::Executing)
            }
        },
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use chrono::DateTime;
    use chrono::Utc;

    use super::*;
    use crate::lint::history;
    use crate::lint::history::CacheRetentionPolicy;
    use crate::lint::runtime;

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
    fn parse_run_cases() {
        let mut running = run(LintRunStatus::Running);
        running.started_at = Utc::now().format("%+").to_string();
        running.finished_at = LintRunFinishTime::NotRecorded;

        let mut stale = run(LintRunStatus::Running);
        stale.started_at = "2020-01-01T00:00:00+00:00".to_string();
        stale.finished_at = LintRunFinishTime::NotRecorded;

        let mut garbage = run(LintRunStatus::Passed);
        garbage.started_at = "not a valid timestamp".to_string();
        garbage.finished_at = LintRunFinishTime::Recorded("not a valid timestamp".to_string());

        let mut empty = run(LintRunStatus::Passed);
        empty.started_at.clear();
        empty.finished_at = LintRunFinishTime::NotRecorded;

        let cases = [
            ("passed", run(LintRunStatus::Passed)),
            ("failed", run(LintRunStatus::Failed)),
            ("env_unavailable", run(LintRunStatus::EnvUnavailable)),
            ("running", running),
            ("stale", stale),
            ("garbage", garbage),
            ("empty", empty),
        ];

        for (name, run) in cases {
            let status = parse_run(&run);
            match name {
                "passed" => assert!(matches!(status, LintStatus::Passed(_)), "{name}"),
                "failed" => assert!(matches!(status, LintStatus::Failed(_)), "{name}"),
                "env_unavailable" => {
                    assert!(matches!(status, LintStatus::EnvUnavailable(_)), "{name}");
                },
                "running" => assert!(
                    matches!(status, LintStatus::Running(_, LintRunPhase::Executing)),
                    "{name}"
                ),
                "stale" => assert!(matches!(status, LintStatus::Stale), "{name}"),
                "garbage" | "empty" => assert!(matches!(status, LintStatus::NoLog), "{name}"),
                _ => panic!("unexpected case"),
            }
        }
    }

    #[test]
    fn aggregate_prefers_highest_severity() {
        let ts = DateTime::parse_from_rfc3339("2026-03-30T14:22:18-05:00").expect("timestamp");
        let status = LintStatus::aggregate([
            LintStatus::Passed(ts),
            LintStatus::Stale,
            LintStatus::Running(ts, LintRunPhase::Executing),
            LintStatus::Failed(ts),
        ]);
        assert!(matches!(status, LintStatus::Failed(_)));
    }

    /// A group rollup must show a broken environment over a sibling still
    /// running, and a real finding over a broken environment.
    #[test]
    fn aggregate_places_env_unavailable_between_running_and_failed() {
        let ts = DateTime::parse_from_rfc3339("2026-03-30T14:22:18-05:00").expect("timestamp");
        assert!(matches!(
            LintStatus::aggregate([
                LintStatus::Running(ts, LintRunPhase::Executing),
                LintStatus::EnvUnavailable(ts),
            ]),
            LintStatus::EnvUnavailable(_)
        ));
        assert!(matches!(
            LintStatus::aggregate([LintStatus::EnvUnavailable(ts), LintStatus::Failed(ts)]),
            LintStatus::Failed(_)
        ));
    }

    #[test]
    fn aggregate_running_prefers_blocked_phase() {
        let ts = DateTime::parse_from_rfc3339("2026-03-30T14:22:18-05:00").expect("timestamp");
        let status = LintStatus::aggregate([
            LintStatus::Running(ts, LintRunPhase::Executing),
            LintStatus::Running(ts, LintRunPhase::Blocked),
        ]);
        assert_eq!(status, LintStatus::Running(ts, LintRunPhase::Blocked));
    }

    #[test]
    fn aggregate_keeps_latest_timestamp_within_variant() {
        let older = DateTime::parse_from_rfc3339("2026-03-30T14:22:18-05:00").expect("older");
        let newer = DateTime::parse_from_rfc3339("2026-03-30T15:22:18-05:00").expect("newer");
        let status = LintStatus::aggregate([LintStatus::Passed(older), LintStatus::Passed(newer)]);
        assert_eq!(status, LintStatus::Passed(newer));
    }

    fn write_latest(cache_root: &Path, project_root: &Path, run: &LintRun) {
        runtime::write_latest_under(cache_root, project_root, run).expect("write latest");
    }

    #[test]
    fn read_status_reads_latest_and_reports_missing_log() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        write_latest(cache_dir.path(), dir.path(), &run(LintRunStatus::Passed));
        assert!(matches!(
            read_status_under(cache_dir.path(), dir.path()),
            LintStatus::Passed(_)
        ));

        let missing = tempfile::tempdir().expect("tempdir");
        assert!(matches!(
            read_status_under(cache_dir.path(), missing.path()),
            LintStatus::NoLog
        ));
    }

    #[test]
    fn read_status_uses_latest_over_history() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        history::append_history_under(
            cache_dir.path(),
            dir.path(),
            &run(LintRunStatus::Failed),
            CacheRetentionPolicy::Unlimited,
        )
        .expect("append history");
        write_latest(cache_dir.path(), dir.path(), &run(LintRunStatus::Passed));
        assert!(
            matches!(
                read_status_under(cache_dir.path(), dir.path()),
                LintStatus::Passed(_)
            ),
            "should read latest.json, not older history"
        );
    }
}
