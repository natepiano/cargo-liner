use crate::http::client::ServiceKind;
use crate::http::client::ServiceSignal;
use crate::project::PullRequestUnavailableReason;

pub(in crate::http::client::github_pull_requests) const fn unavailable_reason_from_signal(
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
