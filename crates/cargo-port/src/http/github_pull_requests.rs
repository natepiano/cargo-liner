use serde::Deserialize;
use serde_json::Value;

use super::client::ServiceKind;
use super::client::ServiceSignal;
use super::constants::GITHUB_PR_PAGE_SIZE;
use crate::ci::OwnerRepo;
use crate::project::ProjectPrInfo;
use crate::project::PullRequestCompleteness;
use crate::project::PullRequestGoneReason;
use crate::project::PullRequestInfo;
use crate::project::PullRequestState;
use crate::project::PullRequestUnavailableReason;

#[derive(Deserialize)]
struct GqlViewer {
    login: String,
}

#[derive(Deserialize)]
struct GqlViewerData {
    viewer: GqlViewer,
}

#[derive(Deserialize)]
struct GqlViewerResponse {
    data:   Option<GqlViewerData>,
    errors: Option<Vec<Value>>,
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
pub(super) struct GqlPageInfo {
    pub(super) has_next_page: bool,
    pub(super) end_cursor:    Option<String>,
}

#[derive(Deserialize)]
struct GqlRepositoryOwner {
    login: String,
}

#[derive(Deserialize)]
struct GqlPullRequestHeadRepository {
    name:  String,
    owner: GqlRepositoryOwner,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GqlPullRequestNode {
    number:             u32,
    title:              String,
    url:                String,
    is_draft:           bool,
    review_decision:    Option<String>,
    merge_state_status: Option<String>,
    head_ref_name:      String,
    base_ref_name:      String,
    head_repository:    Option<GqlPullRequestHeadRepository>,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlPullRequestStatusNode {
    merged:        bool,
    closed:        bool,
    base_ref_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlPullRequestStatusRepository {
    pull_request: Option<GqlPullRequestStatusNode>,
}

#[derive(Deserialize)]
struct GqlPullRequestStatusData {
    repository: Option<GqlPullRequestStatusRepository>,
}

#[derive(Deserialize)]
struct GqlPullRequestStatusResponse {
    data:   Option<GqlPullRequestStatusData>,
    errors: Option<Vec<Value>>,
}

pub(super) struct GqlPullRequestPage {
    pub(super) default_branch: Option<String>,
    pub(super) page_info:      GqlPageInfo,
    pub(super) nodes:          Vec<Option<GqlPullRequestNode>>,
}

pub(super) fn decode_viewer_login(body: &[u8]) -> Result<String, PullRequestUnavailableReason> {
    let Ok(gql_viewer_response) = serde_json::from_slice::<GqlViewerResponse>(body) else {
        return Err(PullRequestUnavailableReason::GraphQlError);
    };
    if gql_viewer_response
        .errors
        .as_ref()
        .is_some_and(|errors| !errors.is_empty())
    {
        return Err(PullRequestUnavailableReason::Forbidden);
    }
    let Some(login) = gql_viewer_response.data.map(|data| data.viewer.login) else {
        return Err(PullRequestUnavailableReason::GraphQlError);
    };
    Ok(login)
}

pub(super) fn decode_pull_request_page(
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

pub(super) fn decode_pull_request_status(body: &[u8]) -> PullRequestGoneReason {
    let Ok(gql_pull_request_status_response) =
        serde_json::from_slice::<GqlPullRequestStatusResponse>(body)
    else {
        return PullRequestGoneReason::Unknown;
    };
    if gql_pull_request_status_response
        .errors
        .as_ref()
        .is_some_and(|errors| !errors.is_empty())
    {
        return PullRequestGoneReason::Unknown;
    }
    let Some(gql_pull_request_status_repository) = gql_pull_request_status_response
        .data
        .and_then(|data| data.repository)
    else {
        return PullRequestGoneReason::Missing;
    };
    let Some(pull_request) = gql_pull_request_status_repository.pull_request else {
        return PullRequestGoneReason::Missing;
    };
    PullRequestGoneReason::from_github_status(
        pull_request.merged,
        pull_request.closed,
        pull_request.base_ref_name,
    )
}

pub(super) const fn unavailable_reason_from_signal(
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

fn graphql_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

pub(super) fn pull_requests_query(
    owner: &str,
    repo: &str,
    search_query: &str,
    cursor: Option<&str>,
) -> String {
    let owner = graphql_string(owner);
    let repo = graphql_string(repo);
    let search_query = graphql_string(search_query);
    let after = cursor.map_or_else(String::new, |cursor| {
        format!(", after: {}", graphql_string(cursor))
    });
    format!(
        "{{ repository(owner: {owner}, name: {repo}) {{ defaultBranchRef {{ name }} }} \
         search(type: ISSUE, first: {GITHUB_PR_PAGE_SIZE}{after}, query: {search_query}) \
         {{ pageInfo {{ hasNextPage endCursor }} nodes {{ ... on PullRequest {{ number title url \
         isDraft reviewDecision mergeStateStatus headRefName baseRefName \
         headRepository {{ name owner {{ login }} }} }} }} }} }}"
    )
}

pub(super) fn pull_request_status_query(owner: &str, repo: &str, number: u32) -> String {
    let owner = graphql_string(owner);
    let repo = graphql_string(repo);
    format!(
        "{{ repository(owner: {owner}, name: {repo}) {{ pullRequest(number: {number}) \
         {{ merged closed baseRefName }} }} }}"
    )
}

pub(super) fn build_project_pr_info(
    owner_repo: OwnerRepo,
    viewer_login: String,
    default_branch: String,
    nodes: Vec<GqlPullRequestNode>,
    pull_request_completeness: PullRequestCompleteness,
) -> ProjectPrInfo {
    ProjectPrInfo::new(
        nodes.into_iter().map(pull_request_info_from_node).collect(),
        default_branch,
        pull_request_completeness,
        viewer_login,
        owner_repo,
    )
}

fn pull_request_info_from_node(node: GqlPullRequestNode) -> PullRequestInfo {
    let pull_request_state = PullRequestState::from_github_status(
        node.is_draft,
        node.review_decision.as_deref(),
        node.merge_state_status.as_deref(),
    );
    PullRequestInfo {
        number:     node.number,
        title:      node.title,
        url:        node.url,
        state:      pull_request_state,
        head:       node.head_ref_name,
        head_owner: node
            .head_repository
            .as_ref()
            .map(|repo| repo.owner.login.clone()),
        head_repo:  node.head_repository.map(|repo| repo.name),
        base:       node.base_ref_name,
    }
}
