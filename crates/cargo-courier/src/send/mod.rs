//! The `send` command.

mod body;
mod constants;
mod options;
mod refusal;

use std::process::ExitCode;

use body::BodyError;
use options::SendOptions;
pub(crate) use refusal::run_without_settings;

use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants::LONGEST_DEADLINE;
use crate::constants::PROGRAM;

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let options = match SendOptions::read(&arguments) {
        Ok(options) => options,
        Err(error) => return refusal::reject(arguments, error),
    };
    // The caller can take its time to write the body, so only the size has a limit here.
    let mut budget = Budget::for_attempt(settings, settings.new_attempt(LONGEST_DEADLINE));
    match options.body.read(settings.body_bytes, &mut budget) {
        Ok(_) => refusal::refuse(format!("{PROGRAM} send cannot deliver yet")),
        Err(error @ BodyError::TooLarge { .. }) => refusal::refuse(error),
        // The caller can do nothing about this error, so it is no usage error.
        Err(BodyError::Unreadable {
            error: ReadError::Allowance(_),
            ..
        }) => refusal::refuse("`courier.attempt.read_bytes` is too small for the message"),
        Err(error) => arguments.usage_error(error),
    }
}
