//! Send and read local staff mail.

#[cfg(not(target_os = "linux"))]
use std::io::Write;
use std::process::ExitCode;

#[cfg(not(target_os = "linux"))]
use crate::constants::FAILURE_STATUS;
#[cfg(not(target_os = "linux"))]
use crate::constants::PROGRAM;
use crate::constants::WAIT;

mod address;
mod cli;
mod config;
mod constants;
#[cfg(target_os = "linux")]
mod hook;
mod identity;
mod journal;
mod limited_command;
#[cfg(all(test, target_os = "linux"))]
#[path = "../tests/support/machine.rs"]
mod machine;
mod mailbox;
mod message;
mod notice;
mod outcome;
mod phone_alert;
mod read;
mod routing;
mod send;
#[cfg(test)]
mod shared_fixture;
mod status;
mod support;
#[cfg(target_os = "linux")]
mod wait;
mod zone;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.next_if(|command| command == WAIT).is_some() {
        #[cfg(target_os = "linux")]
        return wait::run(args);
        #[cfg(not(target_os = "linux"))]
        {
            // The hook can close the error pipe before the command ends.
            let _ = writeln!(std::io::stderr(), "{PROGRAM} wait needs Linux inotify");
            return ExitCode::from(FAILURE_STATUS);
        }
    }
    cli::run(args)
}
