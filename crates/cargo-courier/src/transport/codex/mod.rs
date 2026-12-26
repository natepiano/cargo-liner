//! The route to a Codex conversation through the queue of its account.

mod client;
// macOS gives the arguments of another process through no safe call. So a standalone client is not
// found there, and its thread has no proved owner.
#[cfg(target_os = "linux")]
mod client_process;
mod codex_transport;
mod constants;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod fixture;
mod route;
mod websocket;

pub(super) use codex_transport::CodexTransport;
pub(super) use route::CodexRoute;
