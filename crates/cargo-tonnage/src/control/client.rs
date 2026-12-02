//! Sends requests from the rewalk command to the service.

use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::Context;
use thiserror::Error;

use super::line;
use super::request::MountWithNewlineError;
use super::request::RewalkTarget;
use crate::config::Config;
use crate::constants::ANSWER_ERROR_PREFIX;
use crate::constants::ANSWER_OK;
use crate::constants::CONTROL_CLIENT_TIMEOUT;
use crate::constants::CONTROL_SOCKET_NAME;

/// Read the settings and request a rewalk from the service.
pub(crate) fn rewalk(config_path: &Path, target: &RewalkTarget) -> anyhow::Result<()> {
    let config = Config::read(config_path).context("read settings for rewalk")?;
    request_rewalk(config.runtime_directory(), target).context("request a rewalk")
}

/// Why a `rewalk` request did not succeed.
#[derive(Debug, Error)]
enum RewalkError {
    #[error("the service does not run: {}", .path.display())]
    NotRunning { path: PathBuf, source: io::Error },
    #[error("no answer from the service")]
    NoAnswer(#[source] io::Error),
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    InvalidMount(#[from] MountWithNewlineError),
}

/// Ask the service in `runtime_directory` to walk the drives in `target`.
fn request_rewalk(runtime_directory: &Path, target: &RewalkTarget) -> Result<(), RewalkError> {
    let request = target.request_line()?;
    let path = runtime_directory.join(CONTROL_SOCKET_NAME);
    let service =
        UnixStream::connect(&path).map_err(|source| RewalkError::NotRunning { path, source })?;
    let answer = exchange(&service, &request).map_err(RewalkError::NoAnswer)?;
    match Answer::try_from(answer.as_str()).map_err(RewalkError::NoAnswer)? {
        Answer::Ok => Ok(()),
        Answer::Refused(reason) => Err(RewalkError::Refused(reason.to_owned())),
    }
}

/// Send `request` to `service` and read the answer line.
fn exchange(mut service: &UnixStream, request: &[u8]) -> io::Result<String> {
    service.set_write_timeout(Some(CONTROL_CLIENT_TIMEOUT))?;
    service.write_all(request)?;
    let answer = line::read_line(service, Instant::now() + CONTROL_CLIENT_TIMEOUT)?;
    String::from_utf8(answer).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
}

/// The reply to a complete rewalk request.
enum Answer<'a> {
    Ok,
    Refused(&'a str),
}

impl<'a> TryFrom<&'a str> for Answer<'a> {
    type Error = io::Error;

    fn try_from(line: &'a str) -> io::Result<Self> {
        match line.trim_end_matches('\n') {
            ANSWER_OK => Ok(Self::Ok),
            refusal => refusal
                .strip_prefix(ANSWER_ERROR_PREFIX)
                .map(Self::Refused)
                .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "invalid answer")),
        }
    }
}
