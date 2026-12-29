//! The route to a Claude conversation.

mod approved_delivery;
mod body;
mod claude_transport;
mod connection;
mod constants;
mod conversation;
mod courier_end;
mod endpoint;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod fixture;
mod frame;
mod held_folder;
pub(crate) mod hook_check;
mod http;
pub(crate) mod listen;
mod live_session;
mod matches;
mod peer;
mod receipt;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod receipt_tests;
mod request;
mod send_limit;
pub(crate) mod session_record;

pub(super) use claude_transport::ClaudeRoute;
pub(super) use claude_transport::ClaudeTransport;
pub(crate) use constants::HOOK_INPUT_BYTES;
pub(crate) use constants::SEND_LIMIT_FOLDER;
pub(crate) use constants::SEND_PLACES;
pub(crate) use conversation::Conversation;
pub(super) use receipt::expected_text;
pub(super) use receipt::proves_read;
pub(crate) use receipt::smallest_check;
