//! Select candidate tickets for one style unit.

pub(crate) mod busy;
pub(crate) mod constants;
mod held;
pub(crate) mod proposal_header;
pub(crate) mod proposals;
pub(crate) mod ranking;
pub(crate) mod reply;
pub(crate) mod request;
pub(crate) mod selection;
pub(crate) mod slices;
pub(crate) mod state;
pub(crate) mod tickets;

use std::ffi::OsString;
use std::process::ExitCode;

use request::UnitRequest;

pub(crate) const SUBCOMMAND: &str = "queue";

pub(crate) fn run(arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match UnitRequest::parse(arguments, SUBCOMMAND).and_then(UnitRequest::answer_queue) {
        Ok(code) => code,
        Err(error) => {
            eprintln!(
                "cargo-style: {}",
                crate::error_chain(&error).replace(['\r', '\n'], " ")
            );
            ExitCode::FAILURE
        },
    }
}
