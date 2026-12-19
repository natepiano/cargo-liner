//! Use the recorded searches when the host has no ripgrep.

use std::env;
use std::ffi::OsString;
use std::path::Path;

pub(super) fn path() -> Result<OsString, env::JoinPathsError> {
    let path = env::var_os("PATH").unwrap_or_default();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/search");
    env::join_paths(env::split_paths(&path).chain([fixtures]))
}
