//! The `prompt` command and its three parts.

mod codex;
mod record;

use std::ffi::OsStr;
use std::process::ExitCode;

use crate::cli::arguments::Arguments;
use crate::config::Settings;

pub(crate) fn run(mut arguments: Arguments, settings: &Settings) -> ExitCode {
    let word = arguments.take_word();
    match word.as_deref().and_then(OsStr::to_str) {
        Some("record") => record::run(arguments.renamed("prompt record"), settings),
        Some("hold") => codex::run_hold(arguments.renamed("prompt hold"), settings),
        Some("settle") => codex::run_settle(arguments.renamed("prompt settle"), settings),
        _ => arguments.usage_error("the next word must be `record`, `hold` or `settle`"),
    }
}
