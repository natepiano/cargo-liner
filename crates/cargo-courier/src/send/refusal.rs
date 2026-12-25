//! The refusal of a message.

use std::fmt::Display;
use std::process::ExitCode;

use super::options::OptionError;
use super::options::SendOptions;
use crate::address::AddressError;
use crate::cli;
use crate::cli::arguments::Arguments;
use crate::cli::recipient_options::RecipientError;
use crate::outcome::Outcome;
use crate::outcome::Report;

/// Reads the options and refuses the message, because `error` leaves the settings unknown.
pub(crate) fn run_without_settings(arguments: Arguments, error: impl Display) -> ExitCode {
    match SendOptions::read(&arguments) {
        Ok(_) => refuse(error),
        Err(error) => reject(arguments, error),
    }
}

/// An option or a recipient that `send` knows and does not act on gives a result line, and so does
/// an ID that a program made in another form. Each other error is a usage error.
pub(super) fn reject(arguments: Arguments, error: OptionError) -> ExitCode {
    match error {
        OptionError::NotHandled(_)
        | OptionError::Id(_)
        | OptionError::Recipient(RecipientError::Address(
            AddressError::NoConversation(_) | AddressError::NotDelivered(_),
        )) => refuse(error),
        error => arguments.usage_error(error),
    }
}

pub(super) fn refuse(detail: impl Display) -> ExitCode {
    cli::print(&Report::new(Outcome::Refused, detail.to_string()))
}
