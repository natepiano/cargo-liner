//! Scratch repositories, journal files, and journal events shared by the unit tests.

use std::fs;
use std::path::Path;

use cargo_berth_test_support::CommandDeadlineExt as _;
use tempfile::TempDir;
use tempfile::tempdir;

use super::journal::JournalEvent;
use super::journal::JournalOperation;
use crate::git;
use crate::ids::EventId;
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

/// Publish a copy of the journal as a new file at the same path, as a compaction does.
pub(crate) fn replace_journal(journal: &Path) {
    let replacement = journal.with_extension("replacement");
    fs::copy(journal, &replacement).expect("journal should copy");
    fs::rename(&replacement, journal).expect("journal should be replaced");
}

/// Copy `event` `count` times, and give each copy its own `EventId`.
pub(super) fn copies_with_new_event_ids(event: &JournalEvent, count: usize) -> Vec<JournalEvent> {
    (0..count)
        .map(|_| {
            let mut copy = event.clone();
            copy.event_id = EventId::new();
            copy
        })
        .collect()
}

/// The first `JournalOperation::Bypass` record of `events`.
pub(super) fn first_bypass(events: &[JournalEvent]) -> &JournalEvent {
    events
        .iter()
        .find(|event| matches!(event.operation, JournalOperation::Bypass { .. }))
        .expect("the events should hold a bypass record")
}

/// The first `JournalOperation::EvidenceRevalidated` record of `events`.
pub(super) fn first_evidence_revalidation(events: &[JournalEvent]) -> &JournalEvent {
    events
        .iter()
        .find(|event| {
            matches!(
                event.operation,
                JournalOperation::EvidenceRevalidated { .. }
            )
        })
        .expect("the events should hold an evidence revalidation")
}
