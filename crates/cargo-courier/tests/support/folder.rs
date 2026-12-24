//! The folders of the tests.

use std::io;

use tempfile::TempDir;

/// A temporary folder in memory, where the system has one. A change of a folder on the disk waits
/// while another program flushes that disk.
pub(crate) fn in_memory() -> io::Result<TempDir> {
    TempDir::new_in("/dev/shm").or_else(|_| TempDir::new())
}
