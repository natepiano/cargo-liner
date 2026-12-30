use std::io;
use std::io::IsTerminal;
use std::io::Stdin;

use rustix::fs;
use rustix::fs::FileType;
use rustix::io::Errno;
use rustix::io::ioctl_fionread;

use crate::cli::arguments::TEXT;
use crate::outcome::Problem;
use crate::support::limited_read;
use crate::support::limited_read::ReadError;

// This check cannot see data that arrives later.
fn has_input(input: &Stdin) -> io::Result<bool> {
    if input.is_terminal() {
        return Ok(false);
    }
    let stat = match fs::fstat(input) {
        Ok(stat) => stat,
        Err(Errno::BADF) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let kind = FileType::from_raw_mode(stat.st_mode);
    if kind.is_file() {
        return Ok(u64::try_from(stat.st_size).unwrap_or_default() > fs::tell(input)?);
    }
    if kind.is_fifo() || kind.is_socket() {
        return Ok(ioctl_fionread(input)? != 0);
    }
    Ok(false)
}

pub(super) fn check_argument(input: &Stdin) -> Result<(), Problem> {
    if has_input(input)? {
        return Err(Problem::Refused(format!(
            "give the message with {TEXT} or on standard input, but not both"
        )));
    }
    Ok(())
}

pub(super) fn read(text: Option<&str>, limit: u64) -> Result<String, Problem> {
    let input = io::stdin();
    let cap = usize::try_from(limit).unwrap_or(usize::MAX);
    let bytes = match text {
        Some(value) => {
            check_argument(&input)?;
            limited_read::read(value.as_bytes(), cap)
        },
        None if input.is_terminal() => {
            return Err(Problem::refuse("give the message on standard input"));
        },
        None => limited_read::read(input.lock(), cap),
    }
    .map_err(|error| match error {
        ReadError::TooLarge => Problem::Refused(format!("the message has more than {limit} bytes")),
        ReadError::Io(error) => Problem::Failed(error),
    })?;
    let mut body =
        String::from_utf8(bytes).map_err(|_| Problem::refuse("the message is not UTF-8 text"))?;
    body.truncate(body.trim_end_matches(['\r', '\n']).len());
    if body.trim().is_empty() {
        return Err(Problem::refuse("the message is empty"));
    }
    Ok(body)
}
