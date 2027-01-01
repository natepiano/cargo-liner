//! Direct HTTP client for GitHub and crates.io APIs.
//!
//! Uses `reqwest` (async) backed by a `tokio` runtime for concurrent
//! HTTP. Sync wrappers (`handle.block_on`) are provided for callers
//! that run on std/rayon threads during TUI startup and background work.

mod client;
mod constants;
mod github_actions;
mod github_auth;
mod rate_limit;
#[cfg(test)]
mod support;

pub(crate) use client::HttpClient;
pub(crate) use client::RepoMetadataAvailability;
pub(crate) use client::RepositoryDescription;
pub(crate) use client::ServiceKind;
pub(crate) use client::ServiceRecovery;
pub(crate) use client::ServiceSignal;
pub(crate) use client::WorkflowRunWindow;
pub(crate) use github_actions::GhRun;
pub(crate) use github_actions::build_ci_run;
pub(crate) use github_auth::GithubAuthGap;
pub(crate) use github_auth::GithubAuthStatus;
pub(crate) use github_auth::GithubAuthentication;
pub(crate) use rate_limit::GitHubRateLimit;
pub(crate) use rate_limit::RateLimitQuota;
