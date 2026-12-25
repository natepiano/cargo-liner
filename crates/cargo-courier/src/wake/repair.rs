//! The `repair` command, which arms the wake of a mailbox after its last pass failed.

use std::path::Path;
use std::process::ExitCode;

use serde::Deserialize;
use serde::Serialize;

use super::constants::ERROR_TEXT_BYTES;
use super::constants::INSTANCE_MARK;
use super::constants::INSTANCE_OPTION;
use super::constants::MAILBOX_OPTION;
use super::constants::OWNER_OPTION;
use super::constants::REPAIR_COMMAND;
use super::constants::REPAIR_OPTIONS;
use super::constants::REPAIR_WAKE_PREFIX;
use super::constants::REPAIRS_FOLDER;
use super::constants::SCHEDULE_VERSION_OPTION;
use super::constants::STATE_FILE_SUFFIX;
use super::pass;
use super::pass::OptionError;
use super::pass::WakeVersion;
use super::restore::WakeCheck;
use super::state_file::StateError;
use super::state_file::StateFile;
use super::state_file::StoredState;
use super::timer::TimerError;
use super::timer::Timers;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::constants::PROGRAM;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::log;
use crate::message::Timestamp;

/// The error of the last pass of a mailbox. The request is the only store of the alert about it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RepairRequest {
    pub(super) owner:   MachineName,
    pub(super) mailbox: MailboxId,
    /// The version that names the timer of the last pass that failed.
    pub(super) version: WakeVersion,
    /// The time of the first failure.
    pub(super) opened:  Timestamp,
    pub(super) error:   LastError,
    pub(super) alert:   AlertState,
}

/// The error text of the last pass that failed. The file form is a text or `null`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum LastError {
    Reported(String),
    /// The pass ended before it could write its error, for example after a signal.
    NotReported,
}

/// Whether a person gets an alert about the mailbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AlertState {
    /// The service manager still starts the pass again.
    None,
    Open,
    Sent,
}

/// The request for the repair of one mailbox.
pub(super) struct RequestFile<'a> {
    pub(super) file: StateFile,
    owner:           &'a MachineName,
    mailbox:         &'a MailboxId,
}

impl<'a> RequestFile<'a> {
    pub(super) fn new(state_root: &Path, owner: &'a MachineName, mailbox: &'a MailboxId) -> Self {
        Self {
            file: StateFile::new(
                state_root.join(REPAIRS_FOLDER),
                format!("{owner}-{mailbox}{STATE_FILE_SUFFIX}"),
            ),
            owner,
            mailbox,
        }
    }

    pub(super) fn read(
        &self,
        budget: &mut Budget,
    ) -> Result<StoredState<RepairRequest>, StateError> {
        self.file.read(budget)
    }

    /// Stores the error `text` of a pass that failed. It opens no alert and keeps a stored one. A
    /// damaged request is written again.
    pub(super) fn record_failure(
        &self,
        version: WakeVersion,
        text: &str,
        now: Timestamp,
        budget: &mut Budget,
    ) -> Result<(), StateError> {
        let text = &text[..text.floor_char_boundary(ERROR_TEXT_BYTES)];
        let error = LastError::Reported(text.to_owned());
        let lock = self.file.lock(budget)?;
        let request = match self.read(budget)? {
            StoredState::Present(stored) => RepairRequest {
                version,
                error,
                ..stored
            },
            StoredState::Absent | StoredState::Damaged(_) => {
                self.first(version, error, AlertState::None, now)
            },
        };
        self.file.store(&lock, &request)
    }

    /// Opens the alert. An alert that is open or sent stays as it is. A damaged request is written
    /// again.
    fn open_alert(
        &self,
        version: WakeVersion,
        now: Timestamp,
        budget: &mut Budget,
    ) -> Result<(), StateError> {
        let lock = self.file.lock(budget)?;
        let request = match self.read(budget)? {
            StoredState::Present(stored) if stored.alert != AlertState::None => return Ok(()),
            StoredState::Present(stored) => RepairRequest {
                alert: AlertState::Open,
                ..stored
            },
            StoredState::Absent | StoredState::Damaged(_) => {
                self.first(version, LastError::NotReported, AlertState::Open, now)
            },
        };
        self.file.store(&lock, &request)
    }

    /// Removes the request after a pass with no failure.
    pub(super) fn end(&self, budget: &Budget) -> Result<(), StateError> { self.file.remove(budget) }

    fn first(
        &self,
        version: WakeVersion,
        error: LastError,
        alert: AlertState,
        now: Timestamp,
    ) -> RepairRequest {
        RepairRequest {
            owner: self.owner.clone(),
            mailbox: self.mailbox.clone(),
            version,
            opened: now,
            error,
            alert,
        }
    }
}

/// Why the wake of the mailbox is not repaired.
#[derive(Debug, thiserror::Error)]
pub(super) enum RepairError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("the repair request cannot be used")]
    Request(#[from] StateError),
    #[error(transparent)]
    Timer(#[from] TimerError),
    /// One repair wake comes after the repair interval.
    #[error("the wake of the mailbox is not armed, and a repair wake tries again")]
    Wake(#[source] MailboxError),
    #[error("the wake of the mailbox is not armed ({cause}), and no repair wake started")]
    NoRepairWake {
        cause:  Box<MailboxError>,
        source: TimerError,
    },
}

/// The mailbox that needs a repair.
#[derive(Debug)]
struct Target {
    owner:   MachineName,
    mailbox: MailboxId,
    version: WakeVersion,
}

/// Reads the text that a template unit has for `%i`.
impl TryFrom<&str> for Target {
    type Error = OptionError;

    fn try_from(instance: &str) -> Result<Self, Self::Error> {
        let parts: Vec<_> = instance.split(INSTANCE_MARK).collect();
        let [owner, mailbox, version] = parts[..] else {
            return Err(OptionError::Instance(instance.to_owned()));
        };
        Ok(Self {
            owner:   MachineName::try_from(owner)?,
            mailbox: MailboxId::try_from(mailbox)?,
            version: WakeVersion::try_from(version)?,
        })
    }
}

/// One repair of a mailbox at one time.
pub(super) struct Repair<'a> {
    pub(super) state_root: &'a Path,
    /// The folder of the mailboxes.
    pub(super) mailboxes:  &'a Path,
    pub(super) owner:      &'a MachineName,
    pub(super) mailbox:    &'a MailboxId,
    /// The version of the pass that failed. It is unknown for a repair wake, which has no work
    /// when the request is absent or has no alert.
    pub(super) version:    WakeVersion,
    pub(super) settings:   &'a Settings,
    pub(super) now:        Timestamp,
}

impl Repair<'_> {
    /// Opens the alert and arms the wake that the schedule needs. The request stays until a pass
    /// ends with no failure. An error of the request does not stop the wake, and the caller gets it
    /// after that.
    pub(super) fn run(&self, timers: Result<Timers, TimerError>) -> Result<(), RepairError> {
        let request = RequestFile::new(self.state_root, self.owner, self.mailbox);
        let budget = &mut pass::attempt_budget(self.settings);
        let requested = match self.version {
            WakeVersion::Known(_) => request.open_alert(self.version, self.now, budget),
            WakeVersion::Unknown => match request.read(budget) {
                Ok(StoredState::Present(stored)) if stored.alert != AlertState::None => Ok(()),
                Ok(StoredState::Present(_) | StoredState::Absent) => return Ok(()),
                // The request can have an alert.
                Ok(StoredState::Damaged(error)) => Err(error.into()),
                Err(error) => Err(error),
            },
        };
        match (requested, self.arm(timers)) {
            (Err(error), Err(cause)) => {
                cli::print_error(format_args!(
                    "{PROGRAM} {REPAIR_COMMAND}: {:#}",
                    anyhow::Error::from(error)
                ));
                Err(cause)
            },
            (requested, armed) => {
                armed?;
                Ok(requested?)
            },
        }
    }

    fn arm(&self, timers: Result<Timers, TimerError>) -> Result<(), RepairError> {
        if self.settings.machines.this.as_ref() != Some(self.owner) {
            return Err(TimerError::RemoteNotBuilt.into());
        }
        let timers = timers?;
        let check = WakeCheck {
            mailboxes: self.mailboxes,
            timers:    &timers,
            settings:  self.settings,
            now:       self.now,
        };
        let budget = &mut pass::attempt_budget(self.settings);
        let Err(cause) = check.repair(self.mailbox, self.version, budget) else {
            return Ok(());
        };
        match self.start_repair_wake(&timers) {
            Ok(()) => Err(RepairError::Wake(cause)),
            Err(source) => Err(RepairError::NoRepairWake {
                cause: Box::new(cause),
                source,
            }),
        }
    }

    /// Starts one more repair of the mailbox after the repair interval.
    fn start_repair_wake(&self, timers: &Timers) -> Result<(), TimerError> {
        let at = self.now.plus(self.settings.repair_interval);
        timers.start(
            &format!("{REPAIR_WAKE_PREFIX}{}-{at}", self.mailbox),
            at,
            &[],
            &[
                &self.settings.program,
                REPAIR_COMMAND,
                OWNER_OPTION,
                &self.owner.to_string(),
                MAILBOX_OPTION,
                &self.mailbox.to_string(),
            ],
            &pass::attempt_budget(self.settings).deadline,
        )
    }
}

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let target = match read_options(&arguments) {
        Ok(target) => target,
        Err(error) => return arguments.usage_error(error),
    };
    match repair(&target, Timestamp::now(), settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(format!("{:#}", anyhow::Error::from(error))),
    }
}

fn read_options(arguments: &Arguments) -> Result<Target, OptionError> {
    let read = arguments.read(&REPAIR_OPTIONS)?;
    read.no_words()?;
    if let Some(instance) = read.filled(INSTANCE_OPTION)? {
        for other in [MAILBOX_OPTION, OWNER_OPTION, SCHEDULE_VERSION_OPTION] {
            if read.value(other)?.is_some() {
                return Err(ArgumentError::Exclusive(INSTANCE_OPTION, other).into());
            }
        }
        return Target::try_from(instance);
    }
    Ok(Target {
        owner:   MachineName::try_from(read.required(OWNER_OPTION)?)?,
        mailbox: MailboxId::try_from(read.required(MAILBOX_OPTION)?)?,
        version: WakeVersion::from_option(&read)?,
    })
}

fn repair(target: &Target, now: Timestamp, settings: &Settings) -> Result<(), RepairError> {
    let state_root = constants::state_root()?;
    let repaired = Repair {
        state_root: &state_root,
        mailboxes: &mailbox::root()?,
        owner: &target.owner,
        mailbox: &target.mailbox,
        version: target.version,
        settings,
        now,
    }
    .run(Timers::from_path(settings.machines.timer_place()));
    log::append_repair(&state_root, &target.mailbox, &repaired, now, settings);
    repaired
}

/// Removes the request of a mailbox of this machine after a pass with no failure. A machine with no
/// known name has no request.
pub(super) fn end_request(mailbox: &MailboxId, settings: &Settings) -> Result<(), StateError> {
    let Some(owner) = &settings.machines.this else {
        return Ok(());
    };
    RequestFile::new(&constants::state_root()?, owner, mailbox).end(&pass::attempt_budget(settings))
}

/// Stores the error `text` of a pass of this machine that failed.
pub(super) fn record_failure(
    mailbox: &MailboxId,
    version: WakeVersion,
    text: &str,
    now: Timestamp,
    settings: &Settings,
) -> Result<(), StateError> {
    let Some(owner) = &settings.machines.this else {
        return Ok(());
    };
    RequestFile::new(&constants::state_root()?, owner, mailbox).record_failure(
        version,
        text,
        now,
        &mut pass::attempt_budget(settings),
    )
}
