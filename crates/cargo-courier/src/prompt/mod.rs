//! The `prompt` command and its three parts.

mod codex;
mod constants;
mod record;

use std::ffi::OsStr;
use std::process::ExitCode;

pub(crate) use codex::settle_pass;
pub(crate) use constants::AT;
use constants::HOLD;
use constants::HOLD_COMMAND;
pub(crate) use constants::NATIVE;
pub(crate) use constants::RECORD;
use constants::RECORD_COMMAND;
pub(crate) use constants::RECORD_TIMEOUT;
use constants::SETTLE;
use constants::SETTLE_COMMAND;

use crate::cli::arguments::Arguments;
use crate::config::Settings;

pub(crate) fn run(mut arguments: Arguments, settings: &Settings) -> ExitCode {
    let word = arguments.take_word();
    match word.as_deref().and_then(OsStr::to_str) {
        Some(RECORD) => record::run(arguments.renamed(RECORD_COMMAND), settings),
        Some(HOLD) => codex::run_hold(arguments.renamed(HOLD_COMMAND), settings),
        Some(SETTLE) => codex::run_settle(arguments.renamed(SETTLE_COMMAND), settings),
        _ => arguments.usage_error(format_args!(
            "the next word must be `{RECORD}`, `{HOLD}` or `{SETTLE}`"
        )),
    }
}
