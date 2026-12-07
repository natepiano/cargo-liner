use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use super::constants::GITHUB_GRAPHQL_DATA_KEY;
use super::constants::GITHUB_GRAPHQL_DESCRIPTION_KEY;
use super::constants::GITHUB_GRAPHQL_REPO_KEY;
use super::constants::GITHUB_GRAPHQL_RUN_ALIAS_PREFIX;
use super::constants::GITHUB_GRAPHQL_STARGAZER_COUNT_KEY;
use super::constants::GITHUB_PR_PAGE_SIZE;
use super::workflow_runs::GhRun;
use crate::project::RepositoryDescription;

#[derive(Clone, Default)]
pub(crate) enum RepoMetadataAvailability {
    Loaded {
        stars:       u64,
        description: RepositoryDescription,
    },
    #[default]
    Unavailable,
}

pub(crate) type GitHubJobsAndMeta = (HashMap<u64, Vec<GqlCheckRun>>, RepoMetadataAvailability);

/// Job from the GraphQL `checkRuns` response (upper-case conclusion).
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GqlCheckRun {
    pub(crate) name:         String,
    pub(crate) conclusion:   Option<String>,
    pub(crate) started_at:   Option<String>,
    pub(crate) completed_at: Option<String>,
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

pub(super) fn jobs_and_meta_query(owner: &str, repo: &str, runs: &[&GhRun]) -> String {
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

pub(super) fn parse_jobs_and_meta(body: &[u8]) -> Option<GitHubJobsAndMeta> {
    let json: Value = serde_json::from_slice(body).ok()?;
    let data = json.get(GITHUB_GRAPHQL_DATA_KEY)?;

    // Read the repository metadata from `GITHUB_GRAPHQL_REPO_KEY`.
    let repo_meta_info = data
        .get(GITHUB_GRAPHQL_REPO_KEY)
        .and_then(|r| {
            let stars = r.get(GITHUB_GRAPHQL_STARGAZER_COUNT_KEY)?.as_u64()?;
            let description = r
                .get(GITHUB_GRAPHQL_DESCRIPTION_KEY)
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .map_or(RepositoryDescription::NotProvided, |text| {
                    RepositoryDescription::Text(text.to_string())
                });
            Some(RepoMetadataAvailability::Loaded { stars, description })
        })
        .unwrap_or_default();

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

    Some((jobs, repo_meta_info))
}

#[cfg(test)]
mod tests {
    use anyhow::Context;

    use super::RepoMetadataAvailability;
    use super::RepositoryDescription;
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
        let runs = jobs.get(&42).context("get check runs for job 42")?;
        assert_eq!(runs.len(), 1);
        assert!(runs.iter().any(|run| run.name == "check"));
        assert!(matches!(
            metadata,
            RepoMetadataAvailability::Loaded { stars: 17, description: RepositoryDescription::Text(text) }
                if text == "Build results"
        ));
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
