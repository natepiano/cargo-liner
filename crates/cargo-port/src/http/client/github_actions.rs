use super::HttpClient;
use super::HttpOutcome;
use crate::http::github_jobs_and_meta;
use crate::http::github_jobs_and_meta::GitHubJobsAndMeta;
use crate::http::workflow_runs;
use crate::http::workflow_runs::GhRun;
use crate::http::workflow_runs::GhRunsList;
use crate::http::workflow_runs::WorkflowRunWindow;

impl HttpClient {
    pub(crate) async fn list_runs_async(
        &self,
        owner: &str,
        repo: &str,
        branch: Option<&str>,
        count: u32,
        run_window: WorkflowRunWindow<'_>,
    ) -> HttpOutcome<GhRunsList> {
        let path = workflow_runs::workflow_runs_path(owner, repo, branch, count, run_window);
        let (body, signal) = self.github_get_async(&path).await;
        (
            body.as_deref().and_then(workflow_runs::parse_workflow_runs),
            signal,
        )
    }

    /// Fetch job details and repository metadata in one GraphQL request.
    pub(crate) async fn batch_fetch_jobs_and_meta_async(
        &self,
        owner: &str,
        repo: &str,
        runs: &[&GhRun],
    ) -> HttpOutcome<GitHubJobsAndMeta> {
        let query = github_jobs_and_meta::jobs_and_meta_query(owner, repo, runs);
        let (body, signal) = self.github_graphql_async(&query).await;
        (
            body.as_deref()
                .and_then(github_jobs_and_meta::parse_jobs_and_meta),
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
