//! What several parts of a mailbox do with an error.

use std::error;

use anyhow::Chain;
use anyhow::Error;

use crate::cli;
use crate::constants::PROGRAM;

/// The text of `error` and of each error below it.
pub(crate) fn text_with_causes(error: &(dyn error::Error + 'static)) -> String {
    let texts: Vec<_> = Chain::new(error).map(ToString::to_string).collect();
    texts.join(": ")
}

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
