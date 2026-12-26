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
use super::constants::NO_START_LIMIT;
use super::constants::RESTART;
use super::constants::RESTART_FIRST;
use super::constants::RESTORE_AGAIN_PREFIX;
use super::constants::RESTORE_COMMAND;
use super::constants::RESTORE_FILE;
use super::constants::RESTORE_OPTIONS;
use super::constants::RESTORE_TIME;
use super::notifier;
use super::notifier::NoticeError;
use super::notifier::Notifier;
use super::pass;
use super::pass::OptionError;
use super::restore_failure;
use super::state_file::StateError;
use super::state_file::StateFile;
use super::state_file::StoredState;
use super::timer::TimerError;
use super::timer::Timers;
use super::timer::UnitState;
use super::wake_check;
use super::wake_check::CheckReason;
use super::wake_check::Checked;
use super::wake_check::WakeCheck;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::cli;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::constants::PROGRAM;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::mailbox;
use crate::mailbox::MailboxError;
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
    #[error("the file with the last failure of the command cannot be removed")]
    Failure(#[from] StateError),
    #[error("the folder `{path}` cannot be read")]
    Folder { path: PathBuf, source: Error },
    #[error("the result cannot be written")]
    Output(#[source] Error),
    #[error("{0} mailboxes have no verified wake")]
    Unverified(usize),
    #[error(
        "the time for the checks ended: {unchecked} mailboxes got no check, and {unverified} \
         others have no verified wake"
    )]
    Stopped {
        unchecked:  usize,
        unverified: usize,
    },
}

/// What the check of one group of mailboxes gave.
#[derive(Debug, Default)]
struct GroupResult<'a> {
    armed:        usize,
    /// The mailboxes with an error.
    unverified:   usize,
    /// The mailboxes that got no check, because the time for the checks ended.
    unchecked:    usize,
    /// The last mailbox with work that got its check.
    last_checked: Option<&'a MailboxId>,
}

impl GroupResult<'_> {
    /// Counts and prints an error of the mailbox `id`.
    fn add_error(&mut self, id: &MailboxId, error: impl Into<anyhow::Error>) {
        self.unverified += 1;
        cli::print_command_error(RESTORE_COMMAND, error.into().context(id.clone()));
    }
}

/// The last mailbox of the last complete group that had a change or an error, or the last mailbox
/// that got its check before the time for the checks ended.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestorePosition {
    after: MailboxId,
}

/// The mailboxes that a call checks.
pub(super) enum Scope {
    Each,
    One(MailboxId),
}

/// The check of each mailbox, in groups. A call after a stop begins after the stored position. Then
/// it checks the mailboxes up to there again, because a restart of the machine loses their
/// timers too.
pub(super) struct Restore<'a> {
    pub(super) state_root: &'a Path,
    pub(super) check:      WakeCheck<'a>,
}

impl Restore<'_> {
    /// Checks the mailboxes. After an error of one mailbox the others continue. The position only
    /// saves time, so they also continue after an error of its file. No check begins after the time
    /// for the checks, so the caller can store the failure before the service manager stops it.
    pub(super) fn run(&self) -> Result<(), RestoreError> {
        let settings = self.check.settings;
        let file = StateFile::new(
            self.state_root,
            self.state_root.to_owned(),
            RESTORE_FILE.to_owned(),
        );
        let mut position_errors = 0;
        let position = match file.read::<RestorePosition>(&mut self.check.budget()) {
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
        let mut last_checked = None;
        let mut groups = mailboxes.chunks(size).peekable();
        while let Some(group) = groups.next() {
            let GroupResult {
                armed,
                unverified: errors,
                unchecked,
                last_checked: last_in_group,
            } = self.restore_group(group);
            unverified += errors;
            if unchecked > 0 {
                // The next call begins with the mailboxes that got no check. When the reads of the
                // first group use the whole time, there is no position. Those reads take no lock,
                // so only a disk that does not answer or a very large group can do that.
                if let Some(after) = last_in_group.or(last_checked)
                    && let Err(error) =
                        store_position(&file, after, &pass::attempt_budget(settings))
                {
                    print_position_error(error);
                }
                return Err(RestoreError::Stopped {
                    unchecked: unchecked + groups.map(<[_]>::len).sum::<usize>(),
                    unverified,
                });
            }
            last_checked = group.last();
            // A group that needed nothing is quick to check again. After the last group no position
            // is necessary. When the time ended, the next turn stores the position.
            if armed + errors > 0
                && self.check.deadline.remaining().is_ok()
                && let (Some(last), Some(_)) = (last_checked, groups.peek())
                && let Err(error) = store_position(&file, last, &self.check.budget())
            {
                count_error(&mut position_errors, error);
            }
        }
        // The store of a failure needs the time after the checks. An old position only changes the
        // order of the next call.
        if self.check.deadline.remaining().is_ok()
            && let Err(error) = file.remove(&self.check.budget())
        {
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

    /// Checks one group with one question about all of its timers. Each mailbox and the question
    /// have their own budgets, because another process can hold the lock of a mailbox for the whole
    /// time of a budget. An error of the question is an error of each mailbox with work. A question
    /// that had less than the time of one attempt and did not end is no check of a mailbox.
    fn restore_group<'a>(&self, group: &'a [MailboxId]) -> GroupResult<'a> {
        let WakeCheck {
            timers, deadline, ..
        } = self.check;
        let mut result = GroupResult::default();
        let mut candidates = Vec::new();
        for id in group {
            if deadline.remaining().is_err() {
                result.unchecked += 1;
                continue;
            }
            match self
                .check
                .candidate(id, CheckReason::Restore, &mut self.check.budget())
            {
                Ok(candidate) => candidates.extend(candidate),
                Err(error) => result.add_error(id, error),
            }
        }
        let units: Vec<_> = candidates
            .iter()
            .filter_map(|candidate| candidate.wake.timer())
            .collect();
        let has_full_time = deadline
            .remaining()
            .is_ok_and(|time| time >= self.check.settings.delivery.timeout);
        let states = match timers.states(&units, &mut self.check.budget()) {
            Err(TimerError::Deadline(_)) if !has_full_time => {
                result.unchecked += candidates.len();
                return result;
            },
            states => states.map_err(|error| format!("{:#}", anyhow::Error::from(error))),
        };
        for candidate in &candidates {
            if deadline.remaining().is_err() {
                result.unchecked += 1;
                continue;
            }
            result.last_checked = Some(candidate.id);
            let timer = match (candidate.wake.timer(), &states) {
                (_, Err(text)) => Err(anyhow::Error::msg(text.clone())),
                (None, Ok(_)) => Ok(UnitState::Absent),
                (Some(unit), Ok(states)) => states.of(unit).map_err(anyhow::Error::from),
            };
            let checked = timer
                .and_then(|timer| Ok(self.check.cover(candidate, timer, CheckReason::Restore)?));
            match checked {
                Ok(Checked::Verified) => {},
                Ok(Checked::Armed) => result.armed += 1,
                Err(error) => result.add_error(candidate.id, error),
            }
        }
        result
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

/// Stores the mailbox after which the next call begins.
fn store_position(file: &StateFile, after: &MailboxId, budget: &Budget) -> Result<(), StateError> {
    let lock = file.lock(budget)?;
    let after = after.clone();
    file.store(&lock, &RestorePosition { after })
}

/// Counts and prints an error of the position file.
fn count_error(errors: &mut usize, error: StateError) {
    *errors += 1;
    print_position_error(error);
}

fn print_position_error(error: StateError) {
    let error = anyhow::Error::from(error).context(RESTORE_FILE);
    cli::print_command_error(RESTORE_COMMAND, error);
}

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let scope = match read_options(&arguments) {
        Ok(scope) => scope,
        Err(error) => return arguments.usage_error(error),
    };
    let now = Timestamp::now();
    let Err(error) = restore(&scope, now, settings) else {
        return ExitCode::SUCCESS;
    };
    let text = format!("{:#}", anyhow::Error::from(error));
    // A machine with no known name has no name for the timer and stores no failure.
    if let Some(owner) = &settings.machines.this {
        if matches!(scope, Scope::Each)
            && let Err(error) =
                constants::state_root()
                    .map_err(StateError::from)
                    .and_then(|state_root| {
                        restore_failure::record_failure(&state_root, &text, now, settings)
                    })
        {
            cli::print_command_error(RESTORE_COMMAND, error);
        }
        if let Err(error) = follow_failure(&scope, owner, now, settings) {
            cli::print_command_error(RESTORE_COMMAND, error);
        }
    }
    arguments.failure(text)
}

/// Starts the next try after a failure. Then it sends the open alert about the failures of a
/// `restore` for all mailboxes, also when that start failed. With no timer program the alert stays
/// open, and stderr has one line about that.
fn follow_failure(
    scope: &Scope,
    owner: &MachineName,
    now: Timestamp,
    settings: &Settings,
) -> Result<(), NoticeError> {
    let timers = match Timers::from_path(settings.machines.timer_place()) {
        Ok(timers) => timers,
        Err(error) => {
            if matches!(scope, Scope::Each)
                && restore_failure::open_failure(&constants::state_root()?, settings)?.is_some()
            {
                cli::print_command_error(RESTORE_COMMAND, NoticeError::NoTimers);
            }
            return Err(error.into());
        },
    };
    if let Err(error) = restore_again(scope, owner, &timers, now, settings) {
        cli::print_command_error(RESTORE_COMMAND, error);
    }
    match scope {
        Scope::Each => restore_failure::send_failure_alert(
            &constants::state_root()?,
            &Notifier {
                mailboxes: &mailbox::root()?,
                timers: &timers,
                find_owner: &notifier::alert_holder,
                settings,
                now,
            },
        ),
        Scope::One(_) => Ok(()),
    }
}

/// Starts one timer that runs `restore` with the same `scope` after the repair interval. Its
/// service starts again after each interval until a run has no failure. A loaded unit already does
/// this. The service can be the one that runs this process, and its timer can be gone then.
pub(super) fn restore_again(
    scope: &Scope,
    owner: &MachineName,
    timers: &Timers,
    now: Timestamp,
    settings: &Settings,
) -> Result<(), TimerError> {
    let mut unit = format!("{RESTORE_AGAIN_PREFIX}{owner}");
    let mut command = vec![PROGRAM.to_owned(), RESTORE_COMMAND.to_owned()];
    if let Scope::One(id) = scope {
        let mailbox = id.to_string();
        unit = format!("{unit}-{mailbox}");
        command.extend([MAILBOX_OPTION.to_owned(), mailbox]);
    }
    let restart = [
        RESTART.to_owned(),
        NO_START_LIMIT.to_owned(),
        format!("{RESTART_FIRST}{}", settings.repair_interval.as_secs()),
    ];
    let command: Vec<_> = command.iter().map(String::as_str).collect();
    let at = now.plus(settings.repair_interval);
    let budget = &mut pass::attempt_budget(settings);
    timers.start_once(&unit, at, &restart, &command, budget)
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
        read_facts: &wake_check::read_facts,
        settings,
        now,
        deadline: Deadline::after(RESTORE_TIME),
    };
    match scope {
        Scope::Each => {
            let state_root = &constants::state_root()?;
            Restore { state_root, check }.run()?;
            Ok(restore_failure::end_failure(state_root, settings)?)
        },
        Scope::One(id) => {
            let checked = check.restore(id, &mut check.budget())?;
            writeln!(io::stdout().lock(), "{}", checked.word()).map_err(RestoreError::Output)
        },
    }
}
