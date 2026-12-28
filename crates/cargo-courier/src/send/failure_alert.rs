//! The alerts to the owner about deliveries that stopped before their write.
//!
//! An open condition gives one alert, and a mark shows it. An alert is a normal stored message, so
//! it never goes as direct mail.

use std::error::Error;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;

use super::constants::DIRECT_FAILURES_FOLDER;
use super::constants::MACHINE_FAILURES_FOLDER;
use super::constants::SESSION_RECORDS_MARK;
use super::constants::WAIT_TIMES_MARK;
use super::direct::DirectError;
use super::failure_mark;
use super::failure_mark::Claim;
use super::failure_mark::Mark;
use super::failure_mark::MarkError;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::DeadlineError;
use crate::cli;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::identity::MailboxId;
use crate::identity::MessageId;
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
pub(crate) type StoreAlert<'a> = dyn Fn(String, &mut Budget) -> Result<(), NoticeError> + 'a;

/// Looks for a recipient in the staff record. An error says nothing about the recipient.
pub(crate) type FindListing<'a> =
    dyn Fn(&MailboxId, &mut Budget) -> Result<Listing, RoutingError> + 'a;

/// What an alert is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlertSubject<'a> {
    /// The deliveries to the recipient with this mailbox.
    Recipient(&'a MailboxId),
    /// The session records of this machine.
    SessionRecords,
    WaitTimes,
}

/// How long the alerts can take.
#[derive(Clone, Copy, Debug)]
pub(crate) enum AlertTime {
    /// Each alert has its own time limit.
    Each,
    /// All alerts of the command end at this time, because its caller waits.
    Until(Deadline),
}

/// Whether the staff record has a recipient.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Listing {
    Listed,
    Unlisted,
}

/// The alerts about failed deliveries of one state folder. No function here changes a delivery, and
/// each alert has a read limit of its own.
pub(crate) struct FailureAlerts<'a> {
    pub(crate) state_root:   PathBuf,
    pub(crate) store:        Box<StoreAlert<'a>>,
    pub(crate) find_listing: Box<FindListing<'a>>,
    pub(crate) alert_time:   AlertTime,
    pub(crate) settings:     &'a Settings,
}

impl<'a> FailureAlerts<'a> {
    /// The alerts of this machine at the time `now`.
    pub(crate) fn of_this_machine(
        settings: &'a Settings,
        now: Timestamp,
        alert_time: AlertTime,
    ) -> Result<Self, HomeError> {
        Ok(Self {
            state_root: constants::state_root()?,
            store: Box::new(move |text, budget| {
                let timers = Timers::from_path(settings.machines.timer_place())?;
                let notifier = Notifier {
                    mailboxes: &mailbox::root()?,
                    timers: &timers,
                    find_owner: &notifier::alert_holder,
                    settings,
                    now,
                };
                notifier.alert_owner(MessageId::new(), text, budget)
            }),
            find_listing: Box::new(move |mailbox, budget| listing(mailbox, settings, budget)),
            alert_time,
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
            ConditionChange::WaitTimes => self.open_wait_fault(),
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

    pub(crate) fn wait_times(&self, command: &str) {
        if let Err(error) = self.open_wait_fault() {
            cli::print_command_error(command, error);
        }
    }

    fn open_wait_fault(&self) -> Result<(), AlertError> {
        let mut faults = self.settings.waits.faults();
        let Some(first) = faults.next() else {
            return Ok(());
        };
        let mut text = first.to_string();
        if let Some(second) = faults.next()
            && first != second
        {
            text.push_str(". ");
            text.push_str(&second.to_string());
        }
        text.push_str(". A missing or invalid short time stops new urgent mail. \
            A missing or invalid fast time stops new local urgent mail and new mail to an unknown local Claude conversation. \
            Stored mail goes out, but its proof checks wait for a valid fast time. Correct waits.conf.");
        self.open(AlertSubject::WaitTimes, text)
    }

    /// Stores the alert `text` if the condition of `subject` has none yet.
    fn open(&self, subject: AlertSubject<'_>, text: String) -> Result<(), AlertError> {
        let time_limit = match subject {
            AlertSubject::WaitTimes => self.settings.delivery.timeout,
            AlertSubject::Recipient(_) | AlertSubject::SessionRecords => self
                .settings
                .waits
                .short
                .as_ref()
                .copied()
                .unwrap_or(self.settings.delivery.timeout),
        };
        // The time starts before the mark, so the store normally ends before the mark is abandoned.
        // The last writes of an admission can end later, and then a second alert is possible.
        let budget = &mut Budget::for_attempt(self.settings, self.settings.new_attempt(time_limit));
        if let AlertTime::Until(deadline) = self.alert_time {
            budget.deadline = deadline.within(time_limit);
        }
        budget.deadline.remaining()?;
        let mark = self.mark(subject);
        if mark.claim(time_limit)? == Claim::Covered {
            return Ok(());
        }
        match (self.store)(text, budget) {
            Ok(()) => Ok(mark.set_sent()?),
            Err(error) => {
                // A mark that stays here is abandoned after its time limit.
                let _ = mark.remove();
                Err(error.into())
            },
        }
    }

    fn mark(&self, subject: AlertSubject<'_>) -> Mark<'_> {
        match subject {
            AlertSubject::Recipient(mailbox) => self.recipient_mark(mailbox),
            AlertSubject::SessionRecords => machine_mark(&self.state_root, SESSION_RECORDS_MARK),
            AlertSubject::WaitTimes => machine_mark(&self.state_root, WAIT_TIMES_MARK),
        }
    }

    fn recipient_mark(&self, mailbox: &MailboxId) -> Mark<'_> {
        Mark {
            state_root: &self.state_root,
            folder:     self.state_root.join(DIRECT_FAILURES_FOLDER),
            name:       mailbox.to_string(),
        }
    }
}

fn machine_mark<'a>(root: &'a Path, name: &str) -> Mark<'a> {
    Mark {
        state_root: root,
        folder:     root.join(MACHINE_FAILURES_FOLDER),
        name:       name.to_owned(),
    }
}

pub(crate) fn clear_wait_mark(root: &Path) -> Result<(), MarkError> {
    machine_mark(root, WAIT_TIMES_MARK).remove()
}

/// What the end of a delivery means for the condition of its recipient.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ConditionChange {
    WaitTimes,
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
            Ok(report) if report.is_sent() => return Self::End(recipient),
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
            #[cfg(target_os = "linux")]
            DirectError::Route(RouteError::ThirdEnd {
                account,
                cause,
                peak,
                ..
            }) => server_text(&recipient, account, cause, peak),
            DirectError::Route(
                error @ (RouteError::ReadLimit { .. } | RouteError::ReadsTooLarge { .. }),
            ) => read_limit_text(&recipient, error),
            error => direct_text(message, &recipient, error),
        };
        Self::Open { recipient, text }
    }

    /// What a delivery of stored mail means for `recipient`. Large files and the third server
    /// failure open an alert.
    pub(crate) fn after_stored(
        recipient: &MailboxId,
        delivered: &Result<Delivered, DeliveryError>,
    ) -> Self {
        match delivered {
            Ok(Delivered::Confirmed | Delivered::ConfirmedOpen) => Self::End(recipient.clone()),
            #[cfg(target_os = "linux")]
            Ok(Delivered::RouteRefused(RouteError::ThirdEnd {
                account,
                cause,
                peak,
                ..
            })) => Self::Open {
                recipient: recipient.clone(),
                text:      server_text(recipient, account, cause, peak),
            },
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
            #[cfg(target_os = "linux")]
            DirectError::Route(RouteError::ServersFull | RouteError::ThirdEnd { .. }) => Self::Send,
            #[cfg(target_os = "linux")]
            DirectError::Route(RouteError::ServerPaused(_)) => Self::None,
            DirectError::Moved
            | DirectError::Later(_)
            | DirectError::Route(RouteError::Off(_) | RouteError::NotLive)
            | DirectError::Rejected(RejectionReason::Stopped) => Self::None,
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
                | RouteError::UnknownAccount
                | RouteError::StaleEndpoint
                | RouteError::NoTranscript
                | RouteError::SeveralTranscripts
                | RouteError::NoServer
                | RouteError::SeveralOwners
                | RouteError::ServerRefused
                | RouteError::ReadLimit { .. }
                | RouteError::ReadsTooLarge { .. }
                | RouteError::ProofTooLarge(_)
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
    #[error("the time for the alerts to the owner is over, so no new alert is stored")]
    Time(#[from] DeadlineError),
    #[error("the alert to the owner is not stored")]
    Store(#[from] NoticeError),
    #[error("the recipient of a mark cannot be read")]
    Recipient(#[from] RoutingError),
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

#[cfg(target_os = "linux")]
fn server_text(recipient: &MailboxId, account: &str, cause: &str, peak: &str) -> String {
    format!(
        "The Codex server of {account} ended 3 times. The recipient is {}. The cause was {cause}. The peak was {peak}.",
        Address::from(recipient)
    )
}

fn direct_text(message: &StoredMessage, recipient: &MailboxId, error: &DirectError) -> String {
    format!(
        "The direct message {} to {} failed, and this command sent nothing to the recipient. \
         Cause: {}. A later failure for this recipient gives no alert until a message reaches it.",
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
