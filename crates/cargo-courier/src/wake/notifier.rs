//! The way of a notice or an alert into the mailbox of its receiver.
//!
//! A notice is a normal stored message, so it goes through the admission of that mailbox. No
//! mailbox is locked during that.

use std::path::Path;

use super::repair::LastError;
use super::state_file::StateError;
use super::timer::TimerError;
use super::timer::Timers;
use crate::address::Address;
use crate::budget::Budget;
use crate::config::Settings;
use crate::constants::HomeError;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::AdmitRequest;
use crate::mailbox::MailboxError;
use crate::message::AddressType;
use crate::message::BoundRecipient;
use crate::message::Hold;
use crate::message::Protection;
use crate::message::QuietPeriod;
use crate::message::Sender;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome;
use crate::routing;
use crate::routing::CurrentConversation;
use crate::routing::Recipient;
use crate::routing::RoutingError;

/// Why a notice was not sent. Its condition stays open, and a later call tries again.
#[derive(Debug, thiserror::Error)]
pub(crate) enum NoticeError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Mailbox(#[from] MailboxError),
    #[error("the holder of the alert duty is not known")]
    Owner(#[source] RoutingError),
    #[error("the sender of a message cannot be read")]
    Sender(#[source] RoutingError),
    #[error("the notice did not enter the mailbox of its receiver")]
    Admission(#[from] AdmitRefusal),
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Timer(#[from] TimerError),
    #[error("no timer program is available, so the alert stays open")]
    NoTimers,
}

/// The agent that gets a notice.
pub(crate) struct Receiver {
    /// The address that always names the mailbox of the agent.
    pub(super) address: Address,
    pub(super) bound:   BoundRecipient,
    pub(super) quiet:   QuietPeriod,
    pub(super) hold:    Hold,
    pub(super) current: CurrentConversation,
}

impl Receiver {
    /// Whether `mailbox` is the mailbox of the agent or of its current conversation.
    pub(crate) fn has_mailbox(&self, mailbox: &MailboxId) -> bool {
        let has_conversation = match (mailbox, &self.current) {
            (MailboxId::Conversation(native_id), CurrentConversation::Known(current)) => {
                native_id == current
            },
            _ => false,
        };
        has_conversation || self.address == Address::from(mailbox)
    }
}

impl From<Recipient> for Receiver {
    fn from(recipient: Recipient) -> Self {
        Self {
            address: Address::from(&recipient.mailbox),
            bound:   recipient.bound,
            quiet:   recipient.quiet_period,
            hold:    recipient.hold,
            current: recipient.current,
        }
    }
}

/// Finds the agent that gets the alerts.
pub(crate) type FindOwner<'a> =
    dyn Fn(&Settings, &mut Budget) -> Result<Receiver, RoutingError> + 'a;

/// The way of a notice into the mailbox of its receiver. The caller holds no lock.
#[derive(Clone, Copy)]
pub(crate) struct Notifier<'a> {
    /// The folder of the mailboxes.
    pub(crate) mailboxes:  &'a Path,
    pub(crate) timers:     &'a Timers,
    pub(crate) find_owner: &'a FindOwner<'a>,
    pub(crate) settings:   &'a Settings,
    pub(crate) now:        Timestamp,
}

impl Notifier<'_> {
    /// Finds the owner, who gets each alert.
    pub(crate) fn owner(&self, budget: &mut Budget) -> Result<Receiver, NoticeError> {
        (self.find_owner)(self.settings, budget).map_err(NoticeError::Owner)
    }

    /// Stores the alert `text` in the mailbox of the owner.
    pub(super) fn alert_owner(
        &self,
        id: MessageId,
        text: String,
        budget: &mut Budget,
    ) -> Result<(), NoticeError> {
        let owner = self.owner(budget)?;
        self.store(owner, (id, Priority::Urgent), text, budget)
    }

    /// Stores the notice `text` in the mailbox of `receiver`. A notice that an earlier call stored
    /// has the same ID, and it is no error.
    pub(crate) fn store(
        &self,
        receiver: Receiver,
        (id, priority): (MessageId, Priority),
        text: String,
        budget: &mut Budget,
    ) -> Result<(), NoticeError> {
        let request = AdmitRequest {
            message:    StoredMessage {
                id,
                from: Sender::delivery_service(),
                sender_family: None,
                to: receiver.address.to_string(),
                address_type: AddressType::from(&receiver.address),
                recipient: receiver.bound,
                reply_route: None,
                sent_at: self.now,
                priority,
                body: text,
            },
            quiet:      receiver.quiet,
            hold:       receiver.hold,
            protection: Protection::Protected,
        };
        match mailbox::admit_with(
            self.mailboxes,
            &request,
            self.now,
            self.timers,
            self.settings,
            budget,
        ) {
            // The mailbox has the notice also after these refusals.
            Ok(_) | Err(AdmitRefusal::IdReused | AdmitRefusal::Unsettled) => Ok(()),
            Err(refusal) => Err(refusal.into()),
        }
    }
}

/// The `FindOwner` of the commands: the holder of the duty in `courier.alert.duty`.
pub(crate) fn alert_holder(
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Receiver, RoutingError> {
    routing::duty_recipient(&settings.alert_duty, settings, budget).map(Receiver::from)
}

/// The alert about an open request for the repair of `mailbox`. A pass runs one time and then one
/// time for each retry delay.
pub(super) fn repair_text(mailbox: &MailboxId, error: &LastError, settings: &Settings) -> String {
    format!(
        "The wake of mailbox {mailbox} failed {} times. A repair request is open. Last error: {}.",
        1 + settings.wake.retry_delays.len(),
        error_text(error)
    )
}

/// The alert about a `restore` that failed two times in sequence.
pub(super) fn restore_text(error: &LastError) -> String {
    format!(
        "The restore of the wakes failed again. Last error: {}.",
        error_text(error)
    )
}

fn error_text(error: &LastError) -> String {
    match error {
        LastError::Reported(text) => outcome::one_line(text),
        LastError::NotReported => "not reported".to_owned(),
    }
}
