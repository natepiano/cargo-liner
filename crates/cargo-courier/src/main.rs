//! Send, store and confirm messages between agent sessions.

mod address;
mod bounded;
mod budget;
mod cli;
mod config;
mod constants;
mod identity;
mod mailbox;
mod measure;
mod message;
mod outcome;
mod process;
mod prompt;
mod remote;
mod routing;
mod send;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod shared_fixture;
#[cfg(test)]
#[path = "../tests/support/short_folder.rs"]
mod short_folder;
mod status;
mod stream;
mod support;
mod transport;
mod wake;
mod zone;

use std::process::ExitCode;

fn main() -> ExitCode { cli::run(std::env::args_os()) }
