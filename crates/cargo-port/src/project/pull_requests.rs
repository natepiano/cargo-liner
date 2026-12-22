use chrono::Utc;

use crate::ci::OwnerRepo;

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

impl ProjectPrUnavailable {
    pub(crate) const fn new(
        reason: PullRequestUnavailableReason,
        stale: Option<ProjectPrInfo>,
    ) -> Self {
        Self {
            reason,
            stale,
            fetched_at: PullRequestObservationTime::Unrecorded,
        }
    }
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
