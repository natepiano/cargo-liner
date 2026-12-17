//! Scratch repositories shared by the unit tests of this module's submodules.

use std::path::Path;

use cargo_berth_test_support::CommandDeadlineExt as _;
use tempfile::TempDir;
use tempfile::tempdir;

use crate::git;
use crate::ids::GitObjectId;

/// Initialize an empty git repository in a temporary directory.
pub(super) fn scratch_repository() -> TempDir {
    let repository = tempdir().expect("temporary repository should exist");
    let git_init = cargo_berth_test_support::fixture_git_command()
        .args(["init", "--quiet"])
        .current_dir(repository.path())
        .bounded_status()
        .expect("git should initialize a scratch repository");
    assert!(git_init.success());
    repository
}

/// Give a claim a commit that the repository can retain.
pub(super) fn claim_base(root: &Path) -> GitObjectId {
    if git::head_object_id(root).is_err() {
        let commit = cargo_berth_test_support::fixture_git_command()
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "claim base",
            ])
            .current_dir(root)
            .bounded_output()
            .expect("create the claim base");
        assert!(commit.status.success(), "{commit:?}");
    }
    git::head_object_id(root).expect("read the claim base")
}
