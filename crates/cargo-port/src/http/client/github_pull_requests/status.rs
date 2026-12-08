use serde::Deserialize;
use serde_json::Value;

use super::graphql_input;
use crate::project::PullRequestGoneReason;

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

pub(in crate::http::client) fn decode_pull_request_status(body: &[u8]) -> PullRequestGoneReason {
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

pub(in crate::http::client) fn pull_request_status_query(
    owner: &str,
    repo: &str,
    number: u32,
) -> String {
    let owner = graphql_input::graphql_string(owner);
    let repo = graphql_input::graphql_string(repo);
    format!(
        "{{ repository(owner: {owner}, name: {repo}) {{ pullRequest(number: {number}) \
         {{ merged closed baseRefName }} }} }}"
    )
}
