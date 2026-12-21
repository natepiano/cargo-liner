use std::path::Path;

use tui_pane::total_bytes_under;

use crate::lint::cache_size_index;
use crate::lint::cache_size_index::IndexedCacheSize;
use crate::lint::paths;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheUsage {
    pub bytes: u64,
}

pub fn retained_cache_usage() -> CacheUsage { retained_cache_usage_under(&paths::cache_root()) }

fn retained_cache_usage_under(cache_root: &Path) -> CacheUsage {
    let bytes = match cache_size_index::read(cache_root) {
        IndexedCacheSize::Bytes(bytes) => bytes,
        IndexedCacheSize::RecountRequired => {
            let bytes = total_bytes_under(cache_root);
            let _ = cache_size_index::write(cache_root, bytes);
            bytes
        },
    };
    CacheUsage { bytes }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "history test operations must succeed")]
mod tests {
    use super::retained_cache_usage_under;
    use crate::lint::CacheRetentionLimit;
    use crate::lint::history::records;
    use crate::lint::latest_lint_record;
    use crate::lint::run::LintRun;
    use crate::lint::run::LintRunDuration;
    use crate::lint::run::LintRunFinishTime;
    use crate::lint::run::LintRunStatus;

    fn run(lint_run_status: LintRunStatus) -> LintRun {
        LintRun {
            run_id:        "run-1".to_string(),
            started_at:    "2026-03-30T14:22:01-05:00".to_string(),
            finished_at:   LintRunFinishTime::Recorded("2026-03-30T14:22:18-05:00".to_string()),
            duration_ms:   LintRunDuration::MeasuredMilliseconds(17_000),
            status:        lint_run_status,
            commands:      Vec::new(),
            archive_bytes: 0,
        }
    }

    #[test]
    fn retained_cache_usage_counts_latest_and_history_bytes() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let completed_lint_run = run(LintRunStatus::Passed);

        latest_lint_record::write_latest_under(
            cache_dir.path(),
            project_dir.path(),
            &completed_lint_run,
        )
        .expect("write latest");
        records::append_history_under(
            cache_dir.path(),
            project_dir.path(),
            &completed_lint_run,
            CacheRetentionLimit::Unlimited,
        )
        .expect("append history");

        let usage = retained_cache_usage_under(cache_dir.path());
        assert!(usage.bytes > 0);
    }
}
