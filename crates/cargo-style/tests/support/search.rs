//! Put the recorded searches before the ripgrep of the host, so a search without a record fails on
//! each host.

use std::env;
use std::ffi::OsString;
use std::iter;
use std::path::Path;

pub(super) fn path() -> Result<OsString, env::JoinPathsError> {
    let path = env::var_os("PATH").unwrap_or_default();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/search");
    env::join_paths(iter::once(fixtures).chain(env::split_paths(&path)))
}
