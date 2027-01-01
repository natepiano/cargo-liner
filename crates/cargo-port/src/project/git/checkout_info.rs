use std::path::Path;

use serde::Serialize;

use super::CheckoutBisect;
use super::branches::ResolvedBranch;
use super::checkout_bisect;
use super::commit_date::CommitDate;
use super::constants::GIT_FORMAT_ISO8601_ARG;
use super::constants::GIT_HEAD;
use super::constants::GIT_HEAD_REVSPEC_PREFIX;
use super::constants::GIT_LOG_COMMAND;
use super::constants::GIT_LOG_LAST_COMMIT_ARG;
use super::constants::GIT_QUIET_SHORT_ARG;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::constants::GIT_VERIFY_ARG;
use super::directories;
use super::directories::CheckoutGitDirectory;
use super::head_state;
use super::head_state::HeadState;
use super::probes;
use super::repo::RemoteFetchUrl;
use super::repo::RemoteInfo;
use super::repo::RepoInfo;
use super::repository_root;
use super::repository_root::GitRepositoryRoot;
use super::status;
use super::status::GitStatus;
use super::support;
use super::support::Comparison;
use super::support::GitAnswer;
use super::support::TrackedRef;
use crate::constants::GIT_DIR;
use crate::project::AbsolutePath;
use crate::project::RemoteList;

enum PrimaryRemoteResolution<'a> {
    NoUpstream,
    TrackedRefNotInRemoteMetadata,
    Resolved(&'a RemoteInfo),
}

pub(crate) enum PrimaryRemoteUrl<'a> {
    NoResolvedTrackedRemote,
    UrlUnavailable,
    Known(&'a str),
}

/// Per-checkout git metadata: state that can legitimately differ between
/// two worktrees of the same repo. Lives inside `ProjectInfo.local_git_state`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct CheckoutInfo {
    /// Git path state (clean, modified, untracked, etc.) for this project path.
    pub status:               GitStatus,
    /// The resolved state of `HEAD` (branch, detached, unborn, or unreadable).
    pub head:                 HeadState,
    /// ISO 8601 date of the most recent commit on this branch.
    pub last_commit:          CommitDate,
    /// Commits ahead and behind the local `{local_main_branch}`.
    pub ahead_behind_local:   Comparison,
    /// Commits ahead and behind the primary worktree's `HEAD`. `NotCompared`
    /// outside a linked worktree.
    pub ahead_behind_primary: Comparison,
    /// The current branch's `@{upstream}` tracked ref (e.g. `origin/main`).
    /// Stored as a string instead of an index so a primary-side remotes
    /// rewrite cannot silently invalidate a linked checkout's pointer.
    /// `Untracked` when the current branch has no upstream tracking ref.
    pub primary_tracked_ref:  TrackedRef,
    /// The availability and progress of Git bisect in this checkout.
    pub bisect:               CheckoutBisect,
}

impl CheckoutInfo {
    /// Find the first remote whose tracked ref matches `primary_tracked_ref`.
    fn primary_remote<'a>(&self, repo: &'a RepoInfo) -> PrimaryRemoteResolution<'a> {
        match &self.primary_tracked_ref {
            TrackedRef::Named(want) => repo
                .remotes
                .listed()
                .iter()
                .find(
                    |remote| matches!(&remote.tracked_ref, TrackedRef::Named(name) if name == want),
                )
                .map_or(
                    PrimaryRemoteResolution::TrackedRefNotInRemoteMetadata,
                    PrimaryRemoteResolution::Resolved,
                ),
            TrackedRef::Untracked | TrackedRef::Unreadable => PrimaryRemoteResolution::NoUpstream,
        }
    }

    /// Resolve the URL of the remote named by `primary_tracked_ref`.
    pub(crate) fn primary_url<'a>(&self, repo: &'a RepoInfo) -> PrimaryRemoteUrl<'a> {
        match self.primary_remote(repo) {
            PrimaryRemoteResolution::Resolved(remote) => match &remote.url {
                RemoteFetchUrl::Normalized(url) => PrimaryRemoteUrl::Known(url),
                RemoteFetchUrl::Unrecognized => PrimaryRemoteUrl::UrlUnavailable,
            },
            PrimaryRemoteResolution::NoUpstream
            | PrimaryRemoteResolution::TrackedRefNotInRemoteMetadata => {
                PrimaryRemoteUrl::NoResolvedTrackedRemote
            },
        }
    }

    pub(crate) fn primary_ahead_behind(&self, repo: &RepoInfo) -> Comparison {
        match &self.primary_tracked_ref {
            TrackedRef::Unreadable => Comparison::Unreadable,
            TrackedRef::Named(_) => match &repo.remotes {
                RemoteList::Unreadable => Comparison::Unreadable,
                RemoteList::Listed(_) => match self.primary_remote(repo) {
                    PrimaryRemoteResolution::Resolved(remote) => remote.ahead_behind,
                    PrimaryRemoteResolution::NoUpstream
                    | PrimaryRemoteResolution::TrackedRefNotInRemoteMetadata => {
                        Comparison::NotCompared
                    },
                },
            },
            TrackedRef::Untracked => Comparison::NotCompared,
        }
    }

    /// Probe per-checkout git metadata for `probe_path`. Cheap (no
    /// per-remote loop). `local_main_branch` is supplied by the caller —
    /// usually pulled from the entry's `RepoInfo.local_main_branch`,
    /// which is identical across siblings so probing it once at the
    /// `RepoInfo::get` call avoids redundant work.
    pub(crate) fn get(probe_path: &Path, local_main_branch: &ResolvedBranch) -> CheckoutProbe {
        let GitRepositoryRoot::Detected(repo_root) = repository_root::git_repo_root(probe_path)
        else {
            return CheckoutProbe::NoRepositoryDetected;
        };
        let head = head_state::resolve_head_state(&repo_root);
        let (status, refs) = std::thread::scope(|scope| {
            let status = scope.spawn(|| status::get_git_status(probe_path, &repo_root, &head));
            let refs = CheckoutRefs::probe(&repo_root, head.clone(), local_main_branch);
            (probes::finish_probe(status), refs)
        });
        CheckoutProbe::Detected(Self::from_refs(status, refs))
    }

    /// Replace each field that `refs` holds, and keep the Git status.
    pub(crate) fn apply_refs(&mut self, refs: CheckoutRefs) {
        *self = Self::from_refs(self.status, refs);
    }

    fn from_refs(status: GitStatus, refs: CheckoutRefs) -> Self {
        let CheckoutRefs {
            head,
            last_commit,
            ahead_behind_local,
            ahead_behind_primary,
            primary_tracked_ref,
            bisect,
        } = refs;
        Self {
            status,
            head,
            last_commit,
            ahead_behind_local,
            ahead_behind_primary,
            primary_tracked_ref,
            bisect,
        }
    }
}

pub(crate) enum CheckoutProbe {
    NoRepositoryDetected,
    Detected(CheckoutInfo),
}

/// Wrapper for `CheckoutInfo` that distinguishes "not yet detected"
/// from "detected with full metadata."
#[derive(Clone, Debug, Default)]
pub(crate) enum LocalGitState {
    /// Not yet detected (during startup/scan).
    #[default]
    Pending,
    /// Per-checkout git metadata detected for this project path.
    Detected(Box<CheckoutInfo>),
}

impl LocalGitState {
    pub(crate) fn detected(checkout_info: CheckoutInfo) -> Self {
        Self::Detected(Box::new(checkout_info))
    }

    pub(crate) fn info(&self) -> CheckoutDetection<'_> {
        match self {
            Self::Detected(info) => CheckoutDetection::Detected(info),
            Self::Pending => CheckoutDetection::Pending,
        }
    }
}

pub(crate) enum CheckoutDetection<'a> {
    Pending,
    Detected(&'a CheckoutInfo),
}

impl<'a> From<CheckoutDetection<'a>> for Option<&'a CheckoutInfo> {
    fn from(detection: CheckoutDetection<'a>) -> Self {
        match detection {
            CheckoutDetection::Pending => None,
            CheckoutDetection::Detected(info) => Some(info),
        }
    }
}

/// The `CheckoutInfo` fields other than `status`. A change of a ref that
/// `HEAD` does not name cannot change the Git status, so the watcher then
/// probes only these fields.
#[derive(Debug, Clone)]
pub(crate) struct CheckoutRefs {
    head:                 HeadState,
    last_commit:          CommitDate,
    ahead_behind_local:   Comparison,
    ahead_behind_primary: Comparison,
    primary_tracked_ref:  TrackedRef,
    bisect:               CheckoutBisect,
}

impl CheckoutRefs {
    /// Probe the fields of `CheckoutInfo` other than `status` for `probe_path`.
    pub(crate) fn get(probe_path: &Path, local_main_branch: &ResolvedBranch) -> Option<Self> {
        let GitRepositoryRoot::Detected(repo_root) = repository_root::git_repo_root(probe_path)
        else {
            return None;
        };
        let head = head_state::resolve_head_state(&repo_root);
        Some(Self::probe(&repo_root, head, local_main_branch))
    }

    fn probe(repo_root: &Path, head: HeadState, local_main_branch: &ResolvedBranch) -> Self {
        let (primary_tracked_ref, last_commit, bisect, ahead_behind_primary, ahead_behind_local) =
            std::thread::scope(|scope| {
                let upstream =
                    scope.spawn(|| support::get_upstream_branch(repo_root, head.branch_name()));
                let commit = scope.spawn(|| last_commit_date(repo_root, &head));
                let bisect = scope.spawn(|| checkout_bisect::bisect_progress(repo_root));
                let primary = scope.spawn(|| {
                    linked_primary_root(repo_root).map_or(Comparison::NotCompared, |primary_root| {
                        worktree_ahead_behind_primary(repo_root, &primary_root)
                    })
                });
                let local = local_main_comparison(repo_root, &head, local_main_branch);
                (
                    probes::finish_probe(upstream),
                    probes::finish_probe(commit),
                    probes::finish_probe(bisect),
                    probes::finish_probe(primary),
                    local,
                )
            });
        Self {
            head,
            last_commit,
            ahead_behind_local,
            ahead_behind_primary,
            primary_tracked_ref,
            bisect,
        }
    }
}

/// Compare `HEAD` with the local main branch.
fn local_main_comparison(
    repo_root: &Path,
    head: &HeadState,
    local_main_branch: &ResolvedBranch,
) -> Comparison {
    match (head, local_main_branch) {
        (
            HeadState::Unreadable,
            ResolvedBranch::Named(_) | ResolvedBranch::NotFound | ResolvedBranch::Unreadable,
        )
        | (
            HeadState::Branch(_) | HeadState::Unborn | HeadState::Detached { .. },
            ResolvedBranch::Unreadable,
        ) => Comparison::Unreadable,
        (HeadState::Unborn, ResolvedBranch::Named(_) | ResolvedBranch::NotFound)
        | (HeadState::Branch(_) | HeadState::Detached { .. }, ResolvedBranch::NotFound) => {
            Comparison::NotCompared
        },
        (HeadState::Branch(name), ResolvedBranch::Named(main)) if name == main => {
            Comparison::NotCompared
        },
        (HeadState::Branch(_) | HeadState::Detached { .. }, ResolvedBranch::Named(main)) => {
            support::parse_ahead_behind(
                repo_root,
                &format!("{GIT_HEAD_REVSPEC_PREFIX}{main}"),
                "configured_local_main",
            )
            .map_or(Comparison::Unreadable, Comparison::Counted)
        },
    }
}

fn last_commit_date(repo_root: &Path, head: &HeadState) -> CommitDate {
    match head {
        HeadState::Unborn => CommitDate::NoCommits,
        HeadState::Unreadable => CommitDate::Unreadable,
        HeadState::Branch(_) | HeadState::Detached { .. } => match support::git_output_logged(
            repo_root,
            "log_last_commit",
            &[
                GIT_LOG_COMMAND,
                GIT_LOG_LAST_COMMIT_ARG,
                GIT_FORMAT_ISO8601_ARG,
            ],
        ) {
            Ok(output) if !output.trimmed().is_empty() => {
                CommitDate::At(output.trimmed().to_string())
            },
            Ok(_) | Err(_) => CommitDate::Unreadable,
        },
    }
}

/// Resolve the primary worktree root for a linked worktree.
///
/// A linked worktree's git dir holds a `commondir` file. The primary root is the
/// parent of the common `.git` directory. A primary checkout, a submodule and a
/// bare common directory return `None`.
fn linked_primary_root(repo_root: &Path) -> Option<AbsolutePath> {
    let CheckoutGitDirectory::Resolved(git_dir) = directories::resolve_git_dir(repo_root) else {
        return None;
    };
    let contents = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common_git_dir = AbsolutePath::resolve(contents.trim(), &git_dir);
    if common_git_dir.as_path().file_name() != Some(std::ffi::OsStr::new(GIT_DIR)) {
        return None;
    }
    common_git_dir.as_path().parent().map(AbsolutePath::from)
}

/// Compare `HEAD` in `worktree_dir` with `HEAD` in `primary_dir`.
/// Use the primary commit SHA to compare across the two ref namespaces.
fn worktree_ahead_behind_primary(worktree_dir: &Path, primary_dir: &Path) -> Comparison {
    match support::git_answer_logged(
        primary_dir,
        "worktree_primary_sha",
        &[
            GIT_REV_PARSE_COMMAND,
            GIT_QUIET_SHORT_ARG,
            GIT_VERIFY_ARG,
            GIT_HEAD,
        ],
    ) {
        Ok(GitAnswer::Yes(output)) if !output.trimmed().is_empty() => support::parse_ahead_behind(
            worktree_dir,
            &format!("{GIT_HEAD_REVSPEC_PREFIX}{}", output.trimmed()),
            "worktree_vs_primary",
        )
        .map_or(Comparison::Unreadable, Comparison::Counted),
        Ok(GitAnswer::No) => Comparison::NotCompared,
        Ok(GitAnswer::Yes(_)) | Err(_) => Comparison::Unreadable,
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::*;
    use crate::project::git::support::AheadBehind;
    use crate::project::git::support::HeadBranch;
    use crate::project::git::support::committed_repo;
    use crate::project::git::support::run_git;

    #[test]
    fn applied_refs_change_the_branch_and_keep_the_status() -> Result<(), &'static str> {
        let repo = committed_repo(&[("lib.rs", "one\n")]);
        std::fs::write(repo.path().join("lib.rs"), "two\n").expect("modify");
        let CheckoutProbe::Detected(mut info) =
            CheckoutInfo::get(repo.path(), &ResolvedBranch::NotFound)
        else {
            return Err("checkout");
        };
        assert_eq!(info.status, GitStatus::Modified);

        run_git(repo.path(), &["switch", "--quiet", "-c", "feature"]);
        let refs = CheckoutRefs::get(repo.path(), &ResolvedBranch::NotFound).expect("refs");
        info.apply_refs(refs);

        assert_eq!(info.head.branch_name(), HeadBranch::Named("feature"));
        assert_eq!(info.status, GitStatus::Modified);
        Ok(())
    }

    #[test]
    fn unborn_checkout_has_no_local_comparison_even_with_a_named_main() -> Result<(), &'static str>
    {
        let repo = tempfile::tempdir().expect("fixture");
        assert!(
            std::process::Command::new(crate::test_support::git_binary())
                .arg("init")
                .current_dir(repo.path())
                .output()
                .expect("init")
                .status
                .success()
        );
        for branch in [
            ResolvedBranch::Named("main".into()),
            ResolvedBranch::NotFound,
        ] {
            let CheckoutProbe::Detected(info) = CheckoutInfo::get(repo.path(), &branch) else {
                return Err("checkout");
            };
            assert_eq!(info.head, HeadState::Unborn);
            assert_eq!(info.ahead_behind_local, Comparison::NotCompared);
        }
        Ok(())
    }

    #[test]
    fn value_reads_of_an_unreadable_checkout_are_unreadable() -> Result<(), &'static str> {
        let corrupt = tempfile::tempdir().expect("fixture");
        crate::test_support::init_git_repo(corrupt.path());
        std::fs::write(corrupt.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        let CheckoutProbe::Detected(info) =
            CheckoutInfo::get(corrupt.path(), &ResolvedBranch::Named("main".into()))
        else {
            return Err("checkout");
        };
        assert_eq!(info.head, HeadState::Unreadable);
        assert_eq!(info.head.branch_name(), HeadBranch::Unreadable);
        assert_eq!(info.status, GitStatus::Unreadable);
        assert_eq!(info.last_commit, CommitDate::Unreadable);
        assert_eq!(info.primary_tracked_ref, TrackedRef::Unreadable);
        assert_eq!(info.ahead_behind_local, Comparison::Unreadable);

        let unborn = tempfile::tempdir().expect("fixture");
        assert!(
            std::process::Command::new(crate::test_support::git_binary())
                .arg("init")
                .current_dir(unborn.path())
                .output()
                .expect("init")
                .status
                .success()
        );
        let CheckoutProbe::Detected(info) =
            CheckoutInfo::get(unborn.path(), &ResolvedBranch::NotFound)
        else {
            return Err("checkout");
        };
        assert_eq!(info.last_commit, CommitDate::NoCommits);
        assert_eq!(info.primary_tracked_ref, TrackedRef::Untracked);
        Ok(())
    }

    #[test]
    fn primary_head_failure_is_unreadable_but_unborn_is_not_compared() {
        let checkout = tempfile::tempdir().expect("fixture");
        crate::test_support::init_git_repo(checkout.path());
        let primary = tempfile::tempdir().expect("fixture");
        assert!(
            std::process::Command::new(crate::test_support::git_binary())
                .arg("init")
                .current_dir(primary.path())
                .output()
                .expect("init")
                .status
                .success()
        );
        assert_eq!(
            worktree_ahead_behind_primary(checkout.path(), primary.path()),
            Comparison::NotCompared
        );
        std::fs::write(primary.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        assert_eq!(
            worktree_ahead_behind_primary(checkout.path(), primary.path()),
            Comparison::Unreadable
        );
    }

    #[test]
    fn linked_worktree_probe_compares_head_to_the_primary() -> Result<(), &'static str> {
        let tmp = tempfile::tempdir().expect("fixture");
        let primary = tmp.path().join("primary");
        let linked = tmp.path().join("linked");
        std::fs::create_dir_all(&primary).expect("primary directory");
        crate::test_support::init_git_repo(&primary);
        let linked_arg = linked.to_string_lossy().into_owned();
        run_git(&primary, &["worktree", "add", "-b", "fix", &linked_arg]);
        run_git(
            &linked,
            &[
                "-c",
                "user.name=cargo-port-tests",
                "-c",
                "user.email=cargo-port-tests@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-m",
                "ahead",
            ],
        );

        let CheckoutProbe::Detected(linked_info) =
            CheckoutInfo::get(&linked, &ResolvedBranch::NotFound)
        else {
            return Err("linked checkout");
        };
        assert_eq!(
            linked_info.ahead_behind_primary,
            Comparison::Counted(AheadBehind {
                ahead:  1,
                behind: 0,
            })
        );
        let CheckoutProbe::Detected(primary_info) =
            CheckoutInfo::get(&primary, &ResolvedBranch::NotFound)
        else {
            return Err("primary checkout");
        };
        assert_eq!(primary_info.ahead_behind_primary, Comparison::NotCompared);
        Ok(())
    }
}
