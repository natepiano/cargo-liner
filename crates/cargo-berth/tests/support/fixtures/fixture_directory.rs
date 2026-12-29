//! Private fixture directories owned by each test.

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use tempfile::TempDir;

use super::fixture_cache;

/// Only the owner can read, write or enter a private fixture directory.
pub(super) const PRIVATE_MODE: u32 = 0o700;

/// Create a private directory under the test scratch root.
///
/// Nextest's scratch wrapper provides a private root. Direct tests use the cache's `private`
/// directory. Cached executables use hard links on the same filesystem and copies across
/// filesystems. The returned owner removes the directory on drop.
///
/// # Panics
/// Panics if the fixture parent or private directory cannot be resolved.
#[must_use]
pub fn fixture_tempdir(prefix: &str) -> TempDir {
    let parent = env::var_os("CARGO_BERTH_TEST_SCRATCH_ROOT").map_or_else(
        || fixture_cache::fixture_cache_root().join("private"),
        Into::into,
    );
    fs::create_dir_all(&parent).expect("private fixture parent should exist");
    tempfile::Builder::new()
        .prefix(prefix)
        .permissions(fs::Permissions::from_mode(PRIVATE_MODE))
        .tempdir_in(parent)
        .expect("private fixture directory should exist under its scratch parent")
}
