//! Send and read local staff mail.

use std::process::ExitCode;
mod address;
mod cli;
mod config;
mod constants;
mod identity;
mod mailbox;
mod message;
mod notice;
mod outcome;
mod read;
mod routing;
mod send;
#[cfg(test)]
mod shared_fixture;
mod status;
mod support;
mod zone;

fn main() -> ExitCode { cli::run(std::env::args_os().skip(1)) }
