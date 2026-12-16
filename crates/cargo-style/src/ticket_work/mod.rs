//! Prepare operations on a ticket from inputs supplied by the ticket owner.

mod verify;

use std::ffi::OsString;
use std::io;
use std::process::ExitCode;

use serde::Deserialize;

use self::verify::VerifyInput;
use self::verify::VerifyPlan;
use crate::error_chain;
use crate::finding_source::FindingSourceFailure;

pub(crate) const SUBCOMMAND: &str = "ticket-work";

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum Request {
    VerifyPlan(VerifyInput),
}

#[derive(Debug, thiserror::Error)]
enum RequestError {
    #[error("ticket-work takes one JSON request on stdin")]
    Arguments,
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
    let reply = match request {
        Request::VerifyPlan(input) => VerifyPlan::read(&input)?,
    };
    serde_json::to_writer(io::stdout().lock(), &reply).map_err(RequestError::Encode)
}
