use std::process::Command;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use reqwest::Client;
use tokio::runtime::Handle;

use super::connection;
use super::connection::ProxyPolicy;
use super::service_signal::HttpOutcome;
use super::service_signal::ServiceKind;
use super::service_signal::ServiceSignal;
use crate::ci::GhRun;
use crate::config;
use crate::config::GitHubRateLimitMode;
use crate::constants::CRATES_IO_API_BASE;
use crate::constants::CRATES_IO_USER_AGENT;
use crate::constants::GITHUB_API_BASE;
use crate::constants::GITHUB_GRAPHQL_URL;
use crate::http::constants::ACCEPT_HEADER;
use crate::http::constants::AUTHORIZATION_HEADER;
use crate::http::constants::CONTENT_TYPE_HEADER;
use crate::http::constants::CRATES_IO_CRATE_KEY;
use crate::http::constants::GITHUB_CORE_RATE_LIMIT_CAP;
use crate::http::constants::GITHUB_JSON_MEDIA_TYPE;
use crate::http::constants::JSON_MEDIA_TYPE;
use crate::http::constants::SYNTHETIC_RATE_LIMIT_SECS;
use crate::http::constants::USER_AGENT_HEADER;
use crate::http::crates_io;
use crate::http::github_auth::GithubAuth;
use crate::http::github_auth::GithubAuthGap;
use crate::http::github_jobs;
use crate::http::github_jobs::GitHubJobsAndMeta;
use crate::http::rate_limit;
use crate::http::rate_limit::GitHubRateLimit;
use crate::http::rate_limit::RateLimitBucket;
use crate::http::rate_limit::RateLimitDisposition;
use crate::http::rate_limit::RateLimitQuota;
use crate::http::workflow_runs;
use crate::http::workflow_runs::GhRunsList;
use crate::http::workflow_runs::WorkflowRunWindow;
use crate::project::CratesIoRelease;

/// A quota reply or the service failure that requires a fallback probe.
type GithubQuotaProbeResult = Result<GitHubRateLimit, ServiceSignal>;

/// Whether GitHub requests use live quotas or a simulated exhausted quota.
#[derive(Clone, Copy)]
enum GithubQuotaMode {
    Real,
    Synthetic { reset_at: u64 },
}

pub(in crate::http) enum GithubViewerIdentity {
    Unresolved,
    Known(String),
}

/// Shared HTTP client backed by `reqwest::Client` for connection
/// pooling and async I/O. `Clone` is cheap — the underlying client uses
/// `Arc`. A `tokio::runtime::Handle` is stored so sync callers can
/// dispatch async work via `block_on`.
#[derive(Clone)]
pub(crate) struct HttpClient {
    client:                                  Client,
    github_auth:                             GithubAuth,
    pub(in crate::http) github_viewer_login: Arc<Mutex<GithubViewerIdentity>>,
    rate_limit:                              Arc<Mutex<GitHubRateLimit>>,
    /// In `GithubQuotaMode::Synthetic`, every GitHub REST + GraphQL call (and
    /// the recovery probe) short-circuits to a synthetic rate-limited outcome
    /// so the rate-limit UI and toast flow can be exercised deterministically.
    /// `/rate_limit` itself stays real — the display must keep ticking.
    /// `GithubQuotaMode::Synthetic::reset_at` holds the epoch-seconds reset,
    /// rebased when enabled so the countdown starts at `00:59:59`.
    github_quota_mode:                       Arc<Mutex<GithubQuotaMode>>,
    pub(crate) handle:                       Handle,
    retry_timeout:                           Duration,
}

impl HttpClient {
    /// Build a new client. Obtains the GitHub auth token from `gh auth
    /// token` (single subprocess call). If `gh` is unavailable or not
    /// authenticated, GitHub API methods degrade gracefully.
    pub(crate) fn new(handle: Handle) -> Option<Self> {
        let http_config = config::active_config().http;
        let client = connection::build_client(ProxyPolicy::System, &http_config).ok()?;
        let github_auth = GithubAuth::classify(Command::new("gh").args(["auth", "token"]).output());
        Some(Self {
            client,
            github_auth,
            github_viewer_login: Arc::new(Mutex::new(GithubViewerIdentity::Unresolved)),
            rate_limit: Arc::new(Mutex::new(GitHubRateLimit::default())),
            github_quota_mode: Arc::new(Mutex::new(GithubQuotaMode::Real)),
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
            rate_limit: Arc::new(Mutex::new(GitHubRateLimit::default())),
            github_quota_mode: Arc::new(Mutex::new(GithubQuotaMode::Real)),
            handle,
            retry_timeout: http_config.retry(),
        })
    }

    /// Whether a GitHub auth token was obtained at construction. When
    /// false, every authenticated REST / GraphQL call short-circuits to
    /// a no-op (see `github_get_async` / `github_graphql_async`), so CI
    /// runs and rate-limit buckets never load.
    pub(crate) const fn has_github_token(&self) -> bool {
        matches!(self.github_auth, GithubAuth::Authenticated(_))
    }

    /// The GitHub auth gap to surface at startup, or `None` when a token
    /// was obtained. Drives the startup toast copy and the git-pane row.
    pub(crate) const fn github_auth_gap(&self) -> Option<GithubAuthGap> { self.github_auth.gap() }

    /// Toggle the synthetic GitHub rate-limit short-circuit at runtime.
    /// Intended for the `[debug] force_github_rate_limit` config flag.
    /// Turning the flag on rebases the synthetic countdown to
    /// `now + SYNTHETIC_RATE_LIMIT_SECS` so the display starts at
    /// `00:59:59` and counts down from there.
    pub(crate) fn set_force_github_rate_limit(&self, policy: GitHubRateLimitMode) {
        let mode = match policy {
            GitHubRateLimitMode::Forced => {
                let reset_at =
                    rate_limit::now_epoch_secs().saturating_add(SYNTHETIC_RATE_LIMIT_SECS);
                GithubQuotaMode::Synthetic { reset_at }
            },
            GitHubRateLimitMode::Normal => GithubQuotaMode::Real,
        };
        *self
            .github_quota_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = mode;
    }

    fn github_quota_mode(&self) -> GithubQuotaMode {
        *self
            .github_quota_mode
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn github_rate_limit_forced(&self) -> bool {
        matches!(self.github_quota_mode(), GithubQuotaMode::Synthetic { .. })
    }

    const fn synthetic_core_quota(reset_at: u64) -> RateLimitQuota {
        RateLimitQuota {
            limit:     GITHUB_CORE_RATE_LIMIT_CAP,
            used:      GITHUB_CORE_RATE_LIMIT_CAP,
            remaining: 0,
            reset_at:  Some(reset_at),
        }
    }

    /// the current live rate-limit state. Returned by value —
    /// `GitHubRateLimit` is `Copy`. In `GithubQuotaMode::Synthetic`,
    /// the `core` bucket is overridden with a synthetic `0/5000`
    /// reading whose reset timestamp is stable so the countdown ticks
    /// down instead of oscillating. `graphql` stays real so the
    /// live-refresh behaviour of the `/rate_limit` endpoint is still
    /// visible during debug.
    pub(crate) fn rate_limit(&self) -> GitHubRateLimit {
        let real = self.rate_limit.lock().map_or_default(|state| *state);
        match self.github_quota_mode() {
            GithubQuotaMode::Real => real,
            GithubQuotaMode::Synthetic { reset_at } => GitHubRateLimit {
                core:    Some(Self::synthetic_core_quota(reset_at)),
                graphql: real.graphql,
            },
        }
    }

    fn update_rate_limit_bucket(&self, bucket: RateLimitBucket, quota: RateLimitQuota) {
        let Ok(mut state) = self.rate_limit.lock() else {
            return;
        };
        match bucket {
            RateLimitBucket::Core => state.core = Some(quota),
            RateLimitBucket::GraphQl => state.graphql = Some(quota),
        }
    }

    fn set_rate_limit(&self, github_rate_limit: GitHubRateLimit) {
        if let Ok(mut state) = self.rate_limit.lock() {
            state.core = github_rate_limit.core.or(state.core);
            state.graphql = github_rate_limit.graphql.or(state.graphql);
        }
    }

    #[cfg(test)]
    pub(crate) fn store_rate_limit_for_test(&self, quota: GitHubRateLimit) {
        self.set_rate_limit(quota);
    }

    // `HttpClient::github_get_async` and the following methods perform asynchronous requests.

    async fn github_get_async(&self, path: &str) -> HttpOutcome<Vec<u8>> {
        if self.github_rate_limit_forced() {
            return (None, Some(ServiceSignal::RateLimited(ServiceKind::GitHub)));
        }
        let Some(token) = self.github_auth.token() else {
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
                    rate_limit::classify_network_error(ServiceKind::GitHub, &error),
                );
            },
        };
        if let Some((bucket, quota)) = rate_limit::parse_rate_limit_headers(response.headers()) {
            self.update_rate_limit_bucket(bucket, quota);
        }
        let status = response.status();
        let rate_limit_disposition =
            rate_limit::github_rate_limit_disposition(status, response.headers());
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                return (
                    None,
                    rate_limit::classify_network_error(ServiceKind::GitHub, &error)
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

    pub(in crate::http) async fn github_graphql_async(&self, query: &str) -> HttpOutcome<Vec<u8>> {
        if self.github_rate_limit_forced() {
            return (None, Some(ServiceSignal::RateLimited(ServiceKind::GitHub)));
        }
        let Some(token) = self.github_auth.token() else {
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
                    rate_limit::classify_network_error(ServiceKind::GitHub, &error),
                );
            },
        };
        if let Some((bucket, quota)) = rate_limit::parse_rate_limit_headers(response.headers()) {
            self.update_rate_limit_bucket(bucket, quota);
        }
        let status = response.status();
        let http_rate_limit = rate_limit::github_rate_limit_disposition(status, response.headers());
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                return (
                    None,
                    rate_limit::classify_network_error(ServiceKind::GitHub, &error)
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
        // `rate_limit::graphql_body_rate_limit_disposition` inspects the body's
        // `errors[].type` for `RATE_LIMITED` because GraphQL returns HTTP 200 on rate-limit,
        // making status-code detection alone insufficient.
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) {
            match rate_limit::graphql_body_rate_limit_disposition(&json) {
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

    // `HttpClient::fetch_rate_limit_async` and `HttpClient::probe_service_async` expose
    // asynchronous requests.

    /// `HttpClient::fetch_rate_limit_async` fetches and stores the GitHub `/rate_limit` quotas.
    pub(crate) async fn fetch_rate_limit_async(&self) -> HttpOutcome<GitHubRateLimit> {
        let url = format!("{GITHUB_API_BASE}/rate_limit");
        self.fetch_rate_limit_from_url_async(&url).await
    }

    async fn fetch_rate_limit_from_url_async(&self, url: &str) -> HttpOutcome<GitHubRateLimit> {
        let Some(token) = self.github_auth.token() else {
            return (None, None);
        };
        let response = match self
            .client
            .get(url)
            .header(AUTHORIZATION_HEADER, format!("Bearer {token}"))
            .header(ACCEPT_HEADER, GITHUB_JSON_MEDIA_TYPE)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                return (
                    None,
                    rate_limit::classify_network_error(ServiceKind::GitHub, &error),
                );
            },
        };
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                return (
                    None,
                    rate_limit::classify_network_error(ServiceKind::GitHub, &error)
                        .or(Some(ServiceSignal::Reachable(ServiceKind::GitHub))),
                );
            },
        };
        let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) else {
            return (None, Some(ServiceSignal::Reachable(ServiceKind::GitHub)));
        };
        let github_rate_limit = rate_limit::parse_rate_limit_response(&json);
        self.set_rate_limit(github_rate_limit);
        (
            Some(github_rate_limit),
            Some(ServiceSignal::Reachable(ServiceKind::GitHub)),
        )
    }

    /// Recovery probe used while retrying after an `Unreachable` signal.
    ///
    /// For GitHub, a plain `HEAD https://api.github.com` is not enough —
    /// it returns 200 even when fully rate-limited (no auth, no quota
    /// debit). That made "recovery" fire within ~100ms of every
    /// Unreachable signal, dismissing the toast only to have it
    /// immediately re-created by the next 429. Use `/rate_limit` (which
    /// is exempt from the quota) and treat the service as recovered
    /// only when both core and graphql have at least 1 request
    /// remaining. While the debug force flag is on, GitHub never
    /// recovers — the probe always returns `false`.
    pub(crate) async fn probe_service_async(&self, service: ServiceKind) -> bool {
        match service {
            ServiceKind::GitHub => self.probe_github_rate_limit_async().await,
            ServiceKind::CratesIo => self
                .client
                .head(service.probe_url())
                .timeout(self.retry_timeout)
                .send()
                .await
                .is_ok(),
        }
    }

    async fn probe_github_rate_limit_async(&self) -> bool {
        let (github_rate_limit, _signal) = self.fetch_rate_limit_async().await;
        self.github_recovery_after_quota_async(
            github_rate_limit.ok_or(ServiceSignal::Unreachable(ServiceKind::GitHub)),
        )
        .await
    }

    async fn github_recovery_after_quota_async(
        &self,
        github_rate_limit: GithubQuotaProbeResult,
    ) -> bool {
        if self.github_rate_limit_forced() {
            // `fetch_rate_limit_async` keeps the quota display current, but
            // `github_rate_limit_forced()` prevents reporting recovery so
            // the error toast persists for testing.
            return false;
        }
        match github_rate_limit {
            Ok(s) => {
                s.core.is_some_and(|q| q.remaining > 0)
                    && s.graphql.is_some_and(|q| q.remaining > 0)
            },
            Err(_) => self
                .client
                .head(ServiceKind::GitHub.probe_url())
                .timeout(self.retry_timeout)
                .send()
                .await
                .is_ok(),
        }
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
                    rate_limit::classify_network_error(ServiceKind::CratesIo, &error),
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
                    rate_limit::classify_network_error(ServiceKind::CratesIo, &error)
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
    /// Check recovery without repeating the quota request.
    pub(crate) fn github_recovery_after_quota(&self, quota: GithubQuotaProbeResult) -> bool {
        self.handle
            .block_on(self.github_recovery_after_quota_async(quota))
    }

    pub(crate) fn probe_service(&self, service: ServiceKind) -> bool {
        self.handle.block_on(self.probe_service_async(service))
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
            rate_limit:          Arc::new(Mutex::new(GitHubRateLimit::default())),
            github_quota_mode:   Arc::new(Mutex::new(GithubQuotaMode::Real)),
            handle:              handle.clone(),
            retry_timeout:       crate::config::HttpConfig::default().retry(),
        }
    }

    #[test]
    fn force_rate_limit_synthesizes_zero_core_with_future_reset() {
        let runtime = test_support::test_runtime();
        let client = test_client(runtime.handle());
        let real_graphql = RateLimitQuota {
            limit:     5000,
            used:      12,
            remaining: 4988,
            reset_at:  Some(1_800_000_000),
        };
        client.update_rate_limit_bucket(RateLimitBucket::GraphQl, real_graphql);

        let before = rate_limit::now_epoch_secs();
        client.set_force_github_rate_limit(GitHubRateLimitMode::Forced);
        let after = rate_limit::now_epoch_secs();

        let github_rate_limit = client.rate_limit();
        let core = github_rate_limit.core.expect("synthetic core bucket");
        assert_eq!(core.limit, 5000);
        assert_eq!(core.remaining, 0);
        assert_eq!(core.used, 5000);
        let reset_at = core.reset_at.expect("synthetic reset_at");
        assert!(reset_at >= before + SYNTHETIC_RATE_LIMIT_SECS);
        assert!(reset_at <= after + SYNTHETIC_RATE_LIMIT_SECS);
        assert!(matches!(
            client.github_quota_mode(),
            GithubQuotaMode::Synthetic { reset_at: mode_reset } if mode_reset == reset_at
        ));
        assert!(client.github_rate_limit_forced());

        // `github_rate_limit.graphql` retains `real_graphql` so quota
        // refresh remains observable while forced rate limiting is on.
        assert_eq!(github_rate_limit.graphql, Some(real_graphql));

        client.set_force_github_rate_limit(GitHubRateLimitMode::Normal);
        let github_rate_limit = client.rate_limit();
        // Only the GraphQL bucket was set with `update_rate_limit_bucket`,
        // so disabling `force_github_rate_limit` leaves `github_rate_limit.core`
        // at `None`.
        assert!(github_rate_limit.core.is_none());
        assert_eq!(github_rate_limit.graphql, Some(real_graphql));
    }

    #[test]
    fn quota_mode_rebases_on_each_off_on_cycle_and_is_shared_by_clones() {
        let runtime = test_support::test_runtime();
        let client = test_client(runtime.handle());
        let clone = client.clone();

        for elapsed_reset in [1_700_000_000, 1_700_000_001] {
            // Set `client.github_quota_mode` to `GithubQuotaMode::Synthetic` with `elapsed_reset`
            // to model an elapsed countdown without sleeping or changing the clock.
            *client
                .github_quota_mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = GithubQuotaMode::Synthetic {
                reset_at: elapsed_reset,
            };
            assert!(clone.github_rate_limit_forced());

            // `refreshed_core` must survive the `GithubQuotaMode::Synthetic` overlay.
            let refreshed_core = RateLimitQuota {
                limit:     5000,
                used:      23,
                remaining: 4977,
                reset_at:  Some(elapsed_reset + 7200),
            };
            clone.update_rate_limit_bucket(RateLimitBucket::Core, refreshed_core);
            assert_eq!(
                clone.rate_limit().core.and_then(|quota| quota.reset_at),
                Some(elapsed_reset)
            );

            clone.set_force_github_rate_limit(GitHubRateLimitMode::Normal);
            assert!(matches!(client.github_quota_mode(), GithubQuotaMode::Real));
            assert!(matches!(clone.github_quota_mode(), GithubQuotaMode::Real));
            assert!(!client.github_rate_limit_forced());
            assert!(!clone.github_rate_limit_forced());
            assert_eq!(client.rate_limit().core, Some(refreshed_core));

            let before = rate_limit::now_epoch_secs();
            client.set_force_github_rate_limit(GitHubRateLimitMode::Forced);
            let after = rate_limit::now_epoch_secs();
            assert!(matches!(
                clone.github_quota_mode(),
                GithubQuotaMode::Synthetic { reset_at }
                    if reset_at >= before + SYNTHETIC_RATE_LIMIT_SECS
                        && reset_at <= after + SYNTHETIC_RATE_LIMIT_SECS
                        && reset_at > elapsed_reset
            ));
            assert!(clone.github_rate_limit_forced());
            assert_eq!(client.rate_limit(), clone.rate_limit());
        }
    }

    #[test]
    fn synthetic_core_quota_preserves_every_mode_reset_including_epoch_zero() {
        let runtime = test_support::test_runtime();
        let client = test_client(runtime.handle());

        for reset_at in [0, 1_700_000_000, u64::MAX] {
            *client
                .github_quota_mode
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = GithubQuotaMode::Synthetic { reset_at };

            // `displayed_core` must retain `GithubQuotaMode::Synthetic::reset_at`, even when
            // expired; zero is an epoch timestamp here, never an absent-reset marker.
            let displayed_core = client.rate_limit().core;
            assert!(displayed_core.is_some());
            assert_eq!(
                displayed_core.and_then(|quota| quota.reset_at),
                Some(reset_at)
            );
            assert_eq!(client.rate_limit().core, displayed_core);
        }
    }

    #[test]
    fn rate_limit_reflects_bucket_updates() {
        let runtime = test_support::test_runtime();
        let client = test_client(runtime.handle());

        assert_eq!(client.rate_limit(), GitHubRateLimit::default());

        let core_quota = RateLimitQuota {
            limit:     5000,
            used:      42,
            remaining: 4958,
            reset_at:  Some(1_717_000_000),
        };
        client.update_rate_limit_bucket(RateLimitBucket::Core, core_quota);
        let github_rate_limit = client.rate_limit();
        assert_eq!(github_rate_limit.core, Some(core_quota));
        assert!(github_rate_limit.graphql.is_none());

        let gql_quota = RateLimitQuota {
            limit:     5000,
            used:      1,
            remaining: 4999,
            reset_at:  None,
        };
        client.update_rate_limit_bucket(RateLimitBucket::GraphQl, gql_quota);
        let github_rate_limit = client.rate_limit();
        assert_eq!(github_rate_limit.core, Some(core_quota));
        assert_eq!(github_rate_limit.graphql, Some(gql_quota));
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
