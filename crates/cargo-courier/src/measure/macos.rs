//! The memory of a process from `libproc`. The system gives no byte counts.

use std::io;
use std::io::ErrorKind;
use std::path::Path;

use libproc::pid_rusage;
use libproc::pid_rusage::RUsageInfoV0;
use nix::sys::resource;
use nix::sys::resource::UsageWho;

use super::usage::ByteCount;
use super::usage::ByteCounts;
use super::usage::MissingReason;

/// The byte counts of a child, which this system does not give.
pub(super) struct ByteCounter {
    counts: ByteCounts,
}

impl ByteCounter {
    pub(super) const fn start() -> Self {
        let count = ByteCount::Incomplete {
            reason: MissingReason::System,
        };
        Self {
            counts: ByteCounts {
                read:    count,
                written: count,
            },
        }
    }

    pub(super) const fn stop(self, _: usize) -> ByteCounts { self.counts }
}

/// The memory of a process that runs.
pub(super) struct LiveMemory {
    pub(super) resident: u64,
    /// The memory that the process adds to the machine, which is its physical footprint. It has
    /// the compressed pages and the pages in swap.
    pub(super) added:    u64,
    /// The pages in swap, which this system does not give apart from `added`.
    pub(super) swapped:  ByteCount,
}

impl LiveMemory {
    pub(super) fn of(pid: u32) -> io::Result<Self> {
        let pid = i32::try_from(pid).map_err(io::Error::other)?;
        let usage: RUsageInfoV0 = pid_rusage::pidrusage(pid).map_err(io::Error::other)?;
        Ok(Self {
            resident: usage.ri_resident_size,
            added:    usage.ri_phys_footprint,
            swapped:  ByteCount::Incomplete {
                reason: MissingReason::System,
            },
        })
    }
}

/// The largest memory that this process had.
pub(super) fn own_peak() -> io::Result<u64> {
    let peak = resource::getrusage(UsageWho::RUSAGE_SELF)?.max_rss();
    u64::try_from(peak).map_err(io::Error::other)
}

/// This system has no call that removes the pages of one file from the file cache.
pub(super) fn remove_from_cache(_: &Path) -> io::Result<()> { Err(ErrorKind::Unsupported.into()) }
