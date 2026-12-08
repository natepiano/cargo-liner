use reqwest::Error;

use crate::constants::CRATES_IO_API_BASE;
use crate::constants::GITHUB_API_BASE;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) enum ServiceKind {
    GitHub,
    CratesIo,
}

impl ServiceKind {
    pub(super) const fn probe_url(self) -> &'static str {
        match self {
            Self::GitHub => GITHUB_API_BASE,
            Self::CratesIo => CRATES_IO_API_BASE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ServiceSignal {
    Reachable(ServiceKind),
    /// The service is unreachable over the network (DNS failure,
    /// connection refused, timeout, 5xx). Distinct from `RateLimited`
    /// because the recovery path and user-facing message differ.
    Unreachable(ServiceKind),
    /// The service is reachable but refusing our requests with a
    /// rate-limit status (GitHub 429, 403 + `X-RateLimit-Remaining: 0`,
    /// or GraphQL body `errors[].type == "RATE_LIMITED"`). The display
    /// buckets can still refresh via the quota-exempt `/rate_limit`
    /// endpoint.
    RateLimited(ServiceKind),
}

impl ServiceSignal {
    /// `ServiceSignal::combine` gives `Unreachable` priority over `RateLimited` and `Reachable`.
    /// This makes network failure take priority over rate limiting within a batch.
    /// `RateLimited` takes priority over `Reachable` so a failure takes priority over success.
    /// The left signal takes priority when both variants match.
    pub(crate) const fn combine(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        match (left, right) {
            (Some(Self::Unreachable(service)), _) | (_, Some(Self::Unreachable(service))) => {
                Some(Self::Unreachable(service))
            },
            (Some(Self::RateLimited(service)), _) | (_, Some(Self::RateLimited(service))) => {
                Some(Self::RateLimited(service))
            },
            (Some(Self::Reachable(service)), _) | (_, Some(Self::Reachable(service))) => {
                Some(Self::Reachable(service))
            },
            (None, None) => None,
        }
    }
}

pub(crate) type HttpOutcome<T> = (Option<T>, Option<ServiceSignal>);

pub(in crate::http) fn classify_network_error(
    service_kind: ServiceKind,
    error: &Error,
) -> Option<ServiceSignal> {
    if error.is_connect() || error.is_timeout() {
        Some(ServiceSignal::Unreachable(service_kind))
    } else {
        None
    }
}
