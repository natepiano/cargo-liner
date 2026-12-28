//! One transient server for each real account folder on Linux.

use std::env;
use std::fs;
use std::io::Error;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use super::server_constants;
use super::server_ends::Peak;
use super::server_ends::ServerEnds;
use super::server_ends::ServerExit;
use super::service_manager;
use super::slice;
use super::slice::Verification;
use super::socket;
use crate::budget::Budget;
use crate::config::CodexServerSettings;
use crate::config::SERVER_TASKS;
use crate::config::Settings;
use crate::constants::CHECKSUM_PREFIX;
use crate::identity::Checksum;
use crate::process;
use crate::process::Liveness;
use crate::process::ProcessIdentity;
use crate::transport::RouteError;
use crate::wake::constants::PATH_VARIABLE;
use crate::wake::constants::SERVICE_SUFFIX;
use crate::wake::constants::SHOW_COMMAND;
use crate::wake::constants::STOP_COMMAND;
use crate::wake::constants::UNIT_NOT_FOUND;
use crate::wake::constants::USER_MANAGER;
use crate::wake::program;

pub(super) struct Unit {
    home:    PathBuf,
    hash:    String,
    name:    String,
    runtime: PathBuf,
    socket:  PathBuf,
}

impl Unit {
    pub(super) fn of(home: &Path) -> Result<Self, RouteError> {
        let home = fs::canonicalize(home)?;
        let hash = Checksum::of(home.as_os_str().as_encoded_bytes())
            .to_string()
            .chars()
            .skip(CHECKSUM_PREFIX.len())
            .take(server_constants::HASH_DIGITS)
            .collect::<String>();
        let runtime = env::var_os(server_constants::RUNTIME_DIRECTORY)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(RouteError::NoServer)?;
        let folder = format!("{}{hash}", server_constants::PREFIX);
        let socket = runtime.join(&folder).join(server_constants::SOCKET);
        Ok(Self {
            home,
            hash,
            name: format!("{folder}{SERVICE_SUFFIX}"),
            runtime,
            socket,
        })
    }

    pub(super) fn accepted(&self, budget: &mut Budget) -> Result<(), RouteError> {
        ServerEnds::accepted(&self.runtime, &self.hash, budget)
    }

    pub(super) fn existing(
        &self,
        limits: &CodexServerSettings,
        budget: &mut Budget,
    ) -> Result<Availability, RouteError> {
        if !self.socket.try_exists()? {
            return Ok(Availability::Absent);
        }
        let guard = ServerEnds::acquire(&self.runtime, budget)?;
        let availability = self.checked_socket(limits, budget);
        drop(guard);
        availability
    }

    fn checked_socket(
        &self,
        limits: &CodexServerSettings,
        budget: &mut Budget,
    ) -> Result<Availability, RouteError> {
        match socket::at_socket(&self.socket, budget) {
            Ok((stream, server)) => match self.verify(limits, budget)? {
                Verification::LimitsCorrect => Ok(Availability::Connected(stream, server)),
                Verification::ServerEnded => Err(RouteError::NoServer),
            },
            Err(RouteError::NoServer) => Ok(Availability::Absent),
            Err(error) => Err(error),
        }
    }

    pub(super) fn start(
        &self,
        owner: &ProcessIdentity,
        settings: &Settings,
        budget: &mut Budget,
    ) -> Result<(UnixStream, ProcessIdentity), RouteError> {
        let mut server_ends = ServerEnds::lock(&self.runtime, budget)?;
        let limits = &settings.codex_servers;
        if let Availability::Connected(stream, server) = self.checked_socket(limits, budget)? {
            return Ok((stream, server));
        }
        self.prepare(owner, settings, &mut server_ends, budget)?;
        let verification = self.check_start(
            self.verify(limits, budget),
            ServerExit::WrongLimit,
            &mut server_ends,
            settings,
            budget,
        )?;
        if matches!(verification, Verification::ServerEnded) {
            // Leave the start open. The next attempt reads the cause before the reset.
            return Err(RouteError::NoServer);
        }
        // The lock stays until the connection, so no other sender can replace the checked server.
        let connection = loop {
            let left = budget.deadline.remaining()?;
            match socket::at_socket(&self.socket, budget) {
                Err(RouteError::NoServer) => {
                    thread::sleep(left.min(server_constants::SOCKET_RETRY));
                },
                result => break result,
            }
        };
        server_ends.release();
        connection
    }

    fn verify(
        &self,
        limits: &CodexServerSettings,
        budget: &mut Budget,
    ) -> Result<Verification, RouteError> {
        let result = slice::verify(&self.name, limits.memory, budget);
        if !matches!(result, Ok(Verification::LimitsCorrect)) {
            // A later attempt checks both limits again even if the stop fails.
            let _ = service_manager::control(&[USER_MANAGER, STOP_COMMAND, &self.name], budget);
        }
        result
    }

    fn prepare(
        &self,
        owner: &ProcessIdentity,
        settings: &Settings,
        server_ends: &mut ServerEnds,
        budget: &mut Budget,
    ) -> Result<(), RouteError> {
        let executable = process::executable(owner.pid).map_err(|_| RouteError::NoServer)?;
        if !executable.is_file() || owner.liveness(budget)? != Liveness::Alive {
            return Err(RouteError::NoServer);
        }
        let state = service_manager::control(
            &[
                USER_MANAGER,
                SHOW_COMMAND,
                &self.name,
                server_constants::STATE_OPTION,
            ],
            budget,
        )?;
        match (
            service_manager::property(&state, server_constants::LOAD_STATE)?,
            service_manager::property(&state, server_constants::ACTIVE_STATE)?,
        ) {
            (_, server_constants::FAILED) => {
                let settlement = server_ends.settle(&self.hash, || failed_exit(&state))?;
                let reset = service_manager::control(
                    &[USER_MANAGER, server_constants::RESET_FAILED, &self.name],
                    budget,
                );
                server_ends.permit(&self.hash, &self.home, settings, settlement)?;
                reset?;
            },
            (UNIT_NOT_FOUND, _) | (_, server_constants::INACTIVE) => {
                let settlement = server_ends.settle(&self.hash, || Ok(ServerExit::Absent))?;
                server_ends.permit(&self.hash, &self.home, settings, settlement)?;
            },
            (_, server_constants::ACTIVE | server_constants::ACTIVATING) => return Ok(()),
            _ => return Err(RouteError::NoServer),
        }
        let limits = &settings.codex_servers;
        slice::prepare(limits.memory, budget)?;
        let arguments = self.arguments(&executable, limits)?;
        budget.deadline.remaining()?;
        server_ends.open(&self.hash, limits.lifetime.as_secs())?;
        self.check_start(
            service_manager::launch(&arguments, budget),
            ServerExit::StartError,
            server_ends,
            settings,
            budget,
        )
    }

    fn check_start<T>(
        &self,
        result: Result<T, RouteError>,
        failure: ServerExit,
        server_ends: &mut ServerEnds,
        settings: &Settings,
        budget: &Budget,
    ) -> Result<T, RouteError> {
        match result {
            result @ (Ok(_) | Err(RouteError::Deadline(_) | RouteError::Allowance(_))) => result,
            // A command that the deadline ended can give a read error.
            Err(error) if budget.deadline.remaining().is_err() => Err(error),
            Err(error) => {
                let settlement = server_ends.settle(&self.hash, || Ok(failure))?;
                server_ends.permit(&self.hash, &self.home, settings, settlement)?;
                Err(error)
            },
        }
    }

    fn arguments(
        &self,
        executable: &Path,
        limits: &CodexServerSettings,
    ) -> Result<Vec<String>, RouteError> {
        let timeout = program::find(
            &env::var_os(PATH_VARIABLE).unwrap_or_default(),
            server_constants::TIMEOUT,
        )
        .map_err(Error::other)?;
        let bytes = limits.memory.server_bytes();
        let seconds = limits.lifetime.as_secs();
        let directory = self.socket.parent().ok_or(RouteError::NoServer)?;
        let properties = [
            format!("{}={bytes}", server_constants::MEMORY_MAX),
            format!(
                "{}={}",
                server_constants::MEMORY_HIGH,
                bytes - bytes / server_constants::HIGH_DIVISOR
            ),
            format!("{}={SERVER_TASKS}", server_constants::TASKS_MAX),
            format!(
                "{}={}",
                server_constants::RUNTIME_MAX,
                seconds + server_constants::RUNTIME_MARGIN
            ),
            format!(
                "{}={}",
                server_constants::STOP_TIMEOUT,
                server_constants::STOP_SECONDS
            ),
            format!(
                "{}={}",
                server_constants::RUNTIME_FOLDER,
                self.name.trim_end_matches(SERVICE_SUFFIX)
            ),
            format!("{}={}", server_constants::WRITE_PATHS, text(directory)?),
        ];
        let mut arguments = vec![
            USER_MANAGER.to_owned(),
            server_constants::QUIET.to_owned(),
            format!("{}={}", server_constants::UNIT_OPTION, self.name),
            format!(
                "{}={}",
                server_constants::SLICE_OPTION,
                server_constants::SLICE
            ),
        ];
        arguments.extend(
            server_constants::FIXED_PROPERTIES
                .into_iter()
                .chain(properties.iter().map(String::as_str))
                .map(|value| format!("{}={value}", server_constants::PROPERTY_OPTION)),
        );
        arguments.extend([
            format!("{}={}", server_constants::HOME_OPTION, text(&self.home)?),
            text(&timeout)?.to_owned(),
            format!(
                "{}={}",
                server_constants::KILL_AFTER,
                server_constants::STOP_SECONDS
            ),
            seconds.to_string(),
            text(executable)?.to_owned(),
            server_constants::APP_SERVER.to_owned(),
            server_constants::LISTEN.to_owned(),
            format!("{}{}", server_constants::UNIX, text(&self.socket)?),
        ]);
        Ok(arguments)
    }
}

pub(super) enum Availability {
    Absent,
    Connected(UnixStream, ProcessIdentity),
}

fn failed_exit(state: &str) -> Result<ServerExit, RouteError> {
    let number = |key| {
        service_manager::property(state, key)?
            .parse::<u64>()
            .map_err(|_| RouteError::NoServer)
    };
    let start = number(server_constants::START_STAMP)?;
    let exit = number(server_constants::EXIT_STAMP)?;
    let result = service_manager::property(state, server_constants::RESULT)?;
    if result.is_empty()
        || result.len() > server_constants::RESULT_BYTES
        || !result
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(RouteError::NoServer);
    }
    let status = number(server_constants::EXIT_STATUS)?;
    Ok(ServerExit::Failed {
        runtime: Duration::from_micros(exit.saturating_sub(start)),
        cause:   format!("{result}, status {status}"),
        peak:    Peak::from(
            service_manager::property(state, server_constants::PEAK).unwrap_or_default(),
        ),
    })
}

fn text(path: &Path) -> Result<&str, RouteError> { path.to_str().ok_or(RouteError::NoServer) }
