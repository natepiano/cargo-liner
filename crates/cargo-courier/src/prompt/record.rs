//! The `prompt record` command.

use std::process::ExitCode;

use crate::cli::arguments::Arguments;
use crate::config::Settings;

pub(super) fn run(arguments: Arguments, _: &Settings) -> ExitCode { arguments.not_built() }
