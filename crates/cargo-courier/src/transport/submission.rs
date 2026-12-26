//! One submission of a text and what is known about it later.

use std::io::Error;
use std::io::ErrorKind;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::message::Timestamp;
use crate::stream::WriteError;

/// The complete text of one delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Submission {
    pub(crate) delivery: DeliveryId,
    pub(crate) text:     String,
    pub(crate) checksum: Checksum,
}

#[cfg(test)]
impl Submission {
    pub(super) fn of(text: &str) -> Self {
        Self {
            delivery: DeliveryId::new(),
            text:     text.to_owned(),
            checksum: Checksum::of(text),
        }
    }
}

/// What identifies the input that a submission makes in the record of its recipient. It holds no
/// part of the text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExpectedText {
    checksum:   Checksum,
    /// The bytes of the text as a JSON string, with its quotes.
    json_bytes: u64,
}

impl ExpectedText {
    pub(super) fn of(text: &str) -> Self {
        Self {
            checksum:   Checksum::of(text),
            json_bytes: Value::from(text).to_string().len() as u64,
        }
    }

    pub(super) const fn json_bytes(&self) -> u64 { self.json_bytes }

    /// Whether `text` is the complete text.
    pub(super) fn is(&self, text: &str) -> bool { Checksum::of(text) == self.checksum }
}

/// The answer of the caller immediately before the first byte leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreWrite {
    Proceed,
    Stop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SubmitResult {
    /// Proof exists that the recipient got no byte.
    Rejected(RejectionReason),
    /// Nothing went out. The route takes the message from this time.
    Later(Timestamp),
    /// The queue of the recipient took the message. Only a receipt check can show more.
    Submitted,
    /// A write is possible.
    Uncertain(UncertainReason),
}

impl From<WriteError> for SubmitResult {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::NothingWritten(error) => Self::Rejected(nothing_written(error)),
            WriteError::Partial(error) => {
                Self::Uncertain(UncertainReason::of_partial_write(&error))
            },
        }
    }
}

/// Why the recipient got no byte.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RejectionReason {
    /// The Courier made no request that can go to the recipient, with the text of `cause`.
    #[error("{0}")]
    NoRequest(String),
    /// A failure with proof that no byte left, with the text of `cause`.
    #[error("{0}")]
    NothingWritten(String),
    /// The search for the process of the recipient stopped at this limit before the write. The same
    /// limit in the proof of the route gives `RouteError::SessionRecordsTooLarge`.
    #[error("the session records have more than {0} bytes")]
    SessionRecordsTooLarge(u64),
    /// An explicit error reply of the peer.
    #[error("the recipient refused the message")]
    Refused,
    /// `before_write` returned `PreWrite::Stop`.
    #[error("the delivery stopped before its first byte")]
    Stopped,
}

/// Why the result of a submission is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum UncertainReason {
    #[error("the time limit passed during the write of the message")]
    Deadline,
    #[error("the connection closed during the write of the message")]
    Disconnected,
    /// The write is complete. Only a receipt check can show more.
    #[error("the write of the message is complete, and no proof of its arrival was found")]
    Unproven,
}

impl UncertainReason {
    /// The reason when `error` stopped a write after its first byte.
    fn of_partial_write(error: &Error) -> Self {
        if error.kind() == ErrorKind::TimedOut {
            Self::Deadline
        } else {
            Self::Disconnected
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiptCheck {
    /// The conversation recorded the complete input.
    Confirmed,
    /// The input queue of the conversation got the complete input. No record shows that the
    /// conversation read it.
    Queued,
    /// The input queue got the complete input, and then the check stopped before the last record.
    QueuedThenStopped(StopReason),
    /// The records after the cursor do not hold the input. This never means failure.
    NotFound,
    Stopped(StopReason),
}

/// Why a receipt check cannot give an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum StopReason {
    #[error("the receipt check is not built")]
    NotBuilt,
    #[error("another file is in the place of the record of the conversation")]
    Replaced,
    /// The file is shorter than the cursor.
    #[error("the record of the conversation is shorter than before")]
    Truncated,
    /// The cursor is not at the start of a record.
    #[error("the position in the record of the conversation is lost")]
    PositionLost,
    #[error("the record of the conversation is compressed")]
    Compressed,
    #[error("an entry of the record of the conversation is too large")]
    OversizedRecord,
    /// The read allowance has too few bytes.
    #[error("the read limit is too small for the receipt check")]
    Allowance,
    #[error("the deadline passed during the receipt check")]
    Deadline,
    #[error("the record of the conversation cannot be read")]
    Unreadable,
}

/// The text of `error` and of each error below it.
pub(super) fn cause(error: impl Into<anyhow::Error>) -> String { format!("{:#}", error.into()) }

/// The reason when `error` is the proof that no byte left.
pub(super) fn nothing_written(error: impl Into<anyhow::Error>) -> RejectionReason {
    RejectionReason::NothingWritten(cause(error))
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::UncertainReason;

    #[test]
    fn an_incomplete_write_keeps_its_reason() {
        for (kind, expected) in [
            (ErrorKind::TimedOut, UncertainReason::Deadline),
            (ErrorKind::BrokenPipe, UncertainReason::Disconnected),
        ] {
            assert_eq!(UncertainReason::of_partial_write(&kind.into()), expected);
        }
    }
}
