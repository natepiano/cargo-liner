use chrono::Utc;

use crate::ci::CiRun;
use crate::ci::OwnerRepo;

// Per-repo metadata (`github_info`, `ci_data`, ...) lives on
// `ProjectEntry::git_repo`, not here. Submodules in particular get neither
// — `is_submodule_path` suppresses fetches at the parent's level, so
// per-submodule storage would be dead.

/// Visibility state for projects and worktree groups.
/// Progression: `Visible -> Deleted -> Dismissed`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Visibility {
    #[default]
    Visible,
    Deleted,
    Dismissed,
}

/// Whether a worktree's `.git` file points to a valid gitdir.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WorktreeHealth {
    /// Not a worktree, or health not yet checked.
    #[default]
    Normal,
    /// The `.git` file's gitdir target does not exist on disk.
    Broken,
}

#[derive(Clone)]
pub(crate) enum RepositoryDescription {
    NotProvided,
    Text(String),
}

impl From<RepositoryDescription> for Option<String> {
    fn from(description: RepositoryDescription) -> Self {
        match description {
            RepositoryDescription::NotProvided => None,
            RepositoryDescription::Text(text) => Some(text),
        }
    }
}

/// GitHub repository metadata fetched from the GitHub API.
/// `GitHubMetadata::Loaded` can contain zero stars or no description.
#[derive(Clone, Debug)]
pub(crate) struct GitHubInfo {
    pub stars:       u64,
    pub description: Option<String>,
}

/// Whether the cached CI run list may have older pages available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CiPagination {
    #[default]
    HasMore,
    Exhausted,
}

impl CiPagination {
    #[cfg(test)]
    pub(crate) const fn is_exhausted(self) -> bool { matches!(self, Self::Exhausted) }
}

impl From<bool> for CiPagination {
    fn from(exhausted: bool) -> Self {
        if exhausted {
            Self::Exhausted
        } else {
            Self::HasMore
        }
    }
}

/// The repository run count and the request state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum GithubRunCount {
    #[default]
    Loading,
    Known(u32),
    Unavailable,
}

impl GithubRunCount {
    /// Retain a known count when a request cannot supply a count.
    pub(crate) const fn retain_known(self, incoming: Self) -> Self {
        match (self, incoming) {
            (_, Self::Known(count)) | (Self::Known(count), _) => Self::Known(count),
            (_, state) => state,
        }
    }
}

/// CI runs and their repository count for one project.
#[derive(Clone)]
pub(crate) struct ProjectCiInfo {
    pub runs:          Vec<CiRun>,
    pub github_total:  GithubRunCount,
    pub ci_pagination: CiPagination,
}

/// Hierarchy-backed CI ownership. `Unfetched` means we have not resolved CI
/// data for this project yet.
#[derive(Clone, Default)]
pub(crate) enum ProjectCiData {
    #[default]
    Unfetched,
    Loaded(ProjectCiInfo),
}

impl ProjectCiData {
    pub(crate) const fn info(&self) -> Option<&ProjectCiInfo> {
        match self {
            Self::Unfetched => None,
            Self::Loaded(info) => Some(info),
        }
    }

    pub(crate) const fn github_total(&self) -> GithubRunCount {
        match self {
            Self::Unfetched => GithubRunCount::Loading,
            Self::Loaded(info) => info.github_total,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PullRequestUnavailableReason {
    Unauthenticated,
    RateLimited,
    Network,
    Forbidden,
    RepositoryMissing,
    GraphQlError,
    IncompletePagination,
}

impl PullRequestUnavailableReason {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Unauthenticated => "unauthenticated",
            Self::RateLimited => "rate limited",
            Self::Network => "network unavailable",
            Self::Forbidden => "forbidden",
            Self::RepositoryMissing => "repository missing",
            Self::GraphQlError => "github query failed",
            Self::IncompletePagination => "incomplete results",
        }
    }
}

/// The recorded time of a pull-request observation.
#[derive(Clone, Debug, Default)]
pub(crate) enum PullRequestObservationTime {
    #[default]
    Unrecorded,
    RecordedAt(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PullRequestState {
    Draft,
    ChangesRequested,
    ChecksFailing,
    Blocked,
    Behind,
    ReviewRequired,
    Approved,
    Ready,
    Unknown,
}

impl PullRequestState {
    pub(crate) fn from_github_status(
        is_draft: bool,
        review_decision: Option<&str>,
        merge_state_status: Option<&str>,
    ) -> Self {
        if is_draft {
            return Self::Draft;
        }
        if review_decision == Some("CHANGES_REQUESTED") {
            return Self::ChangesRequested;
        }
        match merge_state_status {
            Some("UNSTABLE") => return Self::ChecksFailing,
            Some("BLOCKED" | "DIRTY" | "HAS_HOOKS") => return Self::Blocked,
            Some("BEHIND") => return Self::Behind,
            _ => {},
        }
        match review_decision {
            Some("REVIEW_REQUIRED") => Self::ReviewRequired,
            Some("APPROVED") => Self::Approved,
            _ => match merge_state_status {
                Some("CLEAN") | None => Self::Ready,
                Some(_) => Self::Unknown,
            },
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::ChangesRequested => "changes",
            Self::ChecksFailing => "checks",
            Self::Blocked => "blocked",
            Self::Behind => "behind",
            Self::ReviewRequired => "review",
            Self::Approved => "approved",
            Self::Ready => "ready",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PullRequestInfo {
    pub number:     u32,
    pub title:      String,
    pub url:        String,
    pub state:      PullRequestState,
    pub head:       String,
    pub head_owner: Option<String>,
    pub head_repo:  Option<String>,
    pub base:       String,
}

impl PullRequestInfo {
    pub(crate) fn branch_label(&self, base_default: &str) -> String {
        let head = self.head_owner.as_ref().map_or_else(
            || self.head.clone(),
            |owner| format!("{owner}:{}", self.head),
        );
        if self.base == base_default {
            head
        } else {
            format!("{head} -> {}", self.base)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PullRequestCompleteness {
    Complete,
    Truncated { shown: usize },
}

#[derive(Clone)]
pub(crate) struct ProjectPrInfo {
    pub open:           Vec<PullRequestInfo>,
    pub default_branch: String,
    pub fetched_at:     String,
    pub completeness:   PullRequestCompleteness,
    pub viewer_login:   String,
    pub owner_repo:     OwnerRepo,
}

impl ProjectPrInfo {
    pub(crate) fn new(
        open: Vec<PullRequestInfo>,
        default_branch: String,
        completeness: PullRequestCompleteness,
        viewer_login: String,
        owner_repo: OwnerRepo,
    ) -> Self {
        Self {
            open,
            default_branch,
            fetched_at: Utc::now().format("%+").to_string(),
            completeness,
            viewer_login,
            owner_repo,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ProjectPrUnavailable {
    pub reason:     PullRequestUnavailableReason,
    pub stale:      Option<ProjectPrInfo>,
    pub fetched_at: PullRequestObservationTime,
}

/// Access to a current or retained pull-request result.
pub(crate) enum PullRequestInfoAccess<'a> {
    NoCachedResult,
    Available(&'a ProjectPrInfo),
}

/// Persisted pull-request metadata for a single GitHub repository.
#[derive(Clone, Default)]
pub(crate) enum ProjectPrData {
    #[default]
    Unfetched,
    Loading(Option<ProjectPrInfo>),
    Loaded(ProjectPrInfo),
    Unavailable(ProjectPrUnavailable),
}

impl ProjectPrData {
    pub(crate) const fn info(&self) -> PullRequestInfoAccess<'_> {
        match self {
            Self::Loaded(info)
            | Self::Loading(Some(info))
            | Self::Unavailable(ProjectPrUnavailable {
                stale: Some(info), ..
            }) => PullRequestInfoAccess::Available(info),
            Self::Unfetched | Self::Loading(None) | Self::Unavailable(_) => {
                PullRequestInfoAccess::NoCachedResult
            },
        }
    }

    pub(crate) const fn needs_fetch(&self) -> bool {
        matches!(self, Self::Unfetched | Self::Unavailable(_))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PullRequestGoneReason {
    Merged { base: String },
    Closed,
    Missing,
    Unknown,
}

impl PullRequestGoneReason {
    pub(crate) fn from_github_status(merged: bool, closed: bool, base: String) -> Self {
        if merged {
            Self::Merged { base }
        } else if closed {
            Self::Closed
        } else {
            Self::Unknown
        }
    }
}

/// A single language entry in the language statistics breakdown.
#[derive(Clone, Debug)]
pub(crate) struct LangEntry {
    /// Tokei language name (e.g., "Rust", "C++", "Python").
    pub language: String,
    pub files:    usize,
    pub code:     usize,
    pub comments: usize,
    pub blanks:   usize,
    /// Optional child rows rendered underneath this language.
    pub children: Vec<Self>,
}

/// Per-project language statistics collected by tokei.
///
/// `None` on `ProjectInfo` means the scan hasn't completed yet.
#[derive(Clone, Debug, Default)]
pub(crate) struct LanguageStats {
    /// Sorted by `line_count` descending (dominant language first).
    pub entries: Vec<LangEntry>,
}

impl LanguageStats {
    /// The table rows: one for each language and one for each child row.
    pub(crate) fn row_count(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| 1 + entry.children.len())
            .sum()
    }
}

/// Per-project test counts collected by a source scan, bucketed by the
/// directory and kind of test each one represents.
///
/// `ProjectTestCountScan::AwaitingResult` means the scan has no result yet.
/// `scan::test_counts` matches a fixed set of `#[test]`-family attributes for `unit` and
/// `integration`. It counts rustdoc code fences for `doc`.
/// Neither count uses the item boundaries that rustdoc detects.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TestCounts {
    /// `#[test]`-family functions under `src/` (unit tests).
    pub unit:        usize,
    /// `#[test]`-family functions under `tests/` (integration tests).
    pub integration: usize,
    /// Runnable rustdoc doctests — code fences in doc comments under
    /// `src/` that rustdoc would compile and run.
    pub doc:         usize,
    /// Doctests rustdoc registers but skips: `ignore`-tagged fences under
    /// `src/`. Surfaced as an annotation, not folded into the total.
    pub doc_ignored: usize,
}

impl TestCounts {
    /// Sum two count snapshots — used to fold a workspace's members into
    /// the workspace-level total.
    pub(crate) const fn merged(self, other: Self) -> Self {
        Self {
            unit:        self.unit + other.unit,
            integration: self.integration + other.integration,
            doc:         self.doc + other.doc,
            doc_ignored: self.doc_ignored + other.doc_ignored,
        }
    }
}

/// Whether a project has a result from the test count scan.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum ProjectTestCountScan {
    #[default]
    AwaitingResult,
    Counted(TestCounts),
}

impl ProjectTestCountScan {
    pub(crate) fn counts_or_default(self) -> TestCounts {
        match self {
            Self::AwaitingResult => TestCounts::default(),
            Self::Counted(counts) => counts,
        }
    }
}

/// The measurement state of a project's disk total and parts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DiskMeasurement {
    /// No disk measurement has arrived.
    #[default]
    NotMeasured,
    /// The total is known, but its parts have not arrived.
    TotalOnly(u64),
    /// The total and both parts come from one measurement.
    Measured {
        total:  u64,
        target: u64,
        other:  u64,
    },
}

impl DiskMeasurement {
    pub(crate) const fn total(self) -> Option<u64> {
        match self {
            Self::NotMeasured => None,
            Self::TotalOnly(total) | Self::Measured { total, .. } => Some(total),
        }
    }
}
