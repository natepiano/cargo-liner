use serde::Deserialize;
use serde_json::Value;

use super::gql_node::GqlPullRequestNode;
use super::support;
use crate::constants::DEFAULT_MAIN_BRANCH;
use crate::http::client::HttpClient;
use crate::http::client::HttpOutcome;
use crate::http::client::ServiceSignal;
use crate::http::constants::GITHUB_PR_PAGE_CAP;
use crate::http::constants::GITHUB_PR_PAGE_SIZE;
use crate::project::OwnerRepo;
use crate::project::PullRequestCompleteness;
use crate::project::PullRequestUnavailableReason;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlPageInfo {
    has_next_page: bool,
    end_cursor:    Option<String>,
}

struct GqlPullRequestPage {
    default_branch: Option<String>,
    page_info:      GqlPageInfo,
    nodes:          Vec<Option<GqlPullRequestNode>>,
}

#[derive(Deserialize)]
struct GqlBranchRef {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlPullRequestRepository {
    default_branch_ref: Option<GqlBranchRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlPullRequestSearch {
    page_info: GqlPageInfo,
    nodes:     Vec<Option<GqlPullRequestNode>>,
}

#[derive(Deserialize)]
struct GqlPullRequestsData {
    repository: Option<GqlPullRequestRepository>,
    search:     Option<GqlPullRequestSearch>,
}

#[derive(Deserialize)]
struct GqlPullRequestsResponse {
    data:   Option<GqlPullRequestsData>,
    errors: Option<Vec<Value>>,
}

impl HttpClient {
    pub(super) async fn fetch_pull_request_pages(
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
            let query = pull_requests_query(
                owner_repo.owner(),
                owner_repo.repo(),
                search_query,
                cursor.as_deref(),
            );
            let (body, page_signal) = self.github_graphql_async(&query).await;
            signal = ServiceSignal::combine(signal, page_signal);
            let Some(body) = body else {
                return (
                    Some(Err(support::unavailable_reason_from_signal(signal))),
                    signal,
                );
            };
            let page = match decode_pull_request_page(&body) {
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

fn decode_pull_request_page(
    body: &[u8],
) -> Result<GqlPullRequestPage, PullRequestUnavailableReason> {
    let gql_pull_requests_response: GqlPullRequestsResponse =
        serde_json::from_slice(body).map_err(|_| PullRequestUnavailableReason::GraphQlError)?;
    if gql_pull_requests_response
        .errors
        .as_ref()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(PullRequestUnavailableReason::GraphQlError);
    }
    let gql_pull_requests_data = gql_pull_requests_response
        .data
        .ok_or(PullRequestUnavailableReason::GraphQlError)?;
    let repository = gql_pull_requests_data
        .repository
        .ok_or(PullRequestUnavailableReason::RepositoryMissing)?;
    let search = gql_pull_requests_data
        .search
        .ok_or(PullRequestUnavailableReason::GraphQlError)?;
    Ok(GqlPullRequestPage {
        default_branch: repository.default_branch_ref.map(|branch| branch.name),
        page_info:      search.page_info,
        nodes:          search.nodes,
    })
}

fn pull_requests_query(
    owner: &str,
    repo: &str,
    search_query: &str,
    cursor: Option<&str>,
) -> String {
    let owner = support::graphql_string(owner);
    let repo = support::graphql_string(repo);
    let search_query = support::graphql_string(search_query);
    let after = cursor.map_or_else(String::new, |cursor| {
        format!(", after: {}", support::graphql_string(cursor))
    });
    format!(
        "{{ repository(owner: {owner}, name: {repo}) {{ defaultBranchRef {{ name }} }} \
         search(type: ISSUE, first: {GITHUB_PR_PAGE_SIZE}{after}, query: {search_query}) \
         {{ pageInfo {{ hasNextPage endCursor }} nodes {{ ... on PullRequest {{ number title url \
         isDraft reviewDecision mergeStateStatus headRefName baseRefName \
         headRepository {{ name owner {{ login }} }} }} }} }} }}"
    )
}
