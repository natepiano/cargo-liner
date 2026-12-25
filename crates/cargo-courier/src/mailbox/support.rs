//! What several parts of a mailbox do with an error that changes no result.

use anyhow::Error;

use crate::cli;
use crate::constants::PROGRAM;

/// Prints `error` with its causes on stderr.
pub(super) fn print_with_causes(error: impl Into<Error>) {
    let error: Error = error.into();
    cli::print_error(format_args!("{PROGRAM}: {error:#}"));
}

/// Prints the error of `result` with its causes on stderr.
pub(super) fn print_failure<E: Into<Error>>(result: Result<(), E>) {
    if let Err(error) = result {
        print_with_causes(error);
    }
}
