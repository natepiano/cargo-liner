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
use super::constants::BUILD_TRIES;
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

/// Builds the index of the current staff record at its usual place.
pub(super) fn build_index() -> Result<(), IndexError> {
    Paths {
        staff: None,
        index: None,
    }
    .build()
}

/// The paths that the options name.
struct Paths {
    staff: Option<PathBuf>,
    index: Option<PathBuf>,
}

impl Paths {
    fn read(arguments: &Arguments) -> Result<Self, ArgumentError> {
        let read = arguments.read(&BUILD_OPTIONS)?;
        read.no_words()?;
        let path = |option| read.value(option).map(|value| value.map(PathBuf::from));
        Ok(Self {
            staff: path(STAFF_OPTION)?,
            index: path(OUT_OPTION)?,
        })
    }

    fn build(self) -> Result<(), IndexError> {
        let staff = self.staff.map_or_else(constants::staff_record, Ok)?;
        let index = self
            .index
            .unwrap_or_else(|| staff.with_file_name(INDEX_FILE));
        replace_index(&staff, &index, read_record)
    }
}

/// Replaces the index in one step. An error leaves the old index.
///
/// A record that changes during a build starts the build again, because another build can already
/// have installed the index of the newer record.
fn replace_index(
    staff: &Path,
    index: &Path,
    mut read: impl FnMut(&Path) -> io::Result<(String, Source)>,
) -> Result<(), IndexError> {
    let unreadable = |error| IndexError::Read {
        path: staff.to_owned(),
        error,
    };
    let unwritable = |error| IndexError::Write {
        path: index.to_owned(),
        error,
    };
    for _ in 0..BUILD_TRIES {
        let (text, source) = read(staff).map_err(unreadable)?;
        let bytes = staff_index::build(&text, source.modified_ns)?;
        let new_index = NewIndex::write(index, &bytes).map_err(unwritable)?;
        let current = File::open(staff)
            .and_then(|record| Source::of(&record))
            .map_err(unreadable)?;
        if current == source {
            return new_index.install().map_err(unwritable);
        }
    }
    Err(IndexError::Changed(staff.to_owned()))
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum IndexError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error("read `{}`: {error}", .path.display())]
    Read { path: PathBuf, error: Error },
    #[error(transparent)]
    Build(#[from] BuildError),
    #[error("write `{}`: {error}", .path.display())]
    Write { path: PathBuf, error: Error },
    #[error("`{}` changed during each of {BUILD_TRIES} tries", .0.display())]
    Changed(PathBuf),
}

/// Reads the whole staff record. This is the one read of the crate with no limit and no budget.
fn read_record(path: &Path) -> io::Result<(String, Source)> {
    let mut record = File::open(path)?;
    let source = Source::of(&record)?;
    let mut text = String::new();
    record.read_to_string(&mut text)?;
    Ok((text, source))
}

/// A complete index that is not at its place yet. It is removed when nothing installs it.
struct NewIndex<'path> {
    index:     &'path Path,
    temporary: PathBuf,
}

impl<'path> NewIndex<'path> {
    fn write(index: &'path Path, bytes: &[u8]) -> io::Result<Self> {
        let mut temporary = index.as_os_str().to_owned();
        temporary.push(format!(".{}", process::id()));
        let new_index = Self {
            index,
            temporary: temporary.into(),
        };
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(INDEX_MODE)
            .open(&new_index.temporary)?
            .write_all(bytes)?;
        Ok(new_index)
    }

    fn install(self) -> io::Result<()> { fs::rename(&self.temporary, self.index) }
}

impl Drop for NewIndex<'_> {
    fn drop(&mut self) {
        // The file is absent after `install`. Another error leaves a file that no lookup reads.
        let _ = fs::remove_file(&self.temporary);
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::BUILD_TRIES;
    use super::INDEX_FILE;
    use super::IndexError;
    use super::read_record;
    use super::replace_index;

    /// A staff record of `members` rows, so each number gives another length.
    fn record(members: usize) -> String {
        let rows: Vec<_> = (0..members)
            .map(|number| format!(r#"{{"id":"s{number:011}","kind":"unit","name":"n{number}"}}"#))
            .collect();
        format!(r#"{{"rows":[{}]}}"#, rows.join(","))
    }

    /// Puts another staff record in the place of `staff`, as its writer does.
    fn change(staff: &Path, members: usize) {
        fs::remove_file(staff).unwrap();
        fs::write(staff, record(members)).unwrap();
    }

    #[test]
    fn a_record_that_changes_during_a_build_gets_its_own_index() {
        let folder = TempDir::new().unwrap();
        let staff = folder.path().join("staff.json");
        let index = folder.path().join(INDEX_FILE);
        fs::write(&staff, record(1)).unwrap();
        let mut reads = 0;
        replace_index(&staff, &index, |path| {
            let old = read_record(path);
            reads += 1;
            if reads == 1 {
                change(path, 2);
            }
            old
        })
        .unwrap();
        assert_eq!(reads, 2);

        let expected = folder.path().join("expected");
        replace_index(&staff, &expected, read_record).unwrap();
        assert_eq!(fs::read(index).unwrap(), fs::read(expected).unwrap());
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_record_that_changes_during_each_try_keeps_the_old_index() {
        let folder = TempDir::new().unwrap();
        let staff = folder.path().join("staff.json");
        let index = folder.path().join(INDEX_FILE);
        fs::write(&staff, record(1)).unwrap();
        fs::write(&index, "old").unwrap();
        let mut reads = 0;
        let result = replace_index(&staff, &index, |path| {
            let old = read_record(path);
            reads += 1;
            change(path, reads + 1);
            old
        });
        assert!(matches!(result, Err(IndexError::Changed(_))));
        assert_eq!(reads, BUILD_TRIES);
        assert_eq!(fs::read_to_string(index).unwrap(), "old");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
    }
}
