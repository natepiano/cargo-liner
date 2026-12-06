mod quotas;
mod refusals;

pub(crate) use quotas::GitHubRateLimit;
pub(super) use quotas::RateLimitBucket;
pub(crate) use quotas::RateLimitQuota;
pub(super) use quotas::parse_rate_limit_headers;
pub(super) use quotas::parse_rate_limit_response;
pub(super) use refusals::RateLimitDisposition;
pub(super) use refusals::github_rate_limit_disposition;
pub(super) use refusals::graphql_body_rate_limit_disposition;
#[cfg(test)]
use reqwest::header::HeaderMap;
#[cfg(test)]
use reqwest::header::HeaderName;
#[cfg(test)]
use reqwest::header::HeaderValue;

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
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
