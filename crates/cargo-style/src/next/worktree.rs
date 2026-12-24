//! Capture reserved source paths in a temporary Git repository.

use std::collections::BTreeSet;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

use crate::finding_source;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::git_objects;
use crate::outside_reads;
use crate::tip_reads;

#[derive(Default)]
pub(super) enum WorktreeEnd {
    #[default]
    Committed,
    Snapshot(WorktreeSnapshot),
}

pub(super) struct WorktreeSnapshot {
    repository:        TempDir,
    pub(super) commit: String,
}

impl WorktreeEnd {
    pub(super) fn read(
        worktree: &Path,
        branch: &str,
        head: &str,
        paths: &HashSet<String>,
    ) -> Result<Self, FindingSourceFailure> {
        if !outside_reads::is_dir(worktree) {
            return Ok(Self::Committed);
        }
        let output =
            git_objects::recorded_output(Command::new("git").arg("-C").arg(worktree).args([
                "symbolic-ref",
                "--quiet",
                "HEAD",
            ]))
            .map_err(|source| FindingSourceFailure::GitStart {
                command: "symbolic-ref",
                source,
            })?;
        if output.status.code() == Some(1) {
            return Ok(Self::Committed);
        }
        let branch_at_head = finding_source::successful("symbolic-ref", output)?;
        if finding_source::git_text("symbolic-ref", &branch_at_head)?.trim() != branch {
            return Ok(Self::Committed);
        }
        tip_reads::outside();
        Ok(Self::Snapshot(WorktreeSnapshot::read(
            worktree, head, paths,
        )?))
    }
}

impl WorktreeSnapshot {
    fn read(
        worktree: &Path,
        head: &str,
        paths: &HashSet<String>,
    ) -> Result<Self, FindingSourceFailure> {
        let repository = tempfile::tempdir().map_err(FindingSourceFailure::Snapshot)?;
        let format = read_git(worktree, "rev-parse", &["--show-object-format"])?;
        let objects = read_git(
            worktree,
            "rev-parse",
            &["--path-format=absolute", "--git-path", "objects"],
        )?;
        read_git(
            repository.path(),
            "init",
            &[
                "--bare",
                "--quiet",
                "--template=",
                &format!("--object-format={format}"),
            ],
        )?;
        fs::write(
            repository.path().join("objects/info/alternates"),
            format!("{objects}\n"),
        )
        .map_err(FindingSourceFailure::Snapshot)?;
        let snapshot = |command, arguments: &[&str]| {
            snapshot_git(repository.path(), worktree, command, arguments)
        };
        let _ = snapshot("read-tree", &[head])?;
        let requested = sources(worktree, head, paths)?;
        if !requested.is_empty() {
            let mut arguments = vec!["-A", "--"];
            arguments.extend(requested.iter().map(String::as_str));
            let _ = snapshot("add", &arguments)?;
        }
        let tree = snapshot("write-tree", &[])?;
        let commit = snapshot(
            "commit-tree",
            &[
                "--no-gpg-sign",
                tree.trim(),
                "-p",
                head,
                "-m",
                "style-footprint",
            ],
        )?;
        Ok(Self {
            repository,
            commit: commit.trim().to_owned(),
        })
    }

    pub(super) fn source(&self) -> Result<FindingSource<'_>, FindingSourceFailure> {
        FindingSource::open(self.repository.path())
    }
}

fn sources(
    worktree: &Path,
    head: &str,
    paths: &HashSet<String>,
) -> Result<BTreeSet<String>, FindingSourceFailure> {
    if paths.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut requested: Vec<_> = paths
        .iter()
        .map(|path| format!(":(literal){path}"))
        .collect();
    requested.sort_unstable();
    let mut arguments = vec!["-rz", "--name-only", head, "--"];
    arguments.extend(requested.iter().map(String::as_str));
    let output = finding_source::git(worktree, "ls-tree", &arguments)?;
    let output = finding_source::successful("ls-tree", output)?;
    let tracked = finding_source::git_text("ls-tree", &output)?
        .split('\0')
        .filter(|path| !path.is_empty());
    let present = paths
        .iter()
        .filter(|path| fs::symlink_metadata(worktree.join(path)).is_ok())
        .map(String::as_str);
    Ok(tracked
        .chain(present)
        .map(|path| format!(":(literal){path}"))
        .collect())
}

fn read_git(
    repo: &Path,
    command: &'static str,
    arguments: &[&str],
) -> Result<String, FindingSourceFailure> {
    let output = finding_source::git(repo, command, arguments)?;
    let bytes = finding_source::successful(command, output)?;
    Ok(finding_source::git_text(command, &bytes)?.trim().to_owned())
}

fn snapshot_git(
    repository: &Path,
    worktree: &Path,
    command: &'static str,
    arguments: &[&str],
) -> Result<String, FindingSourceFailure> {
    let output = git_objects::output(
        Command::new("git")
            .arg("-C")
            .arg(worktree)
            .arg(command)
            .args(arguments)
            .env("GIT_INDEX_FILE", repository.join("index"))
            .env("GIT_OBJECT_DIRECTORY", repository.join("objects")),
    )
    .map_err(|source| FindingSourceFailure::GitStart { command, source })?;
    let bytes = finding_source::successful(command, output)?;
    Ok(finding_source::git_text(command, &bytes)?.to_owned())
}
