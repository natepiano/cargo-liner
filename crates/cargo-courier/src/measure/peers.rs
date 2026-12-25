//! The fixtures of the tests that the scenarios also use.

#[path = "../../tests/support/claude_peers.rs"]
mod claude_peers;
#[path = "../../tests/support/claude_recording.rs"]
mod claude_recording;
#[path = "../../tests/support/live_process.rs"]
mod live_process;
#[path = "../../tests/support/machine.rs"]
mod machine;
#[path = "../../tests/support/request.rs"]
mod request;
#[path = "../../tests/support/running_command.rs"]
mod running_command;

pub(super) use claude_peers::ClaudePeers;
pub(super) use claude_peers::Scene;
pub(super) use claude_recording::Recording;
pub(super) use live_process::poll;
pub(super) use machine::BUILDER;
pub(super) use machine::Folders;
pub(super) use machine::Machine;
pub(super) use machine::THERE;
pub(super) use request::Request;
pub(super) use request::reply;
pub(super) use running_command::output_during;
