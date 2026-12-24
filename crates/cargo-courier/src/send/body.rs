//! The source of a message body and its size limit.

use std::fmt::Display;
use std::fs::File;
use std::io;
use std::io::Error;
use std::io::IsTerminal;
use std::io::Read;
use std::path::PathBuf;

use super::constants::TEXT;

/// Where the message body comes from.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BodySource {
    Text(String),
    File(PathBuf),
    StandardInput,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum BodyError {
    #[error("give the message with `--text`, `--file` or the standard input")]
    Absent,
    #[error("the message is empty")]
    Empty,
    #[error("the message is not UTF-8 text")]
    NotText,
    #[error("the message has {bytes} bytes; the limit is {limit}")]
    TooLarge { bytes: u64, limit: u64 },
    #[error("cannot read {origin}: {error}")]
    Unreadable { origin: String, error: Error },
}

impl BodySource {
    /// Reads the body without the line ends after its last line. Memory holds at most `limit`
    /// bytes of a body that is too large.
    pub(super) fn read(self, limit: u64) -> Result<String, BodyError> {
        let bytes = match self {
            Self::Text(text) => read_to_limit(text.as_bytes(), limit, TEXT),
            Self::File(path) => {
                let origin = format!("`{}`", path.display());
                let file = File::open(path).map_err(|error| BodyError::Unreadable {
                    origin: origin.clone(),
                    error,
                })?;
                read_to_limit(file, limit, origin)
            },
            Self::StandardInput if io::stdin().is_terminal() => Err(BodyError::Absent),
            Self::StandardInput => read_to_limit(io::stdin().lock(), limit, "the standard input"),
        }?;
        let mut body = String::from_utf8(bytes).map_err(|_| BodyError::NotText)?;
        body.truncate(body.trim_end_matches(['\r', '\n']).len());
        if body.trim().is_empty() {
            return Err(BodyError::Empty);
        }
        Ok(body)
    }
}

fn read_to_limit(
    mut reader: impl Read,
    limit: u64,
    origin: impl Display,
) -> Result<Vec<u8>, BodyError> {
    let mut bytes = Vec::new();
    let rest = reader
        .by_ref()
        .take(limit)
        .read_to_end(&mut bytes)
        .and_then(|_| io::copy(&mut reader, &mut io::sink()))
        .map_err(|error| BodyError::Unreadable {
            origin: origin.to_string(),
            error,
        })?;
    if rest == 0 {
        Ok(bytes)
    } else {
        Err(BodyError::TooLarge {
            bytes: limit.saturating_add(rest),
            limit,
        })
    }
}
