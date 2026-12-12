use std::path::Path;

use super::cached_status::CachedLintStatus;
use super::history_file;
use super::latest_lint_record;
use super::latest_lint_record::LatestLintRecord;
use super::paths;
use super::run::LintRunStatus;
use super::run_lock;
use crate::constants::LINTS_HISTORY_JSONL;
use crate::constants::LINTS_LATEST_JSON;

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

#[cfg(test)]
mod tests {
    use std::fs::File;

    use anyhow::Context;

    use super::read_status_from_disk;
    use crate::constants::LINTS_RUN_LOCK;
    use crate::lint::history;
    use crate::lint::history::CacheRetentionPolicy;
    use crate::lint::latest_lint_record;
    use crate::lint::paths;
    use crate::lint::run;
    use crate::lint::run::LintRunStatus;
    use crate::lint::status::LintStatus;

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
            CacheRetentionPolicy::Unlimited,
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
