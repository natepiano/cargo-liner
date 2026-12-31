use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;

use super::pruning;
use super::pruning::ProtectedHistoryRun;
use super::pruning::PruneStats;
use crate::constants::LINTS_HISTORY_JSONL;
use crate::lint::indexed_cache_size;
use crate::lint::latest_lint_record;
use crate::lint::latest_lint_record::LatestLintRecord;
use crate::lint::paths;
use crate::lint::run::LintRun;
use crate::lint::run::LintRunStatus;
#[cfg(test)]
use crate::lint::support;
use crate::project::AbsolutePath;

/// The byte limit for retained lint artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheRetentionLimit {
    Unlimited,
    Bytes(u64),
}

pub(in crate::lint) fn history_path_under(cache_root: &Path, project_root: &Path) -> AbsolutePath {
    paths::project_dir_under(cache_root, project_root)
        .join(LINTS_HISTORY_JSONL)
        .into()
}

pub(in crate::lint) fn append_history_under(
    cache_root: &Path,
    project_root: &Path,
    run: &LintRun,
    cache_retention: CacheRetentionLimit,
) -> io::Result<PruneStats> {
    #[cfg(test)]
    support::assert_not_default_user_cache_root(cache_root);

    let path = history_path_under(cache_root, project_root);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json =
        serde_json::to_string(run).map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
    {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        writeln!(file, "{json}")?;
    }
    // Close the file before `prune_runs_under` measures the cache with
    // `tui_pane::total_bytes_under`. On Windows, the directory entry for a file open for append
    // updates its length on close. An open file could hide the appended line from pruning.
    let line_bytes = u64::try_from(json.len().saturating_add(1)).unwrap_or(u64::MAX);
    indexed_cache_size::adjust(cache_root, i64::try_from(line_bytes).unwrap_or(i64::MAX));
    match cache_retention {
        CacheRetentionLimit::Unlimited => Ok(PruneStats::default()),
        CacheRetentionLimit::Bytes(bytes) => pruning::prune_runs_under(
            cache_root,
            bytes,
            ProtectedHistoryRun {
                history_path: &path,
                run_id:       &run.run_id,
            },
        ),
    }
}

pub(in crate::lint) fn read_history_file(path: &Path) -> Vec<LintRun> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    reader
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<LintRun>(&line).ok())
        .collect()
}

pub fn read_history(project_root: &Path) -> Vec<LintRun> {
    read_history_under(&paths::cache_root(), project_root)
}

pub(in crate::lint) fn read_history_under(cache_root: &Path, project_root: &Path) -> Vec<LintRun> {
    let mut runs: Vec<LintRun> = read_history_file(&history_path_under(cache_root, project_root))
        .into_iter()
        .filter(|run| !matches!(run.status, LintRunStatus::Running))
        .collect();
    if let LatestLintRecord::Readable(latest_run) =
        latest_lint_record::read_latest_file(&paths::latest_path_under(cache_root, project_root))
        && !matches!(latest_run.status, LintRunStatus::Running)
        && runs
            .last()
            .is_none_or(|run| run.run_id != latest_run.run_id)
    {
        runs.push(latest_run);
    }

    runs.reverse();
    runs
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "history test operations must succeed")]
mod tests {
    use super::*;
    use crate::lint::latest_lint_record::write_latest_under;
    use crate::lint::run::LintRunDuration;
    use crate::lint::run::LintRunFinishTime;
    use crate::lint::run::run_with_commands;

    #[test]
    fn reads_newest_first_and_excludes_running_records() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let completed = LintRun {
            run_id:        "completed".to_string(),
            started_at:    "2026-04-01T18:00:00-04:00".to_string(),
            finished_at:   LintRunFinishTime::Recorded("2026-04-01T18:00:10-04:00".to_string()),
            duration_ms:   LintRunDuration::MeasuredMilliseconds(10_000),
            status:        LintRunStatus::Passed,
            commands:      Vec::new(),
            archive_bytes: 0,
        };
        let running = LintRun {
            run_id:        "running".to_string(),
            started_at:    "2026-04-01T18:05:00-04:00".to_string(),
            finished_at:   LintRunFinishTime::NotRecorded,
            duration_ms:   LintRunDuration::NotRecorded,
            status:        LintRunStatus::Running,
            commands:      Vec::new(),
            archive_bytes: 0,
        };

        append_history_under(
            cache_dir.path(),
            project_dir.path(),
            &completed,
            CacheRetentionLimit::Unlimited,
        )
        .expect("append history");
        append_history_under(
            cache_dir.path(),
            project_dir.path(),
            &running,
            CacheRetentionLimit::Unlimited,
        )
        .expect("append running history");
        write_latest_under(cache_dir.path(), project_dir.path(), &running).expect("write latest");

        let runs = read_history_under(cache_dir.path(), project_dir.path());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, "completed");
    }

    #[test]
    fn latest_final_run_does_not_duplicate_completed_history() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let completed = LintRun {
            run_id:        "same-run".to_string(),
            started_at:    "2026-04-01T18:00:00-04:00".to_string(),
            finished_at:   LintRunFinishTime::Recorded("2026-04-01T18:00:10-04:00".to_string()),
            duration_ms:   LintRunDuration::MeasuredMilliseconds(10_000),
            status:        LintRunStatus::Passed,
            commands:      Vec::new(),
            archive_bytes: 0,
        };

        append_history_under(
            cache_dir.path(),
            project_dir.path(),
            &completed,
            CacheRetentionLimit::Unlimited,
        )
        .expect("append history");
        write_latest_under(cache_dir.path(), project_dir.path(), &completed).expect("write latest");

        let runs = read_history_under(cache_dir.path(), project_dir.path());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, "same-run");
    }

    #[test]
    fn no_cache_size_returns_zero_stats() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");

        let completed = run_with_commands("run-unlimited", "2026-04-01T18:00:00-04:00");

        let stats = append_history_under(
            cache_dir.path(),
            project_dir.path(),
            &completed,
            CacheRetentionLimit::Unlimited,
        )
        .expect("append");

        assert_eq!(stats.runs_evicted, 0);
        assert_eq!(stats.bytes_reclaimed, 0);
    }
}
