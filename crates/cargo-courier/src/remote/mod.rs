//! Requests between machines and the `receive` command.

mod answer;
mod constants;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod fixture;
mod line;
mod protocol;
mod receive;
mod ssh;

pub(crate) use answer::Answer;
pub(crate) use protocol::Action;
pub(crate) use protocol::Mail;
pub(crate) use receive::run;
pub(crate) use ssh::Ssh;
pub(crate) use ssh::SshError;
