//! The helper process of one measured command.
//!
//! The system gives the processor time and the peak memory of all ended children together, so each
//! command needs a parent of its own. On Linux, the peak of a child includes the memory of its
//! parent at the start, so the helper stays small and does no other work before that start.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::iter;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitCode;
use std::process::ExitStatus;
use std::time::Duration;

use nix::sys::resource;
use nix::sys::resource::UsageWho;
use nix::sys::time::TimeVal;
use nix::sys::time::TimeValLike;
use rustix::time;
use rustix::time::ClockId;
use serde::Deserialize;
use serde::Serialize;

use super::constants::COMMAND_MARK;
use super::constants::PEAK_UNIT;
use super::constants::SIGNAL_STATUS_BASE;
#[cfg(all(debug_assertions, not(test)))]
use super::peers;
use super::platform;
use super::platform::ByteCounter;
use super::usage;
use super::usage::MissingReason;
use super::usage::OwnCounts;
use super::usage::ResourceUsage;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::constants::FAILURE_STATUS;
use crate::constants::MEASURE_FILE;

/// What the helper writes about its child.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ChildRecord {
    /// The time of `now` before the start of the child.
    #[serde(rename = "started_microseconds", with = "super::microseconds")]
    pub(super) started:           Duration,
    #[serde(rename = "ended_microseconds", with = "super::microseconds")]
    pub(super) ended:             Duration,
    /// The exit code or the signal, as the standard library shows it.
    pub(super) status:            String,
    /// The peak memory of the helper before the start of the child. On Linux, the peak of the
    /// child includes it, but the two counts of the system can differ by some pages.
    pub(super) helper_peak_bytes: u64,
    #[serde(flatten)]
    pub(super) usage:             ResourceUsage,
}

impl ChildRecord {
    /// The time from the start of the child to its end.
    pub(super) const fn elapsed(&self) -> Duration { self.ended.saturating_sub(self.started) }
}

/// The words after the first word of the helper: `<record> -- <program> <words>`.
struct MeasuredCommand {
    /// The file that gets the `ChildRecord`.
    record:  PathBuf,
    program: OsString,
    words:   Vec<OsString>,
}

impl MeasuredCommand {
    fn take(arguments: &mut Arguments) -> Result<Self, ArgumentError> {
        let record = arguments
            .take_word()
            .ok_or(ArgumentError::MissingWord("record"))?;
        let mark = arguments
            .take_word()
            .ok_or(ArgumentError::MissingWord("mark before the program"))?;
        if mark != COMMAND_MARK {
            return Err(ArgumentError::UnexpectedWord(
                mark.to_string_lossy().into_owned(),
            ));
        }
        Ok(Self {
            record:  record.into(),
            program: arguments
                .take_word()
                .ok_or(ArgumentError::MissingWord("program"))?,
            words:   iter::from_fn(|| arguments.take_word()).collect(),
        })
    }

    /// Runs the command to its end and writes its record. The command has the input and the output
    /// of this process.
    fn run(&self) -> io::Result<ExitStatus> {
        let count_file = self.record.with_extension("count");
        let mut command = Command::new(&self.program);
        command.args(&self.words).env(MEASURE_FILE, &count_file);
        #[cfg(all(debug_assertions, not(test)))]
        if peers::testing() {
            command.env("COURIER_TEST_CLOCK", "still-no-flush");
        }
        // The counter starts after this read, because it would count the bytes of the read.
        let helper_peak_bytes = platform::own_peak()?;
        let counter = ByteCounter::start();
        let started = now();
        let mut child = command.spawn()?;
        let pid = child.id();
        let pid_text = pid.to_string();
        let written = fs::write(pid_file(&self.record), &pid_text);
        // The child must end before an error of this process ends it.
        let status = child.wait()?;
        let ended = now();
        written?;

        let bytes = counter.stop(pid_text.len());
        let children = resource::getrusage(UsageWho::RUSAGE_CHILDREN)?;
        let peak = u64::try_from(children.max_rss()).map_err(io::Error::other)?;
        let own_counts = if status.code().is_some() {
            usage::own_counts(&count_file, pid)
        } else {
            OwnCounts::missing(MissingReason::NoCountLine)
        };
        let record = ChildRecord {
            started,
            ended,
            status: status.to_string(),
            helper_peak_bytes,
            usage: ResourceUsage {
                user_cpu: processor_time(children.user_time())?,
                system_cpu: processor_time(children.system_time())?,
                peak_resident_bytes: peak.saturating_mul(PEAK_UNIT),
                bytes,
                own_counts,
            },
        };
        fs::write(&self.record, serde_json::to_vec(&record)?)?;
        Ok(status)
    }
}

/// Runs the command of `arguments` and gives its exit code.
pub(super) fn run(mut arguments: Arguments) -> ExitCode {
    let command = match MeasuredCommand::take(&mut arguments) {
        Ok(command) => command,
        Err(error) => return arguments.usage_error(error),
    };
    match command.run() {
        Ok(status) => ExitCode::from(exit_code(status)),
        Err(error) => arguments.failure(format_args!(
            "measure `{}`: {error}",
            command.program.display()
        )),
    }
}

/// The exit code of the child. A signal gives the code that a shell gives for it.
fn exit_code(status: ExitStatus) -> u8 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| signal + SIGNAL_STATUS_BASE))
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(FAILURE_STATUS)
}

/// The file with the process ID of the child whose record is `record`.
pub(super) fn pid_file(record: &Path) -> PathBuf { record.with_extension("pid") }

/// The time since a fixed moment. All processes of the machine use the same moment.
pub(super) fn now() -> Duration {
    time::clock_gettime(ClockId::Monotonic)
        .try_into()
        .unwrap_or(Duration::MAX)
}

fn processor_time(time: TimeVal) -> io::Result<Duration> {
    u64::try_from(time.num_microseconds())
        .map(Duration::from_micros)
        .map_err(io::Error::other)
}
