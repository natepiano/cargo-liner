//! The runs of child processes, each with a deadline.

use std::env;
use std::ffi::OsStr;
use std::io;
use std::io::Error;
use std::io::ErrorKind;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::thread;

use super::constants::ERROR_TEXT_BYTES;
use super::constants::EXIT_RETRY;
use super::timer::TimerError;
use crate::bounded;
use crate::budget::Budget;
use crate::budget::Deadline;

/// The output of a program that can still run. The read during the run keeps the pipe free, because
/// a full pipe stops the program. A child of the program can keep the pipe open, so the output ends
/// with the program.
struct ProgramOutput<'a, R> {
    child:    &'a mut Child,
    /// Its reads do not wait.
    output:   R,
    deadline: &'a Deadline,
}

impl<R: Read> Read for ProgramOutput<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            // The text of a program that ended before the read is in the pipe.
            let status = self.child.try_wait()?;
            match self.output.read(buffer) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => {},
                result => return result,
            }
            if status.is_some() {
                return Ok(0);
            }
            let left = self.deadline.remaining().map_err(Error::other)?;
            thread::sleep(left.min(EXIT_RETRY));
        }
    }
}

/// Runs a program to its end before `deadline`.
pub(super) fn run_to_end(
    program: &Path,
    arguments: &[&str],
    deadline: &Deadline,
) -> Result<(), TimerError> {
    let child = start_program(program, arguments, Stdio::null(), deadline)?;
    wait_for_end(program, child, deadline)
}

/// Runs a program to its end before `deadline`, and gives what it wrote to its output. An output of
/// more than `cap` bytes is an error.
pub(super) fn output_of(
    program: &Path,
    arguments: &[&str],
    cap: usize,
    deadline: &Deadline,
    budget: &mut Budget,
) -> Result<Vec<u8>, TimerError> {
    let mut child = start_program(program, arguments, Stdio::piped(), deadline)?;
    let output = child.stdout.take().map_or_else(
        || Ok(Vec::new()),
        |output| {
            rustix::io::ioctl_fionbio(&output, true).map_err(Error::from)?;
            let output = ProgramOutput {
                child: &mut child,
                output,
                deadline,
            };
            bounded::read_capped(output, cap, budget)
        },
    );
    let ended = wait_for_end(program, child, deadline);
    match (output, ended) {
        // The end of the read closes the pipe, and that can stop the program with an error.
        (Err(source), Ok(()) | Err(TimerError::Refused { .. })) => Err(TimerError::Unreadable {
            program: program.to_owned(),
            source,
        }),
        (_, Err(error)) => Err(error),
        (Ok(output), Ok(())) => Ok(output),
    }
}

fn start_program(
    program: &Path,
    arguments: &[&str],
    output: Stdio,
    deadline: &Deadline,
) -> Result<Child, TimerError> {
    deadline.remaining()?;
    Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| TimerError::Run {
            program: program.to_owned(),
            source,
        })
}

/// Waits until the program `child` ends, and stops it at the `deadline`.
fn wait_for_end(program: &Path, mut child: Child, deadline: &Deadline) -> Result<(), TimerError> {
    let failed = |source| TimerError::Run {
        program: program.to_owned(),
        source,
    };
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        match deadline.remaining() {
            Ok(left) => thread::sleep(left.min(EXIT_RETRY)),
            Err(error) => {
                child.kill().map_err(failed)?;
                child.wait().map_err(failed)?;
                return Err(error.into());
            },
        }
    };
    if status.success() {
        return Ok(());
    }
    Err(TimerError::Refused {
        program: program.to_owned(),
        status,
        text: error_text(child, deadline).map_err(failed)?,
    })
}

/// The start of what the program `child`, which ended, wrote to its error output.
fn error_text(mut child: Child, deadline: &Deadline) -> io::Result<String> {
    let mut text = Vec::new();
    if let Some(errors) = child.stderr.take() {
        rustix::io::ioctl_fionbio(&errors, true)?;
        let errors = ProgramOutput {
            child: &mut child,
            output: errors,
            deadline,
        };
        errors
            .take(ERROR_TEXT_BYTES as u64)
            .read_to_end(&mut text)?;
    }
    Ok(String::from_utf8_lossy(&text).trim().to_owned())
}

/// Runs a service command. Reserve the largest error text before the first read.
#[cfg(target_os = "linux")]
pub(crate) fn service_command(
    program: &Path,
    arguments: &[&str],
    cap: usize,
    budget: &mut Budget,
) -> Result<Vec<u8>, TimerError> {
    let reserve = budget
        .reads
        .reserve(ERROR_TEXT_BYTES as u64)
        .map_err(|error| TimerError::Unreadable {
            program: program.to_owned(),
            source:  error.into(),
        })?;
    let deadline = budget.deadline;
    let result = output_of(program, arguments, cap, &deadline, budget);
    let charge = if result.is_err() {
        ERROR_TEXT_BYTES as u64
    } else {
        0
    };
    budget.reads.settle(reserve, charge);
    result
}

/// Returns the first file with the program name in the search path.
pub(crate) fn find(folders: &OsStr, program: &'static str) -> Result<PathBuf, TimerError> {
    env::split_paths(folders)
        .map(|folder| folder.join(program))
        .find(|path| path.is_file())
        .ok_or(TimerError::ProgramMissing(program))
}
