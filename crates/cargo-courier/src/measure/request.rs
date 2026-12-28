//! The request for a measurement, from the words of the command to the report.

use std::env;
use std::fs;
use std::io::Error;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::os::unix::ffi::OsStrExt;
use std::path;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use super::child;
use super::constants::CHILD;
use super::constants::OPTIONS;
use super::constants::OUT;
use super::constants::RUNS;
use super::report::Report;
use super::scenarios;
use super::scenarios::Scenario;
use super::step::StepError;
use super::workspace;
use super::workspace::Workspace;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;

/// Why the words of the command select no measurement.
#[derive(Debug, thiserror::Error)]
enum RequestError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error("unknown scenario `{0}`. The scenarios are: {names}", names = scenarios::names())]
    Scenario(String),
    #[error("`{RUNS}`: `{0}` is not a whole number above 0")]
    Runs(String),
    #[error("`{OUT}`: `{}` is not empty", .0.display())]
    UsedFolder(PathBuf),
    #[error("`{OUT}`: `{}` has a `:`, which ends a folder name in `PATH`", .0.display())]
    Separator(PathBuf),
    #[error("`{OUT}`: `{}` cannot be used: {source}", .folder.display())]
    Folder { folder: PathBuf, source: Error },
    #[error("`TMPDIR`: {0:?} must be UTF-8 text without control characters")]
    InvalidTemporaryPath(PathBuf),
    #[error("`TMPDIR`: `{}` cannot be used: {source}", .folder.display())]
    TemporaryFolder { folder: PathBuf, source: Error },
    #[error(
        "`TMPDIR`: `{}` has {bytes} bytes. The limit is {limit} bytes. \
         Set `TMPDIR` to a shorter folder.",
        .folder.display()
    )]
    TemporaryPathTooLong {
        folder: PathBuf,
        bytes:  usize,
        limit:  usize,
    },
}

/// The measurement that the words of the command select.
struct Request {
    scenario:       Scenario,
    /// An absolute path. The folder is absent or empty.
    out:            PathBuf,
    runtime_parent: PathBuf,
    runs:           NonZeroU32,
}

impl Request {
    /// Reads the options after `scenario`.
    fn read(scenario: &str, arguments: &Arguments) -> Result<Self, RequestError> {
        let scenario =
            Scenario::find(scenario).ok_or_else(|| RequestError::Scenario(scenario.to_owned()))?;
        let read_arguments = arguments.read(&OPTIONS)?;
        read_arguments.no_words()?;
        let runs = read_arguments
            .filled(RUNS)?
            .map_or(Ok(NonZeroU32::MIN), |runs| {
                runs.parse()
                    .map_err(|_| RequestError::Runs(runs.to_owned()))
            })?;
        Ok(Self {
            scenario,
            out: unused_folder(Path::new(read_arguments.required(OUT)?))?,
            runtime_parent: temporary_folder(&env::temp_dir())?,
            runs,
        })
    }

    /// Runs the scenario and writes the report. The report has the cause of each failure too.
    fn measure(&self) -> Result<Report, StepError> {
        let workspace = Workspace::create(&self.out, &self.runtime_parent)?;
        let mut report = Report::new(self.scenario.word());
        for _ in 0..self.runs.get() {
            if let Err(error) = self.scenario.measure(&workspace, &mut report) {
                report.failures.push(error.to_string());
            }
            if report.result().is_err() {
                break;
            }
        }
        drop(workspace);
        report.write(&self.out)?;
        Ok(report)
    }
}

/// Keep symbolic links in the path. The socket calls use the same spelling.
fn temporary_folder(folder: &Path) -> Result<PathBuf, RequestError> {
    let unusable = |source| RequestError::TemporaryFolder {
        folder: folder.to_owned(),
        source,
    };
    let absolute = path::absolute(folder);
    let path = absolute.as_deref().unwrap_or(folder);
    if path
        .to_str()
        .is_none_or(|text| text.contains(char::is_control))
    {
        return Err(RequestError::InvalidTemporaryPath(path.to_owned()));
    }
    let absolute = absolute.map_err(unusable)?;
    let bytes = absolute.as_os_str().len();
    let limit = workspace::parent_limit(&absolute);
    if bytes > limit {
        return Err(RequestError::TemporaryPathTooLong {
            folder: absolute,
            bytes,
            limit,
        });
    }
    if !fs::metadata(&absolute).map_err(unusable)?.is_dir() {
        return Err(unusable(ErrorKind::NotADirectory.into()));
    }
    Ok(absolute)
}

/// The absolute path of `folder`, which must be absent or empty. The folder of the programs of each
/// machine is below it and in `PATH`, so the path has no `:`.
fn unused_folder(folder: &Path) -> Result<PathBuf, RequestError> {
    let unusable = |source| RequestError::Folder {
        folder: folder.to_owned(),
        source,
    };
    let absolute = path::absolute(folder).map_err(unusable)?;
    if absolute.as_os_str().as_bytes().contains(&b':') {
        return Err(RequestError::Separator(absolute));
    }
    match fs::read_dir(&absolute) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(absolute),
        Err(error) => Err(unusable(error)),
        Ok(mut entries) => entries.next().map_or(Ok(absolute), |_| {
            Err(RequestError::UsedFolder(folder.to_owned()))
        }),
    }
}

/// Runs one scenario. The first word `CHILD` starts the helper process of one measured command.
pub(crate) fn run(mut arguments: Arguments) -> ExitCode {
    let Some(word) = arguments.take_word() else {
        return arguments.usage_error(ArgumentError::MissingWord("scenario"));
    };
    if word == CHILD {
        return child::run(arguments);
    }
    let request = match Request::read(&word.to_string_lossy(), &arguments) {
        Ok(request) => request,
        Err(error) => return arguments.usage_error(error),
    };
    match request.measure().and_then(|report| report.result()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(error),
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use super::RequestError;
    use super::temporary_folder;

    #[test]
    fn the_temporary_path_requires_utf8_without_control_characters() {
        for bytes in [b"/\xff", b"/\n"] {
            let path = Path::new(OsStr::from_bytes(bytes));
            assert!(matches!(
                temporary_folder(path),
                Err(RequestError::InvalidTemporaryPath(folder)) if folder == path
            ));
        }
    }
}
