use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde_json::Value;

use super::HttpClient;
use super::github_quota_state::GithubQuotaMode;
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
use crate::http::constants::GRAPHQL_RATE_LIMITED_ERROR_TYPE;
use crate::http::constants::GRAPHQL_RESPONSE_ERRORS_KEY;
use crate::http::constants::GRAPHQL_RESPONSE_TYPE_KEY;
use crate::http::constants::JSON_MEDIA_TYPE;
use crate::http::constants::RATE_LIMIT_REMAINING_HEADER;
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
        // GraphQL returns HTTP 200 when the request exceeds the rate limit.
        // `graphql_body_rate_limit_disposition` checks `errors[].type` for `RATE_LIMITED`.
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
}

/// Whether HTTP policy reports a rate-limit refusal or continues processing the response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RateLimitDisposition {
    ReportRefusal,
    ProcessResponse,
}

/// Report a refusal for `429` or for `403` with `X-RateLimit-Remaining: 0`.
/// A `403` without a zero remaining count is an authentication response.
fn github_rate_limit_disposition(
    status: StatusCode,
    header_map: &HeaderMap,
) -> RateLimitDisposition {
    if status == StatusCode::TOO_MANY_REQUESTS {
        return RateLimitDisposition::ReportRefusal;
    }
    if status == StatusCode::FORBIDDEN
        && header_map
            .get(RATE_LIMIT_REMAINING_HEADER)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.parse::<u64>().ok())
            .is_some_and(|remaining| remaining == 0)
    {
        RateLimitDisposition::ReportRefusal
    } else {
        RateLimitDisposition::ProcessResponse
    }
}

/// Classify a GraphQL refusal when `errors[].type` contains `RATE_LIMITED`.
/// GraphQL can report this refusal in an HTTP 200 response.
fn graphql_body_rate_limit_disposition(body: &Value) -> RateLimitDisposition {
    if body
        .get(GRAPHQL_RESPONSE_ERRORS_KEY)
        .and_then(serde_json::Value::as_array)
        .is_some_and(|errors| {
            errors.iter().any(|err| {
                err.get(GRAPHQL_RESPONSE_TYPE_KEY)
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|t| t == GRAPHQL_RATE_LIMITED_ERROR_TYPE)
            })
        })
    {
        RateLimitDisposition::ReportRefusal
    } else {
        RateLimitDisposition::ProcessResponse
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::http::support;

    #[test]
    fn github_rate_limit_disposition_on_429() {
        let headers = HeaderMap::new();
        assert_eq!(
            github_rate_limit_disposition(StatusCode::TOO_MANY_REQUESTS, &headers),
            RateLimitDisposition::ReportRefusal
        );
    }

    #[test]
    fn github_rate_limit_disposition_on_403_with_zero_remaining() {
        let headers = support::header_map(&[("x-ratelimit-remaining", "0")]);
        assert_eq!(
            github_rate_limit_disposition(StatusCode::FORBIDDEN, &headers),
            RateLimitDisposition::ReportRefusal
        );
    }

    #[test]
    fn github_rate_limit_disposition_on_403_with_remaining() {
        let headers = support::header_map(&[("x-ratelimit-remaining", "500")]);
        assert_eq!(
            github_rate_limit_disposition(StatusCode::FORBIDDEN, &headers),
            RateLimitDisposition::ProcessResponse
        );
    }

    #[test]
    fn github_rate_limit_disposition_on_200() {
        let headers = support::header_map(&[("x-ratelimit-remaining", "0")]);
        assert_eq!(
            github_rate_limit_disposition(StatusCode::OK, &headers),
            RateLimitDisposition::ProcessResponse
        );
    }

    #[test]
    fn github_forbidden_requires_a_parsed_zero_remaining() {
        for (headers, expected) in [
            (HeaderMap::new(), RateLimitDisposition::ProcessResponse),
            (
                support::header_map(&[("x-ratelimit-remaining", "invalid")]),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                support::header_map(&[("x-ratelimit-remaining", "18446744073709551616")]),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                support::header_map(&[("x-ratelimit-remaining", "00")]),
                RateLimitDisposition::ReportRefusal,
            ),
        ] {
            assert_eq!(
                github_rate_limit_disposition(StatusCode::FORBIDDEN, &headers),
                expected
            );
        }
    }

    #[test]
    fn graphql_rate_limited_body_is_detected() {
        let body = json!({ "errors": [{ "type": "RATE_LIMITED", "message": "x" }] });
        assert_eq!(
            graphql_body_rate_limit_disposition(&body),
            RateLimitDisposition::ReportRefusal
        );
    }

    #[test]
    fn graphql_body_without_errors_is_not_rate_limited() {
        let body = json!({ "data": { "repo": null } });
        assert_eq!(
            graphql_body_rate_limit_disposition(&body),
            RateLimitDisposition::ProcessResponse
        );
    }

    #[test]
    fn graphql_body_with_unrelated_errors_is_not_rate_limited() {
        let body = json!({ "errors": [{ "type": "NOT_FOUND", "message": "x" }] });
        assert_eq!(
            graphql_body_rate_limit_disposition(&body),
            RateLimitDisposition::ProcessResponse
        );
    }

    #[test]
    fn graphql_rate_limit_requires_an_exact_error_type_in_an_array() {
        for (body, expected) in [
            (
                json!({ "errors": [] }),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                json!({ "errors": { "type": "RATE_LIMITED" } }),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                json!({ "errors": [{ "type": 42 }] }),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                json!({ "errors": [{ "type": "rate_limited" }] }),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                json!({ "errors": [{ "type": "RATE_LIMITED_EXTRA" }] }),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                json!({ "errors": [{ "type": "NOT_FOUND" }, { "type": "RATE_LIMITED" }] }),
                RateLimitDisposition::ReportRefusal,
            ),
        ] {
            assert_eq!(graphql_body_rate_limit_disposition(&body), expected);
        }
    }
}
