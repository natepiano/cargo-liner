//! The stored claim of the one delivery to builder.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;

use super::peers::BUILDER;
use super::peers::Machine;
use super::step;
use super::step::StepError;
use crate::mailbox::DELIVERY_FOLDER;

/// The content of the claim file at one time.
pub(super) struct ClaimFile {
    path:  PathBuf,
    claim: Value,
}

impl ClaimFile {
    /// Reads the claim. An absent claim or a second one is an error.
    pub(super) fn read(machine: &Machine) -> Result<Self, StepError> {
        let paths = fs::read_dir(machine.mailbox(BUILDER).join(DELIVERY_FOLDER))?
            .map(|entry| Ok(entry?.path()))
            .collect::<io::Result<Vec<_>>>()?;
        let [path] = paths.as_slice() else {
            return Err(StepError::Unexpected {
                step:  "read the claim".to_owned(),
                found: format!("{paths:?}"),
            });
        };
        Ok(Self {
            path:  path.clone(),
            claim: serde_json::from_slice(&fs::read(path)?)?,
        })
    }

    pub(super) fn state(&self) -> &Value { &self.claim["state"] }

    /// The number of receipt checks that are done or passed.
    pub(super) fn checks_done(&self) -> &Value { &self.claim["checks_done"] }

    /// The place in the transcript from which the next check reads.
    pub(super) fn cursor(&self) -> &Value { &self.claim["route"]["cursor"] }

    /// The bytes of the transcript before the cursor.
    pub(super) fn cursor_offset(&self) -> Result<u64, StepError> {
        self.number("/route/cursor/position/after/offset")
    }

    /// The bytes that the later checks of the claim can read.
    pub(super) fn read_bytes(&self) -> Result<u64, StepError> {
        self.number("/remaining/read_bytes")
    }

    fn number(&self, pointer: &str) -> Result<u64, StepError> {
        self.claim
            .pointer(pointer)
            .and_then(Value::as_u64)
            .ok_or_else(|| StepError::Unexpected {
                step:  pointer.to_owned(),
                found: self.claim.to_string(),
            })
    }

    /// Moves the time of the submission back by `age` and changes no other value. A check that
    /// comes so much later is then due now.
    pub(super) fn submit_earlier(mut self, age: Duration) -> Result<(), StepError> {
        let submitted_at = &mut self.claim["submitted_at"];
        let earlier = submitted_at
            .as_str()
            .and_then(|time| time.parse::<Timestamp>().ok()?.checked_sub(age).ok())
            .ok_or_else(|| StepError::Unexpected {
                step:  "read the time of the submission".to_owned(),
                found: submitted_at.to_string(),
            })?;
        *submitted_at = format!("{earlier:.6}").into();
        fs::write(self.path, self.claim.to_string())?;
        Ok(())
    }

    /// Requires the number of the done checks.
    pub(super) fn require_checks(&self, step: &str, checks: u64) -> Result<(), StepError> {
        step::require(self.checks_done() == checks, step, &self.claim)
    }
}
