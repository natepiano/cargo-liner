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

/// The processor time, the memory and the bytes of one process with its ended children, or of all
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
    /// The bytes that the readers of the program counted, also those from a socket.
    pub(super) counted_read_bytes:  ByteCount,
}

impl ResourceUsage {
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
            counted_read_bytes:  self.counted_read_bytes.plus(other.counted_read_bytes),
        }
    }
}

/// The bytes that the system counted. Those that the program took from a socket are not in them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ByteCounts {
    #[serde(rename = "read_bytes")]
    pub(super) read:    ByteCount,
    #[serde(rename = "written_bytes")]
    pub(super) written: ByteCount,
}

/// A number of bytes, or the reason why it is not known. A sum with an incomplete part is
/// incomplete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum ByteCount {
    Complete { value: u64 },
    Incomplete { reason: MissingReason },
}

impl ByteCount {
    const fn plus(self, other: Self) -> Self {
        match (self, other) {
            (Self::Complete { value: first }, Self::Complete { value: second }) => Self::Complete {
                value: first.saturating_add(second),
            },
            (Self::Incomplete { reason }, _) | (_, Self::Incomplete { reason }) => {
                Self::Incomplete { reason }
            },
        }
    }
}

/// The sum of no parts.
impl Default for ByteCount {
    fn default() -> Self { Self::Complete { value: 0 } }
}

impl Display for ByteCount {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Complete { value } => value.fmt(formatter),
            Self::Incomplete { reason } => write!(formatter, "incomplete: {reason}"),
        }
    }
}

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

/// The sum of the counts in the file `path`. The process `pid` must have a line, because a child
/// that it started can have one when it has none.
pub(super) fn counted_reads(path: &Path, pid: u32) -> ByteCount {
    match fs::read_to_string(path) {
        Ok(text) => sum_of_lines(&text, pid),
        Err(error) if error.kind() == ErrorKind::NotFound => ByteCount::Incomplete {
            reason: MissingReason::NoCountLine,
        },
        Err(_) => ByteCount::Incomplete {
            reason: MissingReason::NotReadable,
        },
    }
}

fn sum_of_lines(text: &str, pid: u32) -> ByteCount {
    let lines: io::Result<Vec<(u32, u64)>> = text.lines().map(count_line).collect();
    lines.map_or(
        ByteCount::Incomplete {
            reason: MissingReason::NotReadable,
        },
        |lines| {
            if lines.iter().any(|(writer, _)| *writer == pid) {
                ByteCount::Complete {
                    value: lines.iter().map(|(_, count)| count).sum(),
                }
            } else {
                ByteCount::Incomplete {
                    reason: MissingReason::NoCountLine,
                }
            }
        },
    )
}

/// The process and the count of one line of `write_count`.
fn count_line(line: &str) -> io::Result<(u32, u64)> {
    line.split_once(' ')
        .and_then(|(pid, count)| Some((pid.parse().ok()?, count.parse().ok()?)))
        .ok_or_else(|| ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::ByteCount;
    use super::ByteCounts;
    use super::MissingReason;
    use super::ResourceUsage;

    const NO_LINE: ByteCount = ByteCount::Incomplete {
        reason: MissingReason::NoCountLine,
    };

    const fn complete(value: u64) -> ByteCount { ByteCount::Complete { value } }

    #[test]
    fn an_incomplete_part_makes_the_sum_incomplete() {
        let part = |counted_read_bytes| ResourceUsage {
            bytes: ByteCounts {
                read:    complete(2),
                written: complete(3),
            },
            counted_read_bytes,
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
            assert_eq!(sum.counted_read_bytes, counted, "{parts:?}");
            // The other counts stay complete.
            assert_eq!(sum.bytes.read, complete(4), "{parts:?}");
            assert_eq!(sum.bytes.written, complete(6), "{parts:?}");
        }
    }

    #[test]
    fn a_count_needs_the_line_of_its_own_process() {
        for (text, count) in [
            ("7 10\n", complete(10)),
            ("8 5\n7 10\n", complete(15)),
            ("8 5\n", NO_LINE),
            ("", NO_LINE),
            (
                "7 10\n8\n",
                ByteCount::Incomplete {
                    reason: MissingReason::NotReadable,
                },
            ),
        ] {
            assert_eq!(super::sum_of_lines(text, 7), count, "{text:?}");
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
