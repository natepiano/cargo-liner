//! The folders of the tests.

use std::io;

use tempfile::TempDir;

/// Creates a folder in the system temporary directory.
pub(crate) fn temporary() -> io::Result<TempDir> { TempDir::new() }
