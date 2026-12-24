//! Check a Cargo workspace with the verification script.

mod call;
#[cfg(test)]
mod cargo_command;
#[cfg(test)]
mod child_output;
mod cli;
mod constants;
#[cfg(test)]
mod lint_result;
#[cfg(test)]
mod results;
mod settings;
#[cfg(test)]
mod step_output;
mod verify_script;
mod workspace;

use std::process::ExitCode;

use call::Request;
use cli::Refusal;
use constants::REFUSAL_STATUS;
use settings::SettingsError;
use verify_script::StartError;

#[derive(Debug, thiserror::Error)]
enum InspectError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error(transparent)]
    Start(#[from] StartError),
}

impl InspectError {
    fn status(&self) -> ExitCode {
        match self {
            Self::Refused(_) | Self::Settings(_) => ExitCode::from(REFUSAL_STATUS),
            Self::Start(_) => ExitCode::FAILURE,
        }
    }
}

fn run() -> Result<(), InspectError> {
    let words: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = words.iter().map(String::as_str).collect();
    let call = cli::parse(&args, workspace::open, workspace::OpenedWorkspace::members)?;
    if let Request::Help(topic) = call.request {
        println!("{}", topic.text());
        return Ok(());
    }
    Err(verify_script::replace(&settings::load()?, &words).into())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            error.status()
        },
    }
}
