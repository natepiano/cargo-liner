use crate::http::client::ServiceKind;
use crate::http::client::ServiceSignal;
use crate::project::PullRequestUnavailableReason;

pub(super) fn graphql_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

pub(super) const fn unavailable_reason_from_signal(
    service_signal: Option<ServiceSignal>,
) -> PullRequestUnavailableReason {
    match service_signal {
        Some(ServiceSignal::RateLimited(ServiceKind::GitHub)) => {
            PullRequestUnavailableReason::RateLimited
        },
        Some(ServiceSignal::Unreachable(ServiceKind::GitHub)) => {
            PullRequestUnavailableReason::Network
        },
        _ => PullRequestUnavailableReason::GraphQlError,
    }
}
