//! The request for a measurement, from the words of the command to the report.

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
}

/// The measurement that the words of the command select.
struct Request {
    scenario: Scenario,
    /// An absolute path. The folder is absent or empty.
    out:      PathBuf,
    runs:     NonZeroU32,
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
            runs,
        })
    }

    /// Runs the scenario and writes the report. The report has the cause of each failure too.
    fn measure(&self) -> Result<Report, StepError> {
        let workspace = Workspace::create(&self.out)?;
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
