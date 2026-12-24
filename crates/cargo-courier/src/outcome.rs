//! The result lines and exit codes that callers read.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io;
use std::process::ExitCode;

use crate::identity::MessageId;

/// The result of a send or a status request. Each header and exit code is a fixed contract.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `send` command")
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The intended conversation recorded the complete input.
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
}

/// What a kept message waits for.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `send` command")
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HandoffWait {
    /// The recipient is paused or stopped.
    Resume,
    /// The quiet period of the recipient.
    Batch,
}

impl Display for HandoffWait {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Resume => "resume",
            Self::Batch => "batch",
        })
    }
}

/// How far the delivery of one message is.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `status` command")
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryState {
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
    handoff: Option<HandoffWait>,
    id:      Option<MessageId>,
    state:   Option<DeliveryState>,
    action:  Option<String>,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "first user: the `send` command")
)]
impl Report {
    pub(crate) const fn new(outcome: Outcome, detail: String) -> Self {
        Self {
            outcome,
            detail,
            handoff: None,
            id: None,
            state: None,
            action: None,
        }
    }

    fn with_handoff(self, handoff_wait: HandoffWait) -> Self {
        Self {
            handoff: Some(handoff_wait),
            ..self
        }
    }

    fn with_id(self, message_id: MessageId) -> Self {
        Self {
            id: Some(message_id),
            ..self
        }
    }

    fn with_state(self, delivery_state: DeliveryState) -> Self {
        Self {
            state: Some(delivery_state),
            ..self
        }
    }

    fn with_action(self, action: String) -> Self {
        Self {
            action: Some(action),
            ..self
        }
    }

    /// Writes the header line and then each known line. A reader splits the text at line ends, so
    /// each control character inside `detail` or `action` becomes a space.
    pub(crate) fn write(&self, out: &mut impl io::Write) -> io::Result<()> {
        writeln!(out, "{}: {}", self.outcome.header(), one_line(&self.detail))?;
        if let Some(handoff) = self.handoff {
            writeln!(out, "SEND_HANDOFF: {handoff}")?;
        }
        if let Some(id) = &self.id {
            writeln!(out, "SEND_ID: {id}")?;
        }
        if let Some(state) = self.state {
            writeln!(out, "SEND_STATE: {state}")?;
        }
        if let Some(action) = &self.action {
            writeln!(out, "SEND_ACTION: {}", one_line(action))?;
        }
        Ok(())
    }

    pub(crate) fn exit_code(&self) -> ExitCode { ExitCode::from(self.outcome.exit_code()) }
}

fn one_line(text: &str) -> String { text.replace(char::is_control, " ") }

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::DeliveryState;
    use super::HandoffWait;
    use super::Outcome;
    use super::Report;
    use crate::identity::MessageId;

    fn text(report: &Report) -> String {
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
        assert_eq!(HandoffWait::Resume.to_string(), "resume");
    }

    #[test]
    fn success_has_the_exit_code_zero() {
        for outcome in [Outcome::Sent, Outcome::Kept] {
            assert_eq!(outcome.exit_code(), 0);
        }
        for outcome in [
            Outcome::Pending,
            Outcome::Failed,
            Outcome::Refused,
            Outcome::Held,
        ] {
            assert_ne!(outcome.exit_code(), 0);
        }
    }
}
