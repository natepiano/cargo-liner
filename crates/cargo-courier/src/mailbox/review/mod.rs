//! The `review` command. It shows the mail that needs its owner, ends a delivery that native
//! evidence proves, and gives the messages of a failed delivery to a new one. It never submits.

mod evidence;
mod list;
mod restart;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests;

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::PathBuf;
use std::process::ExitCode;

use self::list::Review;
#[cfg(test)]
pub(super) use self::tests::restart_another;
#[cfg(test)]
pub(super) use self::tests::restarted;
use super::Mailbox;
use super::MailboxError;
use super::arming;
use super::claim::ClaimContent;
use super::claim::ClaimError;
use super::claim::StoredClaim;
use super::constants::ACTION_OPTION;
use super::constants::DELIVERY_OPTION;
use super::constants::EVIDENCE_OPTION;
use super::constants::RETRY_ACTION;
use super::constants::REVIEW_OPTIONS;
use super::record::RecordError;
use super::settlement;
use super::support;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::IdentityError;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::message::Timestamp;
use crate::outcome::Outcome;
use crate::outcome::Report;
use crate::routing::RoutingError;
use crate::wake::constants::MAILBOX_OPTION;
use crate::wake::state_file::StateError;
use crate::wake::timer::Timers;

#[derive(Debug, thiserror::Error)]
enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error("`{0}`: {1}")]
    Identity(&'static str, #[source] IdentityError),
    #[error("`{ACTION_OPTION}` has no action `{0}`")]
    UnknownAction(String),
    #[error("`{DELIVERY_OPTION}` needs `{EVIDENCE_OPTION}` or `{ACTION_OPTION}`")]
    NoChange,
}

/// What the owner asks for.
#[derive(Debug, PartialEq, Eq)]
enum ReviewRequest {
    List,
    /// The file holds one native record of the conversation that has the messages.
    Prove {
        delivery: DeliveryId,
        evidence: PathBuf,
    },
    Retry {
        delivery: DeliveryId,
    },
}

/// Why the command gives no answer.
#[derive(Debug, thiserror::Error)]
enum ReviewError {
    #[error(transparent)]
    Refused(Refusal),
    #[error(transparent)]
    Mailbox(MailboxError),
    #[error("the recipient cannot be read")]
    Recipient(#[source] RoutingError),
    #[error("the repair request cannot be read")]
    Request(#[source] StateError),
    #[error("the messages wait again, and `restore` arms their wake")]
    Wake(#[source] MailboxError),
}

/// Why a review cannot do what its owner asks for. It changed no file.
#[derive(Debug, thiserror::Error)]
enum Refusal {
    #[error("the mailbox is stopped")]
    Stopped,
    #[error("mailbox {0} does not exist")]
    NoMailbox(MailboxId),
    #[error("the mailbox has no delivery {0}")]
    NoDelivery(DeliveryId),
    #[error("delivery {0} is not over, and a later pass continues it")]
    NotOver(DeliveryId),
    #[error("delivery {0} is a direct message, and its sender gets the notice about it")]
    Direct(DeliveryId),
    #[error("delivery {0} failed before it reached the recipient, so no evidence can exist")]
    Failed(DeliveryId),
    #[error("the recipient can have the messages of delivery {0}, so only evidence ends it")]
    Unproved(DeliveryId),
    #[error("the record of delivery {0} is damaged, and no message names this delivery")]
    NoMessages(DeliveryId),
    #[error("the recipient has no conversation now")]
    NoConversation,
    #[error("the recipient is not known")]
    Recipient(#[source] RoutingError),
    #[error("the text of the delivery cannot be made again: {0}")]
    Text(String),
    #[error("the evidence cannot be read")]
    Evidence(#[source] ReadError),
    #[error("the evidence does not prove receipt")]
    NoProof,
}

impl<E: Into<MailboxError>> From<E> for ReviewError {
    fn from(error: E) -> Self { Self::Mailbox(error.into()) }
}

impl From<Refusal> for ReviewError {
    fn from(refusal: Refusal) -> Self { Self::Refused(refusal) }
}

/// The IDs of messages in one line.
struct MessageList<'a>(&'a [MessageId]);

impl Display for MessageList<'_> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("messages")?;
        self.0
            .iter()
            .try_for_each(|message| write!(formatter, " {message}"))
    }
}

/// The claim of `delivery` as its file has it now.
fn read_claim(
    mailbox: &Mailbox,
    delivery: DeliveryId,
    budget: &Budget,
) -> Result<ClaimContent, ReviewError> {
    StoredClaim::read_content(mailbox, delivery, budget.deadline).map_err(|error| match error {
        ClaimError::Record(_, RecordError::Missing) => Refusal::NoDelivery(delivery).into(),
        error => error.into(),
    })
}

fn read_options(arguments: &Arguments) -> Result<(MailboxId, ReviewRequest), OptionError> {
    let read = arguments.read(&REVIEW_OPTIONS)?;
    read.no_words()?;
    let mailbox = MailboxId::try_from(read.required(MAILBOX_OPTION)?)
        .map_err(|error| OptionError::Identity(MAILBOX_OPTION, error))?;
    let evidence = read.filled(EVIDENCE_OPTION)?;
    let action = read.filled(ACTION_OPTION)?;
    let delivery = || {
        DeliveryId::try_from(read.required(DELIVERY_OPTION)?)
            .map_err(|error| OptionError::Identity(DELIVERY_OPTION, error))
    };
    let request = match (evidence, action) {
        (None, None) => match read.value(DELIVERY_OPTION)? {
            Some(_) => return Err(OptionError::NoChange),
            None => ReviewRequest::List,
        },
        (Some(evidence), None) => ReviewRequest::Prove {
            delivery: delivery()?,
            evidence: evidence.into(),
        },
        (None, Some(RETRY_ACTION)) => ReviewRequest::Retry {
            delivery: delivery()?,
        },
        (None, Some(action)) => return Err(OptionError::UnknownAction(action.to_owned())),
        (Some(_), Some(_)) => {
            return Err(ArgumentError::Exclusive(EVIDENCE_OPTION, ACTION_OPTION).into());
        },
    };
    Ok((mailbox, request))
}

/// Does what `request` asks for, and gives the text for its owner.
fn review(
    id: &MailboxId,
    request: &ReviewRequest,
    settings: &Settings,
) -> Result<String, ReviewError> {
    let limits = settings.new_attempt(settings.delivery.timeout);
    let budget = &mut Budget::for_attempt(settings, limits);
    let mailbox = Mailbox::existing(&super::root()?, id, budget)?
        .ok_or_else(|| Refusal::NoMailbox(id.clone()))?;
    let answer = answer(&mailbox, request, settings, budget);
    if let Err(ReviewError::Mailbox(MailboxError::Inconsistent { .. })) = answer {
        support::print_failure(start_recovery(&mailbox, settings, budget));
    }
    answer
}

/// Starts a pass, because a change that stopped left the index newer than the schedule. The
/// recovery of the pass finishes that change, and the owner can then repeat the command.
fn start_recovery(
    mailbox: &Mailbox,
    settings: &Settings,
    budget: &Budget,
) -> Result<(), MailboxError> {
    let timers = Timers::from_path(settings.machines.timer_place())?;
    let budget = &mut settlement::budget_after(budget.deadline, settings);
    arming::wake_again(mailbox, Timestamp::now(), &timers, settings, budget)
}

fn answer(
    mailbox: &Mailbox,
    request: &ReviewRequest,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<String, ReviewError> {
    Ok(match request {
        ReviewRequest::List => Review::read(mailbox, settings, budget)?.to_string(),
        ReviewRequest::Prove { delivery, evidence } => {
            let messages = evidence::close(mailbox, *delivery, evidence, settings, budget)?;
            format!("closed {delivery}: {}", MessageList(&messages))
        },
        ReviewRequest::Retry { delivery } => {
            restart::require_taking(mailbox, budget)?;
            let timers = Timers::from_path(settings.machines.timer_place())?;
            let now = Timestamp::now();
            let messages = restart::restart(mailbox, *delivery, now, &timers, settings, budget)?;
            format!("restarted {delivery}: {}", MessageList(&messages))
        },
    })
}

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let (id, request) = match read_options(&arguments) {
        Ok(options) => options,
        Err(error) => return arguments.usage_error(error),
    };
    match review(&id, &request, settings) {
        Ok(text) => cli::print_text(text),
        Err(ReviewError::Refused(refusal)) => cli::print(&Report::new(
            Outcome::Refused,
            support::text_with_causes(&refusal),
        )),
        Err(error) => arguments.failure(support::text_with_causes(&error)),
    }
}
