//! The slice limits and the kernel memory limits of the slice and each server.

use std::path::Path;

use super::server_constants;
use super::service_manager;
use crate::bounded;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::config::ServerMemory;
use crate::support::regular_file;
use crate::transport::RouteError;
use crate::wake::constants::SHOW_COMMAND;
use crate::wake::constants::USER_MANAGER;

pub(super) fn prepare(server_memory: ServerMemory, budget: &mut Budget) -> Result<(), RouteError> {
    let active = service_manager::control(&server_constants::LIST_UNITS, budget)?;
    let used = active
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count() as u64;
    if used >= server_memory.places() {
        return Err(RouteError::ServersFull);
    }
    let bytes = server_memory.slice_bytes();
    service_manager::control(
        &[
            USER_MANAGER,
            server_constants::SET_PROPERTY,
            server_constants::RUNTIME_OPTION,
            server_constants::SLICE,
            &format!("{}={bytes}", server_constants::MEMORY_MAX),
            server_constants::NO_SWAP,
            &format!(
                "{}={}",
                server_constants::TASKS_MAX,
                server_memory.slice_tasks()
            ),
        ],
        budget,
    )?;
    let answer = service_manager::control(
        &[
            USER_MANAGER,
            SHOW_COMMAND,
            server_constants::SLICE,
            server_constants::LIMITS_OPTION,
        ],
        budget,
    )?;
    if service_manager::property(&answer, server_constants::MEMORY_MAX)? != bytes.to_string()
        || service_manager::property(&answer, server_constants::SWAP_MAX)? != server_constants::ZERO
    {
        return Err(RouteError::NoServer);
    }
    Ok(())
}

pub(super) enum Verification {
    LimitsCorrect,
    ServerEnded,
}

pub(super) fn verify(
    unit: &str,
    server_memory: ServerMemory,
    budget: &mut Budget,
) -> Result<Verification, RouteError> {
    let answer = service_manager::control(
        &[
            USER_MANAGER,
            SHOW_COMMAND,
            server_constants::SLICE,
            server_constants::GROUP_OPTION,
        ],
        budget,
    )?;
    let group = service_manager::property(&answer, server_constants::CONTROL_GROUP)?
        .strip_prefix('/')
        .ok_or(RouteError::NoServer)?;
    let slice = Path::new(server_constants::CGROUP).join(group);
    let server = slice.join(unit);
    let limits = verify_limit(&slice, server_memory.slice_bytes(), budget)
        .and_then(|()| verify_limit(&server, server_memory.server_bytes(), budget));
    match limits {
        Ok(()) => Ok(Verification::LimitsCorrect),
        Err(RouteError::NoServer) if matches!(server.try_exists(), Ok(false)) => {
            Ok(Verification::ServerEnded)
        },
        Err(error) => Err(error),
    }
}

fn verify_limit(group: &Path, expected: u64, budget: &mut Budget) -> Result<(), RouteError> {
    let file = regular_file::open(&group.join(server_constants::KERNEL_LIMIT))
        .map_err(|_| RouteError::NoServer)?;
    let bytes = bounded::read_capped(file, server_constants::MAX_BYTES, budget).map_err(
        |error| match error {
            ReadError::Io(_) | ReadError::TooLarge => RouteError::NoServer,
            ReadError::Allowance(_) | ReadError::Deadline(_) => error.into(),
        },
    )?;
    if bytes.trim_ascii() != expected.to_string().as_bytes() {
        return Err(RouteError::NoServer);
    }
    Ok(())
}
