//! The checks of each step of a scenario.

use std::fmt::Display;
use std::io;
use std::process::Output;

use crate::constants::SEND_ID;
use crate::constants::SEND_STATE;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;

/// Why a scenario stopped.
#[derive(Debug, thiserror::Error)]
pub(super) enum StepError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("no record of `{name}`: {source}")]
    Record { name: String, source: io::Error },
    #[error("{step}: not the expected result: {found}")]
    Unexpected { step: String, found: String },
    /// The first failure of a report.
    #[error("{0}")]
    Failed(String),
    #[error("a thread of the scenario stopped")]
    Thread,
}

/// Gives an error with `found` when the result of `step` is not the expected one.
pub(super) fn require(holds: bool, step: &str, found: impl Display) -> Result<(), StepError> {
    if holds {
        Ok(())
    } else {
        Err(StepError::Unexpected {
            step:  step.to_owned(),
            found: found.to_string(),
        })
    }
}

pub(super) fn require_success(step: &str, output: &Output) -> Result<(), StepError> {
    require(output.status.success(), step, format_args!("{output:?}"))
}

/// Requires the header of `outcome` and the `SEND_STATE` of `send` or `status`, and gives the ID of
/// the message.
pub(super) fn require_result(
    step: &str,
    output: &Output,
    outcome: Outcome,
    delivery_state: DeliveryState,
) -> Result<String, StepError> {
    let text = String::from_utf8_lossy(&output.stdout);
    let value = |label: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(label)?.strip_prefix(": "))
    };
    let holds = value(outcome.header()).is_some()
        && value(SEND_STATE) == Some(delivery_state.to_string().as_str());
    require(holds, step, format_args!("{output:?}"))?;
    Ok(value(SEND_ID).unwrap_or_default().to_owned())
}
