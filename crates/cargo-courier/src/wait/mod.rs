//! Wait for mail without loading settings or other commands.

mod codex;
mod constants;
mod mail;
mod pages;
mod waiter;

pub(crate) use waiter::run;
