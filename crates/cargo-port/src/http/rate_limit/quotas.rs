use reqwest::Client;
use reqwest::header::HeaderMap;
use serde_json::Value;

use crate::http::client;
use crate::http::client::HttpOutcome;
use crate::http::client::ServiceKind;
use crate::http::client::ServiceSignal;
use crate::http::constants::ACCEPT_HEADER;
use crate::http::constants::AUTHORIZATION_HEADER;
use crate::http::constants::GITHUB_CORE_BUCKET;
use crate::http::constants::GITHUB_CORE_RATE_LIMIT_CAP;
use crate::http::constants::GITHUB_GRAPHQL_BUCKET;
use crate::http::constants::GITHUB_JSON_MEDIA_TYPE;
use crate::http::constants::RATE_LIMIT_LIMIT_HEADER;
use crate::http::constants::RATE_LIMIT_LIMIT_KEY;
use crate::http::constants::RATE_LIMIT_REMAINING_HEADER;
use crate::http::constants::RATE_LIMIT_REMAINING_KEY;
use crate::http::constants::RATE_LIMIT_RESET_HEADER;
use crate::http::constants::RATE_LIMIT_RESET_KEY;
use crate::http::constants::RATE_LIMIT_RESOURCE_HEADER;
use crate::http::constants::RATE_LIMIT_RESOURCES_KEY;
use crate::http::constants::RATE_LIMIT_USED_HEADER;
use crate::http::constants::RATE_LIMIT_USED_KEY;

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

impl GitHubRateLimit {
    pub(in crate::http) const fn update_bucket(
        &mut self,
        bucket: RateLimitBucket,
        quota: RateLimitQuota,
    ) {
        match bucket {
            RateLimitBucket::Core => self.core = Some(quota),
            RateLimitBucket::GraphQl => self.graphql = Some(quota),
        }
    }

    pub(in crate::http) fn merge_observed(&mut self, observed: Self) {
        self.core = observed.core.or(self.core);
        self.graphql = observed.graphql.or(self.graphql);
    }

    pub(in crate::http) fn graphql_exhausted(self) -> bool {
        self.graphql.is_some_and(|quota| quota.remaining == 0)
    }

    pub(in crate::http) fn has_requests_in_both_buckets(self) -> bool {
        self.core.is_some_and(|quota| quota.remaining > 0)
            && self.graphql.is_some_and(|quota| quota.remaining > 0)
    }
}

/// Which GitHub rate-limit bucket a response belongs to. The REST and
/// GraphQL APIs share `api.github.com` but track their quotas
/// independently, so detection and display must keep them separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::http) enum RateLimitBucket {
    Core,
    GraphQl,
}

pub(in crate::http) const fn synthetic_core_quota(reset_at: u64) -> RateLimitQuota {
    RateLimitQuota {
        limit:     GITHUB_CORE_RATE_LIMIT_CAP,
        used:      GITHUB_CORE_RATE_LIMIT_CAP,
        remaining: 0,
        reset_at:  Some(reset_at),
    }
}

pub(in crate::http) async fn fetch_quotas(
    client: &Client,
    token: Option<&str>,
    url: &str,
) -> HttpOutcome<GitHubRateLimit> {
    let Some(token) = token else {
        return (None, None);
    };
    let response = match client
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
                client::classify_network_error(ServiceKind::GitHub, &error),
            );
        },
    };
    let body = match response.bytes().await {
        Ok(body) => body,
        Err(error) => {
            return (
                None,
                client::classify_network_error(ServiceKind::GitHub, &error)
                    .or(Some(ServiceSignal::Reachable(ServiceKind::GitHub))),
            );
        },
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return (None, Some(ServiceSignal::Reachable(ServiceKind::GitHub)));
    };
    let github_rate_limit = parse_rate_limit_response(&json);
    (
        Some(github_rate_limit),
        Some(ServiceSignal::Reachable(ServiceKind::GitHub)),
    )
}

/// Read `X-RateLimit-*` headers off a GitHub response and identify which
/// bucket the response counted against. Returns `None` if the bucket
/// header is missing or names a resource we don't track (`search`,
/// `integration_manifest`, etc.).
pub(in crate::http) fn parse_rate_limit_headers(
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
fn parse_rate_limit_response(value: &Value) -> GitHubRateLimit {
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

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use serde_json::json;

    use super::RateLimitBucket;
    use super::parse_rate_limit_headers;
    use super::parse_rate_limit_response;
    use crate::http::rate_limit;

    #[test]
    fn rate_limit_headers_core_bucket_parsed() {
        let headers = rate_limit::header_map(&[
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
        let headers = rate_limit::header_map(&[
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
        let headers = rate_limit::header_map(&[("x-ratelimit-resource", "core")]);
        assert!(parse_rate_limit_headers(&headers).is_none());
    }

    #[test]
    fn rate_limit_headers_unknown_bucket_is_none() {
        let headers = rate_limit::header_map(&[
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
}
