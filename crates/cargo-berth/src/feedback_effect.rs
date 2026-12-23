//! Whether one `PostToolUse` feedback stops the run, and why.
//!
//! A front end reads this from the response in place of the prose. A change to the wording then
//! never changes which feedback stops the run, or for which cause.

use std::collections::BTreeSet;

use serde::Serialize;

/// One condition that stops the run.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StopCause {
    /// The command wrote a path that another holder protects.
    Incursion,
    /// A reservation could not widen, because another run holds the path.
    ScopeOverlap,
    /// More than one reservation can own the changed paths.
    AttributionRequired,
    /// A second run cannot take or widen a reservation in this worktree.
    ScopeAcquisitionRefused,
    /// No current board could confirm whether a reported incursion still stands.
    IncursionUnverified,
    /// The reservation history is not valid.
    HistoryUnreadable,
    /// The hook could not read its input.
    PayloadUnreadable,
    /// The hook could not enter the folder of the command.
    FolderUnavailable,
}

/// Every cause of one stop, each one time.
///
/// Only [`FeedbackEffect`] builds this list, so a stop without a cause cannot exist.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub(crate) struct StopCauses(BTreeSet<StopCause>);

/// Whether one `PostToolUse` feedback tells the run to stop changing this worktree.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FeedbackEffect {
    /// The feedback names conditions the run must resolve before it changes anything more.
    Stop(StopCauses),
    /// The feedback informs the run, and the run continues.
    Notice,
}

impl FeedbackEffect {
    /// Stop the run for one cause.
    pub(crate) fn stop(cause: StopCause) -> Self { Self::from(BTreeSet::from([cause])) }

    /// The causes a front end reads, which only a stop has.
    pub(crate) const fn stop_causes(&self) -> Option<&StopCauses> {
        match self {
            Self::Stop(stop_causes) => Some(stop_causes),
            Self::Notice => None,
        }
    }
}

impl From<BTreeSet<StopCause>> for FeedbackEffect {
    /// Feedback without a cause for a stop is a notice.
    fn from(causes: BTreeSet<StopCause>) -> Self {
        if causes.is_empty() {
            Self::Notice
        } else {
            Self::Stop(StopCauses(causes))
        }
    }
}
