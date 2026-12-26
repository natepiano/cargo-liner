//! The result lines and exit codes that callers read.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io;
use std::process::ExitCode;

use serde::Deserialize;
use serde::Serialize;

use crate::constants::SEND_ID;
use crate::constants::SEND_STATE;
use crate::identity::MessageId;

/// The result of a send or a status request. Each header and exit code is a fixed contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The session of the recipient has the message. `DeliveryState` says if a record of it is
    /// proved.
    Sent,
    /// The mailbox has the complete message and a recovery deadline.
    Kept,
    /// The outcome is uncertain. A second send can make a duplicate.
    Pending,
    /// Proof exists that the destination did not accept the message.
    Failed,
    /// Rejected before any write. Nothing is kept.
    Refused,
    /// The repeat rule held this copy.
    Held,
}

impl Outcome {
    pub(crate) const fn header(self) -> &'static str {
        match self {
            Self::Sent => "SENT",
            Self::Kept => "KEPT",
            Self::Pending => "PENDING",
            Self::Failed => "FAILED",
            Self::Refused => "REFUSED",
            Self::Held => "HELD",
        }
    }

    pub(crate) const fn exit_code(self) -> u8 {
        match self {
            Self::Sent | Self::Kept => 0,
            Self::Refused => 2,
            Self::Failed => 3,
            Self::Held => 4,
            Self::Pending => 5,
        }
    }

    /// What the caller knows when the result line does not arrive. Only a proven refusal or a
    /// proven failure stays, because a second send is safe after it.
    const fn without_result_line(self) -> Self {
        match self {
            Self::Refused | Self::Failed => self,
            Self::Sent | Self::Kept | Self::Held | Self::Pending => Self::Pending,
        }
    }
}

/// What a kept message waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HandoffWait {
    /// The recipient is paused or stopped.
    Resume,
    /// The quiet period of the recipient.
    Batch,
    /// The message goes at once. Each report that shows no wait also has this value.
    Nothing,
}

impl HandoffWait {
    /// The value of the line `SEND_HANDOFF`. A message that waits for nothing has no such line.
    const fn word(self) -> Option<&'static str> {
        match self {
            Self::Resume => Some("resume"),
            Self::Batch => Some("batch"),
            Self::Nothing => None,
        }
    }
}

/// How far the delivery of one message is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeliveryState {
    Saved,
    Submitted,
    Confirmed,
    Failed,
    Uncertain,
    Unknown,
}

impl Display for DeliveryState {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Saved => "saved",
            Self::Submitted => "submitted",
            Self::Confirmed => "confirmed",
            Self::Failed => "failed",
            Self::Uncertain => "uncertain",
            Self::Unknown => "unknown",
        })
    }
}

/// One result with the lines that are known about it.
#[derive(Debug)]
pub(crate) struct Report {
    outcome: Outcome,
    detail:  String,
    handoff: HandoffWait,
    id:      Option<MessageId>,
    state:   Option<DeliveryState>,
    action:  Option<String>,
}

impl Report {
    pub(crate) const fn new(outcome: Outcome, detail: String) -> Self {
        Self {
            outcome,
            detail,
            handoff: HandoffWait::Nothing,
            id: None,
            state: None,
            action: None,
        }
    }

    pub(crate) fn with_handoff(self, handoff: HandoffWait) -> Self { Self { handoff, ..self } }

    pub(crate) fn with_id(self, message_id: MessageId) -> Self {
        Self {
            id: Some(message_id),
            ..self
        }
    }

    pub(crate) fn with_state(self, delivery_state: DeliveryState) -> Self {
        Self {
            state: Some(delivery_state),
            ..self
        }
    }

    pub(crate) fn with_action(self, action: String) -> Self {
        Self {
            action: Some(action),
            ..self
        }
    }

    /// Whether the recipient is proved to have a record of the message.
    pub(crate) const fn is_confirmed(&self) -> bool {
        matches!(self.state, Some(DeliveryState::Confirmed))
    }

    /// Writes the header line and then each known line. A reader splits the text at line ends, so
    /// each control character inside `detail` or `action` becomes a space.
    pub(crate) fn write(&self, out: &mut impl io::Write) -> io::Result<()> {
        writeln!(out, "{}: {}", self.outcome.header(), one_line(&self.detail))?;
        if let Some(handoff) = self.handoff.word() {
            writeln!(out, "SEND_HANDOFF: {handoff}")?;
        }
        if let Some(id) = &self.id {
            writeln!(out, "{SEND_ID}: {id}")?;
        }
        if let Some(state) = self.state {
            writeln!(out, "{SEND_STATE}: {state}")?;
        }
        if let Some(action) = &self.action {
            writeln!(out, "SEND_ACTION: {}", one_line(action))?;
        }
        Ok(())
    }

    pub(crate) fn exit_code(&self) -> ExitCode { ExitCode::from(self.outcome.exit_code()) }

    /// The exit code after a write of the report that failed.
    pub(crate) fn unwritten_exit_code(&self) -> ExitCode {
        ExitCode::from(self.outcome.without_result_line().exit_code())
    }
}

pub(crate) fn one_line(text: &str) -> String { text.replace(char::is_control, " ") }

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
pub(crate) mod tests {
    use std::process::ExitCode;

    use super::DeliveryState;
    use super::HandoffWait;
    use super::Outcome;
    use super::Report;
    use crate::identity::MessageId;

    /// Each header of the old sender with its exit code.
    const OLD_SENDER: [(&str, u8); 12] = [
        ("SENT", 0),
        ("SKIPPED", 0),
        ("QUEUED", 1),
        ("FAILED", 3),
        ("REFUSED", 2),
        ("HELD", 4),
        ("REPLACED", 0),
        ("KEPT", 0),
        ("PENDING", 5),
        ("RETRY", 6),
        ("CLOSED", 7),
        ("ABSENT", 8),
    ];

    /// The lines of `report`.
    pub(crate) fn text(report: &Report) -> String {
        let mut out = Vec::new();
        report.write(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_known_lines_follow_the_header_in_order() {
        let message_id = MessageId::new();
        let report = Report::new(Outcome::Kept, "saved\nfor\rlater".to_owned())
            .with_action("Do not send again.".to_owned())
            .with_state(DeliveryState::Saved)
            .with_id(message_id)
            .with_handoff(HandoffWait::Batch);

        assert_eq!(
            text(&report),
            format!(
                "KEPT: saved for later\nSEND_HANDOFF: batch\nSEND_ID: {message_id}\n\
                 SEND_STATE: saved\nSEND_ACTION: Do not send again.\n"
            )
        );
    }

    #[test]
    fn each_word_has_its_fixed_text() {
        for (state, word) in [
            (DeliveryState::Saved, "saved"),
            (DeliveryState::Submitted, "submitted"),
            (DeliveryState::Confirmed, "confirmed"),
            (DeliveryState::Failed, "failed"),
            (DeliveryState::Uncertain, "uncertain"),
            (DeliveryState::Unknown, "unknown"),
        ] {
            let report = Report::new(Outcome::Pending, "x".to_owned()).with_state(state);
            assert_eq!(text(&report), format!("PENDING: x\nSEND_STATE: {word}\n"));
        }
    }

    #[test]
    fn only_a_wait_has_a_handoff_line() {
        for (wait, line) in [
            (HandoffWait::Resume, "SEND_HANDOFF: resume\n"),
            (HandoffWait::Batch, "SEND_HANDOFF: batch\n"),
            (HandoffWait::Nothing, ""),
        ] {
            let report = Report::new(Outcome::Kept, "x".to_owned()).with_handoff(wait);
            assert_eq!(text(&report), format!("KEPT: x\n{line}"));
        }
    }

    #[test]
    fn each_outcome_keeps_the_header_and_the_exit_code_of_the_old_sender() {
        for (outcome, header) in [
            (Outcome::Sent, "SENT"),
            (Outcome::Kept, "KEPT"),
            (Outcome::Pending, "PENDING"),
            (Outcome::Failed, "FAILED"),
            (Outcome::Refused, "REFUSED"),
            (Outcome::Held, "HELD"),
        ] {
            let pair = (outcome.header(), outcome.exit_code());
            assert_eq!(pair.0, header);
            assert!(OLD_SENDER.contains(&pair), "{pair:?}");

            let report = Report::new(outcome, "detail".to_owned());
            assert_eq!(text(&report), format!("{header}: detail\n"));
            assert_eq!(report.exit_code(), ExitCode::from(pair.1));
        }
    }
}
