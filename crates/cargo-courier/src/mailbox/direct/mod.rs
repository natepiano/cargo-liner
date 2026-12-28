//! The repeat count for direct mail and the later checks of mail without proof of arrival.
//!
//! The mailbox of the recipient keeps one record for each such message, and the record holds no
//! body. It ends when a check finds the proof, or when the sender or the owner has a notice.

mod check;
mod count;
mod store;

pub(crate) use check::DirectCheck;
pub(crate) use check::DirectContext;
pub(crate) use check::DirectNotice;
pub(crate) use count::DirectCount;
pub(crate) use count::count;
pub(crate) use count::take_back;
use serde::Deserialize;
use serde::Serialize;
pub(crate) use store::KeepError;
pub(crate) use store::UnprovenMail;
pub(crate) use store::keep;
#[cfg(test)]
pub(crate) use store::keep_in;

use super::claim::Cause;
use super::claim::ClaimFacts;
use super::claim::Sent;
use crate::message::ReplyRoute;
use crate::message::Sender;
use crate::message::Timestamp;
use crate::transport::ExpectedText;

/// The record of one direct message that went out with no proof of its arrival.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DirectClaim {
    pub(super) facts:  ClaimFacts,
    pub(super) sent:   Sent,
    pub(super) direct: DirectFacts,
}

/// What only the record of a direct message has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DirectFacts {
    mail:             DirectMail,
    expected_text:    ExpectedText,
    queue_row:        QueueRow,
    pub(super) stage: DirectStage,
}

/// The names that the notice about a direct message has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectMail {
    sender:      Sender,
    /// The recipient address as the sender wrote it.
    to:          String,
    /// Absent when a reply cannot reach the sender.
    reply_route: Option<ReplyRoute>,
}

/// Whether a check found the message in the input queue of its recipient. The next check starts
/// after that row, so only this value remembers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum QueueRow {
    NotSeen,
    Seen,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DirectStage {
    Checking,
    /// No check follows. The record waits for its notice.
    Ended {
        result:     DirectResult,
        checked_at: Timestamp,
    },
}

/// What the last check of a direct message found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "cause",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum DirectResult {
    /// The process that had the conversation at the submission ended.
    ProcessEnded,
    /// The process still runs, and its input queue had the message.
    Queued,
    /// The process still runs, and nothing shows the message.
    NoRecord,
    /// The Codex queue accepted the message and keeps it after the process ends.
    KeptInCodexQueue,
    /// No reply proves that the Codex queue accepted the message.
    CodexQueueUnknown,
    /// The check has no answer.
    CheckStopped(Cause),
}
