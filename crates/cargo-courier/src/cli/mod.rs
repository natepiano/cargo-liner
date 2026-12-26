//! The command table and its dispatch.

pub(crate) mod arguments;
mod output;
pub(crate) mod recipient_options;

use std::ffi::OsString;
use std::fmt::Write;
use std::process::ExitCode;

use arguments::Arguments;
pub(crate) use output::load_settings;
pub(crate) use output::print;
pub(crate) use output::print_command_error;
pub(crate) use output::print_error;
pub(crate) use output::print_text;

use crate::config::Settings;
use crate::constants::COMMAND_WIDTH;
use crate::constants::HELP_OPTION;
use crate::constants::PROGRAM;
use crate::constants::RECEIVE;
use crate::constants::USAGE_STATUS;
use crate::constants::VERSION_OPTION;
use crate::mailbox;
use crate::measure;
use crate::prompt;
use crate::remote;
use crate::routing;
use crate::send;
use crate::status;
use crate::transport;
use crate::wake;

#[derive(Clone, Copy)]
pub(crate) enum Command {
    Send,
    Status,
    Receive,
    StaffIndex,
    Wake,
    Timer,
    Repair,
    Restore,
    Prompt,
    HookCheck,
    Listen,
    Review,
    Measure,
    Move,
}

impl Command {
    const ALL: [Self; 14] = [
        Self::Send,
        Self::Status,
        Self::Receive,
        Self::StaffIndex,
        Self::Wake,
        Self::Timer,
        Self::Repair,
        Self::Restore,
        Self::Prompt,
        Self::HookCheck,
        Self::Listen,
        Self::Review,
        Self::Measure,
        Self::Move,
    ];

    fn find(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.word() == word)
    }

    pub(crate) const fn word(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Status => "status",
            Self::Receive => RECEIVE,
            Self::StaffIndex => "staff-index",
            Self::Wake => "wake",
            Self::Timer => "timer",
            Self::Repair => "repair",
            Self::Restore => "restore",
            Self::Prompt => "prompt",
            Self::HookCheck => "hook-check",
            Self::Listen => "listen",
            Self::Review => "review",
            Self::Measure => "measure",
            Self::Move => "move",
        }
    }

    const fn purpose(self) -> &'static str {
        match self {
            Self::Send => "Send one message to one recipient",
            Self::Status => "Show the result of a message by its ID",
            Self::Receive => "Accept a request from another machine",
            Self::StaffIndex => "Build or read the routing index",
            Self::Wake => "Do the due work of a mailbox",
            Self::Timer => "Arm or fire the timer of a mailbox",
            Self::Repair => "Arm the timer of a mailbox after its last wake failed",
            Self::Restore => "Arm each timer that is missing or too late",
            Self::Prompt => "Record a user prompt (record, hold, settle)",
            Self::HookCheck => "Check one tool call before it sends",
            Self::Listen => "Wait for requests to the Claude Courier",
            Self::Review => "Show the mail that needs its owner",
            Self::Move => "Stop or start one mailbox",
            Self::Measure => "Measure the resource use of each command",
        }
    }

    fn run(self, arguments: Arguments) -> ExitCode {
        let run: fn(Arguments, &Settings) -> ExitCode = match self {
            // Most tool calls need no settings, so the check loads them itself.
            Self::HookCheck => return transport::claude::hook_check::run(arguments),
            // The children have their own settings, and those of the caller must not reach them.
            Self::Measure => return measure::run(arguments),
            Self::Move => mailbox::transfer::run,
            Self::Send => send::run,
            Self::Status => status::run,
            Self::Receive => remote::run,
            Self::StaffIndex => routing::run,
            Self::Wake => wake::pass::run,
            Self::Timer => wake::timer::run,
            Self::Repair => wake::repair::run,
            Self::Restore => wake::restore::run,
            Self::Prompt => prompt::run,
            Self::Listen => transport::claude::listen::run,
            Self::Review => mailbox::review::run,
        };
        let error = match output::load_settings() {
            Ok(settings) => return run(arguments, &settings),
            Err(error) => format!("find the settings folder: {error}"),
        };
        match self {
            // The callers of these commands read a result line, so each one states what is proved.
            Self::Send => send::run_without_settings(arguments, error),
            Self::Status => status::run_without_settings(arguments, error),
            _ => arguments.failure(error),
        }
    }
}

/// Runs the command that the first word after the program name selects.
pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let mut words = arguments.skip(1);
    let first = words.next();
    let word = first.as_deref().and_then(|word| word.to_str());
    let exit_code = match word {
        Some(HELP_OPTION) => print_text(usage()),
        Some(VERSION_OPTION) => print_text(format_args!("{PROGRAM} {}", env!("CARGO_PKG_VERSION"))),
        _ => word.and_then(Command::find).map_or_else(
            || {
                output::print_error(usage());
                ExitCode::from(USAGE_STATUS)
            },
            |command| command.run(Arguments::new(command.word(), words)),
        ),
    };
    measure::write_count();
    exit_code
}

/// The usage without a line end after its last line.
fn usage() -> String {
    Command::ALL.into_iter().fold(
        format!("Usage: {PROGRAM} <command> [options]\n\nCommands:"),
        |mut text, command| {
            let _ = write!(
                text,
                "\n  {:<COMMAND_WIDTH$} {}",
                command.word(),
                command.purpose()
            );
            text
        },
    )
}
