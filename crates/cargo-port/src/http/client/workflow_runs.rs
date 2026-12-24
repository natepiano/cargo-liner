use std::fmt::Write;

use super::HttpClient;
use super::HttpOutcome;
use crate::http::github_actions;
use crate::http::github_actions::GhRunsList;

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
        let path = workflow_runs_path(owner, repo, branch, count, run_window);
        let (body, signal) = self.github_get_async(&path).await;
        (
            body.as_deref()
                .and_then(github_actions::parse_workflow_runs),
            signal,
        )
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

#[cfg(test)]
mod tests {
    use super::WorkflowRunWindow;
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
}
