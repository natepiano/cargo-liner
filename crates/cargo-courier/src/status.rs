//! The `status` command.

use std::process::ExitCode;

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

/// Prints what the mailbox of the recipient knows about one message. It writes no file.
pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let options = match StatusOptions::read(&arguments) {
        Ok(options) => options,
        Err(error) => return arguments.usage_error(error),
    };
    let id = options.id;
    let answer = options.ask(settings).unwrap_or_else(Answer::unknown);
    cli::print(&Report::from(answer).with_id(id))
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
            recipient: recipient.mailbox,
        };
        if settings.machines.this.as_ref() == Some(&recipient.machine) {
            return Ok(mailbox::stored_result(&query, settings, &mut budget)?.into());
        }
        Ok(Ssh::default().call(
            &recipient.machine,
            Action::Status(query),
            &[],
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
