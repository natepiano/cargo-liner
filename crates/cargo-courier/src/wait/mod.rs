//! Wait for mail without loading settings or other commands.

mod codex;
pub(crate) mod constants;
mod direct;
mod mail;
mod pages;
pub(crate) mod signals;
mod waiter;

pub(crate) use direct::RecipientState;
pub(crate) use direct::notify;
pub(crate) use waiter::run;
