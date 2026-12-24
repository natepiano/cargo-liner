//! The `send` command.

mod body;
mod constants;
mod options;

use std::fmt::Display;
use std::process::ExitCode;

use body::BodyError;
use options::OptionError;
use options::SendOptions;

use crate::address::AddressError;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::Arguments;
use crate::cli::recipient_options::RecipientError;
use crate::config::Settings;
use crate::constants::LONGEST_DEADLINE;
use crate::constants::PROGRAM;
use crate::outcome::Outcome;
use crate::outcome::Report;

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let options = match SendOptions::read(&arguments) {
        Ok(options) => options,
        Err(
            error @ (OptionError::NotHandled(_)
            | OptionError::Recipient(RecipientError::Address(AddressError::NotDelivered(_)))),
        ) => return refuse(error),
        Err(error) => return arguments.usage_error(error),
    };
    // The caller can take its time to write the body, so only the size has a limit here.
    let mut budget = Budget::for_attempt(settings, settings.new_attempt(LONGEST_DEADLINE));
    match options.body.read(settings.body_bytes, &mut budget) {
        Ok(_) => refuse(format!("{PROGRAM} send cannot deliver yet")),
        Err(error @ BodyError::TooLarge { .. }) => refuse(error),
        Err(error) => arguments.usage_error(error),
    }
}

fn refuse(detail: impl Display) -> ExitCode {
    cli::print(&Report::new(Outcome::Refused, detail.to_string()))
}
