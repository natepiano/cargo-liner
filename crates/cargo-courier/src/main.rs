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
mod status;
mod stream;
mod transport;
mod wake;
mod zone;

use std::process::ExitCode;

fn main() -> ExitCode { cli::run(std::env::args_os()) }
