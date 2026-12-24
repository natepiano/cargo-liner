//! The command table and its dispatch.

pub(crate) mod arguments;
pub(crate) mod recipient_options;

use std::ffi::OsString;
use std::fmt::Write;
use std::io;
use std::process::ExitCode;

use anyhow::Context;
use arguments::Arguments;

use crate::config::Settings;
use crate::constants;
use crate::constants::COMMAND_WIDTH;
use crate::constants::FAILURE_STATUS;
use crate::constants::HELP_OPTION;
use crate::constants::PROGRAM;
use crate::constants::USAGE_STATUS;
use crate::constants::VERSION_OPTION;
use crate::mailbox;
use crate::measure;
use crate::outcome::Report;
use crate::prompt;
use crate::remote;
use crate::routing;
use crate::send;
use crate::status;
use crate::transport;
use crate::wake;

#[derive(Clone, Copy)]
enum Command {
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
}

impl Command {
    const ALL: [Self; 13] = [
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
    ];

    fn find(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|command| command.word() == word)
    }

    const fn word(self) -> &'static str {
        match self {
            Self::Send => "send",
            Self::Status => "status",
            Self::Receive => "receive",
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
            Self::Repair => "Find each mailbox that has no timer",
            Self::Restore => "Arm the timers again after a restart",
            Self::Prompt => "Record a user prompt (record, hold, settle)",
            Self::HookCheck => "Check one tool call before it sends",
            Self::Listen => "Wait for requests to the Claude Courier",
            Self::Review => "Show the mail that needs its owner",
            Self::Measure => "Measure the resource use of each command",
        }
    }

    fn run(self, arguments: Arguments, settings: &Settings) -> ExitCode {
        match self {
            Self::Send => send::run(arguments, settings),
            Self::Status => status::run(arguments, settings),
            Self::Receive => remote::run(arguments, settings),
            Self::StaffIndex => routing::run(arguments, settings),
            Self::Wake => wake::pass::run(arguments, settings),
            Self::Timer => wake::timer::run(arguments, settings),
            Self::Repair => wake::repair::run(arguments, settings),
            Self::Restore => wake::restore::run(arguments, settings),
            Self::Prompt => prompt::run(arguments, settings),
            Self::HookCheck => transport::claude::hook_check::run(arguments, settings),
            Self::Listen => transport::claude::listen::run(arguments, settings),
            Self::Review => mailbox::review::run(arguments, settings),
            Self::Measure => measure::run(arguments, settings),
        }
    }
}

/// Runs the command that the first word after the program name selects.
pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    let mut words = arguments.skip(1);
    let first = words.next();
    let word = first.as_deref().and_then(|word| word.to_str());
    match word {
        Some(HELP_OPTION) => {
            print!("{}", usage());
            ExitCode::SUCCESS
        },
        Some(VERSION_OPTION) => {
            println!("{PROGRAM} {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        },
        _ => word.and_then(Command::find).map_or_else(
            || {
                eprint!("{}", usage());
                ExitCode::from(USAGE_STATUS)
            },
            |command| start(command, Arguments::new(command.word(), words)),
        ),
    }
}

/// Prints the report to stdout and gives the exit code of the process.
pub(crate) fn print(report: &Report) -> ExitCode {
    match report.write(&mut io::stdout().lock()) {
        Ok(()) => report.exit_code(),
        Err(error) => {
            eprintln!("{PROGRAM}: write the result: {error}");
            ExitCode::from(FAILURE_STATUS)
        },
    }
}

fn start(command: Command, arguments: Arguments) -> ExitCode {
    match load_settings() {
        Ok(settings) => {
            for fault in settings.faults() {
                eprintln!("{PROGRAM}: {fault}");
            }
            command.run(arguments, &settings)
        },
        Err(error) => {
            eprintln!("{PROGRAM} {}: {error:#}", command.word());
            ExitCode::from(FAILURE_STATUS)
        },
    }
}

fn load_settings() -> anyhow::Result<Settings> {
    let directory = constants::settings_directory().context("find the settings folder")?;
    Ok(Settings::load(&directory))
}

fn usage() -> String {
    Command::ALL.into_iter().fold(
        format!("Usage: {PROGRAM} <command> [options]\n\nCommands:\n"),
        |mut text, command| {
            let _ = writeln!(
                text,
                "  {:<COMMAND_WIDTH$} {}",
                command.word(),
                command.purpose()
            );
            text
        },
    )
}
