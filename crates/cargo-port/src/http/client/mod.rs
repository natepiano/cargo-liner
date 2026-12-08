mod connection;
mod github_quota_state;
mod rate_limit_disposition;
mod service_recovery;
mod service_signal;

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Client;
use tokio::runtime::Handle;

use self::connection::ProxyPolicy;
use self::github_quota_state::GithubQuotaMode;
use self::github_quota_state::GithubQuotaState;
use self::rate_limit_disposition::RateLimitDisposition;
use self::rate_limit_disposition::github_rate_limit_disposition;
use self::rate_limit_disposition::graphql_body_rate_limit_disposition;
pub(crate) use self::service_recovery::ServiceRecovery;
pub(super) use self::service_signal::HttpOutcome;
pub(crate) use self::service_signal::ServiceKind;
pub(crate) use self::service_signal::ServiceSignal;
pub(super) use self::service_signal::classify_network_error;
use super::GithubAuthentication;
use super::constants::ACCEPT_HEADER;
use super::constants::AUTHORIZATION_HEADER;
use super::constants::CONTENT_TYPE_HEADER;
use super::constants::CRATES_IO_CRATE_KEY;
use super::constants::GITHUB_JSON_MEDIA_TYPE;
use super::constants::GITHUB_PR_PAGE_CAP;
use super::constants::JSON_MEDIA_TYPE;
use super::constants::USER_AGENT_HEADER;
use super::crates_io;
use super::github_auth::GithubAuth;
use super::github_auth::GithubAuthGap;
use super::github_jobs;
use super::github_jobs::GitHubJobsAndMeta;
use super::github_pull_requests;
use super::github_pull_requests::GqlPullRequestNode;
use super::rate_limit;
use super::rate_limit::GitHubRateLimit;
use super::workflow_runs;
use super::workflow_runs::GhRun;
use super::workflow_runs::GhRunsList;
use super::workflow_runs::WorkflowRunWindow;
use crate::ci::OwnerRepo;
use crate::config;
use crate::config::GitHubRateLimitMode;
use crate::constants::CRATES_IO_API_BASE;
use crate::constants::CRATES_IO_USER_AGENT;
use crate::constants::DEFAULT_MAIN_BRANCH;
use crate::constants::GITHUB_API_BASE;
use crate::constants::GITHUB_GRAPHQL_URL;
use crate::project::CratesIoRelease;
use crate::project::ProjectPrInfo;
use crate::project::PullRequestCompleteness;
use crate::project::PullRequestGoneReason;
use crate::project::PullRequestUnavailableReason;

type PullRequestPages = Result<
    (Vec<GqlPullRequestNode>, String, PullRequestCompleteness),
    PullRequestUnavailableReason,
>;

enum GithubViewerIdentity {
    Unresolved,
    Known(String),
}

/// Shared HTTP client backed by `reqwest::Client` for connection
/// pooling and async I/O. `Clone` is cheap — the underlying client uses
/// `Arc`. A `tokio::runtime::Handle` is stored so sync callers can
/// dispatch async work via `block_on`.
#[derive(Clone)]
pub(crate) struct HttpClient {
    client:              Client,
    github_auth:         GithubAuth,
    github_viewer_login: Arc<Mutex<GithubViewerIdentity>>,
    /// `GithubQuotaMode::Synthetic` refuses GitHub REST and GraphQL requests.
    /// `github_recovery_after_quota_async` requires a retry in that mode.
    /// `fetch_rate_limit_async` still fetches live quotas for the display.
    github_quota_state:  Arc<GithubQuotaState>,
    pub(crate) handle:   Handle,
    retry_timeout:       Duration,
}

impl HttpClient {
    /// Build a new client. Obtains the GitHub auth token from `gh auth
    /// token` (single subprocess call). If `gh` is unavailable or not
    /// authenticated, GitHub API methods degrade gracefully.
    pub(crate) fn new(handle: Handle) -> Option<Self> {
        let http_config = config::active_config().http;
        let client = connection::build_client(ProxyPolicy::System, &http_config).ok()?;
        let github_auth = GithubAuth::probe();
        Some(Self {
            client,
            github_auth,
            github_viewer_login: Arc::new(Mutex::new(GithubViewerIdentity::Unresolved)),
            github_quota_state: Arc::default(),
            handle,
            retry_timeout: http_config.retry(),
        })
    }

    #[cfg(test)]
    pub(crate) fn new_without_github_auth_for_test(handle: Handle) -> Option<Self> {
        let http_config = config::active_config().http;
        let client = connection::build_client(ProxyPolicy::Disabled, &http_config).ok()?;
        Some(Self {
            client,
            github_auth: GithubAuth::Unauthenticated,
            github_viewer_login: Arc::new(Mutex::new(GithubViewerIdentity::Unresolved)),
            github_quota_state: Arc::default(),
            handle,
            retry_timeout: http_config.retry(),
        })
    }

    /// Report whether `HttpClient` received a GitHub token at construction.
    /// Without a token, `github_get_async` and `github_graphql_async` skip authenticated requests.
    /// Without authenticated requests, CI runs and quota buckets cannot load.
    pub(crate) const fn github_authentication(&self) -> GithubAuthentication {
        self.github_auth.authentication()
    }

    /// The GitHub auth gap to surface at startup, or `None` when a token
    /// was obtained. Drives the startup toast copy and the git-pane row.
    pub(crate) const fn github_auth_gap(&self) -> Option<GithubAuthGap> { self.github_auth.gap() }

    /// Apply the `[debug] force_github_rate_limit` setting.
    pub(crate) fn set_force_github_rate_limit(&self, policy: GitHubRateLimitMode) {
        self.github_quota_state.set_force_rate_limit(policy);
    }

    /// Return the quota snapshot with the synthetic core quota when enabled.
    pub(crate) fn rate_limit(&self) -> GitHubRateLimit { self.github_quota_state.rate_limit() }

    #[cfg(test)]
    pub(crate) fn store_rate_limit_for_test(&self, quota: GitHubRateLimit) {
        self.github_quota_state.merge_observed(quota);
    }

    // `HttpClient::github_get_async` and the following methods perform asynchronous requests.

    async fn github_get_async(&self, path: &str) -> HttpOutcome<Vec<u8>> {
        let token = match self.github_quota_state.mode() {
            GithubQuotaMode::Real => self.github_auth.token(),
            GithubQuotaMode::Synthetic { .. } => {
                return (None, Some(ServiceSignal::RateLimited(ServiceKind::GitHub)));
            },
        };
        let Some(token) = token else {
            return (None, None);
        };
        let url = format!("{GITHUB_API_BASE}/{path}");
        let response = match self
            .client
            .get(&url)
            .header(AUTHORIZATION_HEADER, format!("Bearer {token}"))
            .header(ACCEPT_HEADER, GITHUB_JSON_MEDIA_TYPE)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return (
                    None,
                    service_signal::classify_network_error(ServiceKind::GitHub, &error),
                );
            },
        };
        if let Some((bucket, quota)) = rate_limit::parse_rate_limit_headers(response.headers()) {
            self.github_quota_state.update_bucket(bucket, quota);
        }
        let status = response.status();
        let rate_limit_disposition = github_rate_limit_disposition(status, response.headers());
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                return (
                    None,
                    service_signal::classify_network_error(ServiceKind::GitHub, &error)
                        .or(Some(ServiceSignal::Reachable(ServiceKind::GitHub))),
                );
            },
        };
        match rate_limit_disposition {
            RateLimitDisposition::ReportRefusal => {
                (None, Some(ServiceSignal::RateLimited(ServiceKind::GitHub)))
            },
            RateLimitDisposition::ProcessResponse => (
                Some(body.to_vec()),
                Some(ServiceSignal::Reachable(ServiceKind::GitHub)),
            ),
        }
    }

    async fn github_graphql_async(&self, query: &str) -> HttpOutcome<Vec<u8>> {
        let token = match self.github_quota_state.mode() {
            GithubQuotaMode::Real => self.github_auth.token(),
            GithubQuotaMode::Synthetic { .. } => {
                return (None, Some(ServiceSignal::RateLimited(ServiceKind::GitHub)));
            },
        };
        let Some(token) = token else {
            return (None, None);
        };
        let payload = serde_json::json!({ "query": query });
        let response = match self
            .client
            .post(GITHUB_GRAPHQL_URL)
            .header(AUTHORIZATION_HEADER, format!("Bearer {token}"))
            .header(CONTENT_TYPE_HEADER, JSON_MEDIA_TYPE)
            .body(payload.to_string())
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return (
                    None,
                    service_signal::classify_network_error(ServiceKind::GitHub, &error),
                );
            },
        };
        if let Some((bucket, quota)) = rate_limit::parse_rate_limit_headers(response.headers()) {
            self.github_quota_state.update_bucket(bucket, quota);
        }
        let status = response.status();
        let http_rate_limit = github_rate_limit_disposition(status, response.headers());
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                return (
                    None,
                    service_signal::classify_network_error(ServiceKind::GitHub, &error)
                        .or(Some(ServiceSignal::Reachable(ServiceKind::GitHub))),
                );
            },
        };
        match http_rate_limit {
            RateLimitDisposition::ReportRefusal => {
                return (None, Some(ServiceSignal::RateLimited(ServiceKind::GitHub)));
            },
            RateLimitDisposition::ProcessResponse => {},
        }
        // `graphql_body_rate_limit_disposition` inspects the body's
        // `errors[].type` for `RATE_LIMITED` because GraphQL returns HTTP 200 on rate-limit,
        // making status-code detection alone insufficient.
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) {
            match graphql_body_rate_limit_disposition(&json) {
                RateLimitDisposition::ReportRefusal => {
                    return (None, Some(ServiceSignal::RateLimited(ServiceKind::GitHub)));
                },
                RateLimitDisposition::ProcessResponse => {},
            }
        }
        (
            Some(body.to_vec()),
            Some(ServiceSignal::Reachable(ServiceKind::GitHub)),
        )
    }

    async fn github_viewer_login_async(
        &self,
    ) -> HttpOutcome<Result<String, PullRequestUnavailableReason>> {
        if let Ok(cache) = self.github_viewer_login.lock()
            && let GithubViewerIdentity::Known(login) = &*cache
        {
            return (Some(Ok(login.clone())), None);
        }
        let (body, signal) = self.github_graphql_async("{ viewer { login } }").await;
        let Some(body) = body else {
            return (
                Some(Err(github_pull_requests::unavailable_reason_from_signal(
                    signal,
                ))),
                signal,
            );
        };
        let login = match github_pull_requests::decode_viewer_login(&body) {
            Ok(login) => login,
            Err(reason) => return (Some(Err(reason)), signal),
        };
        if let Ok(mut cache) = self.github_viewer_login.lock() {
            *cache = GithubViewerIdentity::Known(login.clone());
        }
        (Some(Ok(login)), signal)
    }

    pub(crate) async fn fetch_open_pull_requests_async(
        &self,
        owner_repo: OwnerRepo,
    ) -> HttpOutcome<Result<ProjectPrInfo, PullRequestUnavailableReason>> {
        if matches!(
            self.github_authentication(),
            GithubAuthentication::Unauthenticated
        ) {
            return (
                Some(Err(PullRequestUnavailableReason::Unauthenticated)),
                None,
            );
        }
        if self.rate_limit().graphql_exhausted() {
            return (
                Some(Err(PullRequestUnavailableReason::RateLimited)),
                Some(ServiceSignal::RateLimited(ServiceKind::GitHub)),
            );
        }

        let (viewer, viewer_signal) = self.github_viewer_login_async().await;
        let Some(Ok(viewer_login)) = viewer else {
            let pull_request_unavailable_reason =
                viewer.and_then(Result::err).unwrap_or_else(|| {
                    github_pull_requests::unavailable_reason_from_signal(viewer_signal)
                });
            return (Some(Err(pull_request_unavailable_reason)), viewer_signal);
        };

        let search_query = format!(
            "repo:{}/{} is:pr is:open author:{viewer_login}",
            owner_repo.owner(),
            owner_repo.repo()
        );
        let (pages, signal) = self
            .fetch_pull_request_pages(&owner_repo, &search_query)
            .await;
        let Some(Ok((nodes, default_branch, completeness))) = pages else {
            let pull_request_unavailable_reason = pages
                .and_then(Result::err)
                .unwrap_or_else(|| github_pull_requests::unavailable_reason_from_signal(signal));
            return (Some(Err(pull_request_unavailable_reason)), signal);
        };
        let project_pr_info = github_pull_requests::build_project_pr_info(
            owner_repo,
            viewer_login,
            default_branch,
            nodes,
            completeness,
        );
        (Some(Ok(project_pr_info)), signal)
    }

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
        let query = github_pull_requests::pull_request_status_query(
            owner_repo.owner(),
            owner_repo.repo(),
            number,
        );
        let (body, signal) = self.github_graphql_async(&query).await;
        let Some(body) = body else {
            return (Some(PullRequestGoneReason::Unknown), signal);
        };
        (
            Some(github_pull_requests::decode_pull_request_status(&body)),
            signal,
        )
    }

    async fn fetch_pull_request_pages(
        &self,
        owner_repo: &OwnerRepo,
        search_query: &str,
    ) -> HttpOutcome<PullRequestPages> {
        let mut all_nodes = Vec::new();
        let mut cursor: Option<String> = None;
        let mut default_branch = None;
        let mut signal = None;

        for _ in 0..GITHUB_PR_PAGE_CAP {
            let query = github_pull_requests::pull_requests_query(
                owner_repo.owner(),
                owner_repo.repo(),
                search_query,
                cursor.as_deref(),
            );
            let (body, page_signal) = self.github_graphql_async(&query).await;
            signal = ServiceSignal::combine(signal, page_signal);
            let Some(body) = body else {
                return (
                    Some(Err(github_pull_requests::unavailable_reason_from_signal(
                        signal,
                    ))),
                    signal,
                );
            };
            let page = match github_pull_requests::decode_pull_request_page(&body) {
                Ok(page) => page,
                Err(reason) => return (Some(Err(reason)), signal),
            };
            if default_branch.is_none() {
                default_branch = page.default_branch;
            }
            all_nodes.extend(page.nodes.into_iter().flatten());
            if !page.page_info.has_next_page {
                return (
                    Some(Ok((
                        all_nodes,
                        default_branch.unwrap_or_else(|| DEFAULT_MAIN_BRANCH.to_string()),
                        PullRequestCompleteness::Complete,
                    ))),
                    signal,
                );
            }
            let Some(next_cursor) = page.page_info.end_cursor else {
                return (
                    Some(Err(PullRequestUnavailableReason::IncompletePagination)),
                    signal,
                );
            };
            cursor = Some(next_cursor);
        }

        let shown = all_nodes.len();
        (
            Some(Ok((
                all_nodes,
                default_branch.unwrap_or_else(|| DEFAULT_MAIN_BRANCH.to_string()),
                PullRequestCompleteness::Truncated { shown },
            ))),
            signal,
        )
    }

    /// `HttpClient::fetch_rate_limit_async` fetches and stores the GitHub `/rate_limit` quotas.
    pub(crate) async fn fetch_rate_limit_async(&self) -> HttpOutcome<GitHubRateLimit> {
        let url = Self::quota_url();
        self.fetch_rate_limit_from_url_async(&url).await
    }

    fn quota_url() -> String { format!("{GITHUB_API_BASE}/rate_limit") }

    async fn fetch_rate_limit_from_url_async(&self, url: &str) -> HttpOutcome<GitHubRateLimit> {
        let outcome = rate_limit::fetch_quotas(&self.client, self.github_auth.token(), url).await;
        if let Some(quotas) = outcome.0 {
            self.github_quota_state.merge_observed(quotas);
        }
        outcome
    }

    pub(crate) async fn fetch_crates_io_info_async(
        &self,
        crate_name: &str,
    ) -> HttpOutcome<CratesIoRelease> {
        let url = format!("{CRATES_IO_API_BASE}/crates/{crate_name}");
        let response = match self
            .client
            .get(&url)
            .header(USER_AGENT_HEADER, CRATES_IO_USER_AGENT)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return (
                    None,
                    service_signal::classify_network_error(ServiceKind::CratesIo, &error),
                );
            },
        };
        // Return `ServiceSignal::RateLimited(ServiceKind::CratesIo)` for 429
        // so service recovery can pause, probe and refetch missing versions.
        // Otherwise `crates_io_info_from_crate` could return no version while
        // this request reports `ServiceSignal::Reachable`.
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return (
                None,
                Some(ServiceSignal::RateLimited(ServiceKind::CratesIo)),
            );
        }
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                return (
                    None,
                    service_signal::classify_network_error(ServiceKind::CratesIo, &error)
                        .or(Some(ServiceSignal::Reachable(ServiceKind::CratesIo))),
                );
            },
        };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return (None, Some(ServiceSignal::Reachable(ServiceKind::CratesIo)));
        };
        let Some(krate) = json.get(CRATES_IO_CRATE_KEY) else {
            return (None, Some(ServiceSignal::Reachable(ServiceKind::CratesIo)));
        };
        (
            crates_io::crates_io_info_from_crate(krate),
            Some(ServiceSignal::Reachable(ServiceKind::CratesIo)),
        )
    }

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
        let query = github_jobs::jobs_and_meta_query(owner, repo, runs);
        let (body, signal) = self.github_graphql_async(&query).await;
        (
            body.as_deref().and_then(github_jobs::parse_jobs_and_meta),
            signal,
        )
    }
}

impl HttpClient {
    /// Call GitHub's `/rate_limit` endpoint, which is itself exempt from
    /// the quota and therefore safe to poll while we're rate-limited.
    /// Updates the shared live `rate_limit` on success.
    pub(crate) fn fetch_open_pull_requests(
        &self,
        owner_repo: OwnerRepo,
    ) -> HttpOutcome<Result<ProjectPrInfo, PullRequestUnavailableReason>> {
        self.handle
            .block_on(self.fetch_open_pull_requests_async(owner_repo))
    }

    pub(crate) fn fetch_pull_request_gone_reason(
        &self,
        owner_repo: OwnerRepo,
        number: u32,
    ) -> HttpOutcome<PullRequestGoneReason> {
        self.handle
            .block_on(self.fetch_pull_request_gone_reason_async(owner_repo, number))
    }

    /// Fetch `/rate_limit` (sync wrapper).
    pub(crate) fn fetch_rate_limit(&self) -> HttpOutcome<GitHubRateLimit> {
        self.handle.block_on(self.fetch_rate_limit_async())
    }

    /// Fetch crates.io info (sync wrapper).
    pub(crate) fn fetch_crates_io_info(&self, crate_name: &str) -> HttpOutcome<CratesIoRelease> {
        self.handle
            .block_on(self.fetch_crates_io_info_async(crate_name))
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

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io::Read;
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::thread;

    use serde_json::json;

    use super::rate_limit::RateLimitQuota;
    use super::*;
    use crate::test_support;

    fn test_client(handle: &Handle) -> HttpClient {
        HttpClient {
            client:              connection::build_client(
                ProxyPolicy::Disabled,
                &crate::config::HttpConfig::default(),
            )
            .expect("build http client"),
            github_auth:         GithubAuth::Unauthenticated,
            github_viewer_login: Arc::new(Mutex::new(GithubViewerIdentity::Unresolved)),
            github_quota_state:  Arc::default(),
            handle:              handle.clone(),
            retry_timeout:       crate::config::HttpConfig::default().retry(),
        }
    }

    #[test]
    fn quota_refresh_keeps_cached_buckets_when_replies_omit_them() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind quota listener");
        let addr = listener.local_addr().expect("read quota listener address");
        let replies = [
            (
                "200 OK",
                json!({"resources": {
                    "core": {"limit": 5000, "used": 261, "remaining": 4739, "reset": 1234},
                    "graphql": {"limit": 5000, "used": 179, "remaining": 4821, "reset": 5678}
                }}),
            ),
            (
                "500 Internal Server Error",
                json!({"message": "Internal Server Error"}),
            ),
            (
                "200 OK",
                json!({"resources": {
                    "core": {"limit": 5000, "used": 262, "remaining": 4738, "reset": 1234}
                }}),
            ),
            (
                "200 OK",
                json!({"resources": {
                    "graphql": {"limit": 5000, "used": 180, "remaining": 4820, "reset": 5678}
                }}),
            ),
        ];
        let server = thread::spawn(move || {
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().expect("accept quota request");
                let mut buffer = [0_u8; 4096];
                let size = stream.read(&mut buffer).expect("read quota request");
                assert!(buffer[..size].starts_with(b"GET /rate_limit HTTP/1.1\r\n"));
                let body = body.to_string();
                write!(stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).expect("write quota response");
            }
        });
        let runtime = test_support::test_runtime();
        let mut client = test_client(runtime.handle());
        client.github_auth = GithubAuth::Authenticated("quota-test".to_string());
        let url = format!("http://{addr}/rate_limit");
        let mut snapshots = Vec::new();
        for _ in 0..4 {
            runtime.block_on(client.fetch_rate_limit_from_url_async(&url));
            snapshots.push(client.rate_limit());
        }
        server.join().expect("join quota server");
        let initial = GitHubRateLimit {
            core:    Some(RateLimitQuota {
                limit:     5000,
                used:      261,
                remaining: 4739,
                reset_at:  Some(1234),
            }),
            graphql: Some(RateLimitQuota {
                limit:     5000,
                used:      179,
                remaining: 4821,
                reset_at:  Some(5678),
            }),
        };
        assert_eq!(snapshots[0], initial);
        assert_eq!(
            snapshots[1], initial,
            "error reply must retain both buckets"
        );
        let refreshed_core = RateLimitQuota {
            used: 262,
            remaining: 4738,
            ..initial.core.expect("observed core quota")
        };
        assert_eq!(
            snapshots[2],
            GitHubRateLimit {
                core: Some(refreshed_core),
                ..initial
            }
        );
        assert_eq!(
            snapshots[3],
            GitHubRateLimit {
                core:    Some(refreshed_core),
                graphql: Some(RateLimitQuota {
                    used: 180,
                    remaining: 4820,
                    ..initial.graphql.expect("observed GraphQL quota")
                }),
            }
        );
    }
}
