//! Direct HTTP client for GitHub and crates.io APIs.
//!
//! Uses `reqwest` (async) backed by a `tokio` runtime for concurrent
//! HTTP. Sync wrappers (`handle.block_on`) are provided for callers
//! that run on std/rayon threads during TUI startup and background work.

mod client;
mod constants;
mod crates_io;
mod github_auth;
mod github_jobs;
mod github_pull_requests;
mod rate_limit;
mod workflow_runs;

pub(crate) use client::GithubAuthentication;
pub(crate) use client::HttpClient;
pub(crate) use client::ServiceKind;
pub(crate) use client::ServiceRecovery;
pub(crate) use client::ServiceSignal;
pub(crate) use github_auth::GithubAuthGap;
pub(crate) use github_jobs::RepoMetaInfo;
pub(crate) use github_jobs::RepoMetadataAvailability;
pub(crate) use github_jobs::RepoMetadataDescription;
pub(crate) use github_pull_requests::PullRequestFetch;
pub(crate) use rate_limit::GitHubRateLimit;
pub(crate) use rate_limit::RateLimitQuota;
pub(crate) use workflow_runs::WorkflowRunWindow;
