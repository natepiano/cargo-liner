use crate::ci::CiRun;
use crate::constants::GIT_UNREADABLE_LABEL;
use crate::project;
use crate::project::GitOrigin;
use crate::project::ProjectCiInfoAccess;
use crate::project::RemoteFetchUrl;
use crate::project::RepoInfo;
use crate::tui::app::App;
use crate::tui::state::CiApplicability;

#[derive(Clone, PartialEq, Eq)]
pub enum CiEmptyState {
    Fetching,
    Loading,
    NoRuns,
    NoRunsForBranch(String),
    NoWorkflowConfigured,
    NotGitRepo,
    RequiresGithubRemote,
    Unreadable,
}

impl CiEmptyState {
    pub fn title(&self) -> String {
        match self {
            Self::Unreadable => format!(" CI runs — {GIT_UNREADABLE_LABEL} "),
            Self::Fetching | Self::Loading => " CI runs — loading… ".to_string(),
            Self::NoRuns => " No CI runs ".to_string(),
            Self::NoRunsForBranch(branch) => format!(" No CI runs for branch {branch} "),
            Self::NoWorkflowConfigured => " No CI workflow configured ".to_string(),
            Self::NotGitRepo => " CI runs — not a git repo ".to_string(),
            Self::RequiresGithubRemote => " CI runs — no GitHub remote ".to_string(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct CiData {
    pub runs:           Vec<CiRun>,
    pub mode_label:     Option<String>,
    pub current_branch: Option<String>,
    pub empty_state:    CiEmptyState,
}

impl CiData {
    pub const fn has_runs(&self) -> bool { !self.runs.is_empty() }
}

pub fn build_ci_data(app: &App) -> CiData {
    let selected_path = app.project_list.selected_project_path();
    let has_ci_owner = app.project_list.selected_ci_path().is_some();
    // `ci_branch_owner_path` resolves `ci_owner` for branch, toggle and display-mode lookups, so
    // workspace members read their owning checkout's values.
    let ci_owner = selected_path.map(|path| app.project_list.ci_branch_owner_path(path));
    let checkout_info = ci_owner
        .as_ref()
        .and_then(|owner| app.project_list.git_info_for(owner.as_path()));
    let repo_info = selected_path.and_then(|path| app.project_list.repo_info_for(path));
    let project_ci_info = selected_path.map_or(ProjectCiInfoAccess::Unfetched, |path| {
        app.project_list.ci_info_for(path)
    });
    let current_branch = selected_path
        .and_then(|path| app.project_list.current_branch_for(path))
        .map(str::to_string);
    let ci_runs = app
        .project_list
        .selected_project_path()
        .map_or_else(Vec::new, |path| {
            app.project_list.ci_runs_for_ci_pane(path, &app.ci)
        });
    let is_fetching = selected_path.is_some_and(|path| app.ci.fetch_tracker.is_fetching(path));
    let branch_filtered_empty = selected_path.is_some_and(|path| {
        app.ci_toggle_available_for(path)
            && ci_owner
                .as_ref()
                .is_some_and(|owner| app.ci.display_mode_label_for(owner.as_path()) == "branch")
    }) && matches!(project_ci_info, ProjectCiInfoAccess::Loaded(info) if !info.runs.is_empty())
        && ci_runs.is_empty();
    // `CiRemoteAccess::of(repo_info)` checks GitHub remote access independently of branch upstream
    // tracking, since a branch without upstream still belongs to that repository.
    let ci_remote_access = CiRemoteAccess::of(repo_info);
    let applicability = selected_path.map_or(CiApplicability::Applies, |path| {
        app.project_list.ci_applicability(path)
    });
    let runs = match (ci_remote_access, applicability) {
        (
            CiRemoteAccess::Unreadable,
            CiApplicability::Applies
            | CiApplicability::Unpublished
            | CiApplicability::UnreadableEvidence,
        )
        | (
            CiRemoteAccess::Awaiting | CiRemoteAccess::Github | CiRemoteAccess::Other,
            CiApplicability::UnreadableEvidence,
        ) => Vec::new(),
        (
            CiRemoteAccess::Awaiting | CiRemoteAccess::Github | CiRemoteAccess::Other,
            CiApplicability::Applies | CiApplicability::Unpublished,
        ) => ci_runs,
    };
    let empty_state = if checkout_info.is_none() {
        CiEmptyState::NotGitRepo
    } else if matches!(ci_remote_access, CiRemoteAccess::Unreadable)
        || applicability == CiApplicability::UnreadableEvidence
    {
        CiEmptyState::Unreadable
    } else if has_ci_owner
        && matches!(
            ci_remote_access,
            CiRemoteAccess::Awaiting | CiRemoteAccess::Other
        )
    {
        CiEmptyState::RequiresGithubRemote
    } else if repo_info.is_some_and(|r| !r.workflows.is_present()) {
        CiEmptyState::NoWorkflowConfigured
    } else if is_fetching {
        CiEmptyState::Fetching
    } else if matches!(project_ci_info, ProjectCiInfoAccess::Unfetched) || !app.scan.is_complete() {
        CiEmptyState::Loading
    } else if branch_filtered_empty {
        CiEmptyState::NoRunsForBranch(
            current_branch
                .clone()
                .unwrap_or_else(|| "current".to_string()),
        )
    } else {
        CiEmptyState::NoRuns
    };

    CiData {
        runs,
        mode_label: ci_owner.as_ref().and_then(|owner| {
            selected_path
                .is_some_and(|path| app.ci_toggle_available_for(path))
                .then(|| app.ci.display_mode_label_for(owner.as_path()).to_string())
        }),
        current_branch,
        empty_state,
    }
}

/// Whether a successfully read remote listing provides GitHub access.
#[derive(Clone, Copy)]
enum CiRemoteAccess {
    Awaiting,
    Github,
    Other,
    Unreadable,
}

impl CiRemoteAccess {
    fn of(repo: Option<&RepoInfo>) -> Self {
        repo.map_or(Self::Awaiting, |repo| match repo.origin_kind() {
            GitOrigin::Unreadable => Self::Unreadable,
            GitOrigin::Local => Self::Other,
            GitOrigin::Clone | GitOrigin::Fork => {
                if repo
                    .remotes
                    .listed()
                    .iter()
                    .filter_map(|remote| match &remote.url {
                        RemoteFetchUrl::Normalized(url) => Some(url.as_str()),
                        RemoteFetchUrl::Unrecognized => None,
                    })
                    .any(|url| project::parse_owner_repo(url).is_some())
                {
                    Self::Github
                } else {
                    Self::Other
                }
            },
        })
    }
}
