//! The two commands of `staff-index`.

use std::ffi::OsStr;
use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::Error;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process;
use std::process::ExitCode;

use serde::Serialize;

use super::constants::BUILD;
use super::constants::BUILD_COMMAND;
use super::constants::BUILD_OPTIONS;
use super::constants::INDEX_FILE;
use super::constants::INDEX_MODE;
use super::constants::LOOKUP;
use super::constants::LOOKUP_COMMAND;
use super::constants::OUT_OPTION;
use super::constants::STAFF_OPTION;
use super::lookup;
use super::lookup::Recipient;
use super::lookup::Scope;
use super::staff_index;
use super::staff_index::BuildError;
use super::staff_index::Source;
use crate::address::Address;
use crate::address::AddressError;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants;
use crate::constants::HomeError;
use crate::outcome::Outcome;
use crate::outcome::Report;

pub(crate) fn run(mut arguments: Arguments, settings: &Settings) -> ExitCode {
    let word = arguments.take_word();
    match word.as_deref().and_then(OsStr::to_str) {
        Some(BUILD) => run_build(arguments.renamed(BUILD_COMMAND)),
        Some(LOOKUP) => run_lookup(arguments.renamed(LOOKUP_COMMAND), settings),
        _ => arguments.usage_error(format!("the next word must be `{BUILD}` or `{LOOKUP}`")),
    }
}

fn run_build(arguments: Arguments) -> ExitCode {
    let paths = match Paths::read(&arguments) {
        Ok(paths) => paths,
        Err(error) => return arguments.usage_error(error),
    };
    match paths.build() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(error),
    }
}

/// Prints the recipient that one address names. Writes nothing.
fn run_lookup(arguments: Arguments, settings: &Settings) -> ExitCode {
    let address = match read_address(&arguments) {
        Ok(address) => address,
        Err(LookupError::Address(error @ AddressError::NotDelivered(_))) => {
            return cli::print(&Report::new(Outcome::Refused, error.to_string()));
        },
        Err(error) => return arguments.usage_error(error),
    };
    let limits = settings.new_attempt(settings.delivery.timeout);
    let mut budget = Budget::for_attempt(settings, limits);
    let recipient = match lookup::resolve_recipient(&address, &Scope::Any, settings, &mut budget) {
        Ok(recipient) => recipient,
        Err(error) => return cli::print(&Report::new(error.outcome(), error.to_string())),
    };
    let found = Found {
        recipient,
        bytes_read: budget.reads.used(),
    };
    let printed = serde_json::to_string(&found)
        .map_err(Error::from)
        .and_then(|text| writeln!(io::stdout().lock(), "{text}"));
    match printed {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(format!("write the result: {error}")),
    }
}

/// The result line of `staff-index lookup`.
#[derive(Serialize)]
struct Found {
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

fn read_address(arguments: &Arguments) -> Result<Address, LookupError> {
    let read = arguments.read(&[])?;
    match read.words() {
        [] => Err(ArgumentError::MissingWord("address").into()),
        [address] => Ok(Address::try_from(address.as_str())?),
        [_, word, ..] => Err(ArgumentError::UnexpectedWord(word.clone()).into()),
    }
}

/// The paths that the options name.
struct Paths {
    staff: Option<PathBuf>,
    index: Option<PathBuf>,
}

impl Paths {
    fn read(arguments: &Arguments) -> Result<Self, ArgumentError> {
        let read = arguments.read(&BUILD_OPTIONS)?;
        if let Some(word) = read.words().first() {
            return Err(ArgumentError::UnexpectedWord(word.clone()));
        }
        let path = |option| read.value(option).map(|value| value.map(PathBuf::from));
        Ok(Self {
            staff: path(STAFF_OPTION)?,
            index: path(OUT_OPTION)?,
        })
    }

    /// Replaces the index in one step. An error leaves the old index.
    fn build(self) -> Result<(), IndexError> {
        let staff = self.staff.map_or_else(constants::staff_record, Ok)?;
        let index = self
            .index
            .unwrap_or_else(|| staff.with_file_name(INDEX_FILE));
        let (text, source) = read_record(&staff).map_err(|error| IndexError::Read {
            path: staff.clone(),
            error,
        })?;
        let bytes = staff_index::build(&text, source.modified_ns)?;
        replace(&index, &bytes).map_err(|error| IndexError::Write { path: index, error })
    }
}

#[derive(Debug, thiserror::Error)]
enum IndexError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("read `{}`: {error}", .path.display())]
    Read { path: PathBuf, error: Error },
    #[error(transparent)]
    Build(#[from] BuildError),
    #[error("write `{}`: {error}", .path.display())]
    Write { path: PathBuf, error: Error },
}

fn read_record(path: &Path) -> io::Result<(String, Source)> {
    let mut record = File::open(path)?;
    let source = Source::of(&record)?;
    let mut text = String::new();
    record.read_to_string(&mut text)?;
    Ok((text, source))
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{}", process::id()));
    let written = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(INDEX_MODE)
        .open(&temporary)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        // The first error is the useful one, and the file can be absent.
        let _ = fs::remove_file(&temporary);
    }
    written
}
