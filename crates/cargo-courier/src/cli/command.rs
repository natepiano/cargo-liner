use std::ffi::OsString;
use std::process::ExitCode;

use super::arguments::Arguments;
use super::arguments::TEXT;
use super::arguments::TO;
use super::arguments::URGENT;
use super::output;
use crate::config::Settings;
use crate::constants::HELP_OPTION;
use crate::constants::PROGRAM;
use crate::constants::READ;
use crate::constants::VERSION_OPTION;
use crate::constants::WAIT;
use crate::identity::NativeId;
use crate::notice;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::read;
use crate::routing;
use crate::send;

const SEND: &str = "send";
enum Command {
    Send(NativeId),
    Read,
}

fn usage() -> String {
    format!(
        "Usage: {PROGRAM} <command> [options]
  {SEND} {TO} NAME [{URGENT}] [{TEXT} TEXT]   Saves one message from standard input or {TEXT}.
  {READ}   Prints the due messages of the calling agent and moves them to {READ}/.
  {WAIT}   Only for hook: waits beside the agent and wakes it when mail is due."
    )
}

pub(crate) fn run(mut words: impl Iterator<Item = OsString>) -> ExitCode {
    let first = words.next();
    let command = match first.as_deref().and_then(|word| word.to_str()) {
        Some(HELP_OPTION) => return output::information(usage()),
        Some(VERSION_OPTION) => {
            return output::information(format_args!("{PROGRAM} {}", env!("CARGO_PKG_VERSION")));
        },
        Some(SEND) => match routing::sender_id() {
            Ok(id) => Command::Send(id),
            Err(error) => return output::report(error.outcome(), error),
        },
        Some(READ) => Command::Read,
        _ => {
            output::error(usage());
            return Outcome::Refused.exit();
        },
    };
    let args = Arguments::new(words);
    let settings = Settings::load().map_err(|fault| {
        if let Err(error) = notice::store(&fault) {
            output::error(outcome::one_line(&format!(
                "cannot store the settings notice: {error}"
            )));
        }
        Problem::refuse(fault)
    });
    if settings.is_ok()
        && let Err(error) = notice::clear()
    {
        output::error(format_args!("cannot clear the settings notice: {error}"));
    }
    match command {
        Command::Send(id) => match settings.and_then(|settings| send::run(&args, &settings, id)) {
            Ok(report) => output::report(Outcome::Saved, report),
            Err(error) => output::report(error.outcome(), error),
        },
        Command::Read => match settings.and_then(|settings| read::run(&args, &settings)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let outcome = error.outcome();
                output::error(outcome.line(error));
                outcome.exit()
            },
        },
    }
}
