use serde::Deserialize;
use serde_json::Value;

use super::support;
use crate::http::GithubAuthentication;
use crate::http::client::HttpClient;
use crate::http::client::HttpOutcome;
use crate::project::OwnerRepo;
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

impl HttpClient {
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
        let query = pull_request_status_query(owner_repo.owner(), owner_repo.repo(), number);
        let (body, signal) = self.github_graphql_async(&query).await;
        let Some(body) = body else {
            return (Some(PullRequestGoneReason::Unknown), signal);
        };
        (Some(decode_pull_request_status(&body)), signal)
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

fn decode_pull_request_status(body: &[u8]) -> PullRequestGoneReason {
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

fn pull_request_status_query(owner: &str, repo: &str, number: u32) -> String {
    let owner = support::graphql_string(owner);
    let repo = support::graphql_string(repo);
    format!(
        "{{ repository(owner: {owner}, name: {repo}) {{ pullRequest(number: {number}) \
         {{ merged closed baseRefName }} }} }}"
    )
}
