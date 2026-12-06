use std::collections::HashMap;

use super::cached_status::CachedLintStatus;
use super::cached_status::CachedLintUpdate;
use super::run::LintRun;
#[cfg(test)]
use super::run::LintRunDuration;
#[cfg(test)]
use super::run::LintRunFinishTime;
use super::status;
use super::status::LintStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CachedLintAvailability<'a> {
    SupersededByLiveOrPending,
    Available(&'a CachedLintStatus),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveSizeLookup {
    UnknownRun,
    KnownBytes(u64),
}

/// Per-project lint state: run history and current status.
///
/// Private fields with methods maintain internal consistency.
/// The name matches the UI terminology for a unified domain model.
#[derive(Clone, Debug, Default)]
pub struct LintRuns {
    runs:          Vec<LintRun>,
    status:        LintStatus,
    /// Historical outcome and validated same-run start used by the startup sweep.
    cached_status: CachedLintStatus,
    /// Archive byte size per run, keyed by `run_id`. Populated eagerly on
    /// `set_runs` so UI reads never touch the filesystem.
    archive_bytes: HashMap<String, u64>,
}

impl LintRuns {
    pub fn runs(&self) -> &[LintRun] { &self.runs }

    pub const fn status(&self) -> &LintStatus { &self.status }

    /// Hydrated status with its same-run start time, unless a live or pending
    /// lint supersedes the historical result.
    pub const fn cached_status(&self) -> CachedLintAvailability<'_> {
        match self.status {
            LintStatus::Running(..) | LintStatus::Stale | LintStatus::Waiting => {
                CachedLintAvailability::SupersededByLiveOrPending
            },
            _ => CachedLintAvailability::Available(&self.cached_status),
        }
    }

    /// Apply a startup cache result without discarding its validated start.
    pub fn set_cached_status(&mut self, status: CachedLintStatus) {
        self.status = status.clone().into_lint_status();
        self.cached_status = status;
    }

    /// Return `KnownBytes` for an indexed run, including an empty archive with zero bytes.
    /// Return `UnknownRun` when `set_runs` has no entry for `run_id`.
    /// Renderers distinguish the missing archive from the empty archive to expose watcher or
    /// archive errors.
    pub fn archive_bytes(&self, run_id: &str) -> ArchiveSizeLookup {
        self.archive_bytes
            .get(run_id)
            .map_or(ArchiveSizeLookup::UnknownRun, |bytes| {
                ArchiveSizeLookup::KnownBytes(*bytes)
            })
    }

    /// Replace run history and derive status from the latest run. Archive
    /// sizes are read straight off each run (persisted when the run was
    /// archived), so this does no disk I/O and `archive_bytes` lookups stay
    /// O(1).
    pub fn set_runs(&mut self, runs: Vec<LintRun>) {
        self.status = runs.first().map_or(LintStatus::NoLog, status::parse_run);
        self.cached_status = runs
            .first()
            .and_then(|run| CachedLintStatus::try_from(run).ok())
            .unwrap_or_default();
        self.archive_bytes = runs
            .iter()
            .map(|run| (run.run_id.clone(), run.archive_bytes))
            .collect();
        self.runs = runs;
    }

    /// Replace run history from a cache load without replacing a live status
    /// that the on-disk history can't represent: a worker's `Running` run, or
    /// the `Stale` marker a paused/killed run leaves pending re-lint. Both are
    /// in-memory states, not terminal runs, so a history hydrate must not
    /// overwrite them with the prior terminal result.
    pub fn set_hydrated_runs(&mut self, runs: Vec<LintRun>) {
        let live_status = matches!(self.status, LintStatus::Running(..) | LintStatus::Stale)
            .then(|| self.status.clone());
        self.set_runs(runs);
        if let Some(status) = live_status {
            self.status = status;
        }
    }

    pub const fn set_status(&mut self, status: LintStatus) {
        if let CachedLintUpdate::ReplaceHistory(cached) =
            CachedLintStatus::without_start_time(&status)
        {
            self.cached_status = cached;
        }
        self.status = status;
    }

    pub fn clear_runs(&mut self) {
        self.runs.clear();
        self.archive_bytes.clear();
        self.status = LintStatus::NoLog;
        self.cached_status = CachedLintStatus::NoLog;
    }

    /// True iff `run_id` has an entry in the archive-size map. Distinct from
    /// `archive_bytes(run_id) == 0`, which could mean either "no entry" or
    /// "entry, zero bytes." Test-only — production code always asks for the
    /// size, never whether we know it.
    #[cfg(test)]
    pub fn has_archive_entry(&self, run_id: &str) -> bool {
        self.archive_bytes.contains_key(run_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lint::LintRunStatus;

    fn make_run(run_id: &str) -> LintRun {
        LintRun {
            run_id:        run_id.to_string(),
            started_at:    "2026-04-24T12:00:00Z".to_string(),
            finished_at:   LintRunFinishTime::Recorded("2026-04-24T12:00:01Z".to_string()),
            duration_ms:   LintRunDuration::MeasuredMilliseconds(1000),
            status:        LintRunStatus::Passed,
            commands:      Vec::new(),
            archive_bytes: 0,
        }
    }

    #[test]
    fn set_runs_populates_archive_entry_per_run() {
        let mut lr = LintRuns::default();
        lr.set_runs(vec![make_run("a"), make_run("b")]);

        assert!(lr.has_archive_entry("a"));
        assert!(lr.has_archive_entry("b"));
        assert!(!lr.has_archive_entry("c"));
    }

    #[test]
    fn archive_bytes_returns_unknown_for_unknown_run_id() {
        let lr = LintRuns::default();
        assert_eq!(
            lr.archive_bytes("nonexistent"),
            ArchiveSizeLookup::UnknownRun
        );
    }

    #[test]
    fn archive_bytes_returns_the_size_persisted_on_the_run() {
        // `LintRuns::archive_bytes` stores each run's `LintRun::archive_bytes` value.
        // `ArchiveSizeLookup` distinguishes an indexed archive from an unknown run.
        let mut lr = LintRuns::default();
        lr.set_runs(vec![make_run("a")]);
        assert_eq!(lr.archive_bytes("a"), ArchiveSizeLookup::KnownBytes(0));
        assert_eq!(
            lr.archive_bytes("not-a-real-run"),
            ArchiveSizeLookup::UnknownRun
        );
    }

    #[test]
    fn clear_runs_empties_archive_entries() {
        let mut lr = LintRuns::default();
        lr.set_runs(vec![make_run("a")]);
        assert!(lr.has_archive_entry("a"));

        lr.clear_runs();
        assert!(!lr.has_archive_entry("a"));
        assert_eq!(lr.runs(), []);
    }

    #[test]
    fn set_runs_replaces_previous_archive_entries() {
        let mut lr = LintRuns::default();
        lr.set_runs(vec![make_run("a")]);
        lr.set_runs(vec![make_run("b")]);

        assert!(!lr.has_archive_entry("a"), "old run's entry should be gone");
        assert!(lr.has_archive_entry("b"));
    }

    #[test]
    fn set_hydrated_runs_preserves_live_stale_over_prior_terminal() {
        // A paused/killed run publishes `LintStatus::Stale`; `LintRuns::set_hydrated_runs`
        // must not overwrite it with the prior passed run, or the killed lint
        // would read as settled-green instead of pending re-lint.
        let mut lr = LintRuns::default();
        lr.set_status(LintStatus::Stale);
        lr.set_hydrated_runs(vec![make_run("prior-pass")]);
        assert_eq!(lr.status(), &LintStatus::Stale);
    }

    #[test]
    fn cached_status_keeps_the_hydrated_run_start_and_skips_live_status() {
        let mut lr = LintRuns::default();
        assert_eq!(
            lr.cached_status(),
            CachedLintAvailability::Available(&CachedLintStatus::NoLog)
        );
        let terminal = make_run("terminal");
        let expected = CachedLintStatus::try_from(&terminal).ok();
        lr.set_runs(vec![terminal]);
        assert_eq!(
            lr.cached_status(),
            expected.as_ref().map_or(
                CachedLintAvailability::SupersededByLiveOrPending,
                CachedLintAvailability::Available,
            )
        );

        let mut running = make_run("running");
        running.status = LintRunStatus::Running;
        running.started_at = chrono::Utc::now().to_rfc3339();
        running.finished_at = LintRunFinishTime::NotRecorded;
        lr.set_runs(vec![running, make_run("prior-pass")]);
        assert_eq!(
            lr.cached_status(),
            CachedLintAvailability::SupersededByLiveOrPending
        );

        lr.set_status(LintStatus::Stale);
        assert_eq!(
            lr.cached_status(),
            CachedLintAvailability::SupersededByLiveOrPending
        );
        lr.set_hydrated_runs(vec![make_run("prior-pass")]);
        assert_eq!(
            lr.cached_status(),
            CachedLintAvailability::SupersededByLiveOrPending
        );
    }
}
