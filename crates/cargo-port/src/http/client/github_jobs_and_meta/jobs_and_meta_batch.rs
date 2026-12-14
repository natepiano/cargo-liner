use std::collections::HashMap;

use serde_json::Value;

use super::repo_metadata_availability;
use super::repo_metadata_availability::RepoMetadataAvailability;
use crate::http::client::HttpClient;
use crate::http::client::HttpOutcome;
use crate::http::client::workflow_runs::GhRun;
use crate::http::constants::GITHUB_GRAPHQL_DATA_KEY;
use crate::http::constants::GITHUB_PR_PAGE_SIZE;
use crate::http::github_actions;
use crate::http::github_actions::GqlCheckRun;

pub(crate) type JobsAndMetaBatch = (HashMap<u64, Vec<GqlCheckRun>>, RepoMetadataAvailability);

impl HttpClient {
    /// Fetch job details and repository metadata in one GraphQL request.
    pub(crate) async fn batch_fetch_jobs_and_meta_async(
        &self,
        owner: &str,
        repo: &str,
        runs: &[&GhRun],
    ) -> HttpOutcome<JobsAndMetaBatch> {
        let query = jobs_and_meta_query(owner, repo, runs);
        let (body, signal) = self.github_graphql_async(&query).await;
        (body.as_deref().and_then(parse_jobs_and_meta), signal)
    }

    /// Batch-fetch job details + repo metadata (sync wrapper).
    pub(crate) fn batch_fetch_jobs_and_meta(
        &self,
        owner: &str,
        repo: &str,
        runs: &[&GhRun],
    ) -> HttpOutcome<JobsAndMetaBatch> {
        self.handle
            .block_on(self.batch_fetch_jobs_and_meta_async(owner, repo, runs))
    }
}

fn jobs_and_meta_query(owner: &str, repo: &str, runs: &[&GhRun]) -> String {
    let repo_fragment = format!(
        "repo: repository(owner: \"{owner}\", name: \"{repo}\") {{ stargazerCount description }}"
    );

    let run_fragment = format!(
        "checkSuite {{ checkRuns(first: {GITHUB_PR_PAGE_SIZE}) {{ nodes {{ \
         name conclusion startedAt completedAt }} }} }}"
    );

    let mut parts = vec![repo_fragment];
    for (i, gh_run) in runs.iter().enumerate() {
        parts.push(format!(
            "run_{i}: node(id: \"{}\") \
             {{ ... on WorkflowRun {{ databaseId {run_fragment} }} }}",
            gh_run.node_id
        ));
    }

    format!("{{ {} }}", parts.join(" "))
}

fn parse_jobs_and_meta(body: &[u8]) -> Option<JobsAndMetaBatch> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let data = json.get(GITHUB_GRAPHQL_DATA_KEY)?;
    let metadata = repo_metadata_availability::decode_repo_metadata(data);
    let jobs = github_actions::decode_check_runs(data);

    Some((jobs, metadata))
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::RepoMetadataAvailability;
    use super::parse_jobs_and_meta;

    #[test]
    fn jobs_and_meta_accepts_partial_graphql_data() -> anyhow::Result<()> {
        let (jobs, metadata) = parse_jobs_and_meta(
            br#"{
                "data": {
                    "repo": {"stargazerCount": 17, "description": "Build results"},
                    "run_0": {
                        "databaseId": 42,
                        "checkSuite": {"checkRuns": {"nodes": [{"name": "check"}]}}
                    },
                    "run_1": {"databaseId": 43, "checkSuite": null}
                },
                "errors": [{"message": "Check suite unavailable"}]
            }"#,
        )
        .context("decode GraphQL job data")?;
        assert_eq!(jobs.len(), 1);
        assert!(jobs.contains_key(&42));
        assert!(matches!(metadata, RepoMetadataAvailability::Loaded { .. }));
        Ok(())
    }

    #[test]
    fn jobs_and_meta_distinguishes_missing_reply_data_from_missing_metadata() {
        assert!(parse_jobs_and_meta(br#"{"errors":[]}"#).is_none());
        assert!(matches!(
            parse_jobs_and_meta(br#"{"data":{}}"#),
            Some((jobs, RepoMetadataAvailability::Unavailable)) if jobs.is_empty()
        ));
    }
}
