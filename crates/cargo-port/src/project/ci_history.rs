use crate::ci::CiRun;

/// Whether the cached CI run list may have older pages available.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CiPagination {
    #[default]
    HasMore,
    Exhausted,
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

#[derive(Clone, Copy)]
pub(crate) enum ProjectCiInfoAccess<'a> {
    Unfetched,
    Loaded(&'a ProjectCiInfo),
}

impl ProjectCiInfoAccess<'_> {
    pub(crate) const fn run_count(self) -> usize {
        match self {
            Self::Unfetched => 0,
            Self::Loaded(info) => info.runs.len(),
        }
    }
}

impl ProjectCiData {
    pub(crate) const fn info(&self) -> ProjectCiInfoAccess<'_> {
        match self {
            Self::Unfetched => ProjectCiInfoAccess::Unfetched,
            Self::Loaded(info) => ProjectCiInfoAccess::Loaded(info),
        }
    }

    pub(crate) const fn github_total(&self) -> GithubRunCount {
        match self {
            Self::Unfetched => GithubRunCount::Loading,
            Self::Loaded(info) => info.github_total,
        }
    }
}
