//! Requests between machines and the `receive` command.

use std::process::ExitCode;

use crate::cli::arguments::Arguments;
use crate::config::Settings;

pub(crate) fn run(arguments: Arguments, _: &Settings) -> ExitCode { arguments.not_built() }
