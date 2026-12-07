//! Answer history questions in process when `git` would see the same history.

use gix::Repository;

use crate::commit_ancestry::Ancestry;
use crate::commit_ancestry::CommitAncestry;
use crate::outside_reads;
use crate::outside_reads::Links;
use crate::outside_reads::PathKind;
use crate::stage_times;
use crate::stage_times::Stage;
use crate::tree_changes;
use crate::tree_changes::TreeChanges;

/// Where one request answers ancestry and changed-path questions.
pub(crate) enum HistoryReader {
    InProcess {
        // Boxed: an open repository is large, and the `Git` variant holds nothing.
        repository: Box<Repository>,
        ancestry:   CommitAncestry,
    },
    /// A replacement ref, a graft or a shallow boundary can make `git` see another history.
    Git,
}

impl HistoryReader {
    pub(crate) fn open(repository: Repository, replacements_possible: bool) -> Self {
        let common = repository.common_dir();
        let grafted = outside_reads::path_kind(&common.join("info/grafts"), Links::Follow)
            != PathKind::Absent;
        // Record the shallow file, which `is_shallow` reads.
        let _ = outside_reads::path_kind(&common.join("shallow"), Links::Follow);
        // A shallow check that fails counts as shallow: `git` then decides.
        let shallow = !matches!(repository.is_shallow(), Ok(false));
        if replacements_possible || grafted || shallow {
            return Self::Git;
        }
        Self::InProcess {
            repository: Box::new(repository),
            ancestry:   CommitAncestry::default(),
        }
    }

    pub(crate) fn ancestry(&mut self, base: &str, tip: &str) -> Ancestry {
        match self {
            Self::InProcess {
                repository,
                ancestry,
            } => stage_times::during!(Stage::Git, || ancestry.ancestry(repository, base, tip)),
            Self::Git => Ancestry::Unproved,
        }
    }

    pub(crate) fn changed_paths(&self, read: &str, tip: &str) -> TreeChanges {
        match self {
            Self::InProcess { repository, .. } => stage_times::during!(Stage::Git, || {
                tree_changes::changed_paths(repository, read, tip)
            }),
            Self::Git => TreeChanges::Unproved,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::error::Error;
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use cargo_berth_test_support::FixtureCommand;
    use cargo_berth_test_support::fixture_tempdir;

    use super::HistoryReader;
    use crate::commit_ancestry::Ancestry;
    use crate::tree_changes::TreeChanges;

    type TestResult<T> = Result<T, Box<dyn Error>>;

    /// Run `git` without the user's configuration, which can sign commits or start background
    /// maintenance that holds the output pipe open.
    fn git(repository: &Path, arguments: &[&str]) -> TestResult<(bool, Vec<u8>)> {
        let output = FixtureCommand::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("-C")
            .arg(repository)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
            ])
            .args(arguments)
            .output()?;
        Ok((output.status.success(), output.stdout))
    }

    fn run(repository: &Path, arguments: &[&str]) -> TestResult<String> {
        let (success, stdout) = git(repository, arguments)?;
        assert!(success, "git {arguments:?} failed");
        Ok(String::from_utf8(stdout)?.trim().to_owned())
    }

    fn commit(repository: &Path, message: &str) -> TestResult<String> {
        let _ = run(repository, &["add", "-A"])?;
        let _ = run(repository, &["commit", "-q", "-m", message])?;
        run(repository, &["rev-parse", "HEAD"])
    }

    /// Main has three commits and a merge of a side branch; the side branch replaces a folder
    /// with a file, makes a file executable and adds a link.
    fn history(repository: &Path) -> TestResult<Vec<String>> {
        let _ = run(repository, &["init", "-q", "-b", "main"])?;
        fs::create_dir_all(repository.join("folder/inner"))?;
        fs::write(repository.join("top.txt"), "one\n")?;
        fs::write(repository.join("folder/a.txt"), "a\n")?;
        fs::write(repository.join("folder/inner/b.txt"), "b\n")?;
        let root = commit(repository, "root")?;
        fs::write(repository.join("top.txt"), "two\n")?;
        fs::remove_file(repository.join("folder/inner/b.txt"))?;
        fs::write(repository.join("new.txt"), "new\n")?;
        let second = commit(repository, "second")?;
        let _ = run(repository, &["checkout", "-q", "-b", "side", &root])?;
        fs::remove_dir_all(repository.join("folder"))?;
        fs::write(repository.join("folder"), "now a file\n")?;
        fs::set_permissions(
            repository.join("top.txt"),
            fs::Permissions::from_mode(0o755),
        )?;
        symlink("top.txt", repository.join("link"))?;
        let side = commit(repository, "side")?;
        let _ = run(repository, &["checkout", "-q", "main"])?;
        fs::write(repository.join("third.txt"), "third\n")?;
        let third = commit(repository, "third")?;
        let _ = run(
            repository,
            &["merge", "-q", "--no-ff", "-m", "merge", "side"],
        )?;
        let merge = run(repository, &["rev-parse", "HEAD"])?;
        Ok(vec![root, second, side, third, merge])
    }

    fn reader(repository: &Path) -> TestResult<HistoryReader> {
        Ok(HistoryReader::open(gix::open(repository)?, false))
    }

    #[test]
    fn ancestry_and_changed_paths_match_git_for_every_pair() -> TestResult<()> {
        let directory = fixture_tempdir("cargo-style-history-");
        let repository = directory.path();
        let commits = history(repository)?;
        let mut history = reader(repository)?;
        assert!(matches!(history, HistoryReader::InProcess { .. }));
        for base in &commits {
            for tip in &commits {
                let (ancestor, _) = git(repository, &["merge-base", "--is-ancestor", base, tip])?;
                let expected = if ancestor {
                    Ancestry::Ancestor
                } else {
                    Ancestry::NotAncestor
                };
                assert_eq!(history.ancestry(base, tip), expected, "{base} {tip}");

                let listed = run(
                    repository,
                    &["diff", "--no-renames", "--name-only", base, tip],
                )?;
                let expected: HashSet<String> = listed.lines().map(str::to_owned).collect();
                let TreeChanges::Listed(paths) = history.changed_paths(base, tip) else {
                    return Err(format!("unproved changed paths for {base} {tip}").into());
                };
                assert_eq!(paths, expected, "{base} {tip}");
            }
        }
        Ok(())
    }

    #[test]
    fn objects_the_database_cannot_prove_go_to_git() -> TestResult<()> {
        let directory = fixture_tempdir("cargo-style-history-unproved-");
        let repository = directory.path();
        let commits = history(repository)?;
        let mut history = reader(repository)?;
        let missing = "1111111111111111111111111111111111111111";
        let tree = run(repository, &["rev-parse", "HEAD:"])?;
        let short = &commits[0][..12];
        for (base, tip) in [
            (missing, commits[4].as_str()),
            (commits[0].as_str(), missing),
            (tree.as_str(), commits[4].as_str()),
            (short, commits[4].as_str()),
        ] {
            assert_eq!(
                history.ancestry(base, tip),
                Ancestry::Unproved,
                "{base} {tip}"
            );
            assert!(matches!(
                history.changed_paths(base, tip),
                TreeChanges::Unproved
            ));
        }

        let _ = run(
            repository,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{},module", commits[1]),
            ],
        )?;
        let _ = run(repository, &["commit", "-q", "-m", "submodule"])?;
        let submodule = run(repository, &["rev-parse", "HEAD"])?;
        assert!(matches!(
            history.changed_paths(&commits[4], &submodule),
            TreeChanges::Unproved
        ));
        Ok(())
    }

    #[test]
    fn a_replacement_ref_or_a_graft_sends_history_to_git() -> TestResult<()> {
        let directory = fixture_tempdir("cargo-style-history-git-");
        let repository = directory.path();
        let _ = history(repository)?;
        assert!(matches!(
            HistoryReader::open(gix::open(repository)?, true),
            HistoryReader::Git
        ));
        fs::create_dir_all(repository.join(".git/info"))?;
        fs::write(repository.join(".git/info/grafts"), "")?;
        assert!(matches!(reader(repository)?, HistoryReader::Git));
        Ok(())
    }
}
