//! The `send` command.

mod body;
mod constants;
mod decision;
mod direct;
mod options;
mod refusal;
mod report;

use std::process::ExitCode;

use body::BodyError;
pub(crate) use constants::TEXT;
pub(crate) use constants::URGENT;
use decision::Draft;
use options::SendOptions;
pub(crate) use refusal::run_without_settings;

use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants::LONGEST_DEADLINE;
use crate::message::Timestamp;

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let options = match SendOptions::read(&arguments) {
        Ok(options) => options,
        Err(error) => return refusal::reject(arguments, error),
    };
    // The caller can take its time to write the body, so only the size has a limit here.
    let mut budget = Budget::for_attempt(settings, settings.new_attempt(LONGEST_DEADLINE));
    let body = match options.body.read(settings.body_bytes, &mut budget) {
        Ok(body) => body,
        Err(error @ BodyError::TooLarge { .. }) => return refusal::refuse(error),
        Err(error) => return arguments.usage_error(error),
    };
    let draft = Draft {
        id_source: options.id_source,
        recipient: options.recipient,
        body,
        urgent: options.urgent,
        protection: options.protection,
        timeout: options.timeout,
    };
    cli::print(&decision::decide(draft, Timestamp::now(), settings))
}
