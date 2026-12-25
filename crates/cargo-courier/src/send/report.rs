//! The parts of a result that the stored path and the direct path share.

use std::fmt::Display;

use crate::cli;
use crate::constants::PROGRAM;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;
use crate::outcome::Report;

/// The result of a delivery whose outcome is not known. Direct mail that is in the input queue of
/// the recipient is not such a delivery.
pub(super) fn uncertain(state: DeliveryState, action: &str) -> Report {
    Report::new(Outcome::Pending, "the delivery is uncertain".to_owned())
        .with_state(state)
        .with_action(action.to_owned())
}

/// Prints `cause` with each error below it. The result on stdout does not have it.
pub(super) fn print_cause(cause: impl Display) {
    cli::print_error(format_args!("{PROGRAM} send: {cause:#}"));
}
