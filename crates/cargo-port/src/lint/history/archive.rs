use std::io;
use std::path::Path;

#[cfg(test)]
pub(super) use self::tests::archive_run_with_logs;
#[cfg(test)]
pub(super) use self::tests::run_with_commands;
use crate::lint::cache_size_index;
use crate::lint::paths;
use crate::lint::run::LintRun;

/// `ArchiveDirectory` keeps `archive_run_output` lazy until a source log exists.
enum ArchiveDirectory {
    Uninitialized,
    Ready,
}

/// Archive command output from rolling `*-latest.log` files into a stable
/// per-run directory: `runs/{run_id}/{command_name}.log`.
///
/// Returns a clone of the run with `log_file` paths updated to point at the
/// archived location. The original `*-latest.log` files are left in place as
/// convenience pointers for the current run.
pub(in crate::lint) fn archive_run_output(
    cache_root: &Path,
    project_root: &Path,
    run: &LintRun,
) -> io::Result<LintRun> {
    #[cfg(test)]
    paths::assert_not_default_user_cache_root(cache_root);

    let project_dir = paths::project_dir_under(cache_root, project_root);
    let output_dir = paths::output_dir_under(cache_root, project_root);
    let run_dir = output_dir.join("runs").join(&run.run_id);

    let mut archived = run.clone();
    let mut archive_directory = ArchiveDirectory::Uninitialized;

    let mut archived_bytes: u64 = 0;
    for command in &mut archived.commands {
        let archived_name = format!("{}.log", command.name);
        let archived_rel = format!("runs/{}/{archived_name}", run.run_id);

        // Resolve `source` from `command.log_file` under `project_dir` before
        // assigning `archived_rel` to that field.
        let source = project_dir.join(&command.log_file);
        command.log_file = archived_rel;

        if source.exists() {
            match archive_directory {
                ArchiveDirectory::Uninitialized => {
                    std::fs::create_dir_all(&run_dir)?;
                    archive_directory = ArchiveDirectory::Ready;
                },
                ArchiveDirectory::Ready => {},
            }
            let dest = run_dir.join(&archived_name);
            archived_bytes = archived_bytes.saturating_add(std::fs::copy(&source, &dest)?);
        }
    }

    if archived_bytes > 0 {
        cache_size_index::adjust(
            cache_root,
            i64::try_from(archived_bytes).unwrap_or(i64::MAX),
        );
    }
    archived.archive_bytes = archived_bytes;
    Ok(archived)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "history test operations must succeed")]
mod tests {
    use super::*;
    use crate::lint::command::LintCommand;
    use crate::lint::command::LintCommandDuration;
    use crate::lint::command::LintCommandExitCode;
    use crate::lint::command::LintCommandStatus;
    use crate::lint::run::LintRunDuration;
    use crate::lint::run::LintRunFinishTime;
    use crate::lint::run::LintRunStatus;

    pub(in crate::lint::history) fn run_with_commands(run_id: &str, started_at: &str) -> LintRun {
        LintRun {
            run_id:        run_id.to_string(),
            started_at:    started_at.to_string(),
            finished_at:   LintRunFinishTime::Recorded(started_at.to_string()),
            duration_ms:   LintRunDuration::MeasuredMilliseconds(5_000),
            status:        LintRunStatus::Passed,
            commands:      vec![
                LintCommand {
                    name:        "clippy".to_string(),
                    command:     "cargo clippy".to_string(),
                    status:      LintCommandStatus::Passed,
                    duration_ms: LintCommandDuration::MeasuredMilliseconds(3_000),
                    exit_code:   LintCommandExitCode::Recorded(0),
                    log_file:    "clippy-latest.log".to_string(),
                },
                LintCommand {
                    name:        "mend".to_string(),
                    command:     "cargo mend".to_string(),
                    status:      LintCommandStatus::Passed,
                    duration_ms: LintCommandDuration::MeasuredMilliseconds(2_000),
                    exit_code:   LintCommandExitCode::Recorded(0),
                    log_file:    "mend-latest.log".to_string(),
                },
            ],
            archive_bytes: 0,
        }
    }

    fn write_fake_logs(cache_root: &Path, project_root: &Path, content: &str) {
        let output_dir = paths::output_dir_under(cache_root, project_root);
        std::fs::create_dir_all(&output_dir).expect("create output dir");
        std::fs::write(
            output_dir.join("clippy-latest.log"),
            format!("clippy: {content}\n"),
        )
        .expect("write clippy log");
        std::fs::write(
            output_dir.join("mend-latest.log"),
            format!("mend: {content}\n"),
        )
        .expect("write mend log");
    }

    pub(in crate::lint::history) fn archive_run_with_logs(
        cache_root: &Path,
        project_root: &Path,
        run_id: &str,
        started_at: &str,
        content: &str,
    ) -> LintRun {
        let run = run_with_commands(run_id, started_at);
        write_fake_logs(cache_root, project_root, content);
        archive_run_output(cache_root, project_root, &run).expect("archive run")
    }

    #[test]
    fn archive_run_copies_logs_to_run_id_directory() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let completed = run_with_commands("run-abc", "2026-04-04T10:00:00-04:00");

        write_fake_logs(cache_dir.path(), project_dir.path(), "test output");
        let archived =
            archive_run_output(cache_dir.path(), project_dir.path(), &completed).expect("archive");

        // `archived.commands[*].log_file` should point into `runs/{run_id}/` after
        // `archive_run_output`.
        assert_eq!(archived.commands.len(), 2);
        assert_eq!(archived.commands[0].log_file, "runs/run-abc/clippy.log");
        assert_eq!(archived.commands[1].log_file, "runs/run-abc/mend.log");

        // `run_dir` should contain both command log files copied by
        // `archive_run_output`.
        let project_cache = paths::project_dir_under(cache_dir.path(), project_dir.path());
        let run_dir = project_cache.join("runs/run-abc");
        assert!(run_dir.join("clippy.log").exists());
        assert!(run_dir.join("mend.log").exists());

        // `clippy_content` should equal the original log content from `write_fake_logs`.
        let clippy_content = std::fs::read_to_string(run_dir.join("clippy.log")).expect("read");
        assert_eq!(clippy_content, "clippy: test output\n");

        // `archived.archive_bytes` sums `clippy_bytes` and `mend_bytes` once during
        // `archive_run_output`, so history reads never walk the archive directory.
        let clippy_bytes = std::fs::metadata(run_dir.join("clippy.log"))
            .expect("clippy meta")
            .len();
        let mend_bytes = std::fs::metadata(run_dir.join("mend.log"))
            .expect("mend meta")
            .len();
        assert!(clippy_bytes > 0 && mend_bytes > 0);
        assert_eq!(archived.archive_bytes, clippy_bytes + mend_bytes);

        // `output_dir` should retain clippy-latest.log and mend-latest.log as
        // convenience copies after archiving.
        let output_dir = paths::output_dir_under(cache_dir.path(), project_dir.path());
        assert!(output_dir.join("clippy-latest.log").exists());
        assert!(output_dir.join("mend-latest.log").exists());
    }

    #[test]
    fn archive_run_with_missing_logs_still_succeeds() {
        let cache_dir = tempfile::tempdir().expect("tempdir");
        let project_dir = tempfile::tempdir().expect("tempdir");
        let completed = run_with_commands("run-missing", "2026-04-04T10:00:00-04:00");

        // Call `archive_run_output` without `write_fake_logs`; missing logs must
        // not fail archiving.
        let archived =
            archive_run_output(cache_dir.path(), project_dir.path(), &completed).expect("archive");

        // `archived.commands[0].log_file` changes even when its source log is absent.
        assert_eq!(archived.commands[0].log_file, "runs/run-missing/clippy.log");

        // `run_dir` contains no clippy.log because `archive_run_output` had no
        // source log to copy.
        let project_cache = paths::project_dir_under(cache_dir.path(), project_dir.path());
        let run_dir = project_cache.join("runs/run-missing");
        assert!(!run_dir.join("clippy.log").exists());

        // `archived.archive_bytes` is zero because `archive_run_output` copied no logs.
        assert_eq!(archived.archive_bytes, 0);
    }
}
