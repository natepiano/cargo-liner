use super::ci_history::ProjectCiData;
use super::git::RepoInfo;
use super::pull_requests::ProjectPrData;

/// The Git probe distinguishes pending data from a completed probe outside Git.
#[derive(Clone, Default)]
pub(crate) enum RepositoryProbe {
    #[default]
    Awaiting,
    NoRepository,
    Repository(RepoInfo),
}

impl RepositoryProbe {
    pub(crate) const fn as_ref(&self) -> Option<&RepoInfo> {
        match self {
            Self::Repository(info) => Some(info),
            Self::Awaiting | Self::NoRepository => None,
        }
    }

    pub(crate) const fn as_mut(&mut self) -> Option<&mut RepoInfo> {
        match self {
            Self::Repository(info) => Some(info),
            Self::Awaiting | Self::NoRepository => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum GitHubDescription {
    NotProvided,
    Text(String),
}

/// GitHub repository metadata fetched from the GitHub API.
/// `GitHubMetadata::Loaded` can contain zero stars or no description.
#[derive(Clone, Debug)]
pub(crate) struct GitHubInfo {
    pub stars:       u64,
    pub description: GitHubDescription,
}

/// GitHub metadata stays `NotLoaded` until a repository metadata fetch stores it.
/// Zero stars or an absent description are loaded values.
#[derive(Clone, Default)]
pub(crate) enum GitHubMetadata {
    #[default]
    NotLoaded,
    Loaded(GitHubInfo),
}

impl GitHubMetadata {
    pub(crate) fn store(&mut self, stars: u64, description: GitHubDescription) {
        *self = Self::Loaded(GitHubInfo { stars, description });
    }

    pub(crate) const fn as_ref(&self) -> Option<&GitHubInfo> {
        match self {
            Self::Loaded(info) => Some(info),
            Self::NotLoaded => None,
        }
    }
}

/// Store the repository probe and shared metadata on the containing entry.
/// This keeps repository data separate from `ProjectInfo` for each `ProjectEntry` or `Submodule`.
#[derive(Clone, Default)]
pub(crate) struct GitRepo {
    pub repo_info:   RepositoryProbe,
    pub github_info: GitHubMetadata,
    pub ci_data:     ProjectCiData,
    pub pr_data:     ProjectPrData,
}

impl GitRepo {
    pub(crate) fn without_repository() -> Self {
        Self {
            repo_info: RepositoryProbe::NoRepository,
            ..Self::default()
        }
    }
}
