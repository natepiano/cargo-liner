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
