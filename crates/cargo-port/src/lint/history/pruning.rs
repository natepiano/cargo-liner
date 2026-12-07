use std::collections::HashMap;
use std::collections::HashSet;
use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::Write;
use std::path::Path;

use tui_pane::file_size_or_zero;
use tui_pane::parse_rfc3339_timestamp;
use tui_pane::total_bytes_under;
use walkdir::WalkDir;

use crate::constants::LINTS_HISTORY_JSONL;
use crate::lint::cache_size_index;
use crate::lint::run::LintRun;
use crate::lint::run::LintRunFinishTime;
use crate::project::AbsolutePath;

/// The byte budget for retained lint artifacts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::lint) enum CacheRetentionPolicy {
    #[default]
    Unlimited,
    Limited {
        bytes: u64,
    },
}

#[derive(Clone, Copy)]
pub(super) struct ProtectedHistoryRun<'a> {
    pub(super) history_path: &'a Path,
    pub(super) run_id:       &'a str,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::lint) struct PruneStats {
    pub runs_evicted:    usize,
    pub bytes_reclaimed: u64,
}

/// `PruningProgress` selects the next batch or stops once both pruning goals are met.
enum PruningProgress {
    ContinueBatch,
    AdvanceBatch,
    Complete,
}

impl PruningProgress {
    const fn classify(reclaimed: u64, target: u64, total_bytes: u64, cache_size: u64) -> Self {
        if reclaimed < target {
            Self::ContinueBatch
        } else if total_bytes > cache_size {
            Self::AdvanceBatch
        } else {
            Self::Complete
        }
    }
}

/// A single run in a single history file, with enough context to remove it
/// and its archived output directory.
#[derive(Debug)]
struct PrunableRun {
    history_path:      AbsolutePath,
    line_index:        usize,
    sort_key:          i64,
    run_id:            String,
    /// Project cache directory containing `runs/{run_id}/` archives.
    project_cache_dir: AbsolutePath,
}

fn history_line_sort_key(run: &LintRun) -> i64 {
    match &run.finished_at {
        LintRunFinishTime::Recorded(value) => parse_rfc3339_timestamp(value).ok(),
        LintRunFinishTime::NotRecorded => None,
    }
    .or_else(|| parse_rfc3339_timestamp(&run.started_at).ok())
    .map_or(i64::MIN, |timestamp| timestamp.timestamp_millis())
}

/// Collect all runs across all history files, paired with their archive
/// output directory.
fn collect_prunable_runs(cache_root: &Path) -> io::Result<Vec<PrunableRun>> {
    let mut runs = Vec::new();

    for history_pb in WalkDir::new(cache_root)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .filter(|entry| entry.file_name() == LINTS_HISTORY_JSONL)
        .map(walkdir::DirEntry::into_path)
    {
        let history_path = AbsolutePath::from(history_pb);
        let project_cache_dir = history_path
            .parent()
            .map_or_else(|| "/".into(), AbsolutePath::from);

        let file = File::open(&*history_path)?;
        let reader = BufReader::new(file);
        for (line_index, line) in reader.lines().enumerate() {
            let line = line?;
            let Ok(run) = serde_json::from_str::<LintRun>(&line) else {
                continue;
            };
            runs.push(PrunableRun {
                history_path: history_path.clone(),
                line_index,
                sort_key: history_line_sort_key(&run),
                run_id: run.run_id,
                project_cache_dir: project_cache_dir.clone(),
            });
        }
    }

    Ok(runs)
}

fn rewrite_history_file(path: &Path, kept_indices: &[usize]) -> io::Result<()> {
    if kept_indices.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) | Err(_) => return Ok(()),
        }
    }

    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let all_lines: Vec<String> = reader.lines().map_while(Result::ok).collect();

    let tmp_path = path.with_extension("jsonl.tmp");
    let mut out = File::create(&tmp_path)?;
    for &index in kept_indices {
        if let Some(line) = all_lines.get(index) {
            writeln!(out, "{line}")?;
        }
    }
    std::fs::rename(tmp_path, path)
}

/// Remove the oldest complete runs (history line + archived output directory)
/// in fixed 5%-of-cache-size batches until total bytes fall within the limit.
///
/// Why: trimming to exactly the cache limit causes the very next append to
/// re-trigger eviction. Reclaiming a fixed chunk per call leaves headroom.
/// The chunk is 5% of the cache limit, recorded in bytes up-front so repeated
/// batches do not shrink as the cache drains.
///
/// `ProtectedHistoryRun` identifies the run that `append_history_under` added.
/// Keep that run even if removing every older run leaves the cache over its limit.
pub(super) fn prune_runs_under(
    cache_root: &Path,
    cache_size: u64,
    protected: ProtectedHistoryRun<'_>,
) -> io::Result<PruneStats> {
    let bytes_before = total_bytes_under(cache_root);
    if bytes_before <= cache_size {
        return Ok(PruneStats::default());
    }

    let mut total_bytes = bytes_before;
    let mut runs = collect_prunable_runs(cache_root)?;
    if runs.is_empty() {
        return Ok(PruneStats::default());
    }

    // Sort `runs` by `PrunableRun::sort_key`, then history path and line index,
    // so the least-recent runs are evicted first.
    runs.sort_unstable_by(|lhs, rhs| {
        lhs.sort_key
            .cmp(&rhs.sort_key)
            .then_with(|| lhs.history_path.cmp(&rhs.history_path))
            .then_with(|| lhs.line_index.cmp(&rhs.line_index))
    });

    let batch_bytes = (cache_size / 20).max(1);
    let mut target = batch_bytes;
    let mut reclaimed: u64 = 0;

    // `removed` maps each `PrunableRun::history_path` to the history line indices
    // to remove.
    let mut removed: HashMap<AbsolutePath, Vec<usize>> = HashMap::new();
    let mut runs_evicted: usize = 0;

    for run in &runs {
        match PruningProgress::classify(reclaimed, target, total_bytes, cache_size) {
            PruningProgress::Complete => break,
            PruningProgress::ContinueBatch | PruningProgress::AdvanceBatch => {},
        }

        if run.history_path.as_path() == protected.history_path && run.run_id == protected.run_id {
            continue;
        }

        // Remove `run_dir`, derived from `run.project_cache_dir` and `run.run_id`,
        // and subtract its bytes.
        let run_dir = run.project_cache_dir.join("runs").join(&run.run_id);
        if run_dir.is_dir() {
            let dir_bytes = total_bytes_under(&run_dir);
            std::fs::remove_dir_all(&run_dir).ok();
            total_bytes = total_bytes.saturating_sub(dir_bytes);
            reclaimed = reclaimed.saturating_add(dir_bytes);
        }

        removed
            .entry(run.history_path.clone())
            .or_default()
            .push(run.line_index);
        runs_evicted += 1;

        // When `reclaimed` reaches `target` but `total_bytes` exceeds `cache_size`,
        // advance `target` to the next `batch_bytes` multiple, preserving fixed
        // 5% batches.
        match PruningProgress::classify(reclaimed, target, total_bytes, cache_size) {
            PruningProgress::AdvanceBatch => {
                let batches_done = reclaimed / batch_bytes;
                target = batches_done.saturating_add(1).saturating_mul(batch_bytes);
            },
            PruningProgress::ContinueBatch | PruningProgress::Complete => {},
        }
    }

    // For each `history_path` in `removed`, `rewrite_history_file` keeps only
    // indices outside `removed_set`.
    for (history_path, removed_indices) in &removed {
        let file = File::open(history_path)?;
        let reader = BufReader::new(file);
        let line_count = reader.lines().count();

        let removed_set: HashSet<usize> = removed_indices.iter().copied().collect();
        let kept: Vec<usize> = (0..line_count)
            .filter(|index| !removed_set.contains(index))
            .collect();

        // Subtract `file_before - file_after` after `rewrite_history_file` from
        // `total_bytes` to account for deleted history lines.
        let file_before = file_size_or_zero(history_path.as_path());
        rewrite_history_file(history_path, &kept)?;
        let file_after = file_size_or_zero(history_path.as_path());
        total_bytes = total_bytes.saturating_sub(file_before.saturating_sub(file_after));
    }

    let _ = cache_size_index::write(cache_root, total_bytes);
    Ok(PruneStats {
        runs_evicted,
        bytes_reclaimed: bytes_before.saturating_sub(total_bytes),
    })
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "history test operations must succeed")]
mod tests {
    use super::*;
    use crate::lint::history::archive;
    use crate::lint::history::records;
    use crate::lint::paths;

    fn append_archived_run(
        cache_root: &Path,
        project_root: &Path,
        run: &LintRun,
        cache_retention: CacheRetentionPolicy,
    ) -> PruneStats {
        records::append_history_under(cache_root, project_root, run, cache_retention)
            .expect("append run")
    }

    #[test]
    fn prune_removes_oldest_run_directory_and_history_line() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");

        let older = archive::archive_run_with_logs(
            cache_dir.path(),
            project_dir.path(),
            "run-older",
            "2026-04-01T18:00:00-04:00",
            "older output with padding to exceed batch size",
        );
        append_archived_run(
            cache_dir.path(),
            project_dir.path(),
            &older,
            CacheRetentionPolicy::Unlimited,
        );

        let newer = archive::archive_run_with_logs(
            cache_dir.path(),
            project_dir.path(),
            "run-newer",
            "2026-04-01T19:00:00-04:00",
            "newer output with padding to exceed batch size",
        );

        // Measure total bytes with both runs fully on disk. The cache size must be
        // small enough that keeping both exceeds it, but large enough that the
        // newer run alone fits. We subtract the older run's archived log bytes
        // to create that pressure.
        let total_before_append = total_bytes_under(cache_dir.path());
        let newer_line_bytes = serde_json::to_string(&newer).expect("serialize").len() as u64 + 1;
        let cache_size = total_before_append + newer_line_bytes - 1;

        append_archived_run(
            cache_dir.path(),
            project_dir.path(),
            &newer,
            CacheRetentionPolicy::Limited { bytes: cache_size },
        );

        // `read_history_under` returns only the `newer` run after pruning.
        let runs = records::read_history_under(cache_dir.path(), project_dir.path());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, "run-newer");

        // `project_cache/runs/run-older` should be removed by `append_archived_run` pruning.
        let project_cache = paths::project_dir_under(cache_dir.path(), project_dir.path());
        assert!(
            !project_cache.join("runs/run-older").exists(),
            "older run directory should be pruned"
        );

        // `project_cache/runs/run-newer` should survive `append_archived_run` pruning.
        assert!(
            project_cache.join("runs/run-newer").exists(),
            "newer run directory should survive"
        );
    }

    #[test]
    fn prune_across_projects_removes_globally_oldest() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_a = tempfile::tempdir().expect("tempdir");
        let project_b = tempfile::tempdir().expect("tempdir");

        let old_a = archive::archive_run_with_logs(
            cache_dir.path(),
            project_a.path(),
            "run-old-a",
            "2026-04-01T17:00:00-04:00",
            "project-a output with padding to exceed batch size",
        );
        append_archived_run(
            cache_dir.path(),
            project_a.path(),
            &old_a,
            CacheRetentionPolicy::Unlimited,
        );

        let new_b = archive::archive_run_with_logs(
            cache_dir.path(),
            project_b.path(),
            "run-new-b",
            "2026-04-01T20:00:00-04:00",
            "project-b output with padding to exceed batch size",
        );

        // `cache_size` is `total_before_append + new_b_line_bytes - 1`, forcing
        // pruning of `old_a` to fit while retaining `new_b`.
        let total_before_append = total_bytes_under(cache_dir.path());
        let new_b_line_bytes = serde_json::to_string(&new_b).expect("serialize").len() as u64 + 1;
        let cache_size = total_before_append + new_b_line_bytes - 1;

        append_archived_run(
            cache_dir.path(),
            project_b.path(),
            &new_b,
            CacheRetentionPolicy::Limited { bytes: cache_size },
        );

        // `read_history_under` for `project_a` yields empty `runs_a` after pruning
        // the older run.
        let runs_a = records::read_history_under(cache_dir.path(), project_a.path());
        assert!(runs_a.is_empty(), "older project A run should be pruned");

        // `read_history_under` for `project_b` retains `new_b` in `runs_b`.
        let runs_b = records::read_history_under(cache_dir.path(), project_b.path());
        assert_eq!(runs_b.len(), 1);
        assert_eq!(runs_b[0].run_id, "run-new-b");

        // `cache_a/runs/run-old-a` should be absent after pruning `old_a`.
        let cache_a = paths::project_dir_under(cache_dir.path(), project_a.path());
        assert!(
            !cache_a.join("runs/run-old-a").exists(),
            "pruned run directory should be deleted"
        );
    }

    #[test]
    fn prune_no_op_when_under_cache_size() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");

        let completed = archive::archive_run_with_logs(
            cache_dir.path(),
            project_dir.path(),
            "run-keep",
            "2026-04-01T18:00:00-04:00",
            "keep this output",
        );

        // The large cache-size argument to `append_archived_run` keeps `completed`
        // and its archive.
        append_archived_run(
            cache_dir.path(),
            project_dir.path(),
            &completed,
            CacheRetentionPolicy::Limited {
                bytes: 10 * 1024 * 1024,
            },
        );

        let runs = records::read_history_under(cache_dir.path(), project_dir.path());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, "run-keep");

        let project_cache = paths::project_dir_under(cache_dir.path(), project_dir.path());
        assert!(project_cache.join("runs/run-keep").exists());
    }

    #[test]
    fn prune_returns_stats_about_evicted_runs() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");

        let older = archive::archive_run_with_logs(
            cache_dir.path(),
            project_dir.path(),
            "run-older",
            "2026-04-01T18:00:00-04:00",
            "older output with padding to exceed batch size",
        );
        append_archived_run(
            cache_dir.path(),
            project_dir.path(),
            &older,
            CacheRetentionPolicy::Unlimited,
        );

        let newer = archive::archive_run_with_logs(
            cache_dir.path(),
            project_dir.path(),
            "run-newer",
            "2026-04-01T19:00:00-04:00",
            "newer output with padding to exceed batch size",
        );

        let total_before = total_bytes_under(cache_dir.path());
        let newer_line = serde_json::to_string(&newer).expect("serialize").len() as u64 + 1;
        let cache_size = total_before + newer_line - 1;

        let stats = append_archived_run(
            cache_dir.path(),
            project_dir.path(),
            &newer,
            CacheRetentionPolicy::Limited { bytes: cache_size },
        );

        assert_eq!(stats.runs_evicted, 1);
        assert!(stats.bytes_reclaimed > 0);
    }

    #[test]
    fn prune_protects_just_appended_run_even_when_larger_than_cache() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");

        let older = archive::archive_run_with_logs(
            cache_dir.path(),
            project_dir.path(),
            "run-older",
            "2026-04-01T18:00:00-04:00",
            "older output",
        );
        append_archived_run(
            cache_dir.path(),
            project_dir.path(),
            &older,
            CacheRetentionPolicy::Unlimited,
        );

        // `huge_content` makes the `newer` run's archived logs exceed the cache budget.
        let huge_content = "x".repeat(10_000);
        let newer = archive::archive_run_with_logs(
            cache_dir.path(),
            project_dir.path(),
            "run-newer",
            "2026-04-01T19:00:00-04:00",
            &huge_content,
        );

        // `append_archived_run` gets a tiny cache limit: removing `older` cannot
        // fit the `newer` archive, but its protected just-appended `run_id` must
        // survive.
        let stats = append_archived_run(
            cache_dir.path(),
            project_dir.path(),
            &newer,
            CacheRetentionPolicy::Limited { bytes: 500 },
        );

        let runs = records::read_history_under(cache_dir.path(), project_dir.path());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].run_id, "run-newer");

        let project_cache = paths::project_dir_under(cache_dir.path(), project_dir.path());
        assert!(
            project_cache.join("runs/run-newer").exists(),
            "just-appended run directory should survive"
        );
        assert!(
            !project_cache.join("runs/run-older").exists(),
            "older run directory should be evicted"
        );
        assert_eq!(stats.runs_evicted, 1);
    }

    #[test]
    fn no_prune_returns_zero_stats() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");

        let completed = archive::archive_run_with_logs(
            cache_dir.path(),
            project_dir.path(),
            "run-keep",
            "2026-04-01T18:00:00-04:00",
            "keep this",
        );

        let stats = append_archived_run(
            cache_dir.path(),
            project_dir.path(),
            &completed,
            CacheRetentionPolicy::Limited {
                bytes: 10 * 1024 * 1024,
            },
        );

        assert_eq!(stats.runs_evicted, 0);
        assert_eq!(stats.bytes_reclaimed, 0);
    }
}
