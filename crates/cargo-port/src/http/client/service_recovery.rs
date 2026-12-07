use super::HttpClient;
use super::ServiceKind;
use super::ServiceSignal;
use super::github_quota_state::GithubQuotaMode;
use crate::http::rate_limit::GitHubRateLimit;

/// A quota reply or the service failure that requires a fallback probe.
type GithubQuotaProbeResult = Result<GitHubRateLimit, ServiceSignal>;

pub(crate) enum ServiceRecovery {
    Recovered,
    RetryRequired,
}

impl HttpClient {
    /// Check recovery without repeating the quota request.
    pub(crate) fn github_recovery_after_quota(
        &self,
        quota: GithubQuotaProbeResult,
    ) -> ServiceRecovery {
        self.handle
            .block_on(self.github_recovery_after_quota_async(quota))
    }

    pub(crate) fn probe_service(&self, service: ServiceKind) -> ServiceRecovery {
        self.handle.block_on(self.probe_service_async(service))
    }

    /// `probe_service_async` checks recovery after `ServiceSignal::Unreachable`.
    ///
    /// An unauthenticated GitHub `HEAD` request uses no quota and can return 200 after quota
    /// exhaustion. This response previously dismissed the toast within about 100 ms of
    /// `ServiceSignal::Unreachable`. The next 429 response immediately restored the toast.
    /// `probe_github_rate_limit_async` starts with `/rate_limit`, which uses no quota.
    /// A quota reply permits recovery only when both core and GraphQL have a request remaining.
    /// If the quota request fails, `github_recovery_after_quota_async` uses a `HEAD` request.
    /// `GithubQuotaMode::Synthetic` always requires a retry.
    async fn probe_service_async(&self, service: ServiceKind) -> ServiceRecovery {
        match service {
            ServiceKind::GitHub => self.probe_github_rate_limit_async().await,
            ServiceKind::CratesIo => self.probe_head_async(service).await,
        }
    }

    async fn probe_github_rate_limit_async(&self) -> ServiceRecovery {
        let (github_rate_limit, _signal) = self.fetch_rate_limit_async().await;
        self.github_recovery_after_quota_async(
            github_rate_limit.ok_or(ServiceSignal::Unreachable(ServiceKind::GitHub)),
        )
        .await
    }

    async fn github_recovery_after_quota_async(
        &self,
        github_rate_limit: GithubQuotaProbeResult,
    ) -> ServiceRecovery {
        match self.github_quota_state.mode() {
            GithubQuotaMode::Real => match github_rate_limit {
                Ok(quota)
                    if quota.core.is_some_and(|core| core.remaining > 0)
                        && quota.graphql.is_some_and(|graphql| graphql.remaining > 0) =>
                {
                    ServiceRecovery::Recovered
                },
                Ok(_) => ServiceRecovery::RetryRequired,
                Err(_) => self.probe_head_async(ServiceKind::GitHub).await,
            },
            GithubQuotaMode::Synthetic { .. } => {
                // `fetch_rate_limit_async` keeps the quota display current.
                // `ServiceRecovery::RetryRequired` keeps the error toast visible during tests.
                ServiceRecovery::RetryRequired
            },
        }
    }

    async fn probe_head_async(&self, service: ServiceKind) -> ServiceRecovery {
        match self
            .client
            .head(service.probe_url())
            .timeout(self.retry_timeout)
            .send()
            .await
        {
            Ok(_) => ServiceRecovery::Recovered,
            Err(_) => ServiceRecovery::RetryRequired,
        }
    }
}
