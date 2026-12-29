//! Start one waiter for the agent that called the hook.

mod agent;
mod event;
mod prompt;

pub(crate) use event::run;
