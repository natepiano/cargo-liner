//! Run `sccache --show-stats` and read its aligned fields.

mod stat_field_match;

use std::io;
use std::process::Command;
use std::process::Output;

pub use stat_field_match::SccacheStatFieldMatch;
pub use stat_field_match::split_aligned_stat;

/// The executable name also identifies the server in process scans.
pub const SCCACHE_BINARY: &str = "sccache";
const SCCACHE_STATS_ARG: &str = "--show-stats";

/// Run `sccache --show-stats`. This command can start a server.
///
/// # Errors
///
/// Return the I/O error if the command cannot run or return its output.
pub fn show_stats() -> io::Result<Output> {
    Command::new(SCCACHE_BINARY).arg(SCCACHE_STATS_ARG).output()
}
