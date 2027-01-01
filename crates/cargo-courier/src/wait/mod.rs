//! Wait for mail and report unread messages.

mod codex;
pub(crate) mod constants;
mod direct;
mod mail;
mod pages;
pub(crate) mod signals;
mod unread;
mod waiter;

pub(crate) use direct::RecipientState;
pub(crate) use direct::notify;
pub(crate) use waiter::run;
