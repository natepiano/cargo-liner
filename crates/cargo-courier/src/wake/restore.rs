//! The `restore` command, which arms the wakes that the service manager lost.

use std::fs;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use serde::Deserialize;
use serde::Serialize;

use super::constants::MAILBOX_OPTION;
use super::constants::RESTORE_COMMAND;
use super::constants::RESTORE_FILE;
use super::constants::RESTORE_OPTIONS;
use super::pass;
use super::pass::OptionError;
use super::pass::WakeVersion;
use super::state_file::StateError;
use super::state_file::StateFile;
use super::state_file::StoredState;
use super::timer::TimerError;
use super::timer::Timers;
use super::timer::UnitState;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::identity::MailboxId;
use crate::mailbox;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::arming;
use crate::mailbox::arming::Replacement;
use crate::mailbox::schedule;
use crate::mailbox::schedule::StoredSchedule;
use crate::message::Timestamp;

/// Why `restore` did not check each wake.
#[derive(Debug, thiserror::Error)]
pub(super) enum RestoreError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Timer(#[from] TimerError),
    #[error(transparent)]
    Mailbox(#[from] MailboxError),
    #[error("the file with the position in the list of the mailboxes had {0} errors")]
    Position(usize),
    #[error("the folder `{path}` cannot be read")]
    Folder { path: PathBuf, source: Error },
    #[error("the result cannot be written")]
    Output(#[source] Error),
    #[error("{0} mailboxes have no verified wake")]
    Unverified(usize),
}

/// What the check of a mailbox gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Checked {
    /// The service manager has the wake, another writer changed the schedule during the check, or
    /// the mailbox needs no wake.
    Verified,
    /// The wake was missing.
    Armed,
}

impl Checked {
    const fn word(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Armed => "armed",
        }
    }
}

/// The check of the wakes at one time. It reads no message and starts no delivery.
#[derive(Clone, Copy)]
pub(super) struct WakeCheck<'a> {
    /// The folder of the mailboxes.
    pub(super) mailboxes: &'a Path,
    pub(super) timers:    &'a Timers,
    pub(super) settings:  &'a Settings,
    pub(super) now:       Timestamp,
}

impl WakeCheck<'_> {
    /// Arms a missing wake at the time of its work.
    pub(super) fn restore(
        &self,
        id: &MailboxId,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        self.check(id, WakeVersion::Unknown, self.now, budget)
    }

    /// Arms a missing wake after the repair interval. The wake that started the pass `failed` is
    /// used, so it is missing too.
    pub(super) fn repair(
        &self,
        id: &MailboxId,
        failed: WakeVersion,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        let earliest = self.now.plus(self.settings.repair_interval);
        self.check(id, failed, earliest, budget)
    }

    /// Arms a wake that is not before `earliest` when the mailbox has work and no usable timer.
    fn check(
        &self,
        id: &MailboxId,
        used: WakeVersion,
        earliest: Timestamp,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        let StoredSchedule::Present(schedule) =
            schedule::stored_schedule(self.mailboxes, id, budget)?
        else {
            return Ok(Checked::Verified);
        };
        if schedule.earliest_deadline().is_none() {
            return Ok(Checked::Verified);
        }
        let used_unit = used.unit(id, self.settings);
        if let Some(wake) = &schedule.wake
            && used_unit.as_ref() != Some(&wake.unit)
            && self.timers.timer_state(wake, budget)? == UnitState::Loaded
        {
            return Ok(Checked::Verified);
        }
        let Some(mailbox) = Mailbox::existing(self.mailboxes, id, budget)? else {
            return Ok(Checked::Verified);
        };
        let replacement = arming::replace_missing(
            &mailbox,
            schedule.wake.as_ref(),
            earliest,
            self.timers,
            self.settings,
            budget,
        )?;
        Ok(match replacement {
            Replacement::Armed => Checked::Armed,
            Replacement::NotNeeded => Checked::Verified,
        })
    }
}

/// The last mailbox of the last complete group.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestorePosition {
    after: MailboxId,
}

/// The check of each mailbox, in groups. A call after a stop begins after the last complete group.
/// Then it checks the mailboxes up to there again, because a restart of the machine loses their
/// timers too.
pub(super) struct Restore<'a> {
    pub(super) state_root: &'a Path,
    pub(super) check:      WakeCheck<'a>,
}

impl Restore<'_> {
    /// Checks the mailboxes. After an error of one mailbox the others continue. The position only
    /// saves time, so they also continue after an error of its file.
    pub(super) fn run(&self) -> Result<(), RestoreError> {
        let settings = self.check.settings;
        let file = StateFile::new(self.state_root.to_owned(), RESTORE_FILE.to_owned());
        let mut position_errors = 0;
        let position = match file.read::<RestorePosition>(&mut pass::attempt_budget(settings)) {
            Ok(StoredState::Present(position)) => Some(position),
            Ok(StoredState::Absent | StoredState::Damaged(_)) => None,
            Err(error) => {
                count_error(&mut position_errors, error);
                None
            },
        };
        let mailboxes = self.mailboxes_from(position.as_ref())?;
        let size = usize::try_from(settings.wake.cleanup_entries)
            .unwrap_or(usize::MAX)
            .max(1);
        let mut unverified = 0;
        let mut groups = mailboxes.chunks(size).peekable();
        while let Some(group) = groups.next() {
            for id in group {
                // Another process can hold the lock of a mailbox for the whole time of a budget.
                let budget = &mut pass::attempt_budget(settings);
                if let Err(error) = self.check.restore(id, budget) {
                    unverified += 1;
                    let error = anyhow::Error::from(error).context(id.clone());
                    cli::print_command_error(RESTORE_COMMAND, error);
                }
            }
            // After the last group no position is necessary.
            if let (Some(last), Some(_)) = (group.last(), groups.peek())
                && let Err(error) = store_position(&file, last, settings)
            {
                count_error(&mut position_errors, error);
            }
        }
        if let Err(error) = file.remove(&pass::attempt_budget(settings)) {
            count_error(&mut position_errors, error);
        }
        if unverified > 0 {
            return Err(RestoreError::Unverified(unverified));
        }
        if position_errors > 0 {
            return Err(RestoreError::Position(position_errors));
        }
        Ok(())
    }

    /// Each mailbox in the order of the names. With a `position`, the mailboxes up to and with it
    /// come after the others. A file with another name is no mailbox.
    fn mailboxes_from(
        &self,
        position: Option<&RestorePosition>,
    ) -> Result<Vec<MailboxId>, RestoreError> {
        let folder = self.check.mailboxes;
        let failed = |source| RestoreError::Folder {
            path: folder.to_owned(),
            source,
        };
        let entries = match fs::read_dir(folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries.map_err(failed)?,
        };
        let mut mailboxes = Vec::new();
        for entry in entries {
            let name = entry.map_err(failed)?.file_name();
            let id = name
                .to_str()
                .and_then(|name| MailboxId::try_from(name).ok());
            mailboxes.extend(id);
        }
        mailboxes.sort_unstable();
        if let Some(position) = position {
            let first = mailboxes.partition_point(|id| *id <= position.after);
            mailboxes.rotate_left(first);
        }
        Ok(mailboxes)
    }
}

/// Stores the last mailbox of a complete group.
fn store_position(
    file: &StateFile,
    after: &MailboxId,
    settings: &Settings,
) -> Result<(), StateError> {
    let lock = file.lock(&pass::attempt_budget(settings))?;
    let after = after.clone();
    file.store(&lock, &RestorePosition { after })
}

/// Counts and prints an error of the position file.
fn count_error(errors: &mut usize, error: StateError) {
    *errors += 1;
    let error = anyhow::Error::from(error).context(RESTORE_FILE);
    cli::print_command_error(RESTORE_COMMAND, error);
}

/// The mailboxes that a call checks.
enum Scope {
    Each,
    One(MailboxId),
}

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let scope = match read_options(&arguments) {
        Ok(scope) => scope,
        Err(error) => return arguments.usage_error(error),
    };
    match restore(&scope, Timestamp::now(), settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(format!("{:#}", anyhow::Error::from(error))),
    }
}

fn read_options(arguments: &Arguments) -> Result<Scope, OptionError> {
    let read = arguments.read(&RESTORE_OPTIONS)?;
    read.no_words()?;
    Ok(match read.filled(MAILBOX_OPTION)? {
        Some(mailbox) => Scope::One(MailboxId::try_from(mailbox)?),
        None => Scope::Each,
    })
}

fn restore(scope: &Scope, now: Timestamp, settings: &Settings) -> Result<(), RestoreError> {
    let timers = Timers::from_path(settings.machines.timer_place())?;
    let check = WakeCheck {
        mailboxes: &mailbox::root()?,
        timers: &timers,
        settings,
        now,
    };
    match scope {
        Scope::Each => Restore {
            state_root: &constants::state_root()?,
            check,
        }
        .run(),
        Scope::One(id) => {
            let checked = check.restore(id, &mut pass::attempt_budget(settings))?;
            writeln!(io::stdout().lock(), "{}", checked.word()).map_err(RestoreError::Output)
        },
    }
}
