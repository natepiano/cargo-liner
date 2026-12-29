//! The routing index and the `staff-index` command.

mod command;
mod constants;
mod duty;
mod error;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod fixture;
mod lookup;
mod sender;
mod staff_index;
mod staff_row;

pub(crate) use command::run;
pub(crate) use constants::BUILD;
pub(crate) use constants::CODEX_THREAD;
#[cfg(test)]
pub(crate) use constants::LOOKUP_BYTES;
pub(crate) use duty::Duty;
pub(crate) use duty::DutyHolder;
pub(crate) use duty::duty_holder;
pub(crate) use error::RoutingError;
pub(crate) use lookup::CurrentAccount;
pub(crate) use lookup::CurrentDestination;
pub(crate) use lookup::CurrentMember;
pub(crate) use lookup::EndsError;
pub(crate) use lookup::IndexBuild;
pub(crate) use lookup::MailService;
pub(crate) use lookup::MessageEnds;
pub(crate) use lookup::Recipient;
pub(crate) use lookup::Scope;
pub(crate) use lookup::account_home;
pub(crate) use lookup::current_account;
pub(crate) use lookup::current_member;
pub(crate) use lookup::duty_recipient;
pub(crate) use lookup::mail_service;
pub(crate) use lookup::resolve_ends;
pub(crate) use lookup::resolve_here;
pub(crate) use lookup::resolve_recipient;
pub(crate) use sender::SenderError;
pub(crate) use sender::SenderName;
pub(crate) use sender::resolve_sender;
