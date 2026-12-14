use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

pub(crate) use self::rest::GhRun;
pub(crate) use self::rest::GhRunsList;
pub(super) use self::rest::parse_workflow_runs;
use super::constants::GITHUB_GRAPHQL_RUN_ALIAS_PREFIX;
use crate::ci;
use crate::ci::CiJob;
use crate::ci::CiJobTiming;
use crate::ci::CiRun;
use crate::ci::CiStatus;
use crate::ci::FetchStatus;

/// A job from the GraphQL `checkRuns` response. The conclusion uses uppercase letters.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GqlCheckRun {
    name:         String,
    conclusion:   Option<String>,
    started_at:   Option<String>,
    completed_at: Option<String>,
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

/// Build a `CiRun` from a `GhRun` and its GraphQL check runs.
pub(crate) fn build_ci_run(gh_run: &GhRun, check_runs: Vec<GqlCheckRun>, repo_url: &str) -> CiRun {
    let mut earliest_start: Option<u64> = None;
    let mut latest_completion: Option<u64> = None;

    let ci_jobs: Vec<CiJob> = check_runs
        .into_iter()
        .map(|job| {
            if let Some(start) = job.started_at.as_ref().and_then(|s| parse_iso8601(s).ok()) {
                earliest_start =
                    Some(earliest_start.map_or(start, |current: u64| current.min(start)));
            }
            if let Some(end) = job
                .completed_at
                .as_ref()
                .and_then(|s| parse_iso8601(s).ok())
            {
                latest_completion =
                    Some(latest_completion.map_or(end, |current: u64| current.max(end)));
            }
            let conclusion = parse_gql_conclusion(job.conclusion.as_deref());
            let duration_secs =
                compute_duration_secs(job.started_at.as_ref(), job.completed_at.as_ref());
            CiJob {
                name:      job.name,
                ci_status: conclusion,
                timing:    duration_secs.map_or(CiJobTiming::Unavailable, CiJobTiming::Measured),
            }
        })
        .collect();

    let wall_clock_secs = earliest_start
        .zip(latest_completion)
        .map(|(start, end)| end.saturating_sub(start));

    let conclusion = ci::run_conclusion(&ci_jobs);

    CiRun {
        run_id: gh_run.id,
        created_at: gh_run.created_at.clone(),
        branch: gh_run.head_branch.clone(),
        url: format!("{repo_url}/actions/runs/{}", gh_run.id),
        ci_status: conclusion,
        wall_clock_secs,
        jobs: ci_jobs,
        commit_title: gh_run.display_title.clone(),
        updated_at: Some(gh_run.updated_at.clone()),
        fetched: FetchStatus::Fetched,
    }
}

/// Convert a GraphQL `CheckRun` conclusion to a `CiStatus`.
fn parse_gql_conclusion(conclusion: Option<&str>) -> CiStatus {
    match conclusion {
        Some("SUCCESS") => CiStatus::Passed,
        Some("FAILURE") => CiStatus::Failed,
        Some("SKIPPED") => CiStatus::Skipped,
        _ => CiStatus::Cancelled,
    }
}

fn compute_duration_secs(
    started_at: Option<&String>,
    completed_at: Option<&String>,
) -> Option<u64> {
    let start = started_at?;
    let end = completed_at?;
    let start_ts = parse_iso8601(start).ok()?;
    let end_ts = parse_iso8601(end).ok()?;
    Some(end_ts.saturating_sub(start_ts))
}

/// Convert an ISO 8601 timestamp in `YYYY-MM-DDTHH:MM:SSZ` format to Unix seconds.
fn parse_iso8601(s: &str) -> Result<u64, ()> {
    let s = s.trim_end_matches('Z');
    let (date_part, time_part) = s.split_once('T').ok_or(())?;
    let date_parts: Vec<&str> = date_part.split('-').collect();
    let time_parts: Vec<&str> = time_part.split(':').collect();

    if date_parts.len() != 3 || time_parts.len() != 3 {
        return Err(());
    }

    let year: u64 = date_parts[0].parse().map_err(|_| ())?;
    let month: u64 = date_parts[1].parse().map_err(|_| ())?;
    let day: u64 = date_parts[2].parse().map_err(|_| ())?;
    let hour: u64 = time_parts[0].parse().map_err(|_| ())?;
    let min: u64 = time_parts[1].parse().map_err(|_| ())?;
    let sec: u64 = time_parts[2].parse().map_err(|_| ())?;

    let days = days_from_civil(year, month, day);
    Ok(days * 86400 + hour * 3600 + min * 60 + sec)
}

/// Convert a date to days since the Unix epoch with Howard Hinnant's algorithm.
const fn days_from_civil(year: u64, month: u64, day: u64) -> u64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y / 400;
    let year_of_era = y - era * 400;
    let m = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * m + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days_since_epoch_0 = era * 146_097 + day_of_era;
    // The Unix epoch is day 719468 when day 0 is 0000-03-01.
    days_since_epoch_0 - 719_468
}

mod rest {
    use serde::Deserialize;

    /// Workflow run from the GitHub REST API (`/actions/runs`).
    #[derive(Deserialize)]
    pub(crate) struct GhRun {
        pub id:            u64,
        pub node_id:       String,
        pub created_at:    String,
        pub updated_at:    String,
        pub head_branch:   String,
        pub display_title: Option<String>,
    }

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

    pub(in crate::http) fn parse_workflow_runs(body: &[u8]) -> Option<GhRunsList> {
        serde_json::from_slice::<GhRunsResponse>(body)
            .ok()
            .map(|response| GhRunsList {
                runs:        response.workflow_runs,
                total_count: response.total_count,
            })
    }

    #[cfg(test)]
    mod tests {
        use anyhow::Context;

        use super::parse_workflow_runs;

        #[test]
        fn workflow_runs_list_keeps_total_count_for_a_partial_page() -> anyhow::Result<()> {
            let list = parse_workflow_runs(
                br#"{
                "total_count": 3,
                "workflow_runs": [{
                    "id": 42,
                    "node_id": "run-node",
                    "created_at": "2026-11-01T12:00:00Z",
                    "updated_at": "2026-11-01T12:05:00Z",
                    "head_branch": "main"
                }]
            }"#,
            )
            .context("decode workflow runs")?;
            assert_eq!(list.total_count, 3);
            assert_eq!(list.runs.len(), 1);
            assert!(list.runs.iter().any(|run| run.id == 42));
            assert!(parse_workflow_runs(br#"{"workflow_runs":[]}"#).is_none());
            Ok(())
        }
    }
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
