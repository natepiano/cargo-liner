//! The header and the reply of a request. Each one is one line of JSON.

use serde::Deserialize;
use serde::Serialize;
use serde_json::Error;

use super::answer::Answer;
use super::constants::LINE_END;
use super::constants::PROTOCOL_VERSION;
use super::constants::RECEIVE;
use crate::budget::RemainingBudget;
use crate::constants::PROGRAM;
use crate::identity::Checksum;
use crate::identity::MessageId;
use crate::mailbox::AdmitRequest;
use crate::mailbox::ResultQuery;
use crate::message::Timestamp;

/// The header. For `Action::New` and `Action::Retry`, the text of the message follows it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Request {
    #[serde(rename = "v")]
    pub(super) version:          u64,
    pub(super) settings_version: u64,
    pub(super) sender_clock:     Timestamp,
    pub(super) remaining:        RemainingBudget,
    #[serde(flatten)]
    pub(super) action:           Action,
}

/// What the receiver does.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Action {
    New(Box<Mail>),
    /// The same as `New` for a message that the mailbox can have. A message that is too old gets
    /// its stored result.
    Retry(Box<Mail>),
    /// Changes nothing.
    Status(ResultQuery),
}

impl Action {
    pub(super) const fn id(&self) -> MessageId {
        match self {
            Self::New(mail) | Self::Retry(mail) => mail.admit_request.message.id,
            Self::Status(query) => query.id,
        }
    }
}

/// A message and the facts for its text.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Mail {
    /// The body of its message is empty, because the text comes after the header.
    #[serde(flatten)]
    pub(super) admit_request: AdmitRequest,
    pub(super) body_bytes:    u64,
    pub(super) body_checksum: Checksum,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Reply {
    #[serde(rename = "v")]
    pub(super) version:    u64,
    /// Absent when the receiver could not read the header.
    pub(super) id:         Option<MessageId>,
    #[serde(flatten)]
    pub(super) answer:     Answer,
    /// All bytes that the receiver read for this request.
    pub(super) bytes_read: u64,
}

/// The first line that `receive` writes. The sender gives no byte of a request before this line, so
/// a request never goes to another program.
pub(super) fn ready_line() -> String { format!("{PROGRAM} {RECEIVE} {PROTOCOL_VERSION}") }

/// The JSON of a header or a reply with its line end.
pub(super) fn to_line(value: &impl Serialize) -> Result<Vec<u8>, Error> {
    let mut line = serde_json::to_vec(value)?;
    line.push(LINE_END);
    Ok(line)
}
