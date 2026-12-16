//! Prepare operations on a ticket from inputs supplied by the ticket owner.

mod checkpoint;
mod gate;
mod verify;

use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

use serde::Deserialize;
use serde::Serialize;

use self::checkpoint::Checkpoint;
use self::checkpoint::Recovery;
use self::gate::GateInput;
use self::verify::VerifyInput;
use self::verify::VerifyPlan;
use crate::error_chain;
use crate::finding_source::FindingSourceFailure;

pub(crate) const SUBCOMMAND: &str = "ticket-work";

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    Checkpoint(Checkpoint),
    GatePlan(GateInput),
    Recover(Recovery),
    VerifyPlan(VerifyInput),
}

#[derive(Debug, thiserror::Error)]
enum RequestError {
    #[error("ticket-work takes one JSON request on stdin")]
    Arguments,
    #[error("git status returned an incomplete path record")]
    Status,
    #[error("cannot decode the ticket-work request")]
    Decode(#[source] serde_json::Error),
    #[error("cannot write the ticket-work reply")]
    Encode(#[source] serde_json::Error),
    #[error(transparent)]
    Source(#[from] FindingSourceFailure),
    #[error("cannot read manifest {path}")]
    Manifest {
        path:   String,
        #[source]
        source: Box<toml::de::Error>,
    },
}

pub(crate) fn run(mut arguments: impl Iterator<Item = OsString>) -> ExitCode {
    match answer(arguments.next().as_ref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cargo-style: {}", error_chain(&error));
            ExitCode::from(2)
        },
    }
}

fn answer(argument: Option<&OsString>) -> Result<(), RequestError> {
    if argument.is_some() {
        return Err(RequestError::Arguments);
    }
    let request = serde_json::from_reader(io::stdin().lock()).map_err(RequestError::Decode)?;
    match request {
        Request::Checkpoint(input) => reply(&input.next()?),
        Request::GatePlan(input) => reply(&input.plan()?),
        Request::Recover(input) => reply(&input.plan()),
        Request::VerifyPlan(input) => reply(&VerifyPlan::read(&input)?),
    }
}

fn reply(value: &impl Serialize) -> Result<(), RequestError> {
    serde_json::to_writer(io::stdout().lock(), value).map_err(RequestError::Encode)
}
