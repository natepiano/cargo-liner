use std::fmt::Display;
use std::io;
use std::io::Error;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::HUMAN;
use crate::config::SettingFault;
use crate::config::Settings;
use crate::constants::FAILURE_STATUS;
use crate::constants::USAGE_STATUS;

#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Saved,
    Held,
    SameKey,
    Waits,
    Read,
    Unknown,
    Refused,
    Failed,
}

impl Outcome {
    const fn result(self) -> (&'static str, u8) {
        match self {
            Self::Held => ("HELD", 3),
            Self::SameKey => ("HELD", 0),
            Self::Waits => ("WAITS", 0),
            Self::Read => ("READ", 0),
            Self::Unknown => ("UNKNOWN", USAGE_STATUS),
            Self::Saved => ("SAVED", 0),
            Self::Refused => ("REFUSED", USAGE_STATUS),
            Self::Failed => ("FAILED", FAILURE_STATUS),
        }
    }

    pub(crate) fn line(self, detail: impl Display) -> String {
        let (word, _) = self.result();
        one_line(&format!("{word}: {detail}"))
    }

    pub(crate) fn exit(self) -> ExitCode { ExitCode::from(self.result().1) }
}

pub(crate) fn held(name: &str, settings: &Settings) -> String {
    let seconds = settings.window_seconds;
    let window = if seconds.is_multiple_of(60) {
        format!("{} minutes", seconds / 60)
    } else {
        format!("{seconds} seconds")
    };
    let copies = settings.repeat_count - 1;
    format!(
        "the same urgent message went to {name} at least {copies} times in {window}. Add {HUMAN} if a person asked for this copy."
    )
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Problem {
    #[error("{0}")]
    Refused(String),
    #[error("{detail}")]
    FileRefusal { detail: String, short: String },
    #[error(transparent)]
    Failed(#[from] Error),
}

impl From<&SettingFault> for Problem {
    fn from(fault: &SettingFault) -> Self {
        Self::FileRefusal {
            detail: fault.to_string(),
            short:  fault.short_reason(),
        }
    }
}

impl From<ArgumentError> for Problem {
    fn from(error: ArgumentError) -> Self { Self::refuse(error) }
}

impl Problem {
    pub(crate) fn refuse(reason: impl Display) -> Self { Self::Refused(reason.to_string()) }

    pub(crate) fn short_reason(&self) -> String {
        match self {
            Self::Refused(detail) | Self::FileRefusal { short: detail, .. } => detail.clone(),
            Self::Failed(error) => short_io_reason(error),
        }
    }

    pub(crate) fn undelivered(&self, destination: impl Display) -> (Outcome, String) {
        let reason = self.to_string();
        let stop = if reason.ends_with('.') { "" } else { "." };
        (
            self.outcome(),
            format!("{reason}{stop} The text is {destination}"),
        )
    }

    pub(crate) const fn outcome(&self) -> Outcome {
        match self {
            Self::Refused(_) | Self::FileRefusal { .. } => Outcome::Refused,
            Self::Failed(_) => Outcome::Failed,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{}", full_text(.operation, .path, .cause))]
struct FileError {
    operation: FileOperation,
    path:      PathBuf,
    cause:     Error,
}

fn full_text(operation: &FileOperation, path: &Path, cause: &Error) -> String {
    one_line(&format!("cannot {operation} {}: {cause}", path.display()))
}

#[derive(Debug, thiserror::Error)]
enum FileOperation {
    #[error("{0}")]
    File(String),
    #[error("{0}")]
    Folder(String),
    #[error("rename {} to", .0.display())]
    Rename(PathBuf),
}

impl FileOperation {
    fn failure(self, path: &Path, cause: Error) -> Error {
        Error::new(
            cause.kind(),
            FileError {
                operation: self,
                path: path.to_owned(),
                cause,
            },
        )
    }
}

pub(crate) fn short_io_reason(error: &Error) -> String {
    if let Some(fault) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<FileError>())
    {
        let action = match &fault.operation {
            FileOperation::File(verb) => format!("{verb} a file"),
            FileOperation::Folder(verb) => format!("{verb} a folder"),
            FileOperation::Rename(_) => "rename a file".to_owned(),
        };
        return format!("cannot {action}: {}", short_io_reason(&fault.cause));
    }
    if let Some(code) = error.raw_os_error() {
        let text = error.to_string();
        let reason = text
            .strip_suffix(&format!(" (os error {code})"))
            .unwrap_or(&text);
        let mut chars = reason.chars();
        return chars
            .next()
            .into_iter()
            .flat_map(char::to_lowercase)
            .chain(chars)
            .collect();
    }
    error.kind().to_string()
}

pub(crate) fn at<T>(operation: &str, path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| FileOperation::File(operation.to_owned()).failure(path, error))
}

pub(crate) fn at_folder<T>(operation: &str, path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| FileOperation::Folder(operation.to_owned()).failure(path, error))
}

pub(crate) fn rename_error(source: &Path, destination: &Path, error: Error) -> Error {
    FileOperation::Rename(source.to_owned()).failure(destination, error)
}

#[cold]
pub(crate) fn failed(operation: impl Display, cause: impl Into<Error>) -> Error {
    let error = cause.into();
    Error::new(
        error.kind(),
        one_line(&format!("cannot {operation}: {error}")),
    )
}

pub(crate) fn one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
        .replace(['\u{2028}', '\u{2029}'], " ")
}

#[cfg(test)]
mod tests {
    use std::io;

    use rustix::io::Errno;

    use crate::outcome;

    #[test]
    fn a_disk_fault_keeps_the_system_reason() {
        let error = io::Error::from(Errno::IO);
        assert_eq!(outcome::short_io_reason(&error), "input/output error");
    }
}
