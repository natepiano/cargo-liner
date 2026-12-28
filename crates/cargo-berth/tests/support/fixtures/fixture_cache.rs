//! Cache ownership for test processes and nextest runs.

use std::env;
use std::fs;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::Child;
use std::process::Stdio;
use std::sync::OnceLock;

use crate::fixtures::FixtureCommand;
use crate::fixtures::fixture_directory::PRIVATE_MODE;

/// The fixture cache selected by the setup script or the test wrapper.
pub const FIXTURE_CACHE_ROOT_ENV: &str = "CARGO_BERTH_FIXTURE_ROOT";

/// A direct test keeps the cleanup pipe open for its entire lifetime.
struct ProcessFixtureCache {
    root:    PathBuf,
    cleanup: Child,
}

impl ProcessFixtureCache {
    fn create() -> Self {
        let mut directory = tempfile::Builder::new()
            .prefix("cargo-berth-templates-")
            .permissions(Permissions::from_mode(PRIVATE_MODE))
            .tempdir_in(env::temp_dir())
            .expect("the test process should have a private fixture cache");
        let root = directory
            .path()
            .canonicalize()
            .expect("the cache path should resolve");
        let cleanup = FixtureCommand::new("/bin/sh")
            .args([
                "-c",
                r#"while read -r line; do :; done
chmod -R u+rwX "$1"
exec rm -rf -- "$1""#,
                "fixture-cleanup",
            ])
            .arg(&root)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the fixture cleanup process should start");
        let cache = Self { root, cleanup };
        assert!(
            cache.cleanup.stdin.is_some(),
            "the cache needs a cleanup pipe"
        );
        directory.disable_cleanup(true);
        cache
    }
}

/// Return the supplied cache or the private cache of this test process.
///
/// # Panics
/// Panics if cache creation, path resolution or cleanup setup fails.
#[must_use]
pub fn fixture_cache_root() -> PathBuf {
    static CACHE: OnceLock<ProcessFixtureCache> = OnceLock::new();
    if let Some(root) = env::var_os(FIXTURE_CACHE_ROOT_ENV) {
        fs::create_dir_all(&root).expect("fixture cache root should exist");
        return fs::canonicalize(root).expect("fixture cache root should resolve");
    }
    CACHE.get_or_init(ProcessFixtureCache::create).root.clone()
}
