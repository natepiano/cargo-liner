//! The session records that Claude writes for its processes.

use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::constants::RECORD_LIMITS;
use crate::bounded;
use crate::bounded::ReadError;
use crate::bounded::json_shape;
use crate::bounded::json_shape::JsonError;
use crate::budget::Budget;
use crate::process::Pid;
use crate::process::ProcessStart;
use crate::support::regular_file;

/// The part of a session record that identifies the conversation of a process.
///
/// The record of an earlier process with the same `Pid` can stay, so a user must also compare the
/// start.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionRecord {
    pub(crate) pid:                   Pid,
    pub(crate) session_id:            String,
    pub(crate) proc_start:            ProcessStart,
    /// `null` when the process accepts no messages. Only the search for a recipient uses the path,
    /// so another form does not make the record unusable for a sender.
    #[serde(default)]
    pub(super) messaging_socket_path: Value,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RecordError {
    #[error("the session record does not exist")]
    Absent,
    #[error("the session record is not readable")]
    Read(#[from] ReadError),
    #[error("the session record has an unknown form")]
    Form(#[from] JsonError),
    #[error("the `messagingSocketPath` of the session record has an unknown form")]
    Socket,
}

impl From<Error> for RecordError {
    fn from(error: Error) -> Self {
        if error.kind() == ErrorKind::NotFound {
            Self::Absent
        } else {
            Self::Read(ReadError::Io(error))
        }
    }
}

pub(crate) fn read(path: &Path, budget: &mut Budget) -> Result<SessionRecord, RecordError> {
    let text = bounded::read_capped(regular_file::open(path)?, RECORD_LIMITS.bytes, budget)?;
    Ok(json_shape::parse(&text, RECORD_LIMITS)?)
}
