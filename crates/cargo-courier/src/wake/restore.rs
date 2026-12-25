//! The `restore` command, which arms the wakes that the service manager lost.

use std::fs;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::agenda;
use super::constants::MAILBOX_OPTION;
use super::constants::NO_START_LIMIT;
use super::constants::REPAIR_COMMAND;
use super::constants::RESTART;
use super::constants::RESTART_FIRST;
use super::constants::RESTORE_AGAIN_PREFIX;
use super::constants::RESTORE_COMMAND;
use super::constants::RESTORE_FAILURE_FILE;
use super::constants::RESTORE_FILE;
use super::constants::RESTORE_OPTIONS;
use super::pass;
use super::pass::OptionError;
use super::pass::WakeVersion;
use super::repair::AlertState;
use super::repair::LastError;
use super::state_file::StateError;
use super::state_file::StateFile;
use super::state_file::StoredState;
use super::timer::ArmedWake;
use super::timer::TimerError;
use super::timer::Timers;
use super::timer::UnitState;
use crate::address::Address;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::mailbox;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::arming;
use crate::mailbox::arming::Replacement;
use crate::mailbox::delivery::IndexBuild;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::lock::MailboxLock;
use crate::mailbox::schedule;
use crate::mailbox::schedule::Schedule;
use crate::mailbox::schedule::StoredSchedule;
use crate::mailbox::settlement::Terms;
use crate::message::Hold;
use crate::message::Timestamp;
use crate::routing::RoutingError;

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
}

/// What the check of a mailbox gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Checked {
    /// A timer covers the work, another writer changed the schedule during the check, or the
    /// mailbox needs no wake.
    Verified,
    /// The wake was missing or too late.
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

/// Reads the facts about the recipient of a mailbox.
pub(super) type ReadFacts<'a> =
    dyn Fn(&MailboxId, &Settings, &mut Budget) -> Result<RecipientFacts, RoutingError> + 'a;

/// Why a mailbox gets a check.
#[derive(Clone, Copy, Debug)]
enum CheckReason {
    Restore,
    /// The pass of this version failed.
    Repair(WakeVersion),
}

impl CheckReason {
    const fn command(self) -> &'static str {
        match self {
            Self::Restore => RESTORE_COMMAND,
            Self::Repair(_) => REPAIR_COMMAND,
        }
    }

    /// The timer that started the failed pass. It starts no other pass.
    fn used_unit(self, id: &MailboxId, settings: &Settings) -> Option<String> {
        match self {
            Self::Restore => None,
            Self::Repair(failed) => failed.unit(id, settings),
        }
    }
}

/// The wake that the schedule of a mailbox names.
enum StoredWake {
    Absent,
    /// Its timer started the failed pass, so it starts no other one.
    Used(ArmedWake),
    /// It starts a pass when the service manager has `timer`, its timer with the suffix.
    Usable {
        wake:  ArmedWake,
        timer: String,
    },
}

impl StoredWake {
    const fn armed(&self) -> Option<&ArmedWake> {
        match self {
            Self::Absent => None,
            Self::Used(wake) | Self::Usable { wake, .. } => Some(wake),
        }
    }

    /// The timer that can start a pass.
    fn timer(&self) -> Option<&str> {
        match self {
            Self::Absent | Self::Used(_) => None,
            Self::Usable { timer, .. } => Some(timer),
        }
    }
}

/// What the recipient of a mailbox says about its mail.
#[derive(Clone, Copy)]
enum RecipientState {
    Known {
        hold:  Hold,
        quiet: Duration,
    },
    /// No hold counts, and the pass reports the cause again.
    Unreadable,
}

/// A mailbox with work for a pass.
struct Candidate<'a> {
    id:   &'a MailboxId,
    /// The first time of the mail, the receipt checks and the retries.
    due:  Option<Timestamp>,
    wake: StoredWake,
}

/// The check of the wakes at one time. It reads no message and starts no delivery.
#[derive(Clone, Copy)]
pub(super) struct WakeCheck<'a> {
    /// The folder of the mailboxes.
    pub(super) mailboxes:  &'a Path,
    pub(super) timers:     &'a Timers,
    pub(super) read_facts: &'a ReadFacts<'a>,
    pub(super) settings:   &'a Settings,
    pub(super) now:        Timestamp,
}

impl WakeCheck<'_> {
    /// Arms a wake at the time of the work when no timer covers it.
    pub(super) fn restore(
        &self,
        id: &MailboxId,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        self.check(id, CheckReason::Restore, budget)
    }

    /// Arms a wake after the repair interval when no timer covers the work. The wake that started
    /// the pass `failed` is used, so it covers nothing.
    pub(super) fn repair(
        &self,
        id: &MailboxId,
        failed: WakeVersion,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        self.check(id, CheckReason::Repair(failed), budget)
    }

    fn check(
        &self,
        id: &MailboxId,
        reason: CheckReason,
        budget: &mut Budget,
    ) -> Result<Checked, MailboxError> {
        let Some(candidate) = self.candidate(id, reason, budget)? else {
            return Ok(Checked::Verified);
        };
        let timer = candidate
            .wake
            .timer()
            .map_or(Ok(UnitState::Absent), |unit| {
                self.timers.state(unit, budget)
            })?;
        self.cover(&candidate, timer, reason)
    }

    /// Reads the schedule of the mailbox `id`. It gives nothing when no pass has work there.
    fn candidate<'id>(
        &self,
        id: &'id MailboxId,
        reason: CheckReason,
        budget: &mut Budget,
    ) -> Result<Option<Candidate<'id>>, MailboxError> {
        let StoredSchedule::Present(schedule) =
            schedule::stored_schedule(self.mailboxes, id, budget)?
        else {
            return Ok(None);
        };
        if schedule.pass_due().is_none() {
            return Ok(None);
        }
        let due = schedule.mail_due();
        let used_unit = reason.used_unit(id, self.settings);
        let wake = match schedule.wake {
            None => StoredWake::Absent,
            Some(wake) if used_unit.as_ref() == Some(&wake.unit) => StoredWake::Used(wake),
            Some(wake) => StoredWake::Usable {
                timer: wake.timer()?,
                wake,
            },
        };
        Ok(Some(Candidate { id, due, wake }))
    }

    /// Arms a wake for the `candidate` when its timer with the state `timer` does not cover the
    /// work. The stored times do not show what a hold keeps, so only a gap in them needs the facts
    /// about the recipient. The facts can change until the lock. The pass then reads them again.
    fn cover(
        &self,
        candidate: &Candidate<'_>,
        timer: UnitState,
        reason: CheckReason,
    ) -> Result<Checked, MailboxError> {
        let Candidate { id, due, wake } = candidate;
        let loaded = wake.armed().filter(|_| timer == UnitState::Loaded);
        let is_covered = |work: Timestamp| loaded.is_some_and(|wake| self.covers(wake, work));
        if loaded.is_some() && due.is_none_or(is_covered) {
            return Ok(Checked::Verified);
        }
        let recipient = self.recipient(id, reason);
        let mailbox = Mailbox::at(self.mailboxes, id);
        let earliest = match reason {
            CheckReason::Restore => self.now,
            CheckReason::Repair(_) => self.now.plus(self.settings.repair_interval),
        };
        let next_wake = |lock: &MailboxLock, schedule: &Schedule, budget: &mut Budget| {
            let stored = schedule.pass_due()?;
            let next = match recipient {
                RecipientState::Unreadable => Ok(Some(stored)),
                RecipientState::Known { hold, quiet } => {
                    let terms = Terms {
                        settings: self.settings,
                        now: self.now,
                        quiet,
                    };
                    agenda::read(&mailbox, lock, terms, hold, budget, |agenda| {
                        agenda.next_wake(&[])
                    })
                },
            };
            // The pass finds the same error. It repairs the index or reports the error.
            let work = next.unwrap_or(Some(stored))?;
            (!is_covered(work)).then(|| work.max(earliest))
        };
        let replacement = arming::replace_wake(
            &mailbox,
            wake.armed(),
            next_wake,
            self.timers,
            self.settings,
            // The read of the recipient can use the whole time of its own budget.
            &mut pass::attempt_budget(self.settings),
        )?;
        Ok(match replacement {
            Replacement::Armed => Checked::Armed,
            Replacement::NotNeeded => Checked::Verified,
        })
    }

    /// Whether `wake` is early enough for work at `work`. A pass that no route or slot takes waits
    /// for the repair interval, so its wake must stay.
    fn covers(&self, wake: &ArmedWake, work: Timestamp) -> bool {
        wake.armed_for <= work.max(self.now).plus(self.settings.repair_interval)
    }

    /// Reads the recipient, and prints an error of the read.
    fn recipient(&self, id: &MailboxId, reason: CheckReason) -> RecipientState {
        let budget = &mut pass::attempt_budget(self.settings);
        match (self.read_facts)(id, self.settings, budget) {
            Ok(facts) => RecipientState::Known {
                hold:  facts.hold,
                quiet: facts.quiet.into(),
            },
            Err(error) => {
                let error = anyhow::Error::from(error).context(id.clone());
                cli::print_command_error(reason.command(), error);
                RecipientState::Unreadable
            },
        }
    }
}

/// What the check of one group of mailboxes gave.
#[derive(Debug, Default)]
struct GroupResult {
    armed:      usize,
    /// The mailboxes with an error.
    unverified: usize,
}

impl GroupResult {
    /// Counts and prints an error of the mailbox `id`.
    fn add_error(&mut self, id: &MailboxId, error: impl Into<anyhow::Error>) {
        self.unverified += 1;
        cli::print_command_error(RESTORE_COMMAND, error.into().context(id.clone()));
    }
}

/// The last mailbox of the last complete group that had a change or an error.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestorePosition {
    after: MailboxId,
}

/// The last failure of a `restore` for all mailboxes. The file is the only store of the alert about
/// it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreFailure {
    error: LastError,
    alert: AlertState,
}

/// The mailboxes that a call checks.
pub(super) enum Scope {
    Each,
    One(MailboxId),
}

/// The check of each mailbox, in groups. A call after a stop begins after the last stored group.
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
        let file = StateFile::new(
            self.state_root,
            self.state_root.to_owned(),
            RESTORE_FILE.to_owned(),
        );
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
            let GroupResult {
                armed,
                unverified: errors,
            } = self.restore_group(group);
            unverified += errors;
            // A group that needed nothing is quick to check again. After the last group no position
            // is necessary.
            if armed + errors > 0
                && let (Some(last), Some(_)) = (group.last(), groups.peek())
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

    /// Checks one group with one question about all of its timers. Each mailbox and the question
    /// have their own budgets, because another process can hold the lock of a mailbox for the whole
    /// time of a budget. An error of the question is an error of each mailbox with work.
    fn restore_group(&self, group: &[MailboxId]) -> GroupResult {
        let WakeCheck {
            timers, settings, ..
        } = self.check;
        let mut result = GroupResult::default();
        let mut candidates = Vec::new();
        for id in group {
            let budget = &mut pass::attempt_budget(settings);
            match self.check.candidate(id, CheckReason::Restore, budget) {
                Ok(candidate) => candidates.extend(candidate),
                Err(error) => result.add_error(id, error),
            }
        }
        let units: Vec<_> = candidates
            .iter()
            .filter_map(|candidate| candidate.wake.timer())
            .collect();
        let states = timers
            .states(&units, &mut pass::attempt_budget(settings))
            .map_err(|error| format!("{:#}", anyhow::Error::from(error)));
        for candidate in &candidates {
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

/// The `ReadFacts` of the commands. It can build the staff index, so the caller holds no lock.
pub(super) fn read_facts(
    id: &MailboxId,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<RecipientFacts, RoutingError> {
    RecipientFacts::read(&Address::from(id), IndexBuild::Allowed, settings, budget)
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

fn failure_file(state_root: &Path) -> StateFile {
    StateFile::new(
        state_root,
        state_root.to_owned(),
        RESTORE_FAILURE_FILE.to_owned(),
    )
}

/// Stores the error `text` of a `restore` for all mailboxes. The second failure in sequence opens
/// the alert. An alert that is open or sent stays as it is. After a damaged file, the sequence
/// begins again.
pub(super) fn record_failure(
    state_root: &Path,
    text: &str,
    settings: &Settings,
) -> Result<(), StateError> {
    let budget = &mut pass::attempt_budget(settings);
    let file = failure_file(state_root);
    let lock = file.lock(budget)?;
    let alert = match file.read::<RestoreFailure>(budget)? {
        StoredState::Absent | StoredState::Damaged(_) => AlertState::None,
        StoredState::Present(stored) => match stored.alert {
            AlertState::None => AlertState::Open,
            alert @ (AlertState::Open | AlertState::Sent) => alert,
        },
    };
    let error = LastError::reported(text);
    file.store(&lock, &RestoreFailure { error, alert })
}

/// Ends the sequence of failures after a `restore` for all mailboxes with no error.
pub(super) fn end_failure(state_root: &Path, settings: &Settings) -> Result<(), StateError> {
    failure_file(state_root).remove(&pass::attempt_budget(settings))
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
            && let Err(error) = constants::state_root()
                .map_err(StateError::from)
                .and_then(|state_root| record_failure(&state_root, &text, settings))
        {
            cli::print_command_error(RESTORE_COMMAND, error);
        }
        if let Err(error) = Timers::from_path(settings.machines.timer_place())
            .and_then(|timers| restore_again(&scope, owner, &timers, now, settings))
        {
            cli::print_command_error(RESTORE_COMMAND, error);
        }
    }
    arguments.failure(text)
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
    let mut command = vec![settings.program.clone(), RESTORE_COMMAND.to_owned()];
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
        read_facts: &read_facts,
        settings,
        now,
    };
    match scope {
        Scope::Each => {
            let state_root = &constants::state_root()?;
            Restore { state_root, check }.run()?;
            Ok(end_failure(state_root, settings)?)
        },
        Scope::One(id) => {
            let checked = check.restore(id, &mut pass::attempt_budget(settings))?;
            writeln!(io::stdout().lock(), "{}", checked.word()).map_err(RestoreError::Output)
        },
    }
}
