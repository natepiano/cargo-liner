use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use reqwest::Error;
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde_json::Value;

use super::ServiceKind;
use super::ServiceSignal;
use super::constants::GITHUB_CORE_BUCKET;
use super::constants::GITHUB_GRAPHQL_BUCKET;
use super::constants::GRAPHQL_RATE_LIMITED_ERROR_TYPE;
use super::constants::GRAPHQL_RESPONSE_ERRORS_KEY;
use super::constants::GRAPHQL_RESPONSE_TYPE_KEY;
use super::constants::RATE_LIMIT_LIMIT_HEADER;
use super::constants::RATE_LIMIT_LIMIT_KEY;
use super::constants::RATE_LIMIT_REMAINING_HEADER;
use super::constants::RATE_LIMIT_REMAINING_KEY;
use super::constants::RATE_LIMIT_RESET_HEADER;
use super::constants::RATE_LIMIT_RESET_KEY;
use super::constants::RATE_LIMIT_RESOURCE_HEADER;
use super::constants::RATE_LIMIT_RESOURCES_KEY;
use super::constants::RATE_LIMIT_USED_HEADER;
use super::constants::RATE_LIMIT_USED_KEY;

/// Which GitHub rate-limit bucket a response belongs to. The REST and
/// GraphQL APIs share `api.github.com` but track their quotas
/// independently, so detection and display must keep them separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RateLimitBucket {
    Core,
    GraphQl,
}

/// Whether HTTP policy reports a rate-limit refusal or continues processing the response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RateLimitDisposition {
    ReportRefusal,
    ProcessResponse,
}

/// a single rate-limit bucket. `reset_at` is a Unix epoch
/// timestamp; `None` means the response did not include a reset header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RateLimitQuota {
    pub limit:     u64,
    pub used:      u64,
    pub remaining: u64,
    pub reset_at:  Option<u64>,
}

/// Live rate-limit state for both REST and GraphQL buckets. Either
/// field is `None` until a real response or `/rate_limit` poll
/// populates it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GitHubRateLimit {
    pub core:    Option<RateLimitQuota>,
    pub graphql: Option<RateLimitQuota>,
}

/// Read `X-RateLimit-*` headers off a GitHub response and identify which
/// bucket the response counted against. Returns `None` if the bucket
/// header is missing or names a resource we don't track (`search`,
/// `integration_manifest`, etc.).
pub(super) fn parse_rate_limit_headers(
    header_map: &HeaderMap,
) -> Option<(RateLimitBucket, RateLimitQuota)> {
    let resource = header_map.get(RATE_LIMIT_RESOURCE_HEADER)?.to_str().ok()?;
    let bucket = match resource {
        GITHUB_CORE_BUCKET => RateLimitBucket::Core,
        GITHUB_GRAPHQL_BUCKET => RateLimitBucket::GraphQl,
        _ => return None,
    };
    let parse = |name: &str| -> Option<u64> { header_map.get(name)?.to_str().ok()?.parse().ok() };
    let limit = parse(RATE_LIMIT_LIMIT_HEADER)?;
    let used = parse(RATE_LIMIT_USED_HEADER)?;
    let remaining = parse(RATE_LIMIT_REMAINING_HEADER)?;
    let reset_at = parse(RATE_LIMIT_RESET_HEADER);
    Some((
        bucket,
        RateLimitQuota {
            limit,
            used,
            remaining,
            reset_at,
        },
    ))
}

/// Parse a `/rate_limit` JSON response. Missing buckets stay `None` so
/// the caller can merge selectively.
pub(super) fn parse_rate_limit_response(value: &Value) -> GitHubRateLimit {
    let resources = value.get(RATE_LIMIT_RESOURCES_KEY);
    let bucket = |name: &str| -> Option<RateLimitQuota> {
        let entry = resources?.get(name)?;
        Some(RateLimitQuota {
            limit:     entry.get(RATE_LIMIT_LIMIT_KEY)?.as_u64()?,
            used:      entry.get(RATE_LIMIT_USED_KEY)?.as_u64()?,
            remaining: entry.get(RATE_LIMIT_REMAINING_KEY)?.as_u64()?,
            reset_at:  entry
                .get(RATE_LIMIT_RESET_KEY)
                .and_then(serde_json::Value::as_u64),
        })
    };
    GitHubRateLimit {
        core:    bucket(GITHUB_CORE_BUCKET),
        graphql: bucket(GITHUB_GRAPHQL_BUCKET),
    }
}

/// Classify the two REST forms GitHub uses for rate-limit refusals:
/// `429 Too Many Requests`, or `403 Forbidden` with
/// `X-RateLimit-Remaining: 0` (the secondary-rate-limit / abuse-detection
/// form). A bare 403 is auth-related and not rate-limit.
pub(super) fn github_rate_limit_disposition(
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

/// Classify a GraphQL rate-limit refusal when the body carries an `errors[].type` of
/// `RATE_LIMITED`. GraphQL returns HTTP 200 on rate-limit, so
/// status-based detection alone is not enough for that endpoint.
pub(super) fn graphql_body_rate_limit_disposition(body: &Value) -> RateLimitDisposition {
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

pub(super) fn classify_network_error(
    service_kind: ServiceKind,
    error: &Error,
) -> Option<ServiceSignal> {
    if error.is_connect() || error.is_timeout() {
        Some(ServiceSignal::Unreachable(service_kind))
    } else {
        None
    }
}

pub(super) fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use reqwest::StatusCode;
    use reqwest::header::HeaderMap;
    use reqwest::header::HeaderName;
    use reqwest::header::HeaderValue;
    use serde_json::json;

    use super::RateLimitBucket;
    use super::RateLimitDisposition;
    use super::github_rate_limit_disposition;
    use super::graphql_body_rate_limit_disposition;
    use super::parse_rate_limit_headers;
    use super::parse_rate_limit_response;

    /// Build a `HeaderMap` from `(name, value)` pairs.
    /// Panic on an invalid name or value so a typo fails the test.
    fn header_map(entries: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in entries {
            let header_name: HeaderName = (*name).parse().expect("test header name is valid");
            let value = HeaderValue::from_str(value).expect("test header value is valid");
            headers.insert(header_name, value);
        }
        headers
    }

    #[test]
    fn rate_limit_headers_core_bucket_parsed() {
        let headers = header_map(&[
            ("x-ratelimit-resource", "core"),
            ("x-ratelimit-limit", "5000"),
            ("x-ratelimit-used", "42"),
            ("x-ratelimit-remaining", "4958"),
            ("x-ratelimit-reset", "1717000000"),
        ]);
        let (bucket, quota) = parse_rate_limit_headers(&headers).unwrap();
        assert_eq!(bucket, RateLimitBucket::Core);
        assert_eq!(quota.limit, 5000);
        assert_eq!(quota.used, 42);
        assert_eq!(quota.remaining, 4958);
        assert_eq!(quota.reset_at, Some(1_717_000_000));
    }

    #[test]
    fn rate_limit_headers_graphql_bucket_parsed() {
        let headers = header_map(&[
            ("x-ratelimit-resource", "graphql"),
            ("x-ratelimit-limit", "5000"),
            ("x-ratelimit-used", "12"),
            ("x-ratelimit-remaining", "4988"),
            ("x-ratelimit-reset", "1717000000"),
        ]);
        let (bucket, _) = parse_rate_limit_headers(&headers).unwrap();
        assert_eq!(bucket, RateLimitBucket::GraphQl);
    }

    #[test]
    fn rate_limit_headers_missing_are_none() {
        let headers = header_map(&[("x-ratelimit-resource", "core")]);
        assert!(parse_rate_limit_headers(&headers).is_none());
    }

    #[test]
    fn rate_limit_headers_unknown_bucket_is_none() {
        let headers = header_map(&[
            ("x-ratelimit-resource", "search"),
            ("x-ratelimit-limit", "30"),
            ("x-ratelimit-used", "0"),
            ("x-ratelimit-remaining", "30"),
        ]);
        assert!(parse_rate_limit_headers(&headers).is_none());
    }

    #[test]
    fn parse_rate_limit_response_parses_both_buckets() {
        let body = json!({
            "resources": {
                "core":    { "limit": 5000, "used": 42,  "remaining": 4958, "reset": 1_717_000_000 },
                "graphql": { "limit": 5000, "used": 12,  "remaining": 4988, "reset": 1_717_000_000 },
            },
        });
        let github_rate_limit = parse_rate_limit_response(&body);
        let core = github_rate_limit.core.unwrap();
        assert_eq!(core.limit, 5000);
        assert_eq!(core.used, 42);
        assert_eq!(core.remaining, 4958);
        assert_eq!(core.reset_at, Some(1_717_000_000));
        let gql = github_rate_limit.graphql.unwrap();
        assert_eq!(gql.limit, 5000);
        assert_eq!(gql.remaining, 4988);
    }

    #[test]
    fn parse_rate_limit_response_missing_bucket_is_none() {
        let body = json!({
            "resources": {
                "core": { "limit": 5000, "used": 0, "remaining": 5000 },
            },
        });
        let github_rate_limit = parse_rate_limit_response(&body);
        assert!(github_rate_limit.core.is_some());
        assert!(github_rate_limit.graphql.is_none());
    }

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
        let headers = header_map(&[("x-ratelimit-remaining", "0")]);
        assert_eq!(
            github_rate_limit_disposition(StatusCode::FORBIDDEN, &headers),
            RateLimitDisposition::ReportRefusal
        );
    }

    #[test]
    fn github_rate_limit_disposition_on_403_with_remaining() {
        let headers = header_map(&[("x-ratelimit-remaining", "500")]);
        assert_eq!(
            github_rate_limit_disposition(StatusCode::FORBIDDEN, &headers),
            RateLimitDisposition::ProcessResponse
        );
    }

    #[test]
    fn github_rate_limit_disposition_on_200() {
        let headers = header_map(&[("x-ratelimit-remaining", "0")]);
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
                header_map(&[("x-ratelimit-remaining", "invalid")]),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                header_map(&[("x-ratelimit-remaining", "18446744073709551616")]),
                RateLimitDisposition::ProcessResponse,
            ),
            (
                header_map(&[("x-ratelimit-remaining", "00")]),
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
