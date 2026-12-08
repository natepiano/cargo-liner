use std::fmt::Write;

use serde::Deserialize;

use super::HttpClient;
use super::HttpOutcome;

impl HttpClient {
    pub(crate) async fn list_runs_async(
        &self,
        owner: &str,
        repo: &str,
        branch: Option<&str>,
        count: u32,
        run_window: WorkflowRunWindow<'_>,
    ) -> HttpOutcome<GhRunsList> {
        let path = workflow_runs_path(owner, repo, branch, count, run_window);
        let (body, signal) = self.github_get_async(&path).await;
        (body.as_deref().and_then(parse_workflow_runs), signal)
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
}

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

/// Creation window of a workflow-run listing.
#[derive(Clone, Copy)]
pub(crate) enum WorkflowRunWindow<'a> {
    /// The most recent completed runs, with no creation bound.
    Unrestricted,
    /// Runs created strictly before this ISO 8601 timestamp from `CiRun.created_at`.
    CreatedBefore(&'a str),
}

fn workflow_runs_path(
    owner: &str,
    repo: &str,
    branch: Option<&str>,
    count: u32,
    run_window: WorkflowRunWindow<'_>,
) -> String {
    let mut path = format!("repos/{owner}/{repo}/actions/runs?per_page={count}&status=completed");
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
    path
}

fn parse_workflow_runs(body: &[u8]) -> Option<GhRunsList> {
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

    use super::WorkflowRunWindow;
    use super::parse_workflow_runs;
    use super::workflow_runs_path;

    #[test]
    fn workflow_runs_path_applies_branch_and_strict_creation_bound() {
        let date = "2026-11-01T12:00:00Z";
        let path = workflow_runs_path(
            "owner",
            "repo",
            Some("main"),
            10,
            WorkflowRunWindow::CreatedBefore(date),
        );
        assert_eq!(
            path,
            format!(
                "repos/owner/repo/actions/runs?per_page=10&status=completed&branch=main&created=<{date}"
            )
        );
        assert_eq!(
            workflow_runs_path("owner", "repo", None, 5, WorkflowRunWindow::Unrestricted),
            "repos/owner/repo/actions/runs?per_page=5&status=completed"
        );
    }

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
