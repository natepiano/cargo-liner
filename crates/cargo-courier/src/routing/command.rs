//! The two commands of `staff-index`.

use std::ffi::OsStr;
use std::io;
use std::io::Error;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use serde::Serialize;

use super::constants::BUILD;
use super::constants::BUILD_COMMAND;
use super::constants::BUILD_OPTIONS;
use super::constants::INDEX_FILE;
use super::constants::LOOKUP;
use super::constants::LOOKUP_COMMAND;
use super::constants::OUT_OPTION;
use super::constants::STAFF_OPTION;
use super::lookup;
use super::lookup::Recipient;
use super::lookup::Scope;
use super::staff_index;
use super::staff_index::IndexError;
use crate::address::Address;
use crate::address::AddressError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::constants::LONGEST_DEADLINE;
use crate::outcome::Outcome;
use crate::outcome::Report;

/// The result line of `staff-index lookup`.
#[derive(Serialize)]
struct LookupReport {
    recipient:  Recipient,
    /// The bytes of the settings, the index and the staff record.
    bytes_read: u64,
}

#[derive(Debug, thiserror::Error)]
enum LookupError {
    #[error(transparent)]
    Address(#[from] AddressError),
    #[error(transparent)]
    Argument(#[from] ArgumentError),
}

/// Why the paths of a build are not known.
#[derive(Debug, thiserror::Error)]
enum PathError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error(transparent)]
    Home(#[from] HomeError),
}

/// The files of one build.
struct Paths {
    staff: PathBuf,
    index: PathBuf,
}

impl Paths {
    /// Reads the options. An absent option gives the usual path.
    fn read(arguments: &Arguments) -> Result<Self, PathError> {
        let read = arguments.read(&BUILD_OPTIONS)?;
        read.no_words()?;
        let path = |option| read.value(option).map(|value| value.map(PathBuf::from));
        let index = path(OUT_OPTION)?;
        let staff = path(STAFF_OPTION)?.map_or_else(constants::staff_record, Ok)?;
        Ok(Self {
            index: index.unwrap_or_else(|| staff.with_file_name(INDEX_FILE)),
            staff,
        })
    }
}

pub(crate) fn run(mut arguments: Arguments, settings: &Settings) -> ExitCode {
    let word = arguments.take_word();
    match word.as_deref().and_then(OsStr::to_str) {
        Some(BUILD) => run_build(arguments.renamed(BUILD_COMMAND)),
        Some(LOOKUP) => run_lookup(arguments.renamed(LOOKUP_COMMAND), settings),
        _ => arguments.usage_error(format!("the next word must be `{BUILD}` or `{LOOKUP}`")),
    }
}

fn run_build(arguments: Arguments) -> ExitCode {
    let Paths { staff, index } = match Paths::read(&arguments) {
        Ok(paths) => paths,
        Err(PathError::Argument(error)) => return arguments.usage_error(error),
        Err(PathError::Home(error)) => return arguments.failure(error),
    };
    // This build is no attempt. `RECORD_BYTES` limits each of its reads, and no message waits for
    // it.
    let mut budget = Budget {
        reads:    ReadAllowance::new(u64::MAX),
        deadline: Deadline::after(LONGEST_DEADLINE),
    };
    match staff_index::write_index(&staff, &index, &mut budget) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error @ IndexError::SameFile(_)) => arguments.usage_error(error),
        Err(error) => arguments.failure(error),
    }
}

/// Prints the recipient that one address names. Writes nothing.
fn run_lookup(arguments: Arguments, settings: &Settings) -> ExitCode {
    let address = match read_address(&arguments) {
        Ok(address) => address,
        Err(LookupError::Address(
            error @ (AddressError::NoConversation(_) | AddressError::NotDelivered(_)),
        )) => return cli::print(&Report::new(Outcome::Refused, error.to_string())),
        Err(error) => return arguments.usage_error(error),
    };
    let limits = settings.new_attempt(settings.delivery.timeout);
    let mut budget = Budget::for_attempt(settings, limits);
    let recipient = match lookup::resolve_recipient(&address, &Scope::Any, settings, &mut budget) {
        Ok(recipient) => recipient,
        Err(error) => return cli::print(&Report::new(error.outcome(), error.to_string())),
    };
    let report = LookupReport {
        recipient,
        bytes_read: budget.reads.used(),
    };
    let printed = serde_json::to_string(&report)
        .map_err(Error::from)
        .and_then(|text| writeln!(io::stdout().lock(), "{text}"));
    match printed {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(format!("write the result: {error}")),
    }
}

fn read_address(arguments: &Arguments) -> Result<Address, LookupError> {
    let read = arguments.read(&[])?;
    match read.words() {
        [] => Err(ArgumentError::MissingWord("address").into()),
        [address] => Ok(Address::try_from(address.as_str())?),
        [_, word, ..] => Err(ArgumentError::UnexpectedWord(word.clone()).into()),
    }
}

/// Builds the index of the current staff record at its usual place, inside the `budget` of an
/// attempt.
pub(super) fn build_index(budget: &mut Budget) -> Result<(), IndexError> {
    let staff = constants::staff_record()?;
    staff_index::write_index(&staff, &staff.with_file_name(INDEX_FILE), budget)
}
