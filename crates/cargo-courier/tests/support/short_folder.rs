//! The short folders for the sockets of the tests.

use std::env;
use std::io;

use tempfile::Builder;
use tempfile::TempDir;

const DEFAULT_PARENT: &str = "/tmp";
const FOLDER_PREFIX: &str = "courier-";
/// On Linux a seven-digit process ID leaves 45 bytes for `TMPDIR`.
/// The test needs 32 + 1 + 10 + 1 + 1 bytes, so the folder name can use only 10 bytes.
const RANDOM_CHARACTERS: usize = 2;
const SOCKET_DIR_VARIABLE: &str = "TEST_SOCKET_DIR";

/// Creates a folder in `TEST_SOCKET_DIR`. If the variable is absent or empty, it uses `/tmp`.
pub(crate) fn create() -> io::Result<TempDir> {
    let parent = env::var_os(SOCKET_DIR_VARIABLE)
        .filter(|path| !path.is_empty())
        .unwrap_or_else(|| DEFAULT_PARENT.into());
    Builder::new()
        .prefix(FOLDER_PREFIX)
        .rand_bytes(RANDOM_CHARACTERS)
        .tempdir_in(parent)
}
