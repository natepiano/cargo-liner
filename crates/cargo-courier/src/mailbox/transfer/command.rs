//! The options and results of the move command.

use std::ffi::OsStr;
use std::path::Path;
use std::process::ExitCode;

use super::transition::MoveError;
use super::transition::Started;
use super::transition::Stopped;
use super::transition::Transfer;
use crate::budget::Deadline;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::IdentityError;
use crate::identity::MailboxId;
use crate::mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::constants::MOVE_OPTIONS;
use crate::mailbox::constants::MOVE_START;
use crate::mailbox::constants::MOVE_START_COMMAND;
use crate::mailbox::constants::MOVE_STOP;
use crate::mailbox::constants::MOVE_STOP_COMMAND;
use crate::mailbox::constants::MOVE_TIME;
use crate::mailbox::constants::MOVED_MESSAGE;
use crate::mailbox::constants::MOVED_MESSAGES;
use crate::mailbox::constants::TAKING_MAIL;
use crate::message::Timestamp;
use crate::outcome::Outcome;
use crate::outcome::Report;
use crate::routing;
use crate::routing::IndexBuild;
use crate::wake::constants::MAILBOX_OPTION;

/// Why the words of the command name no mailbox.
#[derive(Debug, thiserror::Error)]
enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error(transparent)]
    Mailbox(#[from] IdentityError),
}

/// Runs `move stop` or `move start`.
pub(crate) fn run(mut arguments: Arguments, settings: &Settings) -> ExitCode {
    let word = arguments.take_word();
    match word.as_deref().and_then(OsStr::to_str) {
        Some(MOVE_STOP) => run_stop(arguments.renamed(MOVE_STOP_COMMAND), settings),
        Some(MOVE_START) => run_start(arguments.renamed(MOVE_START_COMMAND), settings),
        _ => arguments.usage_error(format_args!(
            "the next word must be `{MOVE_STOP}` or `{MOVE_START}`"
        )),
    }
}

fn run_stop(arguments: Arguments, settings: &Settings) -> ExitCode {
    let mailbox = match read_mailbox(&arguments) {
        Ok(mailbox) => mailbox,
        Err(OptionError::Mailbox(error)) => {
            return cli::print(&Report::new(Outcome::Refused, error.to_string()));
        },
        Err(error) => return arguments.usage_error(error),
    };
    let stopped = stop(&mailbox, settings);
    let text = stopped.and_then(|stopped| match stopped {
        Stopped::Listed(list) => Ok(Ok(list.to_text()?)),
        Stopped::Attempt(delivery) => Ok(Err(still_runs(delivery))),
        Stopped::NotRecorded => Ok(Err(Report::new(
            Outcome::Refused,
            format!("the staff record does not have the recipient of mailbox {mailbox}"),
        ))),
    });
    match text {
        Ok(Ok(text)) => cli::print_text(text),
        Ok(Err(report)) => cli::print(&report),
        Err(error) => arguments.failure(format!("{:#}", anyhow::Error::from(error))),
    }
}

fn run_start(arguments: Arguments, settings: &Settings) -> ExitCode {
    let mailbox = match read_mailbox(&arguments) {
        Ok(mailbox) => mailbox,
        Err(error) => return arguments.usage_error(error),
    };
    match start(&mailbox, settings) {
        Ok(Started::TakingMail { moved: 0 }) => cli::print_text(TAKING_MAIL),
        Ok(Started::TakingMail { moved }) => {
            let notice = if moved == 1 {
                MOVED_MESSAGE
            } else {
                MOVED_MESSAGES
            };
            cli::print_text(format_args!("{TAKING_MAIL}\n{moved} {notice}"))
        },
        Ok(Started::Attempt(delivery)) => cli::print(&still_runs(delivery)),
        Err(error) => arguments.failure(format!("{:#}", anyhow::Error::from(error))),
    }
}

fn read_mailbox(arguments: &Arguments) -> Result<MailboxId, OptionError> {
    let read = arguments.read(&MOVE_OPTIONS)?;
    read.no_words()?;
    Ok(MailboxId::try_from(read.required(MAILBOX_OPTION)?)?)
}

fn stop(mailbox: &MailboxId, settings: &Settings) -> Result<Stopped, MoveError> {
    let root = mailbox::root().map_err(MailboxError::from)?;
    transfer(&root, mailbox, settings).stop()
}

fn start(mailbox: &MailboxId, settings: &Settings) -> Result<Started, MoveError> {
    let root = mailbox::root().map_err(MailboxError::from)?;
    transfer(&root, mailbox, settings).start()
}

fn transfer<'a>(root: &'a Path, mailbox: &'a MailboxId, settings: &'a Settings) -> Transfer<'a> {
    Transfer {
        root,
        mailbox,
        find_service: &|id, settings, budget| {
            routing::mail_service(id, IndexBuild::Allowed, settings, budget)
        },
        settings,
        now: Timestamp::now(),
        deadline: Deadline::after(MOVE_TIME),
    }
}

/// The report about an attempt whose process has the claim.
fn still_runs(delivery: DeliveryId) -> Report {
    Report::new(
        Outcome::Pending,
        format!("delivery {delivery} still runs. Run this command again"),
    )
}
