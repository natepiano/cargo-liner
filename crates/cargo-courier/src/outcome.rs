use std::fmt::Display;
use std::io;
use std::io::Error;
use std::path::Path;
use std::process::ExitCode;

use crate::cli::arguments::ArgumentError;
use crate::constants::FAILURE_STATUS;
use crate::constants::USAGE_STATUS;

#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Saved,
    Refused,
    Failed,
}

impl Outcome {
    const fn result(self) -> (&'static str, u8) {
        match self {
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

    pub(crate) const fn outcome(&self) -> Outcome {
        match self {
            Self::Refused(_) => Outcome::Refused,
            Self::Failed(_) => Outcome::Failed,
        }
    }
}

pub(crate) fn at<T>(operation: &str, path: &Path, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|error| {
        io::Error::new(
            error.kind(),
            one_line(&format!("cannot {operation} {}: {error}", path.display())),
        )
    })
}

pub(crate) fn one_line(text: &str) -> String {
    text.replace(char::is_control, " ")
        .replace(['\u{2028}', '\u{2029}'], " ")
}
