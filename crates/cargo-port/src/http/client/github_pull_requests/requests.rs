use super::gql_pull_request_node;
use super::gql_pull_request_node::GqlPullRequestNode;
use super::gql_pull_request_page;
use super::gql_pull_request_status_response;
use super::gql_viewer_response;
use crate::ci::OwnerRepo;
use crate::constants::DEFAULT_MAIN_BRANCH;
use crate::http::GithubAuthentication;
use crate::http::client::HttpClient;
use crate::http::client::HttpOutcome;
use crate::http::client::ServiceKind;
use crate::http::client::ServiceSignal;
use crate::http::client::http_client::GithubViewerIdentity;
use crate::http::constants::GITHUB_PR_PAGE_CAP;
use crate::project::ProjectPrInfo;
use crate::project::PullRequestCompleteness;
use crate::project::PullRequestGoneReason;
use crate::project::PullRequestUnavailableReason;

impl HttpClient {
    const fn unavailable_reason_from_signal(
        service_signal: Option<ServiceSignal>,
    ) -> PullRequestUnavailableReason {
        match service_signal {
            Some(ServiceSignal::RateLimited(ServiceKind::GitHub)) => {
                PullRequestUnavailableReason::RateLimited
            },
            Some(ServiceSignal::Unreachable(ServiceKind::GitHub)) => {
                PullRequestUnavailableReason::Network
            },
            _ => PullRequestUnavailableReason::GraphQlError,
        }
    }

    async fn github_viewer_login_async(
        &self,
    ) -> HttpOutcome<Result<String, PullRequestUnavailableReason>> {
        if let Ok(cache) = self.github_viewer_login.lock()
            && let GithubViewerIdentity::Known(login) = &*cache
        {
            return (Some(Ok(login.clone())), None);
        }
        let (body, signal) = self.github_graphql_async("{ viewer { login } }").await;
        let Some(body) = body else {
            return (
                Some(Err(Self::unavailable_reason_from_signal(signal))),
                signal,
            );
        };
        let login = match gql_viewer_response::decode_viewer_login(&body) {
            Ok(login) => login,
            Err(reason) => return (Some(Err(reason)), signal),
        };
        if let Ok(mut cache) = self.github_viewer_login.lock() {
            *cache = GithubViewerIdentity::Known(login.clone());
        }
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
                .unwrap_or_else(|| Self::unavailable_reason_from_signal(viewer_signal));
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
                .unwrap_or_else(|| Self::unavailable_reason_from_signal(signal));
            return (Some(Err(pull_request_unavailable_reason)), signal);
        };
        let project_pr_info = gql_pull_request_node::build_project_pr_info(
            owner_repo,
            viewer_login,
            default_branch,
            nodes,
            completeness,
        );
        (Some(Ok(project_pr_info)), signal)
    }

    pub(crate) async fn fetch_pull_request_gone_reason_async(
        &self,
        owner_repo: OwnerRepo,
        number: u32,
    ) -> HttpOutcome<PullRequestGoneReason> {
        if matches!(
            self.github_authentication(),
            GithubAuthentication::Unauthenticated
        ) {
            return (Some(PullRequestGoneReason::Unknown), None);
        }
        let query = gql_pull_request_status_response::pull_request_status_query(
            owner_repo.owner(),
            owner_repo.repo(),
            number,
        );
        let (body, signal) = self.github_graphql_async(&query).await;
        let Some(body) = body else {
            return (Some(PullRequestGoneReason::Unknown), signal);
        };
        (
            Some(gql_pull_request_status_response::decode_pull_request_status(&body)),
            signal,
        )
    }

    async fn fetch_pull_request_pages(
        &self,
        owner_repo: &OwnerRepo,
        search_query: &str,
    ) -> HttpOutcome<
        Result<
            (Vec<GqlPullRequestNode>, String, PullRequestCompleteness),
            PullRequestUnavailableReason,
        >,
    > {
        let mut all_nodes = Vec::new();
        let mut cursor: Option<String> = None;
        let mut default_branch = None;
        let mut signal = None;

        for _ in 0..GITHUB_PR_PAGE_CAP {
            let query = gql_pull_request_page::pull_requests_query(
                owner_repo.owner(),
                owner_repo.repo(),
                search_query,
                cursor.as_deref(),
            );
            let (body, page_signal) = self.github_graphql_async(&query).await;
            signal = ServiceSignal::combine(signal, page_signal);
            let Some(body) = body else {
                return (
                    Some(Err(Self::unavailable_reason_from_signal(signal))),
                    signal,
                );
            };
            let page = match gql_pull_request_page::decode_pull_request_page(&body) {
                Ok(page) => page,
                Err(reason) => return (Some(Err(reason)), signal),
            };
            if default_branch.is_none() {
                default_branch = page.default_branch;
            }
            all_nodes.extend(page.nodes.into_iter().flatten());
            if !page.page_info.has_next_page {
                return (
                    Some(Ok((
                        all_nodes,
                        default_branch.unwrap_or_else(|| DEFAULT_MAIN_BRANCH.to_string()),
                        PullRequestCompleteness::Complete,
                    ))),
                    signal,
                );
            }
            let Some(next_cursor) = page.page_info.end_cursor else {
                return (
                    Some(Err(PullRequestUnavailableReason::IncompletePagination)),
                    signal,
                );
            };
            cursor = Some(next_cursor);
        }

        let shown = all_nodes.len();
        (
            Some(Ok((
                all_nodes,
                default_branch.unwrap_or_else(|| DEFAULT_MAIN_BRANCH.to_string()),
                PullRequestCompleteness::Truncated { shown },
            ))),
            signal,
        )
    }
}

impl HttpClient {
    pub(crate) fn fetch_open_pull_requests(
        &self,
        owner_repo: OwnerRepo,
    ) -> HttpOutcome<Result<ProjectPrInfo, PullRequestUnavailableReason>> {
        self.handle
            .block_on(self.fetch_open_pull_requests_async(owner_repo))
    }

    pub(crate) fn fetch_pull_request_gone_reason(
        &self,
        owner_repo: OwnerRepo,
        number: u32,
    ) -> HttpOutcome<PullRequestGoneReason> {
        self.handle
            .block_on(self.fetch_pull_request_gone_reason_async(owner_repo, number))
    }
}
