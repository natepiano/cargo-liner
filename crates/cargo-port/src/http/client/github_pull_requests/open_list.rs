use super::gql_node;
use super::gql_node::GqlPullRequestNode;
use super::gql_viewer_response;
use super::support;
use crate::ci::OwnerRepo;
use crate::http::GithubAuthentication;
use crate::http::client::HttpClient;
use crate::http::client::HttpOutcome;
use crate::http::client::ServiceKind;
use crate::http::client::ServiceSignal;
use crate::project::ProjectPrInfo;
use crate::project::PullRequestCompleteness;
use crate::project::PullRequestUnavailableReason;

impl HttpClient {
    async fn github_viewer_login_async(
        &self,
    ) -> HttpOutcome<Result<String, PullRequestUnavailableReason>> {
        if let Some(login) = self.cached_github_viewer_login() {
            return (Some(Ok(login)), None);
        }
        let (body, signal) = self.github_graphql_async("{ viewer { login } }").await;
        let Some(body) = body else {
            return (
                Some(Err(support::unavailable_reason_from_signal(signal))),
                signal,
            );
        };
        let login = match gql_viewer_response::decode_viewer_login(&body) {
            Ok(login) => login,
            Err(reason) => return (Some(Err(reason)), signal),
        };
        self.store_github_viewer_login(&login);
        (Some(Ok(login)), signal)
    }

    pub(crate) async fn fetch_open_pull_requests_async(
        &self,
        owner_repo: OwnerRepo,
    ) -> HttpOutcome<Result<ProjectPrInfo, PullRequestUnavailableReason>> {
        if matches!(
            self.github_authentication(),
            GithubAuthentication::Unauthenticated
        ) {
            return (
                Some(Err(PullRequestUnavailableReason::Unauthenticated)),
                None,
            );
        }
        if self.rate_limit().graphql_exhausted() {
            return (
                Some(Err(PullRequestUnavailableReason::RateLimited)),
                Some(ServiceSignal::RateLimited(ServiceKind::GitHub)),
            );
        }

        let (viewer, viewer_signal) = self.github_viewer_login_async().await;
        let Some(Ok(viewer_login)) = viewer else {
            let pull_request_unavailable_reason = viewer
                .and_then(Result::err)
                .unwrap_or_else(|| support::unavailable_reason_from_signal(viewer_signal));
            return (Some(Err(pull_request_unavailable_reason)), viewer_signal);
        };

        let search_query = format!(
            "repo:{}/{} is:pr is:open author:{viewer_login}",
            owner_repo.owner(),
            owner_repo.repo()
        );
        let (pages, signal) = self
            .fetch_pull_request_pages(&owner_repo, &search_query)
            .await;
        let Some(Ok((nodes, default_branch, completeness))) = pages else {
            let pull_request_unavailable_reason = pages
                .and_then(Result::err)
                .unwrap_or_else(|| support::unavailable_reason_from_signal(signal));
            return (Some(Err(pull_request_unavailable_reason)), signal);
        };
        let project_pr_info = build_project_pr_info(
            owner_repo,
            viewer_login,
            default_branch,
            nodes,
            completeness,
        );
        (Some(Ok(project_pr_info)), signal)
    }

    pub(crate) fn fetch_open_pull_requests(
        &self,
        owner_repo: OwnerRepo,
    ) -> HttpOutcome<Result<ProjectPrInfo, PullRequestUnavailableReason>> {
        self.handle
            .block_on(self.fetch_open_pull_requests_async(owner_repo))
    }
}

fn build_project_pr_info(
    owner_repo: OwnerRepo,
    viewer_login: String,
    default_branch: String,
    gql_pull_request_nodes: Vec<GqlPullRequestNode>,
    pull_request_completeness: PullRequestCompleteness,
) -> ProjectPrInfo {
    ProjectPrInfo::new(
        gql_pull_request_nodes
            .into_iter()
            .map(gql_node::pull_request_info_from_node)
            .collect(),
        default_branch,
        pull_request_completeness,
        viewer_login,
        owner_repo,
    )
}
