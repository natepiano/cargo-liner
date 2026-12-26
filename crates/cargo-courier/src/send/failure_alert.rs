//! The alerts to the owner about deliveries that stopped before their write.
//!
//! An open condition gives one alert, and a mark shows it. An alert is a normal stored message, so
//! it never goes as direct mail.

use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use super::constants::DIRECT_FAILURES_FOLDER;
use super::constants::MACHINE_FAILURES_FOLDER;
use super::constants::SESSION_RECORDS_MARK;
use super::direct::DirectError;
use super::failure_mark;
use super::failure_mark::Claim;
use super::failure_mark::Mark;
use super::failure_mark::MarkError;
use crate::address::Address;
use crate::budget::Budget;
use crate::cli;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::delivery::Delivered;
use crate::mailbox::delivery::DeliveryError;
use crate::mailbox::durable;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Report;
use crate::routing;
use crate::routing::CurrentMember;
use crate::routing::RoutingError;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::SessionRecords;
use crate::wake::notifier;
use crate::wake::notifier::NoticeError;
use crate::wake::notifier::Notifier;
use crate::wake::slots::SlotError;
use crate::wake::timer::Timers;

/// Stores an alert in the mailbox of the owner.
pub(crate) type StoreAlert<'a> =
    dyn Fn(AlertSubject<'_>, String, &mut Budget) -> Result<AlertEnd, NoticeError> + 'a;

/// Looks for a recipient in the staff record. An error says nothing about the recipient.
pub(crate) type FindListing<'a> =
    dyn Fn(&MailboxId, &mut Budget) -> Result<Listing, RoutingError> + 'a;

/// What an alert is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AlertSubject<'a> {
    /// The deliveries to the recipient with this mailbox.
    Recipient(&'a MailboxId),
    /// The session records of this machine.
    SessionRecords,
}

/// How the step that stores an alert ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AlertEnd {
    Stored,
    /// The alert is about deliveries to the owner, and it would wait for the same delivery.
    Withheld,
}

/// Whether the staff record has a recipient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listing {
    Listed,
    Unlisted,
}

/// The alerts about failed deliveries of one state folder. No function here changes a delivery, and
/// each alert has a budget of its own.
pub(crate) struct FailureAlerts<'a> {
    pub(crate) state_root:   PathBuf,
    pub(crate) store:        Box<StoreAlert<'a>>,
    pub(crate) find_listing: Box<FindListing<'a>>,
    pub(crate) settings:     &'a Settings,
}

impl<'a> FailureAlerts<'a> {
    /// The alerts of this machine at the time `now`.
    pub(crate) fn of_this_machine(
        settings: &'a Settings,
        now: Timestamp,
    ) -> Result<Self, HomeError> {
        Ok(Self {
            state_root: constants::state_root()?,
            store: Box::new(move |subject, text, budget| {
                let timers = Timers::from_path(settings.machines.timer_place())?;
                let notifier = Notifier {
                    mailboxes: &mailbox::root()?,
                    timers: &timers,
                    find_owner: &notifier::alert_holder,
                    settings,
                    now,
                };
                alert_owner(&notifier, subject, text, budget)
            }),
            find_listing: Box::new(move |mailbox, budget| listing(mailbox, settings, budget)),
            settings,
        })
    }

    /// Opens and ends the alerts to the owner after a delivery or its check in `command`. An error
    /// here changes no delivery, so only stderr has it. The next delivery tries again.
    pub(crate) fn tell_owner(
        &self,
        command: &str,
        session_records: SessionRecords,
        condition_change: ConditionChange,
    ) {
        for told in [
            self.after_search(session_records),
            self.after_delivery(condition_change),
        ] {
            if let Err(error) = told {
                cli::print_command_error(command, error);
            }
        }
    }

    /// Opens or ends the condition of a recipient.
    pub(crate) fn after_delivery(
        &self,
        condition_change: ConditionChange,
    ) -> Result<(), AlertError> {
        match condition_change {
            ConditionChange::None => Ok(()),
            ConditionChange::End(recipient) => Ok(self.recipient_mark(&recipient).remove()?),
            ConditionChange::Open { recipient, text } => {
                self.open(AlertSubject::Recipient(&recipient), text)
            },
        }
    }

    /// Opens or ends the condition of the session records.
    pub(super) fn after_search(&self, session_records: SessionRecords) -> Result<(), AlertError> {
        let (count, limit) = match session_records {
            SessionRecords::NotSearched => return Ok(()),
            SessionRecords::Small => {
                return Ok(self.mark(AlertSubject::SessionRecords).remove()?);
            },
            SessionRecords::NearLimit { bytes, limit } => (format!("{bytes}"), limit),
            SessionRecords::AboveLimit { limit } => (format!("more than {limit}"), limit),
        };
        let text = format!(
            "The session records of Claude on this machine have {count} bytes. The limit is \
             {limit} bytes. Above it, no message can go to a Claude agent on this machine. End \
             Claude sessions that are not in use. A killed session leaves its record until the next \
             start of a Claude session."
        );
        self.open(AlertSubject::SessionRecords, text)
    }

    /// Removes the marks of the recipients that are not in the staff record. It looks at no more
    /// than `limit` files. After an error about the staff record, the other marks stay. A mark that
    /// cannot be removed keeps no other one, and the result is the first such error.
    pub(crate) fn expire_marks(&self, limit: usize, budget: &mut Budget) -> Result<(), AlertError> {
        let folder = self.state_root.join(DIRECT_FAILURES_FOLDER);
        durable::require_folders(&self.state_root, &folder).map_err(MarkError::from)?;
        let entries = match fs::read_dir(&folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            entries => entries.map_err(failure_mark::mark_error(&folder))?,
        };
        let marks = entries
            .take(limit)
            .filter_map(Result::ok)
            .filter_map(|entry| failure_mark::marked_mailbox(entry.file_name().to_str()?));
        let mut result = Ok(());
        for recipient in marks {
            if (self.find_listing)(&recipient, budget)? == Listing::Unlisted {
                let removed = self.recipient_mark(&recipient).remove();
                result = result.and(removed);
            }
        }
        Ok(result?)
    }

    /// Stores the alert `text` if the condition of `subject` has none yet.
    fn open(&self, subject: AlertSubject<'_>, text: String) -> Result<(), AlertError> {
        let time_limit = self.settings.delivery.urgent_total;
        // The time starts before the mark, so the store normally ends before the mark is abandoned.
        // The last writes of an admission can end later, and then a second alert is possible.
        let budget = &mut Budget::for_attempt(self.settings, self.settings.new_attempt(time_limit));
        let mark = self.mark(subject);
        if mark.claim(time_limit)? == Claim::Covered {
            return Ok(());
        }
        match (self.store)(subject, text, budget) {
            Ok(AlertEnd::Stored) => Ok(mark.set_sent()?),
            Ok(AlertEnd::Withheld) => Ok(mark.remove()?),
            Err(error) => {
                // A mark that stays here is abandoned after its time limit.
                let _ = mark.remove();
                Err(error.into())
            },
        }
    }

    fn mark(&self, subject: AlertSubject<'_>) -> Mark<'_> {
        let (folder, name) = match subject {
            AlertSubject::Recipient(mailbox) => (DIRECT_FAILURES_FOLDER, mailbox.to_string()),
            AlertSubject::SessionRecords => {
                (MACHINE_FAILURES_FOLDER, SESSION_RECORDS_MARK.to_owned())
            },
        };
        Mark {
            state_root: &self.state_root,
            folder: self.state_root.join(folder),
            name,
        }
    }

    fn recipient_mark(&self, mailbox: &MailboxId) -> Mark<'_> {
        self.mark(AlertSubject::Recipient(mailbox))
    }
}

/// What the end of a delivery means for the condition of its recipient.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ConditionChange {
    /// The delivery says nothing about the condition.
    None,
    End(MailboxId),
    Open {
        recipient: MailboxId,
        /// The text of the alert.
        text:      String,
    },
}

impl ConditionChange {
    /// What the result of a direct message means for its recipient.
    pub(super) fn after_direct(
        message: &StoredMessage,
        result: &Result<Report, DirectError>,
    ) -> Self {
        let recipient = message.mailbox();
        let error = match result {
            Ok(report) if report.is_confirmed() => return Self::End(recipient),
            Ok(_) => return Self::None,
            Err(error) => error,
        };
        match FailureAlert::from(error) {
            FailureAlert::Send if !message.from.is_delivery_service() => {},
            FailureAlert::Send | FailureAlert::SendForMachine | FailureAlert::None => {
                return Self::None;
            },
        }
        let text = match error {
            DirectError::Route(
                error @ (RouteError::ReadLimit { .. } | RouteError::ReadsTooLarge { .. }),
            ) => read_limit_text(&recipient, error),
            error => direct_text(message, &recipient, error),
        };
        Self::Open { recipient, text }
    }

    /// What a delivery of stored mail means for `recipient`. Only files that are too large open its
    /// condition.
    pub(crate) fn after_stored(
        recipient: &MailboxId,
        delivered: &Result<Delivered, DeliveryError>,
    ) -> Self {
        match delivered {
            Ok(Delivered::Confirmed | Delivered::ConfirmedOpen) => Self::End(recipient.clone()),
            Ok(Delivered::RouteRefused(
                error @ (RouteError::ReadLimit { .. } | RouteError::ReadsTooLarge { .. }),
            )) => Self::Open {
                recipient: recipient.clone(),
                text:      read_limit_text(recipient, error),
            },
            _ => Self::None,
        }
    }
}

/// What a cause of a failed direct delivery means for the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureAlert {
    /// The recipient gets a mark, and the owner gets an alert.
    Send,
    /// No message can go to an agent of the family. `FailureAlerts::after_search` opens the one
    /// alert of the machine, so the recipient gets no mark.
    SendForMachine,
    /// This is no fault, and the result tells the sender the cause.
    None,
}

impl From<&DirectError> for FailureAlert {
    /// Names each cause, so a new cause needs a decision here. The README has the same lists.
    fn from(error: &DirectError) -> Self {
        match error {
            DirectError::Moved
            | DirectError::Later(_)
            | DirectError::Route(RouteError::Off(_) | RouteError::NotBuilt | RouteError::NotLive)
            | DirectError::Rejected(RejectionReason::NotBuilt | RejectionReason::Stopped) => {
                Self::None
            },
            DirectError::Route(RouteError::SessionRecordsTooLarge(_))
            | DirectError::Rejected(RejectionReason::SessionRecordsTooLarge(_)) => {
                Self::SendForMachine
            },
            DirectError::Recipient(error) => match error.outcome() {
                Outcome::Failed => Self::Send,
                Outcome::Sent
                | Outcome::Kept
                | Outcome::Pending
                | Outcome::Refused
                | Outcome::Held => Self::None,
            },
            DirectError::Slot(
                SlotError::Busy
                | SlotError::Home(_)
                | SlotError::Io { .. }
                | SlotError::Lock(_)
                | SlotError::Deadline(_)
                | SlotError::Record(_)
                | SlotError::Form(_)
                | SlotError::Durable(_),
            )
            | DirectError::Route(
                RouteError::WrongFamily
                | RouteError::ThisMachine
                | RouteError::NoCourier
                | RouteError::StaleEndpoint
                | RouteError::NoTranscript
                | RouteError::SeveralTranscripts
                | RouteError::NoServer
                | RouteError::SeveralOwners
                | RouteError::ServerRefused
                | RouteError::RecipientRefused
                | RouteError::ReadLimit { .. }
                | RouteError::ReadsTooLarge { .. }
                | RouteError::Allowance(_)
                | RouteError::Deadline(_)
                | RouteError::Home(_)
                | RouteError::Read(_),
            )
            | DirectError::Rejected(
                RejectionReason::NoRequest(_)
                | RejectionReason::NothingWritten(_)
                | RejectionReason::Refused,
            ) => Self::Send,
        }
    }
}

/// Why a mark was not changed or an alert was not stored. The next failure tries again.
#[derive(Debug, thiserror::Error)]
pub(crate) enum AlertError {
    #[error(transparent)]
    Mark(#[from] MarkError),
    #[error("the alert to the owner is not stored")]
    Store(#[from] NoticeError),
    #[error("the recipient of a mark cannot be read")]
    Recipient(#[from] RoutingError),
}

/// Stores the alert `text` in the mailbox of the owner of `notifier`, except an alert about the
/// owner.
pub(crate) fn alert_owner(
    notifier: &Notifier<'_>,
    subject: AlertSubject<'_>,
    text: String,
    budget: &mut Budget,
) -> Result<AlertEnd, NoticeError> {
    let owner = notifier.owner(budget)?;
    if let AlertSubject::Recipient(mailbox) = subject
        && owner.has_mailbox(mailbox)
    {
        return Ok(AlertEnd::Withheld);
    }
    notifier.store(owner, (MessageId::new(), Priority::Urgent), text, budget)?;
    Ok(AlertEnd::Stored)
}

/// Looks for the owner of `mailbox` in the staff record. A conversation is in it while a staff
/// member has this conversation.
fn listing(
    mailbox: &MailboxId,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Listing, RoutingError> {
    if let MailboxId::Conversation(native_id) = mailbox {
        return Ok(match routing::current_member(native_id, budget)? {
            CurrentMember::Known(_) => Listing::Listed,
            CurrentMember::None => Listing::Unlisted,
        });
    }
    match routing::resolve_here(&Address::from(mailbox), settings, budget) {
        Err(RoutingError::Unknown(_)) => Ok(Listing::Unlisted),
        Err(error) if error.outcome() == Outcome::Failed => Err(error),
        // The staff record has the recipient. After an error here, only a delivery to it is
        // refused.
        Ok(_) | Err(_) => Ok(Listing::Listed),
    }
}

fn direct_text(message: &StoredMessage, recipient: &MailboxId, error: &DirectError) -> String {
    format!(
        "The direct message {} to {} failed, and this command sent nothing to the recipient. \
         Cause: {}. A later failure for this recipient gives no alert until a delivery to it is \
         confirmed.",
        message.id,
        Address::from(recipient),
        cause(error)
    )
}

fn read_limit_text(recipient: &MailboxId, error: &RouteError) -> String {
    format!(
        "A delivery to {} stopped before its write, because the files that it must read are too \
         large. Cause: {}. Stored mail waits, and direct mail fails.",
        Address::from(recipient),
        cause(error)
    )
}

/// The text of `error` with each error below it, on one line.
fn cause(error: &(dyn Error + 'static)) -> String {
    outcome::one_line(&mailbox::text_with_causes(error))
}
