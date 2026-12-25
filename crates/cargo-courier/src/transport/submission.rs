//! One submission of a text and what is known about it later.

use anyhow::Error;

use crate::identity::Checksum;
use crate::identity::DeliveryId;

/// The complete text of one delivery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Submission {
    pub(crate) delivery: DeliveryId,
    pub(crate) text:     String,
    pub(crate) checksum: Checksum,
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
    /// The peer accepted the request. This is not a receipt.
    Submitted,
    /// A write is possible.
    Uncertain(UncertainReason),
}

/// Why the recipient got no byte.
#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Codex route"))]
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum RejectionReason {
    #[error("the route is not built")]
    NotBuilt,
    /// The Courier made no request that can go to the recipient, with the text of `cause`.
    #[error("{0}")]
    NoRequest(String),
    /// A failure with proof that no byte left, with the text of `cause`.
    #[error("{0}")]
    NothingWritten(String),
    /// An explicit error reply of the peer.
    #[error("the recipient refused the message")]
    Refused,
    /// `before_write` returned `PreWrite::Stop`.
    #[error("the delivery stopped before its first byte")]
    Stopped,
}

/// Why a submission has no reply that proves its result.
#[expect(dead_code, reason = "first user: the Codex route")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum UncertainReason {
    #[error("the deadline passed after the write could begin")]
    Deadline,
    #[error("the connection closed before a reply")]
    Disconnected,
    #[error("the reply is not in a known form")]
    UnknownReply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiptCheck {
    /// The conversation recorded the complete input.
    Confirmed,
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
pub(super) fn cause(error: impl Into<Error>) -> String { format!("{:#}", error.into()) }
