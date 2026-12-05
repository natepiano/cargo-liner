use std::collections::HashMap;
use std::fmt::Write;

use serde::Deserialize;

use super::client::HttpClient;
use super::client::HttpOutcome;
use super::constants::GITHUB_GRAPHQL_DATA_KEY;
use super::constants::GITHUB_GRAPHQL_DESCRIPTION_KEY;
use super::constants::GITHUB_GRAPHQL_REPO_KEY;
use super::constants::GITHUB_GRAPHQL_RUN_ALIAS_PREFIX;
use super::constants::GITHUB_GRAPHQL_STARGAZER_COUNT_KEY;
use super::constants::GITHUB_PR_PAGE_SIZE;
use crate::ci::GhRun;
use crate::ci::GqlCheckRun;

#[derive(Clone)]
pub(crate) enum RepoMetadataDescription {
    NotProvided,
    Text(String),
}

impl From<RepoMetadataDescription> for Option<String> {
    fn from(description: RepoMetadataDescription) -> Self {
        match description {
            RepoMetadataDescription::NotProvided => None,
            RepoMetadataDescription::Text(text) => Some(text),
        }
    }
}

#[derive(Clone)]
pub(crate) struct RepoMetaInfo {
    pub stars:       u64,
    pub description: RepoMetadataDescription,
}

#[derive(Clone, Default)]
pub(crate) enum RepoMetadataAvailability {
    Loaded(RepoMetaInfo),
    #[default]
    Unavailable,
}

pub(crate) type GitHubJobsAndMeta = (HashMap<u64, Vec<GqlCheckRun>>, RepoMetadataAvailability);
#[derive(Deserialize)]
struct GhRunsResponse {
    total_count:   u32,
    workflow_runs: Vec<GhRun>,
}

/// Workflow runs plus the total count reported by GitHub.
pub(crate) struct GhRunsList {
    pub runs:        Vec<GhRun>,
    pub total_count: u32,
}
#[derive(Deserialize)]
struct GqlCheckRunConnection {
    nodes: Vec<GqlCheckRun>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlCheckSuite {
    check_runs: GqlCheckRunConnection,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GqlRunNode {
    database_id: u64,
    check_suite: Option<GqlCheckSuite>,
}

/// Creation window of a workflow-run listing.
#[derive(Clone, Copy)]
pub(crate) enum WorkflowRunWindow<'a> {
    /// The most recent completed runs, with no creation bound.
    Unrestricted,
    /// Runs created strictly before this ISO 8601 timestamp from `CiRun.created_at`.
    CreatedBefore(&'a str),
}

impl HttpClient {
    pub(crate) async fn list_runs_async(
        &self,
        owner: &str,
        repo: &str,
        branch: Option<&str>,
        count: u32,
        run_window: WorkflowRunWindow<'_>,
    ) -> HttpOutcome<GhRunsList> {
        let mut path =
            format!("repos/{owner}/{repo}/actions/runs?per_page={count}&status=completed");
        if let Some(branch) = branch {
            let _ = write!(path, "&branch={branch}");
        }
        // `WorkflowRunWindow::CreatedBefore` is a strict less-than bound.
        match run_window {
            WorkflowRunWindow::Unrestricted => {},
            WorkflowRunWindow::CreatedBefore(date) => {
                let _ = write!(path, "&created=<{date}");
            },
        }
        let (body, signal) = self.github_get_async(&path).await;
        let value = body.and_then(|body| {
            serde_json::from_slice::<GhRunsResponse>(&body)
                .ok()
                .map(|response| GhRunsList {
                    runs:        response.workflow_runs,
                    total_count: response.total_count,
                })
        });
        (value, signal)
    }

    /// Batch-fetch job details for uncached runs AND repo metadata in a
    /// single GraphQL call (async). Returns jobs map + optional repo
    /// metadata.
    pub(crate) async fn batch_fetch_jobs_and_meta_async(
        &self,
        owner: &str,
        repo: &str,
        runs: &[&GhRun],
    ) -> HttpOutcome<GitHubJobsAndMeta> {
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

        let query = format!("{{ {} }}", parts.join(" "));
        let (body, signal) = self.github_graphql_async(&query).await;
        let Some(body) = body else {
            return (None, signal);
        };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return (None, signal);
        };
        let Some(data) = json.get(GITHUB_GRAPHQL_DATA_KEY) else {
            return (None, signal);
        };

        // Build `RepoMetaInfo` from the `GITHUB_GRAPHQL_REPO_KEY` object.
        let repo_meta_info = data
            .get(GITHUB_GRAPHQL_REPO_KEY)
            .and_then(|r| {
                let stars = r.get(GITHUB_GRAPHQL_STARGAZER_COUNT_KEY)?.as_u64()?;
                let description = r
                    .get(GITHUB_GRAPHQL_DESCRIPTION_KEY)
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map_or(RepoMetadataDescription::NotProvided, |text| {
                        RepoMetadataDescription::Text(text.to_string())
                    });
                Some(RepoMetaInfo { stars, description })
            })
            .map_or(
                RepoMetadataAvailability::Unavailable,
                RepoMetadataAvailability::Loaded,
            );

        // Decode `GqlRunNode` values and index their check runs by `database_id`.
        let jobs = data.as_object().map_or_default(|obj| {
            obj.iter()
                .filter(|(key, _)| key.starts_with(GITHUB_GRAPHQL_RUN_ALIAS_PREFIX))
                .filter_map(|(_, val)| {
                    let gql_run_node: GqlRunNode = serde_json::from_value(val.clone()).ok()?;
                    let check_runs = gql_run_node.check_suite?.check_runs.nodes;
                    Some((gql_run_node.database_id, check_runs))
                })
                .collect()
        });

        (Some((jobs, repo_meta_info)), signal)
    }

    /// List recent completed workflow runs (sync wrapper).
    pub(crate) fn list_runs(
        &self,
        owner: &str,
        repo: &str,
        branch: Option<&str>,
        count: u32,
        run_window: WorkflowRunWindow<'_>,
    ) -> HttpOutcome<GhRunsList> {
        self.handle
            .block_on(self.list_runs_async(owner, repo, branch, count, run_window))
    }

    /// Batch-fetch job details + repo metadata (sync wrapper).
    pub(crate) fn batch_fetch_jobs_and_meta(
        &self,
        owner: &str,
        repo: &str,
        runs: &[&GhRun],
    ) -> HttpOutcome<GitHubJobsAndMeta> {
        self.handle
            .block_on(self.batch_fetch_jobs_and_meta_async(owner, repo, runs))
    }
}
