//! The route to a Codex conversation through the queue of its account.

mod client;
// Only Linux exposes the open files of a client through /proc.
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
mod history;
mod owners;
mod receipt;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod receipt_tests;
mod route;
#[cfg(target_os = "linux")]
mod server_constants;
#[cfg(target_os = "linux")]
mod server_ends;
#[cfg(target_os = "linux")]
mod service_manager;
#[cfg(target_os = "linux")]
mod slice;
mod socket;
#[cfg(target_os = "linux")]
mod unit;
mod websocket;

pub(super) use codex_transport::CodexTransport;
pub(crate) use constants::CONTROL_SOCKET;
pub(crate) use constants::HISTORY_PREFIX;
pub(crate) use constants::HISTORY_SUFFIX;
pub(crate) use constants::SESSIONS;
pub(crate) use history::Content;
pub(crate) use history::Event;
pub(crate) use history::HistoryRecord;
pub(crate) use history::Item;
pub(crate) use history::TurnTrigger;
pub(crate) use history::history_file;
pub(super) use receipt::proves_read;
pub(super) use route::CodexRoute;
