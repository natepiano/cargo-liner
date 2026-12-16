#![cfg(target_os = "linux")]

//! Regression tests for cleanup of the tmpfs fixture cache.

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::fs::symlink;
use std::path::Path;

use cargo_berth_test_support::CommandDeadlineExt as _;
use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_tempdir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn fixture_cache_cleanup_keeps_another_live_target() -> TestResult {
    let root = fixture_tempdir("fixture-cache-");
    let owner = root.path().join("owner");
    let target = root.path().join("other-target");
    fs::create_dir(&target)?;
    let other = owner.join(target_identity(&target)?);
    let other_key = other.join(format!("build-{}", "a".repeat(64)));
    fs::create_dir_all(&other_key)?;
    fs::write(
        other.join("target-path"),
        target.as_os_str().as_encoded_bytes(),
    )?;

    prune_caches(&owner, &owner.join("1-1"), &owner.join("1-1/current"))?;

    assert!(other_key.is_dir());
    Ok(())
}

#[test]
fn fixture_cache_cleanup_removes_a_deleted_targets_cache() -> TestResult {
    let root = fixture_tempdir("fixture-cache-");
    let owner = root.path().join("owner");
    let target = root.path().join("deleted-target");
    fs::create_dir(&target)?;
    let deleted = owner.join(target_identity(&target)?);
    fs::create_dir_all(&deleted)?;
    fs::write(
        deleted.join("target-path"),
        target.as_os_str().as_encoded_bytes(),
    )?;
    fs::remove_dir(&target)?;

    prune_caches(&owner, &owner.join("1-1"), &owner.join("1-1/current"))?;

    assert!(!deleted.exists());
    Ok(())
}

#[test]
fn fixture_cache_cleanup_keeps_a_locked_cache_for_a_deleted_target() -> TestResult {
    let root = fixture_tempdir("fixture-cache-");
    let owner = root.path().join("owner");
    let target = root.path().join("deleted-target");
    fs::create_dir(&target)?;
    let deleted = owner.join(target_identity(&target)?);
    let generation = deleted.join(format!("build-{}", "a".repeat(64)));
    fs::create_dir_all(&generation)?;
    fs::write(
        deleted.join("target-path"),
        target.as_os_str().as_encoded_bytes(),
    )?;
    fs::remove_dir(&target)?;

    let lock = fs::File::open(&deleted)?;
    lock.try_lock_shared()?;
    let own = owner.join("1-1");
    let current = own.join("current");
    prune_caches(&owner, &own, &current)?;
    assert!(generation.is_dir());

    drop(lock);
    prune_caches(&owner, &own, &current)?;
    assert!(!deleted.exists());
    Ok(())
}

#[test]
fn fixture_cache_cleanup_removes_the_cache_for_a_replaced_target() -> TestResult {
    let root = fixture_tempdir("fixture-cache-");
    let owner = root.path().join("owner");
    let target = root.path().join("target");
    let replacement = root.path().join("replacement");
    fs::create_dir(&target)?;
    fs::create_dir(&replacement)?;
    let old = owner.join(target_identity(&target)?);
    fs::create_dir_all(&old)?;
    fs::write(
        old.join("target-path"),
        target.as_os_str().as_encoded_bytes(),
    )?;
    fs::remove_dir(&target)?;
    fs::rename(replacement, &target)?;

    prune_caches(&owner, &owner.join("1-1"), &owner.join("1-1/current"))?;

    assert!(!old.exists());
    assert!(target.is_dir());
    Ok(())
}

#[test]
fn fixture_cache_cleanup_removes_only_old_keys_in_its_own_cache() -> TestResult {
    let root = fixture_tempdir("fixture-cache-");
    let own = root.path().join("1-1");
    let current = own.join(format!("build-{}", "a".repeat(64)));
    let old = own.join(format!("build-{}", "b".repeat(64)));
    fs::create_dir_all(&current)?;
    fs::create_dir_all(&old)?;

    prune_caches(root.path(), &own, &current)?;

    assert!(current.is_dir());
    assert!(!old.exists());
    Ok(())
}

#[test]
fn fixture_cache_cleanup_does_not_follow_symlinks() -> TestResult {
    let root = fixture_tempdir("fixture-cache-");
    let owner = root.path().join("owner");
    let own = owner.join("1-1");
    let linked_key = own.join(format!("build-{}", "a".repeat(64)));
    let outside = root.path().join("outside");
    let missing = root.path().join("missing");
    fs::create_dir_all(&own)?;
    fs::create_dir(&outside)?;
    fs::write(
        outside.join("target-path"),
        missing.as_os_str().as_encoded_bytes(),
    )?;
    symlink(&outside, owner.join("1-2"))?;
    symlink(&outside, &linked_key)?;

    let linked_record = owner.join("1-3");
    fs::create_dir(&linked_record)?;
    symlink(
        outside.join("target-path"),
        linked_record.join("target-path"),
    )?;
    let linked_target = root.path().join("target-link");
    symlink(&outside, &linked_target)?;
    let uncertain = owner.join("1-4");
    fs::create_dir(&uncertain)?;
    fs::write(
        uncertain.join("target-path"),
        linked_target.join("missing").as_os_str().as_encoded_bytes(),
    )?;

    let old = own.join(format!("build-{}", "b".repeat(64)));
    fs::create_dir(&old)?;
    symlink(&outside, old.join("link"))?;

    prune_caches(&owner, &own, &own.join("current"))?;

    assert!(fs::symlink_metadata(owner.join("1-2"))?.is_symlink());
    assert!(fs::symlink_metadata(linked_key)?.is_symlink());
    assert!(fs::symlink_metadata(linked_record.join("target-path"))?.is_symlink());
    assert!(uncertain.is_dir());
    assert!(!old.exists());
    assert!(outside.join("target-path").is_file());
    Ok(())
}

fn target_identity(target: &Path) -> std::io::Result<String> {
    let metadata = fs::metadata(target)?;
    Ok(format!("{}-{}", metadata.dev(), metadata.ino()))
}

fn prune_caches(owner: &Path, own_cache: &Path, current_key: &Path) -> TestResult {
    let helper = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cargo-berth-test-support/src/fixture-storage.sh");
    let output = FixtureCommand::new("sh")
        .args([
            "-ec",
            ". \"$1\"; fixture_prune_memory_caches \"$2\" \"$3\" \"$4\"",
            "fixture-storage",
        ])
        .args([helper.as_path(), owner, own_cache, current_key])
        .bounded_output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
