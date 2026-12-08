use std::fs::File;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::path::Path;

use walkdir::WalkDir;

use crate::constants::LINTS_HISTORY_JSONL;
use crate::lint::run::LintRun;
use crate::project::AbsolutePath;

/// A run's history line and archive location.
#[derive(Debug)]
pub(super) struct PrunableRun {
    pub(super) history_path:      AbsolutePath,
    pub(super) line_index:        usize,
    pub(super) sort_key:          i64,
    pub(super) run_id:            String,
    /// Project cache directory containing `runs/{run_id}/` archives.
    pub(super) project_cache_dir: AbsolutePath,
}

/// Collect runs from all history files with their line indices and archive locations.
pub(super) fn collect_prunable_runs(
    cache_root: &Path,
    sort_key: impl Fn(&LintRun) -> i64,
) -> io::Result<Vec<PrunableRun>> {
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
                sort_key: sort_key(&run),
                run_id: run.run_id,
                project_cache_dir: project_cache_dir.clone(),
            });
        }
    }

    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::constants::LINTS_LATEST_JSON;
    use crate::lint::run::LintRunStatus;
    use crate::lint::run::lint_run_fixture;

    #[test]
    fn candidate_keeps_history_line_index_after_invalid_json() -> io::Result<()> {
        let cache_dir = tempfile::tempdir()?;
        let project_cache_dir = cache_dir.path().join("project");
        std::fs::create_dir(&project_cache_dir)?;
        let history_path = project_cache_dir.join(LINTS_HISTORY_JSONL);
        let run = lint_run_fixture(LintRunStatus::Passed);
        let json = serde_json::to_string(&run).map_err(io::Error::other)?;
        std::fs::write(&history_path, format!("invalid\n{json}\n"))?;

        let candidates = collect_prunable_runs(cache_dir.path(), |_| 42)?;

        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.history_path, AbsolutePath::from(history_path));
        assert_eq!(candidate.line_index, 1);
        assert_eq!(candidate.sort_key, 42);
        assert_eq!(candidate.run_id, run.run_id);
        assert_eq!(
            candidate.project_cache_dir,
            AbsolutePath::from(project_cache_dir)
        );
        Ok(())
    }

    #[test]
    fn collects_history_from_each_project() -> io::Result<()> {
        let cache_dir = tempfile::tempdir()?;
        let mut run = lint_run_fixture(LintRunStatus::Passed);
        for project in ["first", "second"] {
            let project_cache_dir = cache_dir.path().join(project);
            std::fs::create_dir(&project_cache_dir)?;
            project.clone_into(&mut run.run_id);
            let json = serde_json::to_vec(&run).map_err(io::Error::other)?;
            std::fs::write(project_cache_dir.join(LINTS_HISTORY_JSONL), &json)?;
            std::fs::write(project_cache_dir.join(LINTS_LATEST_JSON), json)?;
        }

        let candidates = collect_prunable_runs(cache_dir.path(), |_| 0)?;
        let mut run_ids: Vec<_> = candidates
            .iter()
            .map(|candidate| candidate.run_id.as_str())
            .collect();
        run_ids.sort_unstable();
        assert_eq!(run_ids, ["first", "second"]);
        Ok(())
    }
}
