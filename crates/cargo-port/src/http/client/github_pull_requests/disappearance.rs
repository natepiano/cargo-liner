use super::gql_pull_request_status_response;
use crate::ci::OwnerRepo;
use crate::http::GithubAuthentication;
use crate::http::client::HttpClient;
use crate::http::client::HttpOutcome;
use crate::project::PullRequestGoneReason;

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

    pub(crate) fn fetch_pull_request_gone_reason(
        &self,
        owner_repo: OwnerRepo,
        number: u32,
    ) -> HttpOutcome<PullRequestGoneReason> {
        self.handle
            .block_on(self.fetch_pull_request_gone_reason_async(owner_repo, number))
    }
}
