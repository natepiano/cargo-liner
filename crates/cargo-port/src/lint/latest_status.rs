use std::path::Path;

use super::latest_lint_record;
use super::latest_lint_record::LatestLintRecord;
use super::paths;
use super::status;
use super::status::LintStatus;

pub fn read_status_under(cache_root: &Path, project_root: &Path) -> LintStatus {
    read_status_from_path(&paths::latest_path_under(cache_root, project_root))
}

fn read_status_from_path(path: &Path) -> LintStatus {
    match latest_lint_record::read_latest_file(path) {
        LatestLintRecord::Readable(run) => status::parse_run(&run),
        LatestLintRecord::Unavailable => LintStatus::NoLog,
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::*;
    use crate::lint::CacheRetentionLimit;
    use crate::lint::LintRun;
    use crate::lint::LintRunStatus;
    use crate::lint::history;
    use crate::lint::latest_lint_record::write_latest_under;
    use crate::lint::run::lint_run_fixture;

    fn write_latest(cache_root: &Path, project_root: &Path, run: &LintRun) {
        write_latest_under(cache_root, project_root, run).expect("write latest");
    }

    #[test]
    fn read_status_reads_latest_and_reports_missing_log() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let dir = tempfile::tempdir().expect("tempdir");
        write_latest(
            cache_dir.path(),
            dir.path(),
            &lint_run_fixture(LintRunStatus::Passed),
        );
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
            &lint_run_fixture(LintRunStatus::Failed),
            CacheRetentionLimit::Unlimited,
        )
        .expect("append history");
        write_latest(
            cache_dir.path(),
            dir.path(),
            &lint_run_fixture(LintRunStatus::Passed),
        );
        assert!(
            matches!(
                read_status_under(cache_dir.path(), dir.path()),
                LintStatus::Passed(_)
            ),
            "should read latest.json, not older history"
        );
    }
}
