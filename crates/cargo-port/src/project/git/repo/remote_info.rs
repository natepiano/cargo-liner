use std::fmt::Display;
use std::fmt::Formatter;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::push_state;
use super::push_state::PushState;
use super::push_state::PushUrlSetting;
use crate::config::CargoPortConfig;
use crate::constants::GIT_REMOTE_SUFFIX;
use crate::project::git::branches;
use crate::project::git::branches::ResolvedBranch;
use crate::project::git::checkout_info::Comparison;
use crate::project::git::constants::GIT_GET_URL_ARG;
use crate::project::git::constants::GIT_HEAD_REVSPEC_PREFIX;
use crate::project::git::constants::GIT_REMOTE_COMMAND;
use crate::project::git::constants::GIT_REMOTE_ORIGIN;
use crate::project::git::constants::GIT_REMOTE_UPSTREAM;
use crate::project::git::head_state::HeadState;
use crate::project::git::support;
use crate::project::git::support::GitReadError;
use crate::project::git::support::TrackedRef;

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

/// How a single git remote relates to the repo: a plain clone or the fork
/// origin when an `upstream` remote also exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum RemoteKind {
    Clone,
    Fork,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum RemoteFetchUrl {
    Unrecognized,
    Normalized(String),
}

#[derive(Clone, Copy)]
pub(super) enum RemoteFetchUrlRef<'a> {
    Unrecognized,
    Normalized(&'a str),
}

impl RemoteFetchUrl {
    fn as_ref(&self) -> RemoteFetchUrlRef<'_> {
        match self {
            Self::Unrecognized => RemoteFetchUrlRef::Unrecognized,
            Self::Normalized(url) => RemoteFetchUrlRef::Normalized(url),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum RemoteOwnerName {
    NotExtracted,
    Extracted(String),
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum RemoteRepositoryName {
    NotExtracted,
    Extracted(String),
}

/// Per-remote metadata. A repo may have any number of these (`origin`,
/// `upstream`, and others).
#[derive(Debug, Clone, Serialize)]
pub(crate) struct RemoteInfo {
    pub name:         String,
    pub url:          RemoteFetchUrl,
    pub owner:        RemoteOwnerName,
    pub repo:         RemoteRepositoryName,
    pub tracked_ref:  TrackedRef,
    pub ahead_behind: Comparison,
    pub kind:         RemoteKind,
    pub push:         PushState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UpstreamRemote {
    Present,
    Missing,
}

impl From<&[String]> for UpstreamRemote {
    fn from(remote_names: &[String]) -> Self {
        if remote_names.iter().any(|name| name == GIT_REMOTE_UPSTREAM) {
            Self::Present
        } else {
            Self::Missing
        }
    }
}

pub(super) struct RemoteResolveContext<'a> {
    pub(super) repo_root:         &'a Path,
    pub(super) upstream_remote:   UpstreamRemote,
    pub(super) current_upstream:  &'a TrackedRef,
    pub(super) default_branch:    &'a ResolvedBranch,
    pub(super) current_head:      &'a HeadState,
    pub(super) cargo_port_config: &'a CargoPortConfig,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct OwnerRepo {
    owner: String,
    repo:  String,
}

impl OwnerRepo {
    pub(crate) fn new(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            repo:  repo.into(),
        }
    }

    pub(crate) fn owner(&self) -> &str { &self.owner }

    pub(crate) fn repo(&self) -> &str { &self.repo }
}

impl Display for OwnerRepo {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.owner, self.repo)
    }
}

pub(super) fn build_remote_info(
    context: &RemoteResolveContext<'_>,
    name: &str,
    pushurl: PushUrlSetting<'_>,
) -> Result<RemoteInfo, GitReadError> {
    let output = support::git_output_logged(
        context.repo_root,
        &format!("remote_get_url_{name}"),
        &[GIT_REMOTE_COMMAND, GIT_GET_URL_ARG, name],
    )?;
    let (owner, url, repo) = parse_remote_url(output.trimmed());
    let tracked_ref = branches::resolve_tracked_ref(
        context.repo_root,
        name,
        context.current_upstream,
        context.default_branch,
        context.current_head.branch_name(),
        context.cargo_port_config,
    );
    let comparison = match &tracked_ref {
        TrackedRef::Named(reference) => support::parse_ahead_behind(
            context.repo_root,
            &format!("{GIT_HEAD_REVSPEC_PREFIX}{reference}"),
            &format!("tracked_{name}"),
        )
        .map_or(Comparison::Unreadable, Comparison::Counted),
        TrackedRef::Untracked => Comparison::NotCompared,
        TrackedRef::Unreadable => Comparison::Unreadable,
    };
    let kind = match (name, context.upstream_remote) {
        (GIT_REMOTE_ORIGIN, UpstreamRemote::Present) => RemoteKind::Fork,
        (_, UpstreamRemote::Present | UpstreamRemote::Missing) => RemoteKind::Clone,
    };
    let push = push_state::resolve_push_state(url.as_ref(), pushurl);
    Ok(RemoteInfo {
        name: name.to_string(),
        url,
        owner,
        repo,
        tracked_ref,
        ahead_behind: comparison,
        kind,
        push,
    })
}

pub(super) fn list_remote_names(repo_root: &Path) -> Result<Vec<String>, GitReadError> {
    let output = support::git_output_logged(repo_root, "remote", &[GIT_REMOTE_COMMAND])?;
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(String::from)
        .collect())
}

/// Extract `owner/repo` from a GitHub URL like `https://github.com/owner/repo`.
pub(crate) fn parse_owner_repo(url: &str) -> Option<OwnerRepo> {
    let stripped = url.strip_prefix("https://github.com/")?;
    let mut parts = stripped.split('/');
    let owner = parts.next()?.to_string();
    let repo = parts.next()?.to_string();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(OwnerRepo::new(owner, repo))
}

/// Extract `(owner, url, repo)` from a git remote URL.
///
/// Handles:
/// - `https://github.com/owner/repo.git`
/// - `git@github.com:owner/repo.git`
///
/// SSH forms are canonicalized to HTTPS so downstream prefix-matching against
/// `default_remote_host_url` works uniformly.
fn parse_remote_url(raw: &str) -> (RemoteOwnerName, RemoteFetchUrl, RemoteRepositoryName) {
    let owner_name = |owner: Option<&str>| {
        owner.map_or(RemoteOwnerName::NotExtracted, |name| {
            RemoteOwnerName::Extracted(name.to_string())
        })
    };
    let repository_name = |repo: Option<&str>| {
        repo.map_or(RemoteRepositoryName::NotExtracted, |name| {
            RemoteRepositoryName::Extracted(name.to_string())
        })
    };

    if let Some(after_at) = raw.strip_prefix("git@")
        && let Some((host, path)) = after_at.split_once(':')
    {
        let path = path.strip_suffix(GIT_REMOTE_SUFFIX).unwrap_or(path);
        let mut parts = path.splitn(2, '/');
        let owner = owner_name(parts.next());
        let repo = repository_name(parts.next());
        let url = format!("https://{host}/{path}");
        return (owner, RemoteFetchUrl::Normalized(url), repo);
    }

    if raw.starts_with("https://") || raw.starts_with("http://") {
        let clean = raw.strip_suffix(GIT_REMOTE_SUFFIX).unwrap_or(raw);
        let mut segments = clean.split('/').skip(3);
        let owner = owner_name(segments.next());
        let repo = repository_name(segments.next());
        return (owner, RemoteFetchUrl::Normalized(clean.to_string()), repo);
    }

    (
        RemoteOwnerName::NotExtracted,
        RemoteFetchUrl::Unrecognized,
        RemoteRepositoryName::NotExtracted,
    )
}
