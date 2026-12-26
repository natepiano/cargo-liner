//! The `repair` command, which arms the wake of a mailbox after its last pass failed.

use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::constants::CALENDAR_MARGIN;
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
use super::notifier;
use super::notifier::FindOwner;
use super::notifier::NoticeError;
use super::notifier::Notifier;
use super::pass;
use super::pass::OptionError;
use super::pass::WakeVersion;
use super::state_file::StateError;
use super::state_file::StateFile;
use super::state_file::StoredState;
use super::timer::TimerError;
use super::timer::Timers;
use super::wake_check;
use super::wake_check::ReadFacts;
use super::wake_check::WakeCheck;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::constants::LONGEST_DEADLINE;
use crate::constants::PROGRAM;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::identity::MessageId;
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

/// The error text of the last start that failed. The file form is a text or `null`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum LastError {
    Reported(String),
    /// The pass ended before it could write its error, for example after a signal.
    NotReported,
}

impl LastError {
    /// Keeps the start of `text` that a state file can hold.
    pub(super) fn reported(text: &str) -> Self {
        Self::Reported(text[..text.floor_char_boundary(ERROR_TEXT_BYTES)].to_owned())
    }
}

/// Whether a person gets an alert about a mailbox or about `restore`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AlertState {
    /// The service manager still starts the command again, or a repair wake comes.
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
                state_root,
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
        let error = LastError::reported(text);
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

    /// Notes that the open alert of the request from the time `opened` was sent. A pass with no
    /// failure can have ended that request.
    fn mark_sent(&self, opened: Timestamp, budget: &mut Budget) -> Result<(), StateError> {
        let lock = self.file.lock(budget)?;
        match self.read(budget)? {
            StoredState::Present(
                stored @ RepairRequest {
                    alert: AlertState::Open,
                    ..
                },
            ) if stored.opened == opened => self.file.store(
                &lock,
                &RepairRequest {
                    alert: AlertState::Sent,
                    ..stored
                },
            ),
            StoredState::Present(_) | StoredState::Absent | StoredState::Damaged(_) => Ok(()),
        }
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
    /// One repair wake comes at the next time of the grid.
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
    /// The version of the pass that failed. It is unknown for a repair wake and for a pass that no
    /// timer started.
    pub(super) version:    WakeVersion,
    pub(super) read_facts: &'a ReadFacts<'a>,
    pub(super) find_owner: &'a FindOwner<'a>,
    pub(super) settings:   &'a Settings,
    pub(super) now:        Timestamp,
}

impl Repair<'_> {
    /// Arms the wake that the schedule needs. The last failure of a timer opens the alert before
    /// that. A repair wake opens the alert only when its check fails. It checks the mailbox also
    /// with no request, because the store of the request can fail. The request stays until a pass
    /// ends with no failure. An error of the request does not stop the wake, and the caller gets it
    /// after that. The last step sends an open alert.
    pub(super) fn run(&self, timers: Result<Timers, TimerError>) -> Result<(), RepairError> {
        let request = RequestFile::new(self.state_root, self.owner, self.mailbox);
        let budget = &mut pass::attempt_budget(self.settings);
        let requested = match self.version {
            WakeVersion::Known(_) => self.open_alert(),
            WakeVersion::Unknown => match request.read(budget) {
                Ok(StoredState::Present(_) | StoredState::Absent) => Ok(()),
                Ok(StoredState::Damaged(error)) => Err(error.into()),
                Err(error) => Err(error),
            },
        };
        let (armed, timers) = self.arm(timers);
        let result = match armed {
            Ok(()) => requested.map_err(RepairError::from),
            Err(cause) => {
                let alerted = match self.version {
                    WakeVersion::Known(_) => requested,
                    // This writes a damaged request again, so only its own error remains.
                    WakeVersion::Unknown => self.open_alert(),
                };
                if let Err(error) = alerted {
                    cli::print_command_error(REPAIR_COMMAND, error);
                }
                Err(cause)
            },
        };
        self.send_alert(timers.as_ref());
        result
    }

    /// Arms the wake after a pass that no timer started, so nothing starts that pass again. It
    /// opens the alert only when no repair wake comes. The last step sends an open alert.
    pub(super) fn run_after_pass(
        &self,
        timers: Result<Timers, TimerError>,
    ) -> Result<(), RepairError> {
        let (armed, timers) = self.arm(timers);
        let needs_alert = !matches!(armed, Ok(()) | Err(RepairError::Wake(_)));
        if needs_alert && let Err(error) = self.open_alert() {
            cli::print_command_error(REPAIR_COMMAND, error);
        }
        self.send_alert(timers.as_ref());
        armed
    }

    /// Opens the alert with its own budget.
    fn open_alert(&self) -> Result<(), StateError> {
        RequestFile::new(self.state_root, self.owner, self.mailbox).open_alert(
            self.version,
            self.now,
            &mut pass::attempt_budget(self.settings),
        )
    }

    /// Sends the open alert of the request to the owner and marks it as sent. No lock is held
    /// during that. Without `timers` or after an error the alert stays open, stderr has one line
    /// about that, and the next repair sends it.
    fn send_alert(&self, timers: Option<&Timers>) {
        if let Err(error) = self.send_open_alert(timers) {
            cli::print_command_error(REPAIR_COMMAND, error);
        }
    }

    fn send_open_alert(&self, timers: Option<&Timers>) -> Result<(), NoticeError> {
        let request = RequestFile::new(self.state_root, self.owner, self.mailbox);
        let StoredState::Present(RepairRequest {
            alert: AlertState::Open,
            error,
            opened,
            ..
        }) = request.read(&mut pass::attempt_budget(self.settings))?
        else {
            return Ok(());
        };
        let notifier = Notifier {
            mailboxes:  self.mailboxes,
            timers:     timers.ok_or(NoticeError::NoTimers)?,
            find_owner: self.find_owner,
            settings:   self.settings,
            now:        self.now,
        };
        notifier.alert_owner(
            MessageId::of_notice(opened, &format!("repair {} {}", self.owner, self.mailbox)),
            notifier::repair_text(self.mailbox, &error, self.settings),
            &mut pass::attempt_budget(self.settings),
        )?;
        Ok(request.mark_sent(opened, &mut pass::attempt_budget(self.settings))?)
    }

    /// Arms the wake, and gives back the timers for the alert.
    fn arm(&self, timers: Result<Timers, TimerError>) -> (Result<(), RepairError>, Option<Timers>) {
        if self.settings.machines.this.as_ref() != Some(self.owner) {
            return (Err(TimerError::RemoteNotBuilt.into()), timers.ok());
        }
        match timers {
            Ok(timers) => (self.arm_with(&timers), Some(timers)),
            Err(error) => (Err(error.into()), None),
        }
    }

    fn arm_with(&self, timers: &Timers) -> Result<(), RepairError> {
        let check = WakeCheck {
            mailboxes: self.mailboxes,
            timers,
            read_facts: self.read_facts,
            settings: self.settings,
            now: self.now,
            // One mailbox needs no other end than the end of each budget.
            deadline: Deadline::after(LONGEST_DEADLINE),
        };
        let budget = &mut pass::attempt_budget(self.settings);
        let Err(cause) = check.repair(self.mailbox, self.version, budget) else {
            return Ok(());
        };
        match self.start_repair_wake(timers) {
            Ok(()) => Err(RepairError::Wake(cause)),
            Err(source) => Err(RepairError::NoRepairWake {
                cause: Box::new(cause),
                source,
            }),
        }
    }

    /// Starts one more repair of the mailbox. The failures of one interval share one repair wake,
    /// because its time on the grid gives its name.
    fn start_repair_wake(&self, timers: &Timers) -> Result<(), TimerError> {
        let at = next_grid_time(self.now, self.settings.repair_interval);
        timers.start_once(
            &format!("{REPAIR_WAKE_PREFIX}{}-{}-{at}", self.owner, self.mailbox),
            at,
            &[],
            &[
                PROGRAM,
                REPAIR_COMMAND,
                OWNER_OPTION,
                &self.owner.to_string(),
                MAILBOX_OPTION,
                &self.mailbox.to_string(),
            ],
            &mut pass::attempt_budget(self.settings),
        )
    }
}

/// The first time on the grid of `interval` that is more than `CALENDAR_MARGIN` after `now`. A
/// repair wake that starts at its own time, or a little before it, thus never gets its own name for
/// the next one.
fn next_grid_time(now: Timestamp, interval: Duration) -> Timestamp {
    let epoch = Timestamp::from(jiff::Timestamp::UNIX_EPOCH);
    let interval = interval.as_secs();
    let passed = now.plus(CALENDAR_MARGIN).since(epoch).as_secs() / interval;
    epoch.plus(Duration::from_secs((passed + 1) * interval))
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
        read_facts: &wake_check::read_facts,
        find_owner: &notifier::alert_holder,
        settings,
        now,
    }
    .run(Timers::from_path(settings.machines.timer_place()));
    log::append_repair(&state_root, &target.mailbox, &repaired, now, settings);
    repaired
}

/// Arms the wake of a mailbox of this machine after a failed pass that no timer started. A machine
/// with no known name has no timer.
pub(super) fn repair_after_pass(
    mailbox: &MailboxId,
    now: Timestamp,
    settings: &Settings,
) -> Result<(), RepairError> {
    let Some(owner) = &settings.machines.this else {
        return Ok(());
    };
    Repair {
        state_root: &constants::state_root()?,
        mailboxes: &mailbox::root()?,
        owner,
        mailbox,
        version: WakeVersion::Unknown,
        read_facts: &wake_check::read_facts,
        find_owner: &notifier::alert_holder,
        settings,
        now,
    }
    .run_after_pass(Timers::from_path(settings.machines.timer_place()))
}

/// Removes the request of a mailbox of this machine after a pass with no failure. A machine with no
/// known name has no request.
pub(super) fn end_request(mailbox: &MailboxId, settings: &Settings) -> Result<(), StateError> {
    let Some(owner) = &settings.machines.this else {
        return Ok(());
    };
    RequestFile::new(&constants::state_root()?, owner, mailbox).end(&pass::attempt_budget(settings))
}

/// What the owner of a mailbox sees about its repair request.
pub(crate) enum OpenRequest {
    Absent,
    /// The content of its file gives no request. The next repair writes it again.
    Damaged,
    Open {
        /// The error of the last pass, in one line.
        error: String,
    },
}

/// Reads the repair request of a mailbox of this machine. A machine with no known name has no
/// request.
pub(crate) fn open_request(
    mailbox: &MailboxId,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<OpenRequest, StateError> {
    let Some(owner) = &settings.machines.this else {
        return Ok(OpenRequest::Absent);
    };
    let request = RequestFile::new(&constants::state_root()?, owner, mailbox).read(budget)?;
    Ok(match request {
        StoredState::Absent => OpenRequest::Absent,
        StoredState::Damaged(_) => OpenRequest::Damaged,
        StoredState::Present(request) => OpenRequest::Open {
            error: notifier::error_text(&request.error),
        },
    })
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
