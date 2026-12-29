use std::ffi::OsString;
use std::process::ExitCode;

use super::arguments::Arguments;
use super::arguments::HUMAN;
use super::arguments::TEXT;
use super::arguments::TO;
use super::arguments::URGENT;
use super::output;
use crate::config::SettingFault;
use crate::config::Settings;
use crate::constants::HELP_OPTION;
use crate::constants::HOOK;
use crate::constants::PROGRAM;
use crate::constants::READ;
use crate::constants::VERSION_OPTION;
use crate::constants::WAIT;
#[cfg(target_os = "linux")]
use crate::hook;
use crate::identity::NativeId;
use crate::notice;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::read;
use crate::routing;
use crate::send;
use crate::status;

const STATUS: &str = "status";
const SEND: &str = "send";
enum Command {
    Send(NativeId),
    Read,
    Status,
}

fn usage() -> String {
    format!(
        "Usage: {PROGRAM} <command> [options]
  {SEND} {TO} NAME [{URGENT}] [{HUMAN}] [{TEXT} TEXT]   Saves one message from standard input or {TEXT}.
  {READ}   Prints due mail and archives it. Moves invalid mail to damaged/.
  {STATUS} ID   Shows waiting, read or unknown mail. Changes no mailbox.
  {HOOK}   Only for the hook entries: saves the prompt time and starts the waiter.
  {WAIT}   Only for hook: waits beside the agent and wakes it when mail is due.

Routine mail waits for the quiet period. {HUMAN} permits repeated urgent mail.
With valid settings, {STATUS} clears the settings-notice mark."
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
        Some(STATUS) => Command::Status,
        #[cfg(target_os = "linux")]
        Some(HOOK) => return hook::run(&Arguments::new(words), load_settings()),
        #[cfg(not(target_os = "linux"))]
        Some(HOOK) => {
            output::error(format_args!("{PROGRAM} hook needs Linux"));
            return Outcome::Failed.exit();
        },
        Some(READ) => Command::Read,
        _ => {
            let reason = first.as_deref().map_or_else(
                || "no command given".to_owned(),
                |word| format!("unknown command {}", word.to_string_lossy()),
            );
            output::error(Outcome::Refused.line(reason));
            output::error(usage());
            return Outcome::Refused.exit();
        },
    };
    let args = Arguments::new(words);
    let settings = load_settings().map_err(|fault| {
        if !matches!(command, Command::Status) {
            notice::settings(&fault, routing::sender_id());
        }
        Problem::refuse(fault)
    });
    let report = |result: Result<(Outcome, String), Problem>| match result {
        Ok((outcome, detail)) => output::report(outcome, detail),
        Err(error) => output::report(error.outcome(), error),
    };
    match command {
        Command::Send(id) => report(settings.and_then(|settings| send::run(&args, &settings, id))),
        Command::Status => report(settings.and_then(|settings| status::run(&args, &settings))),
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

fn load_settings() -> Result<Settings, SettingFault> {
    let settings = Settings::load();
    if settings.is_ok()
        && let Err(error) = notice::clear_settings()
    {
        output::error(format_args!("cannot clear the settings notice: {error}"));
    }
    settings
}
