use serde::Deserialize;
use serde_json::Value;

use super::gql_pull_request_node::GqlPullRequestNode;
use super::support;
use crate::http::constants::GITHUB_PR_PAGE_SIZE;
use crate::project::PullRequestUnavailableReason;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::http::client) struct GqlPageInfo {
    pub(in crate::http::client) has_next_page: bool,
    pub(in crate::http::client) end_cursor:    Option<String>,
}

pub(in crate::http::client) struct GqlPullRequestPage {
    pub(in crate::http::client) default_branch: Option<String>,
    pub(in crate::http::client) page_info:      GqlPageInfo,
    pub(in crate::http::client) nodes:          Vec<Option<GqlPullRequestNode>>,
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

pub(in crate::http::client) fn decode_pull_request_page(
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

pub(in crate::http::client) fn pull_requests_query(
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
