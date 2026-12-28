//! Build and copy Git seeds for unit and integration tests.

use std::env;
use std::fmt::Debug;
use std::fs;
use std::fs::File;
use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;
use std::path::Path;
use std::path::PathBuf;

use tempfile::TempDir;

use super::constants::REPOSITORY_DIRECTORY_NAME;
use crate::fixtures::DirectorySnapshot;
use crate::fixtures::fixture_cache_root;
use crate::fixtures::fixture_tempdir;

/// The lock that gives one process ownership of a fixture build.
const BUILD_LOCK_FILE_NAME: &str = "build.lock";
/// The marker published only after every fixture directory is complete.
const COMPLETE_FILE_NAME: &str = "complete";

/// Use both executables to locate immutable fixtures in the cache.
pub(in super::super) fn fixture_build_directory(
    executable: &str,
    category: &str,
    name: &str,
) -> PathBuf {
    let mut identity = DefaultHasher::new();
    name.hash(&mut identity);
    for binary in [
        env::current_exe().expect("test binary should resolve"),
        PathBuf::from(executable),
    ] {
        let metadata = fs::metadata(binary).expect("fixture executable should exist");
        metadata.len().hash(&mut identity);
        metadata
            .modified()
            .expect("executable modification should read")
            .hash(&mut identity);
    }
    let builds = fixture_cache_root()
        .join(category)
        .join(format!("{:016x}", identity.finish()));
    fs::create_dir_all(&builds).expect("fixture build directory should exist");
    fs::canonicalize(builds).expect("fixture build directory should resolve")
}

/// Publish one complete fixture, rebuilding any directories an interrupted build left.
pub(in super::super) fn prepare_fixture_build(
    builds: &Path,
    directories: &[&Path],
    build: impl FnOnce(),
) {
    let lock =
        File::create(builds.join(BUILD_LOCK_FILE_NAME)).expect("fixture build lock should open");
    lock.lock().expect("one fixture builder should run");
    let ready = builds.join(COMPLETE_FILE_NAME);
    if !ready.is_file() {
        for directory in directories {
            if directory.exists() {
                fs::remove_dir_all(directory).expect("incomplete fixture should remove");
            }
            fs::create_dir(directory).expect("fixture directory should exist");
        }
        build();
        File::create(ready).expect("fixture completion should record");
    }
}

/// Copy a plain Git seed without repeating its setup commands in each test process.
///
/// The build owner publishes the immutable seed under the running binary's fixture
/// cache. Each copy gets private working files, index and refs. Seeds with berth
/// identities or journal records use `RepositoryTemplate` instead.
///
/// # Panics
/// Panics when building, locking, reading or copying the seed fails.
pub fn copy_git_repository_seed<E: Debug>(
    name: &str,
    build: impl FnOnce(&Path) -> Result<(), E>,
) -> TempDir {
    let binary = env::current_exe().expect("test executable should resolve");
    let executable = binary.to_str().expect("test executable should be UTF-8");
    let builds = fixture_build_directory(executable, "plain-git", name);
    let source = builds.join(REPOSITORY_DIRECTORY_NAME);
    prepare_fixture_build(&builds, &[&source], || {
        build(&source).expect("plain Git seed should build");
    });
    let repository = fixture_tempdir("git-seed-");
    let destination = fs::canonicalize(repository.path()).expect("seed destination should resolve");
    let mut snapshot = DirectorySnapshot::capture(&source);
    drop(snapshot.replace_text(&source.to_string_lossy(), &destination.to_string_lossy()));
    snapshot.restore(&destination);
    repository
}
