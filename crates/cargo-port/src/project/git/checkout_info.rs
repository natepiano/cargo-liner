use std::path::Component;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;
use tui_pane::PERF_LOG_TARGET;

use super::CheckoutBisect;
use super::bisect_progress;
use super::branches::ResolvedBranch;
use super::constants::GIT_CHECK_IGNORE_COMMAND;
use super::constants::GIT_DIFF_COMMAND;
use super::constants::GIT_DIFF_INDEX_COMMAND;
use super::constants::GIT_DOUBLE_DASH_ARG;
use super::constants::GIT_EXCLUDE_STANDARD_ARG;
use super::constants::GIT_FORMAT_ISO8601_ARG;
use super::constants::GIT_HEAD;
use super::constants::GIT_HEAD_REVSPEC_PREFIX;
use super::constants::GIT_IGNORED_STATUS_CODE;
use super::constants::GIT_LITERAL_PATHSPEC_PREFIX;
use super::constants::GIT_LOG_COMMAND;
use super::constants::GIT_LOG_LAST_COMMIT_ARG;
use super::constants::GIT_LS_FILES_COMMAND;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NO_EXT_DIFF_ARG;
use super::constants::GIT_NULL_ARG;
use super::constants::GIT_OTHERS_ARG;
use super::constants::GIT_QUIET_ARG;
use super::constants::GIT_QUIET_SHORT_ARG;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::constants::GIT_STATUS_COMMAND;
use super::constants::GIT_STATUS_IGNORED_MATCHING_ARG;
use super::constants::GIT_STATUS_PORCELAIN_V1_ARG;
use super::constants::GIT_STATUS_UNTRACKED_ALL_ARG;
use super::constants::GIT_UNTRACKED_STATUS_CODE;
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
use super::support;
use super::support::AheadBehind;
use super::support::GitAnswer;
#[cfg(test)]
use super::support::HeadBranch;
use super::support::TrackedRef;
use crate::constants::GIT_DIR;
use crate::constants::GIT_STATUS_CLEAN;
use crate::constants::GIT_STATUS_MODIFIED;
use crate::constants::GIT_STATUS_UNREADABLE;
use crate::constants::GIT_STATUS_UNTRACKED;
use crate::constants::GIT_UNREADABLE_LABEL;
use crate::project::AbsolutePath;
use crate::project::RemoteList;

/// A commit date keeps an empty history distinct from a failed read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) enum CommitDate {
    At(String),
    #[default]
    NoCommits,
    Unreadable,
}

/// A comparison is absent only when git did not need to compare.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub(crate) enum Comparison {
    Counted(AheadBehind),
    #[default]
    NotCompared,
    Unreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum GitStatus {
    Unreadable,
    Clean,
    Modified,
    Untracked,
    Ignored,
}

impl GitStatus {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Unreadable => GIT_UNREADABLE_LABEL,
            Self::Clean => "clean",
            Self::Modified => "modified",
            Self::Untracked => "untracked",
            Self::Ignored => "ignored",
        }
    }

    pub(crate) const fn icon(self) -> &'static str {
        match self {
            Self::Unreadable => GIT_STATUS_UNREADABLE,
            Self::Clean => GIT_STATUS_CLEAN,
            Self::Modified => GIT_STATUS_MODIFIED,
            Self::Untracked => GIT_STATUS_UNTRACKED,
            Self::Ignored => "",
        }
    }

    pub(crate) fn label_with_icon(self) -> String {
        let icon = self.icon();
        if icon.is_empty() {
            self.label().to_string()
        } else {
            format!("{icon} {}", self.label())
        }
    }
}

/// What the change probe in `tracked_change` proves about tracked paths.
enum TrackedChange {
    /// A tracked path differs from `HEAD`.
    Found,
    /// No index entry differs from `HEAD`, and no file stat differs from the index.
    Absent,
    /// The probe failed, or its first listed path differs only in its file stat.
    Unproved,
}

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
    pub(crate) fn get(probe_path: &Path, local_main_branch: &ResolvedBranch) -> Option<Self> {
        let GitRepositoryRoot::Detected(repo_root) = repository_root::git_repo_root(probe_path)
        else {
            return None;
        };
        let head = head_state::resolve_head_state(&repo_root);
        let (status, refs) = std::thread::scope(|scope| {
            let status = scope.spawn(|| get_git_status(probe_path, &repo_root, &head));
            let refs = CheckoutRefs::probe(&repo_root, head.clone(), local_main_branch);
            (probes::finish_probe(status), refs)
        });
        Some(Self::from_refs(status, refs))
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

    pub(crate) fn info(&self) -> Option<&CheckoutInfo> {
        match self {
            Self::Detected(info) => Some(info),
            Self::Pending => None,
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
                let bisect = scope.spawn(|| bisect_progress::bisect_progress(repo_root));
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

/// Get git path state when the repo root is already known, avoiding a
/// redundant `git_repo_root()` call.
fn get_git_status(project_dir: &Path, repo_root: &Path, head: &HeadState) -> GitStatus {
    let started = std::time::Instant::now();
    let state = read_git_status(project_dir, repo_root, head);
    tracing::trace!(
        target: PERF_LOG_TARGET,
        elapsed_ms = tui_pane::perf_log_ms(started.elapsed().as_millis()),
        repo_root = %repo_root.display(),
        project_dir = %project_dir.display(),
        state = %state.label(),
        "git_status_single"
    );
    state
}

/// The state needs only one real change. `HEAD` with a commit lets
/// `tracked_change` stop at the first changed path, so Git does not read or
/// filter every modified file. Each other answer gets the full `git status`.
fn read_git_status(project_dir: &Path, repo_root: &Path, head: &HeadState) -> GitStatus {
    let relative_path = relative_git_path(repo_root, project_dir);
    if relative_path != "." {
        match support::git_answer_logged(
            repo_root,
            "check_ignore",
            &[
                GIT_CHECK_IGNORE_COMMAND,
                GIT_QUIET_SHORT_ARG,
                GIT_DOUBLE_DASH_ARG,
                &relative_path,
            ],
        ) {
            Ok(GitAnswer::Yes(_)) => return GitStatus::Ignored,
            Ok(GitAnswer::No) => {},
            Err(_) => return GitStatus::Unreadable,
        }
    }
    match head {
        HeadState::Branch(_) | HeadState::Detached { .. } => {
            match tracked_change(repo_root, &relative_path) {
                TrackedChange::Found => GitStatus::Modified,
                TrackedChange::Absent => untracked_status(repo_root, &relative_path),
                TrackedChange::Unproved => full_git_status(repo_root, &relative_path),
            }
        },
        HeadState::Unborn | HeadState::Unreadable => full_git_status(repo_root, &relative_path),
    }
}

/// `git diff-index HEAD` lists each path whose index entry differs from `HEAD`
/// or whose file stat differs from the index. It reads file content only for an
/// index entry that is as new as the index itself.
/// `git diff --quiet HEAD` then reads only the first listed path.
fn tracked_change(repo_root: &Path, relative_path: &str) -> TrackedChange {
    let Ok(listed) = support::git_output_logged(
        repo_root,
        "diff_index_changes",
        &[
            GIT_DIFF_INDEX_COMMAND,
            GIT_NAME_ONLY_ARG,
            GIT_NULL_ARG,
            GIT_HEAD,
            GIT_DOUBLE_DASH_ARG,
            relative_path,
        ],
    ) else {
        return TrackedChange::Unproved;
    };
    let Some(first_path) = listed.nul_paths().next() else {
        return TrackedChange::Absent;
    };
    let pathspec = format!("{GIT_LITERAL_PATHSPEC_PREFIX}{}", first_path.display());
    match support::git_answer_logged(
        repo_root,
        "diff_first_change",
        &[
            GIT_DIFF_COMMAND,
            GIT_QUIET_ARG,
            GIT_NO_EXT_DIFF_ARG,
            GIT_HEAD,
            GIT_DOUBLE_DASH_ARG,
            &pathspec,
        ],
    ) {
        Ok(GitAnswer::No) => TrackedChange::Found,
        Ok(GitAnswer::Yes(_)) | Err(_) => TrackedChange::Unproved,
    }
}

fn untracked_status(repo_root: &Path, relative_path: &str) -> GitStatus {
    support::git_output_logged(
        repo_root,
        "untracked_paths",
        &[
            GIT_LS_FILES_COMMAND,
            GIT_OTHERS_ARG,
            GIT_EXCLUDE_STANDARD_ARG,
            GIT_NULL_ARG,
            GIT_DOUBLE_DASH_ARG,
            relative_path,
        ],
    )
    .map_or(GitStatus::Unreadable, |stdout| {
        if stdout.nul_paths().next().is_some() {
            GitStatus::Untracked
        } else {
            GitStatus::Clean
        }
    })
}

fn full_git_status(repo_root: &Path, relative_path: &str) -> GitStatus {
    let Ok(stdout) = support::git_output_logged(
        repo_root,
        "status",
        &[
            GIT_STATUS_COMMAND,
            GIT_STATUS_PORCELAIN_V1_ARG,
            GIT_STATUS_IGNORED_MATCHING_ARG,
            GIT_STATUS_UNTRACKED_ALL_ARG,
            GIT_DOUBLE_DASH_ARG,
            relative_path,
        ],
    ) else {
        return GitStatus::Unreadable;
    };
    let mut status = GitStatus::Clean;
    for line in stdout.lines().filter(|line| line.len() >= 3) {
        let status_code = &line[..2];
        match status_code {
            GIT_IGNORED_STATUS_CODE => {},
            GIT_UNTRACKED_STATUS_CODE => {
                if status != GitStatus::Modified {
                    status = GitStatus::Untracked;
                }
            },
            _ => status = GitStatus::Modified,
        }
    }
    status
}

fn relative_git_path(repo_root: &Path, project_dir: &Path) -> String {
    project_dir.strip_prefix(repo_root).ok().map_or_else(
        || ".".to_string(),
        |path| {
            let normalized = path
                .components()
                .filter_map(|component| match component {
                    Component::Normal(segment) => Some(segment.to_string_lossy().to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            if normalized.is_empty() {
                ".".to_string()
            } else {
                normalized
            }
        },
    )
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;

    use tempfile::TempDir;
    use tracing::Event;
    use tracing::Metadata;
    use tracing::Subscriber;
    use tracing::field::Field;
    use tracing::field::Visit;
    use tracing::span::Attributes;
    use tracing::span::Id;
    use tracing::span::Record;

    use super::*;

    #[derive(Clone, Default)]
    struct GitStatusTrace {
        events: Arc<Mutex<Vec<String>>>,
    }

    impl Subscriber for GitStatusTrace {
        fn enabled(&self, _: &Metadata<'_>) -> bool { true }
        fn new_span(&self, _: &Attributes<'_>) -> Id { tracing::span::Id::from_u64(1) }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            if event.metadata().target() == PERF_LOG_TARGET {
                let mut fields = TraceFields::default();
                event.record(&mut fields);
                self.events.lock().expect("trace lock").push(fields.message);
            }
        }
    }

    #[derive(Default)]
    struct TraceFields {
        message: String,
    }

    impl Visit for TraceFields {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            if field.name() == "message" {
                self.message = format!("{value:?}");
            }
        }
    }

    #[test]
    fn ignored_git_path_emits_one_status_performance_trace() {
        let repo = tempfile::tempdir().expect("fixture");
        crate::test_support::init_git_repo(repo.path());
        let ignored = repo.path().join("ignored");
        std::fs::create_dir(&ignored).expect("ignored directory");
        std::fs::write(repo.path().join(".gitignore"), "ignored/\n").expect("ignore rule");
        let trace = GitStatusTrace::default();
        tracing::subscriber::with_default(trace.clone(), || {
            assert_eq!(
                get_git_status(
                    &ignored,
                    repo.path(),
                    &head_state::resolve_head_state(repo.path())
                ),
                GitStatus::Ignored
            );
        });
        let events = trace.events.lock().expect("trace lock");
        assert_eq!(
            events
                .iter()
                .filter(|message| message.as_str() == "git_status_single")
                .count(),
            1
        );
    }

    #[test]
    fn git_status_of_an_unreadable_checkout_is_unreadable_not_clean() {
        let repo = tempfile::tempdir().expect("fixture");
        crate::test_support::init_git_repo(repo.path());
        std::fs::create_dir(repo.path().join("member")).expect("member");
        std::fs::write(repo.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        assert_eq!(
            get_git_status(
                repo.path(),
                repo.path(),
                &head_state::resolve_head_state(repo.path())
            ),
            GitStatus::Unreadable
        );
        assert_eq!(
            get_git_status(
                &repo.path().join("member"),
                repo.path(),
                &head_state::resolve_head_state(repo.path())
            ),
            GitStatus::Unreadable
        );
    }

    fn run_git(dir: &Path, args: &[&str]) {
        assert!(
            std::process::Command::new(crate::test_support::git_binary())
                .args(args)
                .current_dir(dir)
                .output()
                .expect("git")
                .status
                .success()
        );
    }

    /// A repository on `main` with one commit that holds `files`. Each file is
    /// 10 s older than the index. Git then trusts the file stats of the index
    /// entries, as it does in a checkout that is not new.
    fn committed_repo(files: &[(&str, &str)]) -> TempDir {
        let repo = tempfile::tempdir().expect("fixture");
        let older = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
        for (name, text) in files {
            let path = repo.path().join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("fixture directory");
            }
            std::fs::write(&path, text).expect("fixture file");
            std::fs::File::options()
                .write(true)
                .open(&path)
                .expect("fixture file")
                .set_modified(older)
                .expect("fixture time");
        }
        crate::test_support::init_git_repo(repo.path());
        repo
    }

    fn status_of(project_dir: &Path, repo_root: &Path) -> GitStatus {
        get_git_status(
            project_dir,
            repo_root,
            &head_state::resolve_head_state(repo_root),
        )
    }

    #[test]
    fn modified_status_filters_only_one_changed_file() {
        let repo = committed_repo(&[
            (".gitattributes", "*.md filter=count\n"),
            ("a.md", "a\n"),
            ("b.md", "b\n"),
            ("c.md", "c\n"),
            ("d.md", "d\n"),
        ]);
        let counter = tempfile::tempdir().expect("counter");
        let count_file = counter.path().join("count");
        let script = counter.path().join("count.sh");
        std::fs::write(
            &script,
            format!("echo x >> '{}'\nexec cat\n", count_file.display()),
        )
        .expect("filter script");
        let filter = format!("sh '{}'", script.display());
        run_git(repo.path(), &["config", "filter.count.clean", &filter]);
        // A change of the same size makes `git status` read and filter each file.
        for (name, text) in [
            ("a.md", "A\n"),
            ("b.md", "B\n"),
            ("c.md", "C\n"),
            ("d.md", "D\n"),
        ] {
            std::fs::write(repo.path().join(name), text).expect("modify");
        }

        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Modified);
        let filter_runs = std::fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert!(filter_runs <= 1, "the clean filter ran {filter_runs} times");
    }

    #[test]
    fn staged_change_reverted_in_the_worktree_is_modified() {
        let repo = committed_repo(&[("lib.rs", "one\n")]);
        std::fs::write(repo.path().join("lib.rs"), "two\n").expect("modify");
        run_git(repo.path(), &["add", "lib.rs"]);
        std::fs::write(repo.path().join("lib.rs"), "one\n").expect("revert");
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Modified);
    }

    #[test]
    fn untracked_file_alone_is_untracked() {
        let repo = committed_repo(&[("lib.rs", "one\n")]);
        std::fs::write(repo.path().join("new.rs"), "new\n").expect("untracked");
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Untracked);
    }

    #[test]
    fn rewritten_file_with_the_same_content_is_clean() {
        let repo = committed_repo(&[("lib.rs", "one\n")]);
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Clean);
        std::fs::write(repo.path().join("lib.rs"), "one\n").expect("rewrite");
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Clean);
    }

    #[test]
    fn change_outside_a_member_leaves_the_member_clean() {
        let repo = committed_repo(&[("member/lib.rs", "one\n"), ("other.rs", "one\n")]);
        std::fs::write(repo.path().join("other.rs"), "two\n").expect("modify");
        std::fs::write(repo.path().join("new.rs"), "new\n").expect("untracked");
        assert_eq!(
            status_of(&repo.path().join("member"), repo.path()),
            GitStatus::Clean
        );
        assert_eq!(status_of(repo.path(), repo.path()), GitStatus::Modified);
    }

    #[test]
    fn applied_refs_change_the_branch_and_keep_the_status() {
        let repo = committed_repo(&[("lib.rs", "one\n")]);
        std::fs::write(repo.path().join("lib.rs"), "two\n").expect("modify");
        let mut info = CheckoutInfo::get(repo.path(), &ResolvedBranch::NotFound).expect("checkout");
        assert_eq!(info.status, GitStatus::Modified);

        run_git(repo.path(), &["switch", "--quiet", "-c", "feature"]);
        let refs = CheckoutRefs::get(repo.path(), &ResolvedBranch::NotFound).expect("refs");
        info.apply_refs(refs);

        assert_eq!(info.head.branch_name(), HeadBranch::Named("feature"));
        assert_eq!(info.status, GitStatus::Modified);
    }

    #[test]
    fn unborn_checkout_has_no_local_comparison_even_with_a_named_main() {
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
            let info = CheckoutInfo::get(repo.path(), &branch).expect("checkout");
            assert_eq!(info.head, HeadState::Unborn);
            assert_eq!(info.ahead_behind_local, Comparison::NotCompared);
        }
    }

    #[test]
    fn value_reads_of_an_unreadable_checkout_are_unreadable() {
        let corrupt = tempfile::tempdir().expect("fixture");
        crate::test_support::init_git_repo(corrupt.path());
        std::fs::write(corrupt.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        let info = CheckoutInfo::get(corrupt.path(), &ResolvedBranch::Named("main".into()))
            .expect("checkout");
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
        let info = CheckoutInfo::get(unborn.path(), &ResolvedBranch::NotFound).expect("checkout");
        assert_eq!(info.last_commit, CommitDate::NoCommits);
        assert_eq!(info.primary_tracked_ref, TrackedRef::Untracked);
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
    fn linked_worktree_probe_compares_head_to_the_primary() {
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

        let linked_info =
            CheckoutInfo::get(&linked, &ResolvedBranch::NotFound).expect("linked checkout");
        assert_eq!(
            linked_info.ahead_behind_primary,
            Comparison::Counted(AheadBehind {
                ahead:  1,
                behind: 0,
            })
        );
        let primary_info =
            CheckoutInfo::get(&primary, &ResolvedBranch::NotFound).expect("primary checkout");
        assert_eq!(primary_info.ahead_behind_primary, Comparison::NotCompared);
    }
}
