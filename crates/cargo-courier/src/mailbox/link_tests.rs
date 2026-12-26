//! Scenarios of a link in the place of a folder or a file of a mailbox.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fmt::Debug;
use std::fs;
use std::os::unix;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Error;
use tempfile::TempDir;

use super::cleanup::CleanupStep;
use super::cleanup_tests;
use super::cleanup_tests::BODY;
use super::constants::DELIVERY_FOLDER;
use super::constants::LOCK_FILE;
use super::constants::LOG_FOLDER;
use super::constants::MAILBOXES_FOLDER;
use super::constants::PENDING_FOLDER;
use super::constants::RECEIPTS_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::constants::TEMPORARY_FOLDER;
use super::delivery_tests;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::durable;
use super::fixture;
use super::fixture::Fixture;
use super::log;
use super::pending;
use super::recovery_tests;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Timestamp;
use crate::transport::ReceiptCheck;

/// The name of what a link names, in its folder outside the state root.
const MOVED: &str = "moved";

/// Moves `path` out of the state root and leaves a link to it. It gives the new parent folder.
fn move_outside(path: &Path) -> TempDir {
    let outside = fixture::folder();
    let moved = outside.path().join(MOVED);
    fs::rename(path, &moved).unwrap();
    unix::fs::symlink(moved, path).unwrap();
    outside
}

/// Each file in `folder` and below it, with its bytes.
fn contents(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(contents(&path));
        } else {
            let bytes = fs::read(&path).unwrap();
            files.insert(path, bytes);
        }
    }
    files
}

/// Checks that `command` gives an error that names `path`, and that each file in `outside` stays as
/// it is.
fn assert_refused<T: Debug, E: Into<Error>>(
    path: &Path,
    outside: &TempDir,
    command: impl FnOnce() -> Result<T, E>,
) {
    let before = contents(outside.path());
    assert!(!before.is_empty());
    let error: Error = command().map_err(Into::into).unwrap_err();
    let text = format!("{error:#}");
    assert!(text.contains(path.to_str().unwrap()), "{text}");
    assert_eq!(contents(outside.path()), before);
}

/// Runs one call of the cleanup of `scene`.
fn clean(scene: &Scene, now: Timestamp) -> Result<CleanupStep, Error> {
    Ok(cleanup_tests::try_clean(
        scene,
        now,
        cleanup_tests::limit(scene),
    )?)
}

/// The time when a temporary file of the time `arrival` is old.
fn temporary_end(scene: &Scene) -> Timestamp {
    delivery_tests::arrival().plus(scene.settings.temporary_expiry)
}

#[test]
fn a_linked_temporary_folder_loses_no_file() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let mailbox = &scene.mailbox.folder;
    let folder = mailbox.join(TEMPORARY_FOLDER);
    let id = MessageId::new();
    // An old file of a stopped process, and a file with the name of the next message.
    cleanup_tests::write_abandoned(&scene, delivery_tests::arrival());
    let same_name = durable::temporary_path(mailbox, OsStr::new(&id.to_string()));
    fs::write(same_name, BODY).unwrap();
    let outside = move_outside(&folder);

    assert_refused(&folder, &outside, || clean(&scene, temporary_end(&scene)));
    assert_refused(&folder, &outside, || {
        pending::write_temporary(mailbox, id, b"other")
    });
}

#[test]
fn a_linked_receipt_folder_loses_no_receipt() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let start = delivery_tests::due();
    cleanup_tests::record(&scene, &[MessageId::new()], Priority::Routine, start);
    let folder = scene.mailbox.folder.join(RECEIPTS_FOLDER);
    let outside = move_outside(&folder);
    let end = cleanup_tests::end_of(&scene, start);
    assert_refused(&folder, &outside, || clean(&scene, end));
}

#[test]
fn a_linked_message_folder_loses_no_message() {
    let fixture = Fixture::new();
    let (scene, _) = recovery_tests::stopped(&fixture, &[]);
    let folder = scene.mailbox.folder.join(PENDING_FOLDER);
    let outside = move_outside(&folder);
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let now = delivery_tests::after(30);
    assert_refused(&folder, &outside, || {
        scene.check(&transport, scene.delivery(), now)
    });
}

#[test]
fn a_linked_claim_folder_loses_no_claim() {
    let fixture = Fixture::new();
    let (scene, _) = recovery_tests::stopped(&fixture, &[]);
    let now = delivery_tests::after(30);
    recovery_tests::complete_and_keep_claim(&scene, now);
    let folder = scene.mailbox.folder.join(DELIVERY_FOLDER);
    let outside = move_outside(&folder);
    assert_refused(&folder, &outside, || {
        recovery_tests::recover(&scene, now, 8)
    });
}

#[test]
fn a_link_with_the_name_of_a_temporary_file_is_not_followed() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let mailbox = &scene.mailbox.folder;
    let now = delivery_tests::due();
    let id = MessageId::new();

    let schedule = durable::temporary_path(mailbox, OsStr::new(SCHEDULE_FILE));
    fs::write(&schedule, BODY).unwrap();
    let outside = move_outside(&schedule);
    assert_refused(&schedule, &outside, || clean(&scene, now));

    let message = durable::temporary_path(mailbox, OsStr::new(&id.to_string()));
    fs::write(&message, BODY).unwrap();
    let outside = move_outside(&message);
    assert_refused(&message, &outside, || {
        pending::write_temporary(mailbox, id, b"other")
    });

    // The refused write removed the link, and a usual file at this name stops no write.
    fs::write(&schedule, BODY).unwrap();
    assert_eq!(clean(&scene, now).unwrap(), CleanupStep::Done);
    assert!(!schedule.exists());
    assert_eq!(clean(&scene, now).unwrap(), CleanupStep::Emptied);
}

#[test]
fn a_linked_lock_file_is_not_followed() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let lock = scene.mailbox.folder.join(LOCK_FILE);
    let outside = fixture::folder();
    let target = outside.path().join(MOVED);
    fs::remove_file(&lock).unwrap();
    unix::fs::symlink(&target, &lock).unwrap();
    assert!(clean(&scene, delivery_tests::due()).is_err());
    assert!(!target.exists());
}

#[test]
fn a_linked_mailbox_does_not_open_and_has_no_cleanup() {
    // The folder of the mailbox, and the folder of all mailboxes.
    let linked: [fn(&Scene) -> &Path; 2] = [
        |scene| scene.mailbox.folder.as_path(),
        |scene| scene.mailbox.folder.parent().unwrap(),
    ];
    for path_of in linked {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        cleanup_tests::write_abandoned(&scene, delivery_tests::arrival());
        let path = path_of(&scene);
        let outside = move_outside(path);
        assert_refused(path, &outside, || {
            fixture::open_at(fixture.root(), &scene.settings, &mut fixture::budget())
        });
        assert_refused(path, &outside, || clean(&scene, temporary_end(&scene)));
    }
}

#[test]
fn a_linked_log_folder_or_file_is_not_followed() {
    let current = format!("{LOG_FOLDER}/{}", log::file_name(0));
    for linked in [LOG_FOLDER, &current] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let folder = fixture.state_root().join(LOG_FOLDER);
        fs::create_dir(&folder).unwrap();
        let written = delivery_tests::arrival();
        for number in 0..2 {
            fixture::write_at(&folder.join(log::file_name(number)), written);
        }
        let outside = move_outside(&fixture.state_root().join(linked));
        let before = contents(outside.path());
        let now = written.plus(scene.settings.log.keep);
        // No result depends on the log, so the cleanup does its work.
        assert_eq!(clean(&scene, now).unwrap(), CleanupStep::Emptied);
        assert_eq!(contents(outside.path()), before, "{linked}");
    }
}

#[test]
fn a_linked_state_root_works() {
    let fixture = Fixture::new();
    let links = fixture::folder();
    let state_root = links.path().join(MOVED);
    unix::fs::symlink(fixture.state_root(), &state_root).unwrap();
    let scene = Scene::open(&state_root.join(MAILBOXES_FOLDER));
    cleanup_tests::write_abandoned(&scene, delivery_tests::arrival());
    let emptied = clean(&scene, temporary_end(&scene)).unwrap();
    assert_eq!(emptied, CleanupStep::Emptied);
    assert_eq!(scene.files(""), 1);
}
