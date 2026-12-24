//! The `send` command.

mod body;
mod constants;
mod options;

use std::fmt::Display;
use std::process::ExitCode;

use body::BodyError;
use options::OptionError;
use options::SendOptions;

use crate::cli;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants::PROGRAM;
use crate::outcome::Outcome;
use crate::outcome::Report;

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let options = match SendOptions::read(&arguments) {
        Ok(options) => options,
        Err(error @ OptionError::NotHandled(_)) => return refuse(error),
        Err(error) => return arguments.usage_error(error),
    };
    match options.body.read(settings.body_bytes) {
        Ok(_) => refuse(format!("{PROGRAM} send cannot deliver yet")),
        Err(error @ BodyError::TooLarge { .. }) => refuse(error),
        Err(error) => arguments.usage_error(error),
    }
}

fn refuse(detail: impl Display) -> ExitCode {
    cli::print(&Report::new(Outcome::Refused, detail.to_string()))
}
