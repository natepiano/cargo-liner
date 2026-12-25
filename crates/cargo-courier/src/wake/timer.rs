//! The `timer` command and the timers of the service manager.

use std::env;
use std::ffi::OsStr;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::ExitCode;
use std::process::ExitStatus;
use std::process::Stdio;
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use super::constants::CALENDAR_MARGIN;
use super::constants::ERROR_TEXT_BYTES;
use super::constants::EXIT_RETRY;
use super::constants::INSTANCE_MARK;
use super::constants::LOAD_STATE_OPTION;
use super::constants::LOAD_STATE_PREFIX;
use super::constants::MAILBOX_OPTION;
use super::constants::ON_FAILURE;
use super::constants::PATH_VARIABLE;
use super::constants::REPAIR_UNIT_PREFIX;
use super::constants::RESTART;
use super::constants::RESTART_FIRST;
use super::constants::RESTART_LAST;
use super::constants::RESTART_MODE;
use super::constants::RESTART_STEPS;
use super::constants::SCHEDULE_VERSION_OPTION;
use super::constants::SERVICE_SUFFIX;
use super::constants::SHORTEST_DELAY;
use super::constants::SHOW_COMMAND;
use super::constants::START_LIMIT;
use super::constants::START_LIMIT_INTERVAL;
use super::constants::START_TIME_DIVISOR;
use super::constants::STOP_COMMAND;
use super::constants::SYSTEMCTL;
use super::constants::SYSTEMD_RUN;
use super::constants::TIMER_ACCURACY;
use super::constants::TIMER_SUFFIX;
use super::constants::UNIT_ABSENT_STATUS;
use super::constants::UNIT_ANSWER_MARK;
use super::constants::UNIT_COLLECTION;
use super::constants::UNIT_ID_OPTION;
use super::constants::UNIT_ID_PREFIX;
use super::constants::UNIT_LOADED;
use super::constants::UNIT_NAME_BYTES;
use super::constants::UNIT_NOT_FOUND;
use super::constants::UNIT_STATE_BYTES;
use super::constants::USER_MANAGER;
use super::constants::WAKE_COMMAND;
use super::constants::WAKE_UNIT_PREFIX;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::DeadlineError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::config::TimerPlace;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::message::Timestamp;

/// The programs that start and stop a timer.
#[derive(Debug)]
pub(crate) struct Timers {
    systemd_run: PathBuf,
    systemctl:   PathBuf,
}

/// The pass that a mailbox needs. A time that is over starts the pass at once.
#[derive(Debug)]
pub(crate) struct WakeRequest {
    /// The machine of the mailbox.
    owner:   MachineName,
    mailbox: MailboxId,
    /// The version of the schedule that needs the pass. It makes the name of the timer unique.
    version: u64,
    at:      Timestamp,
}

/// Whether the service manager has the timer of a wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WakeState {
    /// The schedule names the timer before its start. The start can fail.
    Starting,
    /// The timer started.
    Confirmed,
}

/// Whether the service manager knows a unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnitState {
    Loaded,
    Absent,
}

/// The answer of the service manager to one question about some units.
#[derive(Debug)]
pub(super) struct UnitStates(String);

impl UnitStates {
    /// The state of `unit`, a name of the question. The name in the answer decides, and not the
    /// place.
    pub(super) fn of(&self, unit: &str) -> Result<UnitState, TimerError> {
        let mut answers = self.0.split(UNIT_ANSWER_MARK).filter(|answer| {
            answer
                .lines()
                .any(|line| line.strip_prefix(UNIT_ID_PREFIX) == Some(unit))
        });
        let (Some(answer), None) = (answers.next(), answers.next()) else {
            return Err(TimerError::NoSingleState(unit.to_owned()));
        };
        let state = answer
            .lines()
            .find(|line| line.starts_with(LOAD_STATE_PREFIX))
            .unwrap_or_default();
        match state.strip_prefix(LOAD_STATE_PREFIX) {
            Some(UNIT_LOADED) => Ok(UnitState::Loaded),
            Some(UNIT_NOT_FOUND) => Ok(UnitState::Absent),
            _ => Err(TimerError::UnexpectedState {
                unit:  unit.to_owned(),
                state: state.to_owned(),
            }),
        }
    }
}

/// A timer that starts the next pass.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArmedWake {
    pub(crate) armed_for: Timestamp,
    /// The name of the timer in the service manager.
    pub(crate) unit:      String,
    /// The version of the last schedule whose writer started this timer or kept it. That writer
    /// read all work before that version.
    pub(crate) version:   u64,
    pub(crate) state:     WakeState,
}

impl ArmedWake {
    /// The name of the timer with its suffix.
    pub(super) fn timer(&self) -> Result<String, TimerError> {
        let timer = timer_name(&self.unit);
        check_name_length(&timer)?;
        Ok(timer)
    }
}

impl WakeRequest {
    /// A pass of a mailbox of this machine. This machine must have an alias and hold the timers.
    pub(crate) fn new(
        mailbox: &MailboxId,
        version: u64,
        at: Timestamp,
        settings: &Settings,
    ) -> Result<Self, TimerError> {
        let (TimerPlace::ThisMachine, Some(owner)) =
            (settings.machines.timer_place(), &settings.machines.this)
        else {
            return Err(TimerError::RemoteNotBuilt);
        };
        Ok(Self {
            owner: owner.clone(),
            mailbox: mailbox.clone(),
            version,
            at,
        })
    }

    /// The name of the timer.
    pub(crate) fn unit(&self) -> String { unit_name(&self.owner, &self.mailbox, self.version) }

    /// The wake for the schedule before the start of its timer.
    pub(crate) fn starting_wake(&self) -> ArmedWake { self.wake(WakeState::Starting) }

    fn wake(&self, state: WakeState) -> ArmedWake {
        ArmedWake {
            armed_for: self.at,
            unit: self.unit(),
            version: self.version,
            state,
        }
    }
}

/// Why a timer was not started or not stopped, or the state of a unit is not known.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TimerError {
    #[error("no folder of `PATH` has `{0}`")]
    ProgramMissing(&'static str),
    #[error("a timer on another machine is not built")]
    RemoteNotBuilt,
    #[error("the name `{0}` is too long for a unit")]
    NameTooLong(String),
    #[error("the service manager does not know the unit `{0}`, which a failed wake needs")]
    NoFailureAction(String),
    #[error("the service manager did not give exactly one state for the unit `{0}`")]
    NoSingleState(String),
    #[error("`{unit}` has the unexpected state `{state}`")]
    UnexpectedState { unit: String, state: String },
    #[error("the output of `{program}` cannot be read")]
    Unreadable {
        program: PathBuf,
        source:  ReadError,
    },
    #[error("`{program}` cannot run")]
    Run { program: PathBuf, source: Error },
    #[error("`{program}` ended with {status}: {text}")]
    Refused {
        program: PathBuf,
        status:  ExitStatus,
        text:    String,
    },
    /// The timer can exist, because the program did not end.
    #[error(transparent)]
    Deadline(#[from] DeadlineError),
}

impl Timers {
    /// Finds the programs one time, at the start of a command. A machine whose timers are in
    /// another place needs no program.
    pub(crate) fn from_path(place: TimerPlace) -> Result<Self, TimerError> {
        require_this_machine(place)?;
        Self::in_folders(&env::var_os(PATH_VARIABLE).unwrap_or_default())
    }

    /// Finds the programs in `folders`, which has the form of `PATH`.
    pub(crate) fn in_folders(folders: &OsStr) -> Result<Self, TimerError> {
        let find = |program| {
            env::split_paths(folders)
                .map(|folder| folder.join(program))
                .find(|path| path.is_file())
                .ok_or(TimerError::ProgramMissing(program))
        };
        Ok(Self {
            systemd_run: find(SYSTEMD_RUN)?,
            systemctl:   find(SYSTEMCTL)?,
        })
    }

    /// Starts one timer. Its service starts again after a failure, and the last failure starts
    /// `cargo-courier repair`. The caller holds no lock, because the service manager can be slow.
    pub(crate) fn arm(
        &self,
        request: &WakeRequest,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<ArmedWake, TimerError> {
        let failure_unit = failure_unit(request)?;
        if self.state(&failure_unit, budget)? == UnitState::Absent {
            return Err(TimerError::NoFailureAction(failure_unit));
        }
        let command = [
            &settings.program,
            WAKE_COMMAND,
            MAILBOX_OPTION,
            &request.mailbox.to_string(),
            SCHEDULE_VERSION_OPTION,
            &request.version.to_string(),
        ];
        self.start(
            &request.unit(),
            request.at,
            &failure_properties(&settings.wake.retry_delays, &failure_unit),
            &command,
            &budget.deadline,
        )?;
        Ok(request.wake(WakeState::Confirmed))
    }

    /// Starts the timer `unit`, which runs `command` at `at` in a service with the options
    /// `service`. The start uses only a part of the time before `deadline`, so the caller can still
    /// stop a timer that is not confirmed.
    pub(super) fn start(
        &self,
        unit: &str,
        at: Timestamp,
        service: &[String],
        command: &[&str],
        deadline: &Deadline,
    ) -> Result<(), TimerError> {
        // The service has the longest name of the units that this start makes.
        check_name_length(&format!("{unit}{SERVICE_SUFFIX}"))?;
        let delay = at.since(Timestamp::now());
        // The service manager never starts a calendar time that is over, and only a calendar time
        // continues while the machine sleeps.
        let start = if delay > CALENDAR_MARGIN {
            format!("--on-calendar={}", calendar(at))
        } else {
            format!(
                "--on-active={:.6}s",
                delay.max(SHORTEST_DELAY).as_secs_f64()
            )
        };
        let unit = format!("--unit={unit}");
        let options = [USER_MANAGER, UNIT_COLLECTION, &unit, &start, TIMER_ACCURACY];
        let words: Vec<_> = options
            .into_iter()
            .chain(service.iter().map(String::as_str))
            .chain(command.iter().copied())
            .collect();
        let limit = deadline.within(deadline.remaining()? / START_TIME_DIVISOR);
        run_to_end(&self.systemd_run, &words, &limit)
    }

    /// Starts the timer `unit` as `start` does. When the service manager has this timer or its
    /// service, that one is sufficient. Another process can start the same timer after the first
    /// question, so a start that fails asks again.
    pub(super) fn start_once(
        &self,
        unit: &str,
        at: Timestamp,
        service: &[String],
        command: &[&str],
        budget: &mut Budget,
    ) -> Result<(), TimerError> {
        if self.pair_state(unit, budget)? == UnitState::Loaded {
            return Ok(());
        }
        self.start(unit, at, service, command, &budget.deadline)
            .or_else(|error| match self.pair_state(unit, budget) {
                Ok(UnitState::Loaded) => Ok(()),
                // The first error is the cause.
                Ok(UnitState::Absent) | Err(_) => Err(error),
            })
    }

    /// Whether the service manager knows the timer `unit` or its service. The timer can be gone
    /// while the service runs or waits for its next start.
    fn pair_state(&self, unit: &str, budget: &mut Budget) -> Result<UnitState, TimerError> {
        let timer = timer_name(unit);
        let service = format!("{unit}{SERVICE_SUFFIX}");
        check_name_length(&service)?;
        let states = self.states(&[&timer, &service], budget)?;
        match states.of(&timer)? {
            UnitState::Loaded => Ok(UnitState::Loaded),
            UnitState::Absent => states.of(&service),
        }
    }

    /// Whether the service manager knows `unit`, a name with its suffix. For a template unit, the
    /// name must have an instance.
    pub(super) fn state(&self, unit: &str, budget: &mut Budget) -> Result<UnitState, TimerError> {
        self.states(&[unit], budget)?.of(unit)
    }

    /// Asks for the states of all `units` with one process. The names have their suffixes. With no
    /// unit it starts no process, because the service manager would then describe itself.
    pub(super) fn states(
        &self,
        units: &[&str],
        budget: &mut Budget,
    ) -> Result<UnitStates, TimerError> {
        if units.is_empty() {
            return Ok(UnitStates(String::new()));
        }
        let deadline = budget.deadline;
        let limit = deadline.within(deadline.remaining()? / START_TIME_DIVISOR);
        let options = [
            USER_MANAGER,
            SHOW_COMMAND,
            UNIT_ID_OPTION,
            LOAD_STATE_OPTION,
        ];
        let words: Vec<_> = options.iter().chain(units).copied().collect();
        let cap = units.len().saturating_mul(UNIT_STATE_BYTES);
        let output = output_of(&self.systemctl, &words, cap, &limit, budget)?;
        Ok(UnitStates(String::from_utf8_lossy(&output).into_owned()))
    }

    /// Stops the timer `unit`. A pass that runs continues. A timer that does not exist is stopped.
    pub(crate) fn retire(&self, unit: &str, deadline: &Deadline) -> Result<(), TimerError> {
        let timer = timer_name(unit);
        match run_to_end(
            &self.systemctl,
            &[USER_MANAGER, STOP_COMMAND, &timer],
            deadline,
        ) {
            Err(TimerError::Refused { status, .. })
                if status.code() == Some(UNIT_ABSENT_STATUS) =>
            {
                Ok(())
            },
            result => result,
        }
    }
}

const fn require_this_machine(place: TimerPlace) -> Result<(), TimerError> {
    match place {
        TimerPlace::ThisMachine => Ok(()),
        TimerPlace::OtherMachine => Err(TimerError::RemoteNotBuilt),
    }
}

/// The name of the timer that the writer of `version` starts for `mailbox` of the machine `owner`.
pub(super) fn unit_name(owner: &MachineName, mailbox: &MailboxId, version: u64) -> String {
    format!("{WAKE_UNIT_PREFIX}{owner}-{mailbox}-{version}")
}

/// The name of the timer `unit` with its suffix.
fn timer_name(unit: &str) -> String { format!("{unit}{TIMER_SUFFIX}") }

/// Refuses `unit`, a name with its suffix, when it is too long for the service manager.
fn check_name_length(unit: &str) -> Result<(), TimerError> {
    if unit.len() > UNIT_NAME_BYTES {
        return Err(TimerError::NameTooLong(unit.to_owned()));
    }
    Ok(())
}

/// The instance of the repair template that starts when the last start of a wake fails. Each
/// character of the three parts is permitted in the name of a unit.
pub(super) fn failure_unit(request: &WakeRequest) -> Result<String, TimerError> {
    let WakeRequest {
        owner,
        mailbox,
        version,
        ..
    } = request;
    let unit = format!(
        "{REPAIR_UNIT_PREFIX}{owner}{INSTANCE_MARK}{mailbox}{INSTANCE_MARK}{version}{SERVICE_SUFFIX}"
    );
    check_name_length(&unit)?;
    Ok(unit)
}

/// The options of a service that starts again after each wait of `delays` and then starts
/// `failure_unit`. The service manager computes the waits between the first one and the last one,
/// and the rule of the setting makes sure that they are the same.
pub(super) fn failure_properties(delays: &[Duration], failure_unit: &str) -> Vec<String> {
    let mut properties = vec![
        format!("{ON_FAILURE}{failure_unit}"),
        RESTART.to_owned(),
        RESTART_MODE.to_owned(),
        START_LIMIT_INTERVAL.to_owned(),
        format!("{START_LIMIT}{}", delays.len() + 1),
    ];
    if let Some(first) = delays.first() {
        properties.push(format!("{RESTART_FIRST}{}", first.as_secs()));
    }
    if let [_, later @ .., last] = delays {
        properties.push(format!("{RESTART_STEPS}{}", later.len() + 1));
        properties.push(format!("{RESTART_LAST}{}", last.as_secs()));
    }
    properties
}

pub(crate) fn run(arguments: Arguments, _: &Settings) -> ExitCode { arguments.not_built() }

/// The form of a time that `--on-calendar` reads.
pub(super) fn calendar(at: Timestamp) -> String {
    at.to_string().replace('T', " ").replace('Z', " UTC")
}

/// Runs a program to its end before `deadline`.
fn run_to_end(program: &Path, arguments: &[&str], deadline: &Deadline) -> Result<(), TimerError> {
    let child = start_program(program, arguments, Stdio::null(), deadline)?;
    wait_for_end(program, child, deadline)
}

/// Runs a program to its end before `deadline`, and gives what it wrote to its output. An output of
/// more than `cap` bytes is an error.
fn output_of(
    program: &Path,
    arguments: &[&str],
    cap: usize,
    deadline: &Deadline,
    budget: &mut Budget,
) -> Result<Vec<u8>, TimerError> {
    let mut child = start_program(program, arguments, Stdio::piped(), deadline)?;
    let output = child.stdout.take().map_or_else(
        || Ok(Vec::new()),
        |output| {
            rustix::io::ioctl_fionbio(&output, true).map_err(Error::from)?;
            let output = ProgramOutput {
                child: &mut child,
                output,
                deadline,
            };
            bounded::read_capped(output, cap, budget)
        },
    );
    let ended = wait_for_end(program, child, deadline);
    match (output, ended) {
        // The end of the read closes the pipe, and that can stop the program with an error.
        (Err(source), Ok(()) | Err(TimerError::Refused { .. })) => Err(TimerError::Unreadable {
            program: program.to_owned(),
            source,
        }),
        (_, Err(error)) => Err(error),
        (Ok(output), Ok(())) => Ok(output),
    }
}

fn start_program(
    program: &Path,
    arguments: &[&str],
    output: Stdio,
    deadline: &Deadline,
) -> Result<Child, TimerError> {
    deadline.remaining()?;
    Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| TimerError::Run {
            program: program.to_owned(),
            source,
        })
}

/// Waits until the program `child` ends, and stops it at the `deadline`.
fn wait_for_end(program: &Path, mut child: Child, deadline: &Deadline) -> Result<(), TimerError> {
    let failed = |source| TimerError::Run {
        program: program.to_owned(),
        source,
    };
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        match deadline.remaining() {
            Ok(left) => thread::sleep(left.min(EXIT_RETRY)),
            Err(error) => {
                child.kill().map_err(failed)?;
                child.wait().map_err(failed)?;
                return Err(error.into());
            },
        }
    };
    if status.success() {
        return Ok(());
    }
    Err(TimerError::Refused {
        program: program.to_owned(),
        status,
        text: error_text(child, deadline).map_err(failed)?,
    })
}

/// The output of a program that can still run. The read during the run keeps the pipe free, because
/// a full pipe stops the program. A child of the program can keep the pipe open, so the output ends
/// with the program.
struct ProgramOutput<'a, R> {
    child:    &'a mut Child,
    /// Its reads do not wait.
    output:   R,
    deadline: &'a Deadline,
}

impl<R: Read> Read for ProgramOutput<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            // The text of a program that ended before the read is in the pipe.
            let status = self.child.try_wait()?;
            match self.output.read(buffer) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {},
                result => return result,
            }
            if status.is_some() {
                return Ok(0);
            }
            let left = self.deadline.remaining().map_err(Error::other)?;
            thread::sleep(left.min(EXIT_RETRY));
        }
    }
}

/// The start of what the program `child`, which ended, wrote to its error output.
fn error_text(mut child: Child, deadline: &Deadline) -> io::Result<String> {
    let mut text = Vec::new();
    if let Some(errors) = child.stderr.take() {
        rustix::io::ioctl_fionbio(&errors, true)?;
        let errors = ProgramOutput {
            child: &mut child,
            output: errors,
            deadline,
        };
        errors
            .take(ERROR_TEXT_BYTES as u64)
            .read_to_end(&mut text)?;
    }
    Ok(String::from_utf8_lossy(&text).trim().to_owned())
}
