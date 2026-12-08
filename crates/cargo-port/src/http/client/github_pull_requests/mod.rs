mod search;
mod status;
mod viewer;

pub(super) use search::GqlPullRequestNode;
pub(super) use search::build_project_pr_info;
pub(super) use search::decode_pull_request_page;
pub(super) use search::pull_requests_query;
pub(super) use status::decode_pull_request_status;
pub(super) use status::pull_request_status_query;
pub(super) use viewer::decode_viewer_login;

use super::ServiceKind;
use super::ServiceSignal;
use crate::project::PullRequestUnavailableReason;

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

fn graphql_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}
