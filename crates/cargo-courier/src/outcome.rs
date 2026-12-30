use std::fmt::Display;
use std::io;
use std::io::Error;
use std::path::Path;
use std::process::ExitCode;

use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::HUMAN;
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
    #[error(transparent)]
    Failed(#[from] Error),
}

impl From<ArgumentError> for Problem {
    fn from(error: ArgumentError) -> Self { Self::refuse(error) }
}

impl Problem {
    pub(crate) fn refuse(reason: impl Display) -> Self { Self::Refused(reason.to_string()) }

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
            Self::Refused(_) => Outcome::Refused,
            Self::Failed(_) => Outcome::Failed,
        }
    }
}

pub(crate) fn at<T>(operation: &str, path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| failed(format_args!("{operation} {}", path.display()), error))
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
