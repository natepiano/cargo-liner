use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use reqwest::Client;
use tokio::runtime::Handle;

use super::connection;
use super::connection::ProxyPolicy;
use super::github_quota_state::GithubQuotaState;
use crate::config;
use crate::config::GitHubRateLimitMode;
#[cfg(test)]
use crate::config::HttpConfig;
use crate::http::GitHubRateLimit;
use crate::http::GithubAuthentication;
use crate::http::github_auth::GithubAuth;
use crate::http::github_auth::GithubAuthGap;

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
    pub(super) client:             Client,
    pub(super) github_auth:        GithubAuth,
    github_viewer_login:           Arc<Mutex<GithubViewerIdentity>>,
    /// `GithubQuotaMode::Synthetic` refuses GitHub REST and GraphQL requests.
    /// `github_recovery_after_quota_async` requires a retry in that mode.
    /// `fetch_rate_limit_async` still fetches live quotas for the display.
    pub(super) github_quota_state: Arc<GithubQuotaState>,
    pub(crate) handle:             Handle,
    pub(super) retry_timeout:      Duration,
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
        Self::new_without_github_auth_with_config_for_test(handle, &config::active_config().http)
    }

    #[cfg(test)]
    pub(super) fn new_without_github_auth_with_config_for_test(
        handle: Handle,
        http_config: &HttpConfig,
    ) -> Option<Self> {
        let client = connection::build_client(ProxyPolicy::Disabled, http_config).ok()?;
        Some(Self {
            client,
            github_auth: GithubAuth::Unauthenticated,
            github_viewer_login: Arc::new(Mutex::new(GithubViewerIdentity::Unresolved)),
            github_quota_state: Arc::default(),
            handle,
            retry_timeout: http_config.retry(),
        })
    }

    pub(super) fn cached_github_viewer_login(&self) -> Option<String> {
        let cache = self.github_viewer_login.lock().ok()?;
        match &*cache {
            GithubViewerIdentity::Unresolved => None,
            GithubViewerIdentity::Known(login) => Some(login.clone()),
        }
    }

    pub(super) fn store_github_viewer_login(&self, login: &str) {
        if let Ok(mut cache) = self.github_viewer_login.lock() {
            *cache = GithubViewerIdentity::Known(login.to_owned());
        }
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
}
