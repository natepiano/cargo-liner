use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::http::constants::GITHUB_GRAPHQL_RUN_ALIAS_PREFIX;

/// A job from the GraphQL `checkRuns` response. The conclusion uses uppercase letters.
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

pub(super) fn decode_check_runs(data: &Value) -> HashMap<u64, Vec<GqlCheckRun>> {
    // Decode `GqlRunNode` values and index their check runs by `database_id`.
    data.as_object().map_or_default(|obj| {
        obj.iter()
            .filter(|(key, _)| key.starts_with(GITHUB_GRAPHQL_RUN_ALIAS_PREFIX))
            .filter_map(|(_, val)| {
                let gql_run_node: GqlRunNode = serde_json::from_value(val.clone()).ok()?;
                let check_runs = gql_run_node.check_suite?.check_runs.nodes;
                Some((gql_run_node.database_id, check_runs))
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use anyhow::Context;
    use serde_json::json;

    use super::decode_check_runs;

    #[test]
    fn indexes_check_runs_by_database_id() -> anyhow::Result<()> {
        let jobs = decode_check_runs(&json!({
            "run_0": {
                "databaseId": 42,
                "checkSuite": {"checkRuns": {"nodes": [{"name": "check"}]}}
            },
            "run_1": {"databaseId": 43, "checkSuite": null}
        }));
        assert_eq!(jobs.len(), 1);
        let runs = jobs.get(&42).context("get check runs for job 42")?;
        assert_eq!(runs.len(), 1);
        assert!(runs.iter().any(|run| run.name == "check"));
        Ok(())
    }
}
