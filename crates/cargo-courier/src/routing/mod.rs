//! The routing index and the `staff-index` command.

mod command;
mod constants;
mod error;
mod lookup;
mod sender;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod sender_tests;
mod staff_index;
mod staff_row;

pub(crate) use command::run;
pub(crate) use error::RoutingError;
pub(crate) use lookup::Duty;
pub(crate) use lookup::DutyHolder;
pub(crate) use lookup::Recipient;
pub(crate) use lookup::Scope;
pub(crate) use lookup::duty_holder;
pub(crate) use lookup::resolve_here;
pub(crate) use lookup::resolve_recipient;
pub(crate) use sender::SenderError;
pub(crate) use sender::SenderName;
pub(crate) use sender::resolve_sender;
