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

#[cfg_attr(not(test), expect(dead_code, reason = "first user: the Codex route"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RejectionReason {
    NotBuilt,
    /// The Courier made no request that can go to the recipient, with the text of `cause`.
    NoRequest(String),
    /// A failure with proof that no byte left, with the text of `cause`.
    NothingWritten(String),
    /// An explicit error reply of the peer.
    Refused,
    /// `before_write` returned `PreWrite::Stop`.
    Stopped,
}

#[expect(dead_code, reason = "first user: the Codex route")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UncertainReason {
    /// The deadline passed after the first byte could leave.
    Deadline,
    /// The connection closed before a reply.
    Disconnected,
    /// The reply is not in a known form.
    UnknownReply,
}

#[cfg_attr(not(test), expect(dead_code, reason = "first user: the receipt check"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiptCheck {
    /// The conversation recorded the complete input.
    Confirmed,
    /// The records after the cursor do not hold the input. This never means failure.
    NotFound,
    Stopped(StopReason),
}

/// Why a receipt check cannot give an answer.
#[expect(dead_code, reason = "first user: the receipt check")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    NotBuilt,
    /// A different file is at the path of the record.
    Replaced,
    /// The file is shorter than the cursor.
    Truncated,
    /// The cursor is not at the start of a record.
    PositionLost,
    Compressed,
    OversizedRecord,
    /// The read allowance has too few bytes.
    Allowance,
    Deadline,
    Unreadable,
}

/// The text of `error` and of each error below it.
pub(super) fn cause(error: impl Into<Error>) -> String { format!("{:#}", error.into()) }
