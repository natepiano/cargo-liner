use std::path::Path;

use super::LintRun;
use super::LintRunDuration;
use super::LintRunFinishTime;
use super::LintRunStatus;
use crate::cache_paths;
use crate::constants::LINTS_CACHE_DIR;

pub(super) fn assert_not_default_user_cache_root(cache_root: &Path) {
    let default_lint_root = cache_paths::default_app_cache_root().join(LINTS_CACHE_DIR);
    assert_ne!(
        cache_root,
        default_lint_root.as_path(),
        "tests must write lint artifacts under a temp cache root, not {}",
        default_lint_root.display(),
    );
}

pub(super) fn run(status: LintRunStatus) -> LintRun {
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
