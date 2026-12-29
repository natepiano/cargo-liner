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
#[cfg(target_os = "linux")]
mod wait;
mod wake;
mod zone;

#[cfg(not(target_os = "linux"))]
use std::io::Write;
use std::process::ExitCode;

#[cfg(not(target_os = "linux"))]
use crate::constants::FAILURE_STATUS;
#[cfg(not(target_os = "linux"))]
use crate::constants::PROGRAM;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|command| command == "wait") {
        #[cfg(target_os = "linux")]
        return wait::run(args);
        #[cfg(not(target_os = "linux"))]
        {
            // The hook can close the error pipe before the command ends.
            let _ = writeln!(std::io::stderr(), "{PROGRAM} wait needs Linux inotify");
            return ExitCode::from(FAILURE_STATUS);
        }
    }
    cli::run(std::env::args_os())
}
