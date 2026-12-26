//! The `status` command.

use std::process::ExitCode;

use crate::address::AddressError;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::cli::recipient_options::RecipientError;
use crate::cli::recipient_options::RecipientOptions;
use crate::config::Settings;
use crate::constants::ID;
use crate::constants::STATUS_OPTIONS;
use crate::identity::IdentityError;
use crate::identity::MessageId;
use crate::mailbox;
use crate::mailbox::ResultError;
use crate::mailbox::ResultQuery;
use crate::message::SenderKey;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;
use crate::outcome::Report;
use crate::remote::Action;
use crate::remote::Answer;
use crate::remote::Ssh;
use crate::remote::SshError;
use crate::routing;
use crate::routing::RoutingError;
use crate::routing::SenderError;

#[derive(Debug, thiserror::Error)]
enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error("`{ID}`: {0}")]
    Id(IdentityError),
    #[error(transparent)]
    Recipient(#[from] RecipientError),
}

/// Why no mailbox gave an answer. It says nothing about the message.
#[derive(Debug, thiserror::Error)]
enum StatusError {
    #[error(transparent)]
    Recipient(#[from] RoutingError),
    #[error(transparent)]
    Sender(#[from] SenderError),
    #[error(transparent)]
    Result(#[from] ResultError),
    #[error(transparent)]
    Ssh(#[from] SshError),
}

struct StatusOptions {
    id:        MessageId,
    recipient: RecipientOptions,
}

impl StatusOptions {
    fn read(arguments: &Arguments) -> Result<Self, OptionError> {
        let read_arguments = arguments.read(&STATUS_OPTIONS)?;
        read_arguments.no_words()?;
        Ok(Self {
            id:        MessageId::try_from(read_arguments.required(ID)?)
                .map_err(OptionError::Id)?,
            recipient: RecipientOptions::try_from(&read_arguments)?,
        })
    }

    /// Asks the mailbox on the machine of the recipient.
    fn ask(self, settings: &Settings) -> Result<Answer, StatusError> {
        let RecipientOptions {
            address,
            from,
            scope,
            ..
        } = self.recipient;
        let limits = settings.new_attempt(settings.delivery.timeout);
        let mut budget = Budget::for_attempt(settings, limits);
        let recipient = routing::resolve_recipient(&address, &scope, settings, &mut budget)?;
        let sender = routing::resolve_sender(from, settings, &mut budget)?.sender;
        let query = ResultQuery {
            id:        self.id,
            sender:    SenderKey::from(&sender),
            recipient: recipient.mailbox.clone(),
        };
        if settings.machines.this.as_ref() == Some(recipient.machine()) {
            return Ok(mailbox::stored_result(&query, &mut budget)?.into());
        }
        Ok(Ssh::default().call(
            recipient.machine(),
            Action::Status(query),
            &mut budget,
            settings,
        )?)
    }
}

impl From<Answer> for Report {
    /// Only a stored result proves something. Each other answer leaves the result unknown.
    fn from(answer: Answer) -> Self {
        let (outcome, state, detail) = match answer {
            Answer::Confirmed => (
                Outcome::Sent,
                DeliveryState::Confirmed,
                "the recipient recorded the message".to_owned(),
            ),
            Answer::Saved | Answer::Kept { .. } => (
                Outcome::Kept,
                DeliveryState::Saved,
                "the mailbox has the message".to_owned(),
            ),
            Answer::Claimed => (
                Outcome::Kept,
                DeliveryState::Saved,
                "a delivery has the message".to_owned(),
            ),
            Answer::Failed { detail } => (Outcome::Failed, DeliveryState::Failed, detail),
            Answer::DeliveryFailed { at } => (
                Outcome::Failed,
                DeliveryState::Failed,
                format!("the delivery failed at {at}"),
            ),
            Answer::InProgress => (
                Outcome::Pending,
                DeliveryState::Unknown,
                "another process stores the message now".to_owned(),
            ),
            Answer::Held { detail } | Answer::Refused { detail } | Answer::Unknown { detail } => {
                (Outcome::Pending, DeliveryState::Unknown, detail)
            },
            Answer::NoRecord => (
                Outcome::Pending,
                DeliveryState::Unknown,
                "the mailbox has no record of this message from this sender".to_owned(),
            ),
        };
        Self::new(outcome, detail).with_state(state)
    }
}

/// Prints what the mailbox of the recipient knows about one message. It writes no file.
pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let options = match StatusOptions::read(&arguments) {
        Ok(options) => options,
        Err(error) => return reject(arguments, error),
    };
    let id = options.id;
    let answer = options.ask(settings).unwrap_or_else(Answer::unknown);
    cli::print(&Report::from(answer).with_id(id))
}

/// Reads the options and gives no result, because `detail` leaves the settings unknown.
pub(crate) fn run_without_settings(arguments: Arguments, detail: String) -> ExitCode {
    match StatusOptions::read(&arguments) {
        Ok(options) => cli::print(&Report::from(Answer::Unknown { detail }).with_id(options.id)),
        Err(error) => reject(arguments, error),
    }
}

fn reject(arguments: Arguments, error: OptionError) -> ExitCode {
    match error {
        OptionError::Recipient(RecipientError::Address(
            AddressError::NoConversation(_) | AddressError::NotDelivered(_),
        )) => cli::print(&Report::new(Outcome::Refused, error.to_string())),
        error => arguments.usage_error(error),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::Answer;
    use super::Report;
    use crate::message::Timestamp;
    use crate::outcome::HandoffWait;
    use crate::outcome::tests;

    #[test]
    fn each_answer_has_its_header_and_its_state() {
        let time = Timestamp::try_from("2026-02-28T10:00:00Z").unwrap();
        let detail = || "a reason".to_owned();
        for (answer, header, state) in [
            (Answer::Confirmed, "SENT", "confirmed"),
            (Answer::Saved, "KEPT", "saved"),
            (
                Answer::Kept {
                    due:  time,
                    wait: HandoffWait::Nothing,
                },
                "KEPT",
                "saved",
            ),
            (
                Answer::Kept {
                    due:  time,
                    wait: HandoffWait::Batch,
                },
                "KEPT",
                "saved",
            ),
            (Answer::Claimed, "KEPT", "saved"),
            (Answer::Failed { detail: detail() }, "FAILED", "failed"),
            (Answer::DeliveryFailed { at: time }, "FAILED", "failed"),
            (Answer::InProgress, "PENDING", "unknown"),
            (Answer::Held { detail: detail() }, "PENDING", "unknown"),
            (Answer::Refused { detail: detail() }, "PENDING", "unknown"),
            (Answer::Unknown { detail: detail() }, "PENDING", "unknown"),
            (Answer::NoRecord, "PENDING", "unknown"),
        ] {
            let name = format!("{answer:?}");
            let text = tests::text(&Report::from(answer));
            assert!(text.starts_with(&format!("{header}: ")), "{name}: {text}");
            assert!(
                text.ends_with(&format!("\nSEND_STATE: {state}\n")),
                "{name}: {text}"
            );
        }
    }
}
