//! Direct HTTP client for GitHub and crates.io APIs.
//!
//! Uses `reqwest` (async) backed by a `tokio` runtime for concurrent
//! HTTP. Sync wrappers (`handle.block_on`) are provided for callers
//! that run on std/rayon threads during TUI startup and background work.

mod client;
mod constants;
mod crates_io;
mod github_actions;
mod github_auth;
mod github_pull_requests;
mod rate_limit;

pub(crate) use client::HttpClient;
pub(crate) use client::ServiceKind;
pub(crate) use client::ServiceSignal;
pub(crate) use github_actions::RepoMetaInfo;
pub(crate) use github_actions::RepoMetadataAvailability;
#[cfg(test)]
pub(crate) use github_actions::RepoMetadataDescription;
pub(crate) use github_actions::WorkflowRunWindow;
pub(crate) use github_auth::GithubAuthGap;
pub(crate) use github_pull_requests::PullRequestFetch;
pub(crate) use rate_limit::GitHubRateLimit;
pub(crate) use rate_limit::RateLimitQuota;
