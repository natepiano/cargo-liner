//! The temporary git repository every scoped-proof and reachability test builds on.
//!
//! The fixture seeds one commit and hands back its object id as the phase start,
//! which is what both the patch-equivalence tests and the reachability tests
//! need. It lives in its own module because those tests sit in different files.
//!
//! The import functions make a history with `git fast-import`. [`path_log`] reads its commits.

use std::error::Error;
use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::io::Write as _;
use std::iter;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;

#[cfg(test)]
use cargo_berth_test_support::CommandDeadlineExt as _;
use cargo_berth_test_support::TestProcessGroup;
use cargo_berth_test_support::assert_success;
use cargo_berth_test_support::fixture_git_command;
use tempfile::TempDir;

use super::error::GitError;
use super::patch;
use super::patch::ScopedPatchComparison;
use super::paths;
use super::paths::INCURSION_ATTRIBUTION_RECORD_MARKER;
use super::paths::PathLogHistory;
use super::refs;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ScopeKind;

const INITIAL_PRIMARY: &str = "first\nsecond\nthird\n";
const INITIAL_SECONDARY: &str = "secondary\n";
pub(super) const PRIMARY_BACKUP_PATH: &str = "src/primary.rs~backup";
pub(super) const PRIMARY_PATH: &str = "src/primary.rs";
pub(super) const SCRIPT_PATH: &str = "scripts/run.sh";
pub(super) const SECONDARY_PATH: &str = "src/secondary.rs";
pub(super) const UNAVAILABLE_OBJECT_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

pub(super) type FixtureResult<T = ()> = Result<T, Box<dyn Error>>;

/// The marks of the parents of one commit and the text of each file that it writes.
pub(crate) type HistoryCommit<'a> = (&'a [usize], &'a [(&'a str, &'a str)]);

/// One commit of a path log and its paths.
type LoggedCommit = (GitObjectId, Vec<ReservationScopePath>);

pub(super) struct PatchEquivalenceFixture {
    repository:                  TempDir,
    pub(super) phase_start_head: GitObjectId,
}

impl PatchEquivalenceFixture {
    pub(super) fn new() -> FixtureResult<Self> {
        let repository = cargo_berth_test_support::copy_git_repository_seed(
            "scoped-patch-base",
            Self::build_seed,
        );
        let phase_start_head = refs::head_object_id(repository.path())?;
        Ok(Self {
            repository,
            phase_start_head,
        })
    }

    fn build_seed(root: &Path) -> FixtureResult {
        run_git(root, &["init", "--quiet", "--initial-branch", "main"])?;
        // Appending the seed identity keeps git init's repository format and
        // inherited configuration intact.
        fs::OpenOptions::new()
            .append(true)
            .open(root.join(".git/config"))?
            .write_all(b"\n[user]\n\temail = test@example.com\n\tname = Test User\n")?;
        write_file(root, PRIMARY_PATH, INITIAL_PRIMARY)?;
        write_file(root, SECONDARY_PATH, INITIAL_SECONDARY)?;
        write_file(root, SCRIPT_PATH, "#!/bin/sh\nexit 0\n")?;
        run_git(root, &["add", "."])?;
        run_git(root, &["commit", "--quiet", "-m", "initial"])?;
        Ok(())
    }

    pub(super) fn root(&self) -> &Path { self.repository.path() }

    pub(super) fn write(&self, path: &str, contents: &str) -> io::Result<()> {
        write_file(self.root(), path, contents)
    }

    pub(super) fn remove(&self, path: &str) -> io::Result<()> {
        fs::remove_file(self.root().join(path))
    }

    pub(super) fn git(&self, arguments: &[&str]) -> io::Result<()> {
        run_git(self.root(), arguments)
    }

    pub(super) fn commit(&self, message: &str) -> FixtureResult<GitObjectId> {
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "-m", message])?;
        Ok(refs::head_object_id(self.root())?)
    }

    pub(super) fn amend(&self, message: &str) -> FixtureResult<GitObjectId> {
        self.git(&["commit", "--quiet", "--amend", "-m", message])?;
        Ok(refs::head_object_id(self.root())?)
    }

    pub(super) fn reset_to_phase_start(&self) -> io::Result<()> {
        self.reset_to(&self.phase_start_head)
    }

    pub(super) fn reset_to(&self, target_git_object_id: &GitObjectId) -> io::Result<()> {
        self.git(&["reset", "--hard", &target_git_object_id.to_string()])
    }

    pub(super) fn set_executable(&self, path: &str) -> io::Result<()> {
        let path = self.root().join(path);
        let mut permissions = fs::metadata(&path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions)
    }

    pub(super) fn equivalence(
        &self,
        scopes: &ReservationScopeSet,
        protected_tip: &GitObjectId,
        target_git_object_id: &GitObjectId,
    ) -> Result<ScopedPatchComparison, GitError> {
        patch::scoped_patch_equivalence(
            self.root(),
            &self.phase_start_head,
            scopes,
            protected_tip,
            target_git_object_id,
        )
    }
}

pub(super) fn file_scopes(paths: &[&str]) -> FixtureResult<ReservationScopeSet> {
    scopes(paths, ScopeKind::File)
}

pub(super) fn tree_scopes(paths: &[&str]) -> FixtureResult<ReservationScopeSet> {
    scopes(paths, ScopeKind::Tree)
}

fn scopes(paths: &[&str], scope_kind: ScopeKind) -> FixtureResult<ReservationScopeSet> {
    let scopes = paths
        .iter()
        .map(|path| {
            Ok(ReservationScope {
                path: path.parse()?,
                kind: scope_kind,
            })
        })
        .collect::<FixtureResult<Vec<_>>>()?;
    Ok(ReservationScopeSet::try_from(scopes)?)
}

/// Import each commit with its marked parents. A commit without parents is a root.
pub(crate) fn import_commits(
    checkout: &Path,
    commits: &[HistoryCommit<'_>],
) -> FixtureResult<Vec<GitObjectId>> {
    let mut stream = String::new();
    for (index, (parents, files)) in commits.iter().enumerate() {
        let mark = index + 1;
        if parents.is_empty() {
            // Without a reset, the commit gets the last commit of the branch as its parent.
            writeln!(stream, "reset refs/heads/main")?;
        }
        write_commit_header(&mut stream, mark)?;
        for (parent, word) in parents
            .iter()
            .zip(iter::once("from").chain(iter::repeat("merge")))
        {
            writeln!(stream, "{word} :{parent}")?;
        }
        for (path, text) in *files {
            writeln!(
                stream,
                "M 100644 inline {path}\ndata {}\n{text}",
                text.len()
            )?;
        }
    }
    import(checkout, &stream)
}

/// Import one line of `count` commits. The first commit is the oldest.
pub(crate) fn import_line(checkout: &Path, count: usize) -> FixtureResult<Vec<GitObjectId>> {
    let mut history = String::new();
    for mark in 1..=count {
        write_commit_header(&mut history, mark)?;
    }
    import(checkout, &history)
}

/// Write the start of the commit `mark` to a `git fast-import` stream. Its files can follow.
fn write_commit_header(history: &mut String, mark: usize) -> fmt::Result {
    writeln!(
        history,
        "commit refs/heads/main\nmark :{mark}\n\
         committer Test <test@example.com> {} +0000\ndata 4\nWork",
        1_700_000_000 + mark
    )
}

/// Import a `git fast-import` stream that marks its commits from 1. The oldest commit is first.
fn import(checkout: &Path, history: &str) -> FixtureResult<Vec<GitObjectId>> {
    assert_success(
        &fixture_git_command()
            .args(["init", "--quiet", "--initial-branch", "main"])
            .current_dir(checkout)
            .bounded_output()?,
    );
    let import = TestProcessGroup::spawn(
        fixture_git_command()
            .args([
                "fast-import",
                "--quiet",
                "--export-marks=.git/fixture-marks",
            ])
            .current_dir(checkout)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?;
    assert_success(&import.output_with_input(history.as_bytes())?);
    fs::read_to_string(checkout.join(".git/fixture-marks"))?
        .lines()
        .map(|line| {
            let (_, commit) = line.split_once(' ').ok_or("invalid fixture mark")?;
            Ok(commit.parse()?)
        })
        .collect()
}

/// The commits of one path log and the paths of each commit.
pub(crate) fn path_log(
    checkout: &Path,
    target: &GitObjectId,
    boundary: &[GitObjectId],
    paths: &[&str],
) -> FixtureResult<Vec<LoggedCommit>> {
    let paths = paths
        .iter()
        .map(|path| path.parse())
        .collect::<Result<Vec<ReservationScopePath>, _>>()?;
    let log = paths::incursion_path_log(
        checkout,
        target,
        boundary,
        &paths,
        PathLogHistory::Simplified,
    )?
    .success()?;
    paths::marked_log_records::<3>(&log.output.stdout, INCURSION_ATTRIBUTION_RECORD_MARKER)
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|record| {
            let [commit, ..] = record.fields;
            let paths = record
                .paths
                .into_iter()
                .map(|path| Ok(std::str::from_utf8(path)?.parse::<ReservationScopePath>()?))
                .collect::<FixtureResult<Vec<_>>>()?;
            Ok((std::str::from_utf8(commit)?.parse::<GitObjectId>()?, paths))
        })
        .collect()
}

fn write_file(repository_root: &Path, path: &str, contents: &str) -> io::Result<()> {
    let path = repository_root.join(path);
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("fixture path should have a parent"))?;
    fs::create_dir_all(parent)?;
    fs::write(path, contents)
}

fn run_git(repository_root: &Path, arguments: &[&str]) -> io::Result<()> {
    let output = fixture_git_command()
        .arg("--no-optional-locks")
        .args(arguments)
        .current_dir(repository_root)
        .bounded_output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "git {} failed: {}",
            arguments.join(" "),
            String::from_utf8_lossy(&output.stderr)
        )))
    }
}
