//! Whether one `PostToolUse` feedback stops the run, and why.
//!
//! A front end reads this from the response in place of the prose. A change to the wording then
//! never changes which feedback stops the run, or for which cause.

use std::collections::BTreeSet;

use serde::Serialize;

/// One condition that stops the run.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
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
    /// The hook could not confirm that a recorded incursion is still open.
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

/// The lines of one feedback, and the causes its stop lines give.
///
/// A stop line enters only together with its cause. A new stop line can then never leave the
/// feedback a notice.
#[derive(Debug, Default)]
pub(crate) struct FeedbackLines {
    stop_causes:  BTreeSet<StopCause>,
    stop_lines:   Vec<String>,
    notice_lines: Vec<String>,
}

impl FeedbackLines {
    /// State one line that stops the run, with its cause.
    pub(crate) fn stop(&mut self, cause: StopCause, line: String) {
        self.stop_causes.insert(cause);
        self.stop_lines.push(line);
    }

    /// Keep the cause of a stop line that the reader already received.
    pub(crate) fn told_stop(&mut self, cause: StopCause) { self.stop_causes.insert(cause); }

    /// State one line that lets the run continue.
    pub(crate) fn notice(&mut self, line: String) { self.notice_lines.push(line); }

    /// Return every cause, and every line with the lines of a stop first.
    pub(crate) fn into_causes_and_lines(self) -> (BTreeSet<StopCause>, Vec<String>) {
        let mut lines = self.stop_lines;
        lines.extend(self.notice_lines);
        (self.stop_causes, lines)
    }
}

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

    /// Stop the run for `cause` also, beside each cause that the feedback already has.
    pub(crate) fn with_cause(self, cause: StopCause) -> Self {
        let mut causes = match self {
            Self::Stop(StopCauses(causes)) => causes,
            Self::Notice => BTreeSet::new(),
        };
        causes.insert(cause);
        Self::from(causes)
    }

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

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        reason = "tests should panic on unexpected values"
    )]

    use std::collections::BTreeSet;

    use serde_json::Value;

    use super::StopCause;

    const JSON_CONTRACT: &str = include_str!("../../../docs/cargo-berth/as-built/json-contract.md");

    /// The table in the JSON contract names every cause a front end can read, and no other value.
    #[test]
    fn the_contract_table_names_every_stop_cause() {
        let schema = schemars::schema_for!(StopCause);
        let values = schema
            .get("oneOf")
            .and_then(Value::as_array)
            .expect("the schema should list each cause")
            .iter()
            .map(|value| value["const"].as_str().expect("a cause should be text"))
            .collect::<BTreeSet<_>>();
        let documented = JSON_CONTRACT
            .lines()
            .skip_while(|line| *line != "| Value | Cause | Text line |")
            .skip(2)
            .map_while(|line| line.strip_prefix("| `")?.split_once('`'))
            .map(|(value, _)| value)
            .collect::<BTreeSet<_>>();

        assert_eq!(documented, values);
    }
}
