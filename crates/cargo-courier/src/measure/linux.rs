//! The counts and the memory of a process from the files of `/proc`.

use std::fs;
use std::fs::File;
use std::io;
use std::io::ErrorKind;
use std::path::Path;

use rustix::fs::Advice;

use super::constants::KIBIBYTE;
use super::constants::SELF_IO;
use super::constants::SELF_STATUS;
use super::constants::TMPFS_MAGIC;
use super::usage::ByteCount;
use super::usage::ByteCounts;
use super::usage::MissingReason;

/// The byte counts of this process before it starts a child. After the wait, the system adds those
/// of the child to them. The counts of an ended child itself are not readable.
pub(super) struct ByteCounter {
    first: io::Result<String>,
}

impl ByteCounter {
    pub(super) fn start() -> Self {
        Self {
            first: fs::read_to_string(SELF_IO),
        }
    }

    /// The bytes of the child, after the wait for its end. This process itself read only the text
    /// of `first` and wrote `own_written` bytes.
    pub(super) fn stop(self, own_written: usize) -> ByteCounts {
        let last = fs::read_to_string(SELF_IO);
        let (Ok(first), Ok(last)) = (self.first, last) else {
            return ByteCounts {
                read:    difference(None),
                written: difference(None),
            };
        };
        let count = |name, own: usize| {
            difference(
                field(&last, name)
                    .zip(field(&first, name))
                    .and_then(|(last, first)| last.checked_sub(first)?.checked_sub(own as u64)),
            )
        };
        ByteCounts {
            read:    count("rchar:", first.len()),
            written: count("wchar:", own_written),
        }
    }
}

/// The memory of a process that runs.
pub(super) struct LiveMemory {
    pub(super) resident: u64,
    /// The memory that the process adds to the machine. A page that several processes use counts
    /// in parts.
    pub(super) added:    u64,
    /// The pages in swap, which `added` does not have. They count in parts too.
    pub(super) swapped:  ByteCount,
}

impl LiveMemory {
    pub(super) fn of(pid: u32) -> io::Result<Self> {
        Self::from_rollup(&fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))?)
    }

    fn from_rollup(text: &str) -> io::Result<Self> {
        Ok(Self {
            resident: kibibytes(text, "Rss:")?,
            added:    kibibytes(text, "Pss:")?,
            swapped:  ByteCount::Complete {
                value: kibibytes(text, "SwapPss:")?,
            },
        })
    }
}

fn difference(value: Option<u64>) -> ByteCount {
    value.map_or(
        ByteCount::Incomplete {
            reason: MissingReason::NotReadable,
        },
        |value| ByteCount::Complete { value },
    )
}

/// The largest memory that this process had.
pub(super) fn own_peak() -> io::Result<u64> {
    kibibytes(&fs::read_to_string(SELF_STATUS)?, "VmHWM:")
}

/// Removes the pages of `path` from the file cache. No process can use the file at this time.
/// `ErrorKind::Unsupported` says that the file is only in memory.
pub(super) fn remove_from_cache(path: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    if rustix::fs::fstatfs(&file)?.f_type == TMPFS_MAGIC {
        return Err(ErrorKind::Unsupported.into());
    }
    // A page that the disk does not have stays in the cache.
    file.sync_all()?;
    rustix::fs::fadvise(&file, 0, None, Advice::DontNeed)?;
    Ok(())
}

/// The bytes of the line `name`, whose number is in KiB.
fn kibibytes(text: &str, name: &str) -> io::Result<u64> {
    field(text, name)
        .and_then(|number| number.checked_mul(KIBIBYTE))
        .ok_or_else(|| ErrorKind::InvalidData.into())
}

/// The number of the line that starts with `name`.
fn field(text: &str, name: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(name))?
        .split_ascii_whitespace()
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::ByteCount;
    use super::KIBIBYTE;
    use super::LiveMemory;

    /// The text of the system for a process with pages in swap.
    const ROLLUP: &str = "\
00400000-7ffc1a5e2000 ---p 00000000 00:00 0                              [rollup]
Rss:                1200 kB
Pss:                 340 kB
Pss_Dirty:           300 kB
Swap:                512 kB
SwapPss:             128 kB
Locked:                0 kB
";

    #[test]
    fn pages_in_swap_have_their_own_count() -> io::Result<()> {
        let memory = LiveMemory::from_rollup(ROLLUP)?;
        assert_eq!(memory.resident, 1_200 * KIBIBYTE);
        assert_eq!(memory.added, 340 * KIBIBYTE);
        assert_eq!(
            memory.swapped,
            ByteCount::Complete {
                value: 128 * KIBIBYTE,
            }
        );
        Ok(())
    }
}
