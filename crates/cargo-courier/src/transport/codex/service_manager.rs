//! Bounded service commands and the properties of their replies.

use std::env;
use std::io::Error;

use super::server_constants::COMMAND_BYTES;
use crate::budget::Budget;
use crate::transport::RouteError;
use crate::wake::constants::PATH_VARIABLE;
use crate::wake::constants::SYSTEMCTL;
use crate::wake::constants::SYSTEMD_RUN;
use crate::wake::program;
use crate::wake::timer::TimerError;

pub(super) fn launch(arguments: &[String], budget: &mut Budget) -> Result<(), RouteError> {
    let words = arguments.iter().map(String::as_str).collect::<Vec<_>>();
    command(SYSTEMD_RUN, &words, budget)?;
    Ok(())
}

pub(super) fn control(args: &[&str], budget: &mut Budget) -> Result<String, RouteError> {
    command(SYSTEMCTL, args, budget)
}

fn command(name: &'static str, args: &[&str], budget: &mut Budget) -> Result<String, RouteError> {
    let program = program::find(&env::var_os(PATH_VARIABLE).unwrap_or_default(), name)
        .map_err(Error::other)?;
    let bytes = program::service_command(&program, args, COMMAND_BYTES, budget).map_err(
        |error| match error {
            TimerError::Deadline(error) => RouteError::Deadline(error),
            TimerError::Unreadable { source, .. } => source.into(),
            error => RouteError::Read(Error::other(error)),
        },
    )?;
    String::from_utf8(bytes).map_err(|error| Error::other(error).into())
}

pub(super) fn property<'a>(answer: &'a str, key: &str) -> Result<&'a str, RouteError> {
    let mut values = answer
        .lines()
        .filter_map(|line| line.strip_prefix(key)?.strip_prefix('='));
    match (values.next(), values.next()) {
        (Some(value), None) => Ok(value),
        _ => Err(RouteError::NoServer),
    }
}
