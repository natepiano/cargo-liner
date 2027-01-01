use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use super::history;
use super::push_state::PushUrlSetting;
use super::remote_info;
use super::remote_info::RemoteInfo;
use super::remote_info::RemoteResolveContext;
use super::remote_info::UpstreamRemote;
use super::workflow_presence;
use super::workflow_presence::WorkflowPresence;
use crate::config;
use crate::project::git::branches;
use crate::project::git::branches::ResolvedBranch;
use crate::project::git::commit_date::CommitDate;
use crate::project::git::constants::GIT_CONFIG_COMMAND;
use crate::project::git::constants::GIT_CONFIG_REMOTE_PREFIX;
use crate::project::git::constants::GIT_CONFIG_REMOTE_PUSHURL_PATTERN;
use crate::project::git::constants::GIT_CONFIG_REMOTE_PUSHURL_SUFFIX;
use crate::project::git::constants::GIT_GET_REGEXP_ARG;
use crate::project::git::constants::GIT_REMOTE_COMMAND;
use crate::project::git::constants::GIT_REMOTE_UPSTREAM;
use crate::project::git::head_state;
use crate::project::git::probes;
use crate::project::git::repository_root;
use crate::project::git::repository_root::GitRepositoryRoot;
use crate::project::git::support;
use crate::project::git::support::GitAnswer;
use crate::project::git::support::GitReadError;

/// Remote configuration is one read: a failure invalidates the listing.
#[derive(Debug, Clone, Serialize)]
pub(crate) enum RemoteList {
    Listed(Vec<RemoteInfo>),
    Unreadable,
}

impl RemoteList {
    pub(crate) fn listed(&self) -> &[RemoteInfo] {
        match self {
            Self::Listed(remotes) => remotes,
            Self::Unreadable => &[],
        }
    }
}

impl Default for RemoteList {
    fn default() -> Self { Self::Listed(Vec::new()) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) enum FirstCommit {
    #[default]
    AwaitingProbe,
    Probed(CommitDate),
}

/// Whether a project is a plain clone or a fork (has an "upstream" remote).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum GitOrigin {
    /// The remote configuration could not be read.
    Unreadable,
    /// A local-only repo (no origin remote).
    Local,
    /// A plain git clone (has "origin" remote).
    Clone,
    /// A fork (has an "upstream" remote).
    Fork,
}

/// Repo-level metadata: state that is the same across every checkout of
/// the same git repo. Lives on `GitRepo::repo_info` so siblings cannot
/// drift.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct RepoInfo {
    /// All remotes declared for this repo.
    pub remotes:           RemoteList,
    /// Whether `.github/workflows/` contains any `.yml` or `.yaml` files.
    pub workflows:         WorkflowPresence,
    /// ISO 8601 date of the first commit (inception).
    pub first_commit:      FirstCommit,
    /// ISO 8601 timestamp of the last `git fetch` against any remote,
    /// derived from the mtime of `FETCH_HEAD` in the common git dir.
    pub last_fetched:      Option<String>,
    /// The repo's default branch name resolved from `origin/HEAD`.
    pub default_branch:    ResolvedBranch,
    /// The local branch name used for `M` comparisons.
    pub local_main_branch: ResolvedBranch,
}

impl RepoInfo {
    /// Repo-level origin classification derived from `remotes`.
    pub(crate) fn origin_kind(&self) -> GitOrigin {
        match &self.remotes {
            RemoteList::Unreadable => GitOrigin::Unreadable,
            RemoteList::Listed(remotes) if remotes.is_empty() => GitOrigin::Local,
            RemoteList::Listed(remotes)
                if remotes
                    .iter()
                    .any(|remote| remote.name == GIT_REMOTE_UPSTREAM) =>
            {
                GitOrigin::Fork
            },
            RemoteList::Listed(_) => GitOrigin::Clone,
        }
    }

    /// Probe per-repo git metadata. Run once per repo (typically on the
    /// primary checkout's path) and shared across every linked
    /// worktree. Excludes `first_commit`, which is handled by
    /// `schedule_git_first_commit_refreshes` batched by repo root.
    pub(crate) fn get(probe_path: &Path) -> Option<Self> {
        let GitRepositoryRoot::Detected(repo_root) = repository_root::git_repo_root(probe_path)
        else {
            return None;
        };
        let active_config = config::active_config();

        // `head_state::resolve_head_state`, `support::get_upstream_branch` and the
        // default-branch probe supply `RemoteResolveContext` because
        // `remote_info::build_remote_info` uses it to resolve `RemoteInfo::tracked_ref`
        // and compute `RemoteInfo::ahead_behind`. Linked checkouts reuse this
        // work; the primary checkout's view remains the canonical source.
        let ((head, current_upstream), default_branch, local_main_branch) =
            std::thread::scope(|scope| {
                let current = scope.spawn(|| {
                    let head = head_state::resolve_head_state(&repo_root);
                    let tracked_ref = support::get_upstream_branch(&repo_root, head.branch_name());
                    (head, tracked_ref)
                });
                let default = scope.spawn(|| branches::get_default_branch(&repo_root));
                let main =
                    scope.spawn(|| branches::resolve_local_main_branch(&repo_root, &active_config));
                (
                    probes::finish_probe(current),
                    probes::finish_probe(default),
                    probes::finish_probe(main),
                )
            });

        let remotes = (|| {
            let (remote_names, pushurls) = run_independent_probes(
                || list_remote_names(&repo_root),
                || list_remote_pushurls(&repo_root),
            );
            let remote_names = remote_names?;
            let upstream_remote = UpstreamRemote::from(remote_names.as_slice());
            let pushurls = pushurls?;
            let remote_resolve_context = RemoteResolveContext {
                repo_root: &repo_root,
                upstream_remote,
                current_upstream: &current_upstream,
                default_branch: &default_branch,
                current_head: &head,
                cargo_port_config: &active_config,
            };
            remote_names
                .iter()
                .map(|name| {
                    remote_info::build_remote_info(
                        &remote_resolve_context,
                        name,
                        pushurls
                            .get(name.as_str())
                            .map_or(PushUrlSetting::InheritFetchUrl, |url| {
                                PushUrlSetting::Explicit(url.as_str())
                            }),
                    )
                })
                .collect::<Result<Vec<_>, GitReadError>>()
        })()
        .map_or(RemoteList::Unreadable, RemoteList::Listed);

        Some(Self {
            remotes,
            workflows: workflow_presence::get_workflow_presence(&repo_root),
            first_commit: FirstCommit::AwaitingProbe,
            last_fetched: history::get_last_fetched(&repo_root),
            default_branch,
            local_main_branch,
        })
    }
}

fn list_remote_names(repo_root: &Path) -> Result<Vec<String>, GitReadError> {
    let output = support::git_output_logged(repo_root, "remote", &[GIT_REMOTE_COMMAND])?;
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect())
}

/// Batch-read every `remote.<name>.pushurl` value with a single
/// `git config --get-regexp` shell-out. Returns a map keyed by remote
/// name (with `remote.` and `.pushurl` stripped).
fn list_remote_pushurls(repo_root: &Path) -> Result<HashMap<String, String>, GitReadError> {
    let mut map = HashMap::new();
    let output = support::git_answer_logged(
        repo_root,
        "config_get_regexp_pushurl",
        &[
            GIT_CONFIG_COMMAND,
            GIT_GET_REGEXP_ARG,
            GIT_CONFIG_REMOTE_PUSHURL_PATTERN,
        ],
    )?;
    let stdout = match output {
        GitAnswer::No => return Ok(map),
        GitAnswer::Yes(output) => output,
    };
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        let Some(rest) = key.strip_prefix(GIT_CONFIG_REMOTE_PREFIX) else {
            continue;
        };
        let Some(name) = rest.strip_suffix(GIT_CONFIG_REMOTE_PUSHURL_SUFFIX) else {
            continue;
        };
        map.insert(name.to_string(), value.to_string());
    }
    Ok(map)
}

/// Run local probes on their own threads so network work in rayon cannot delay them.
fn run_independent_probes<A: Send, B: Send>(
    left: impl FnOnce() -> A + Send,
    right: impl FnOnce() -> B + Send,
) -> (A, B) {
    std::thread::scope(|scope| {
        let left = scope.spawn(left);
        let right = scope.spawn(right);
        let left = probes::finish_probe(left);
        let right = probes::finish_probe(right);
        (left, right)
    })
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::RepoInfo;
    use super::ResolvedBranch;
    use super::run_independent_probes;

    const TEST_CALLER_POOL_THREADS: usize = 1;
    const TEST_CALLER_POOL_CREATION_FAILURE: &str = "create probe caller pool";

    #[test]
    fn corrupt_head_makes_repository_metadata_unreadable() {
        let corrupt = tempfile::tempdir().expect("fixture");
        crate::test_support::init_git_repo(corrupt.path());
        std::fs::write(corrupt.path().join(".git/HEAD"), "garbage\n").expect("corrupt HEAD");
        let repo = RepoInfo::get(corrupt.path()).expect("repository");
        assert!(matches!(
            repo.remotes,
            crate::project::RemoteList::Unreadable
        ));
        assert_eq!(repo.origin_kind(), crate::project::GitOrigin::Unreadable);
        assert_eq!(repo.local_main_branch, ResolvedBranch::Unreadable);
    }

    #[test]
    fn independent_git_probes_run_outside_the_callers_rayon_pool() {
        let thread_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(TEST_CALLER_POOL_THREADS)
            .build()
            .expect(TEST_CALLER_POOL_CREATION_FAILURE);
        thread_pool.install(|| {
            assert!(rayon::current_thread_index().is_some());
            let (left, right) =
                run_independent_probes(rayon::current_thread_index, rayon::current_thread_index);
            assert!(
                left.is_none(),
                "left probe must not queue behind rayon work"
            );
            assert!(
                right.is_none(),
                "right probe must not queue behind rayon work"
            );
        });
    }
}
