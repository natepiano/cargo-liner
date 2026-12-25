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

use serde::Deserialize;
use serde::Serialize;

use super::constants::CALENDAR_MARGIN;
use super::constants::ERROR_TEXT_BYTES;
use super::constants::EXIT_RETRY;
use super::constants::MAILBOX_OPTION;
use super::constants::PATH_VARIABLE;
use super::constants::SCHEDULE_VERSION_OPTION;
use super::constants::SHORTEST_DELAY;
use super::constants::START_TIME_DIVISOR;
use super::constants::STOP_COMMAND;
use super::constants::SYSTEMCTL;
use super::constants::SYSTEMD_RUN;
use super::constants::TIMER_ACCURACY;
use super::constants::TIMER_SUFFIX;
use super::constants::UNIT_ABSENT_STATUS;
use super::constants::UNIT_COLLECTION;
use super::constants::USER_MANAGER;
use super::constants::WAKE_COMMAND;
use super::constants::WAKE_UNIT_PREFIX;
use crate::budget::Deadline;
use crate::budget::DeadlineError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::config::TimerPlace;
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
    pub(crate) mailbox: MailboxId,
    /// The version of the schedule that needs the pass. It makes the name of the timer unique.
    pub(crate) version: u64,
    pub(crate) at:      Timestamp,
}

/// A timer that the service manager confirmed. It starts the next pass.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArmedWake {
    pub(crate) armed_for: Timestamp,
    /// The name of the timer in the service manager.
    pub(crate) unit:      String,
    /// The version of the last schedule whose writer started this timer or kept it. That writer
    /// read all work before that version.
    pub(crate) version:   u64,
}

/// Why a timer was not started or not stopped.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TimerError {
    #[error("no folder of `PATH` has `{0}`")]
    ProgramMissing(&'static str),
    #[error("a timer on another machine is not built")]
    RemoteNotBuilt,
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

    /// Starts one timer. The caller holds no lock, because the service manager can be slow.
    pub(crate) fn arm(
        &self,
        request: &WakeRequest,
        settings: &Settings,
        deadline: &Deadline,
    ) -> Result<ArmedWake, TimerError> {
        require_this_machine(settings.machines.timer_place())?;
        let WakeRequest {
            mailbox,
            version,
            at,
        } = request;
        let unit = unit_name(mailbox, *version);
        let command = [
            &settings.program,
            WAKE_COMMAND,
            MAILBOX_OPTION,
            &mailbox.to_string(),
            SCHEDULE_VERSION_OPTION,
            &version.to_string(),
        ];
        self.start(&unit, *at, &command, deadline)?;
        Ok(ArmedWake {
            armed_for: *at,
            unit,
            version: *version,
        })
    }

    /// Starts the timer `unit`, which runs `command` at `at`. The start uses only a part of the
    /// time before `deadline`, so the caller can still stop a timer that is not confirmed.
    pub(super) fn start(
        &self,
        unit: &str,
        at: Timestamp,
        command: &[&str],
        deadline: &Deadline,
    ) -> Result<(), TimerError> {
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
        let limit = deadline.within(deadline.remaining()? / START_TIME_DIVISOR);
        run_to_end(&self.systemd_run, &[&options, command].concat(), &limit)
    }

    /// Stops the timer `unit`. A pass that runs continues. A timer that does not exist is stopped.
    pub(crate) fn retire(&self, unit: &str, deadline: &Deadline) -> Result<(), TimerError> {
        let timer = format!("{unit}{TIMER_SUFFIX}");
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

/// The name of the timer that the writer of `version` starts for `mailbox`.
pub(super) fn unit_name(mailbox: &MailboxId, version: u64) -> String {
    format!("{WAKE_UNIT_PREFIX}{mailbox}-{version}")
}

pub(crate) fn run(arguments: Arguments, _: &Settings) -> ExitCode { arguments.not_built() }

/// The form of a time that `--on-calendar` reads.
pub(super) fn calendar(at: Timestamp) -> String {
    at.to_string().replace('T', " ").replace('Z', " UTC")
}

/// Runs a program to its end before `deadline`.
fn run_to_end(program: &Path, arguments: &[&str], deadline: &Deadline) -> Result<(), TimerError> {
    deadline.remaining()?;
    let failed = |source| TimerError::Run {
        program: program.to_owned(),
        source,
    };
    let mut child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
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
        text: error_text(child).map_err(failed)?,
    })
}

/// The start of what the program wrote to its error output. The program ended, so its text is in
/// the pipe. A child of the program can keep the pipe open, so the read does not wait for its end.
fn error_text(child: Child) -> io::Result<String> {
    let mut text = Vec::new();
    if let Some(errors) = child.stderr {
        rustix::io::ioctl_fionbio(&errors, true)?;
        match errors.take(ERROR_TEXT_BYTES).read_to_end(&mut text) {
            Err(error) if error.kind() != ErrorKind::WouldBlock => return Err(error),
            _ => {},
        }
    }
    Ok(String::from_utf8_lossy(&text).trim().to_owned())
}
