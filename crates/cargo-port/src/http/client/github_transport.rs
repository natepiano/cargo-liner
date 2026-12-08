use super::HttpClient;
use super::github_quota_state::GithubQuotaMode;
use super::rate_limit_disposition;
use super::rate_limit_disposition::RateLimitDisposition;
use super::service_signal;
use super::service_signal::HttpOutcome;
use super::service_signal::ServiceKind;
use super::service_signal::ServiceSignal;
use crate::constants::GITHUB_API_BASE;
use crate::constants::GITHUB_GRAPHQL_URL;
use crate::http::constants::ACCEPT_HEADER;
use crate::http::constants::AUTHORIZATION_HEADER;
use crate::http::constants::CONTENT_TYPE_HEADER;
use crate::http::constants::GITHUB_JSON_MEDIA_TYPE;
use crate::http::constants::JSON_MEDIA_TYPE;
use crate::http::rate_limit;

impl HttpClient {
    pub(super) async fn github_get_async(&self, path: &str) -> HttpOutcome<Vec<u8>> {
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
        let rate_limit_disposition =
            rate_limit_disposition::github_rate_limit_disposition(status, response.headers());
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

    pub(super) async fn github_graphql_async(&self, query: &str) -> HttpOutcome<Vec<u8>> {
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
        let http_rate_limit =
            rate_limit_disposition::github_rate_limit_disposition(status, response.headers());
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
        // GraphQL returns HTTP 200 when the request exceeds the rate limit.
        // `graphql_body_rate_limit_disposition` checks `errors[].type` for `RATE_LIMITED`.
        if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) {
            match rate_limit_disposition::graphql_body_rate_limit_disposition(&json) {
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
}
