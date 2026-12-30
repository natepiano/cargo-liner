use std::ffi::OsString;
use std::process::ExitCode;

use super::arguments::Arguments;
use super::arguments::HUMAN;
use super::arguments::KEY;
use super::arguments::PROGRAM_OPTION;
use super::arguments::REPEAT_MINUTES;
use super::arguments::SEND_OPTIONS;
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
use crate::notice;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::read;
use crate::routing::Caller;
use crate::send;
use crate::status;

const STATUS: &str = "status";
const SEND: &str = "send";
enum Command {
    Read,
    Status,
}

fn usage() -> String {
    format!(
        "Usage: {PROGRAM} <command> [options]
  {SEND} {TO} NAME [{PROGRAM_OPTION} VALUE [{KEY} KEY [{REPEAT_MINUTES} N]]] [{URGENT}] [{HUMAN}] [{TEXT} TEXT]   Saves one message from standard input or {TEXT}.
  {READ}   Prints due mail and archives it. Moves invalid mail to damaged/.
  {STATUS} ID   Shows waiting, read or unknown mail. Changes no mailbox.
  {HOOK}   Only for the hook entries: saves the prompt time and starts the waiter.
  {WAIT}   Only for hook: waits beside the agent and wakes it when mail is due.

Give {PROGRAM_OPTION} a program name or a file path.
Use {STATUS} {KEY} KEY {PROGRAM_OPTION} VALUE {TO} MEMBER to find the newest matching message without changing files.
Routine mail waits for the quiet period. {HUMAN} permits repeated urgent mail without a key.
With valid settings, {STATUS} ID clears the settings-notice mark."
    )
}

pub(crate) fn run(mut words: impl Iterator<Item = OsString>) -> ExitCode {
    let first = words.next();
    let command = match first.as_deref().and_then(|word| word.to_str()) {
        Some(HELP_OPTION) => return output::information(usage()),
        Some(VERSION_OPTION) => {
            return output::information(format_args!("{PROGRAM} {}", env!("CARGO_PKG_VERSION")));
        },
        Some(SEND) => return report(send_mail(&Arguments::new(words))),
        Some(STATUS) => Command::Status,
        #[cfg(target_os = "linux")]
        Some(HOOK) => return hook::run(&Arguments::new(words), load_settings),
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
    if matches!(command, Command::Status) && args.has_options() {
        return report(status::by_key(&args));
    }
    let settings = load_settings().map_err(|fault| {
        if !matches!(command, Command::Status) {
            notice::settings(&fault, Caller::for_read());
        }
        Problem::refuse(fault)
    });
    match command {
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

fn report(result: Result<(Outcome, String), Problem>) -> ExitCode {
    result.map_or_else(
        |error| output::report(error.outcome(), error),
        |(outcome, detail)| output::report(outcome, detail),
    )
}

fn send_mail(args: &Arguments) -> Result<(Outcome, String), Problem> {
    let options = args.read(&SEND_OPTIONS)?;
    options.no_words()?;
    let caller = Caller::for_send(&options)?;
    let repeat = send::RepeatPolicy::read(&options, &caller)?;
    let settings = match load_settings() {
        Ok(settings) => settings,
        Err(fault) => {
            notice::settings(&fault, Ok(caller));
            return Err(Problem::refuse(fault));
        },
    };
    send::run(&options, &settings, &caller, repeat)
}

fn load_settings() -> Result<Settings, SettingFault> {
    let settings = Settings::load()?;
    if let Err(error) = notice::clear_settings() {
        output::error(format_args!("cannot clear the settings notice: {error}"));
    }
    Ok(settings)
}
