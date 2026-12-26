//! What one process or one run used.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::ErrorKind;
use std::io::Write;
use std::path::Path;
use std::process;
use std::time::Duration;

use serde::Deserialize;
use serde::Serialize;

use crate::bounded;
use crate::cli;
use crate::constants;
use crate::constants::PROGRAM;

/// Why a measurement is not complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum MissingReason {
    /// The system cannot give it.
    System,
    NotReadable,
    /// The process ended before it wrote its count.
    NoCountLine,
}

impl Display for MissingReason {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::System => "the system cannot give it",
            Self::NotReadable => "it was not readable",
            Self::NoCountLine => "the process wrote no count",
        })
    }
}

/// A number, or the reason why it is not known. A sum with an incomplete part is
/// incomplete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Count {
    Complete { value: u64 },
    Incomplete { reason: MissingReason },
}

impl Count {
    fn plus(self, other: Self) -> Self { self.combine(other, u64::saturating_add) }

    /// The larger number.
    fn largest(self, other: Self) -> Self { self.combine(other, u64::max) }

    /// The result of `operation`. It is incomplete when one of both is incomplete.
    fn combine(self, other: Self, operation: impl FnOnce(u64, u64) -> u64) -> Self {
        match (self, other) {
            (Self::Complete { value: first }, Self::Complete { value: second }) => Self::Complete {
                value: operation(first, second),
            },
            (Self::Incomplete { reason }, _) | (_, Self::Incomplete { reason }) => {
                Self::Incomplete { reason }
            },
        }
    }
}

/// The sum of no parts.
impl Default for Count {
    fn default() -> Self { Self::Complete { value: 0 } }
}

impl Display for Count {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Complete { value } => value.fmt(formatter),
            Self::Incomplete { reason } => write!(formatter, "incomplete: {reason}"),
        }
    }
}

/// The bytes that the system counted. Those that the program took from a socket are not in them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ByteCounts {
    #[serde(rename = "read_bytes")]
    pub(super) read:    Count,
    #[serde(rename = "written_bytes")]
    pub(super) written: Count,
}

impl ByteCounts {
    /// The larger number of each count.
    pub(super) fn largest(self, other: Self) -> Self {
        Self {
            read:    self.read.largest(other.read),
            written: self.written.largest(other.written),
        }
    }
}

/// The counts that the processes of one command wrote in one file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct OwnCounts {
    /// The bytes that the readers of the program counted, also those from a socket.
    #[serde(rename = "counted_read_bytes")]
    pub(super) read:              Count,
    /// The processes that the command started, without the command itself.
    pub(super) started_processes: Count,
}

impl OwnCounts {
    pub(super) const fn missing(reason: MissingReason) -> Self {
        Self {
            read:              Count::Incomplete { reason },
            started_processes: Count::Incomplete { reason },
        }
    }
}

/// The processor time, the memory and the counts of one process with its ended children, or of all
/// processes of a run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ResourceUsage {
    #[serde(rename = "user_cpu_microseconds", with = "super::microseconds")]
    pub(super) user_cpu:            Duration,
    #[serde(rename = "system_cpu_microseconds", with = "super::microseconds")]
    pub(super) system_cpu:          Duration,
    /// The largest peak of one process, also for a run.
    pub(super) peak_resident_bytes: u64,
    #[serde(flatten)]
    pub(super) bytes:               ByteCounts,
    #[serde(flatten)]
    pub(super) own_counts:          OwnCounts,
}

impl ResourceUsage {
    /// The time of the processor for the program and for the system.
    pub(super) const fn cpu(&self) -> Duration { self.user_cpu.saturating_add(self.system_cpu) }

    /// The usage of both together.
    pub(super) fn plus(self, other: &Self) -> Self {
        Self {
            user_cpu:            self.user_cpu.saturating_add(other.user_cpu),
            system_cpu:          self.system_cpu.saturating_add(other.system_cpu),
            peak_resident_bytes: self.peak_resident_bytes.max(other.peak_resident_bytes),
            bytes:               ByteCounts {
                read:    self.bytes.read.plus(other.bytes.read),
                written: self.bytes.written.plus(other.bytes.written),
            },
            own_counts:          OwnCounts {
                read:              self.own_counts.read.plus(other.own_counts.read),
                started_processes: self
                    .own_counts
                    .started_processes
                    .plus(other.own_counts.started_processes),
            },
        }
    }
}

/// Adds the count of this process to the file that `measure` gave it. A command that `measure` did
/// not start has no such file and does nothing. An error does not change the result of the command.
pub(crate) fn write_count() {
    let Some(path) = constants::measure_file() else {
        return;
    };
    let line = format!("{} {}\n", process::id(), bounded::counted_reads());
    // One write for each line, because a child of the command can use the same file.
    let result = OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()));
    if let Err(error) = result {
        cli::print_error(format_args!(
            "{PROGRAM}: write the count of the read bytes: {error}"
        ));
    }
}

/// The counts in the file `path`, where each process has one line. The process `pid` must have a
/// line, because a child that it started can have one when it has none.
pub(super) fn own_counts(path: &Path, pid: u32) -> OwnCounts {
    match fs::read_to_string(path) {
        Ok(text) => counts_of_lines(&text, pid),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            OwnCounts::missing(MissingReason::NoCountLine)
        },
        Err(_) => OwnCounts::missing(MissingReason::NotReadable),
    }
}

fn counts_of_lines(text: &str, pid: u32) -> OwnCounts {
    let lines: io::Result<Vec<(u32, u64)>> = text.lines().map(count_line).collect();
    let Ok(lines) = lines else {
        return OwnCounts::missing(MissingReason::NotReadable);
    };
    let started = lines.iter().filter(|(writer, _)| *writer != pid).count();
    if started == lines.len() {
        return OwnCounts::missing(MissingReason::NoCountLine);
    }
    OwnCounts {
        read:              Count::Complete {
            value: lines.iter().map(|(_, count)| count).sum(),
        },
        started_processes: Count::Complete {
            value: started as u64,
        },
    }
}

/// The process and the count of one line of `write_count`.
fn count_line(line: &str) -> io::Result<(u32, u64)> {
    line.split_once(' ')
        .and_then(|(pid, count)| Some((pid.parse().ok()?, count.parse().ok()?)))
        .ok_or_else(|| ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::ByteCounts;
    use super::Count;
    use super::MissingReason;
    use super::OwnCounts;
    use super::ResourceUsage;

    const NO_LINE: Count = Count::Incomplete {
        reason: MissingReason::NoCountLine,
    };

    const fn complete(value: u64) -> Count { Count::Complete { value } }

    #[test]
    fn an_incomplete_part_makes_the_sum_incomplete() {
        let part = |read| ResourceUsage {
            bytes: ByteCounts {
                read:    complete(2),
                written: complete(3),
            },
            own_counts: OwnCounts {
                read,
                started_processes: complete(1),
            },
            ..ResourceUsage::default()
        };
        for (parts, counted) in [
            ([complete(1), complete(4)], complete(5)),
            ([NO_LINE, complete(4)], NO_LINE),
            ([complete(1), NO_LINE], NO_LINE),
        ] {
            let sum = parts
                .into_iter()
                .map(part)
                .fold(ResourceUsage::default(), |sum, usage| sum.plus(&usage));
            assert_eq!(sum.own_counts.read, counted, "{parts:?}");
            // The other counts stay complete.
            assert_eq!(sum.bytes.read, complete(4), "{parts:?}");
            assert_eq!(sum.bytes.written, complete(6), "{parts:?}");
            assert_eq!(sum.own_counts.started_processes, complete(2), "{parts:?}");
        }
    }

    #[test]
    fn the_counts_need_the_line_of_the_command() {
        let counts = |read, started_processes| OwnCounts {
            read:              complete(read),
            started_processes: complete(started_processes),
        };
        for (text, expected) in [
            ("7 10\n", counts(10, 0)),
            ("8 5\n7 10\n9 0\n", counts(15, 2)),
            ("8 5\n", OwnCounts::missing(MissingReason::NoCountLine)),
            ("", OwnCounts::missing(MissingReason::NoCountLine)),
            ("7 10\n8\n", OwnCounts::missing(MissingReason::NotReadable)),
        ] {
            assert_eq!(super::counts_of_lines(text, 7), expected, "{text:?}");
        }
    }

    #[test]
    fn the_peak_of_a_sum_is_the_largest_one() {
        let sum = [3, 9, 5]
            .map(|peak_resident_bytes| ResourceUsage {
                peak_resident_bytes,
                ..ResourceUsage::default()
            })
            .iter()
            .fold(ResourceUsage::default(), ResourceUsage::plus);
        assert_eq!(sum.peak_resident_bytes, 9);
    }
}
