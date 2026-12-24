//! The `prompt hold` and `prompt settle` commands.

use std::process::ExitCode;

use crate::cli::arguments::Arguments;
use crate::config::Settings;

pub(super) fn run_hold(arguments: Arguments, _: &Settings) -> ExitCode { arguments.not_built() }

pub(super) fn run_settle(arguments: Arguments, _: &Settings) -> ExitCode { arguments.not_built() }
