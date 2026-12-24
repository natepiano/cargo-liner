//! Scenarios of a stop inside a change, and of its repair.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::MailboxError;
use super::claim::ClaimError;
use super::claim::NextAttempt;
use super::claim::StoredClaim;
use super::constants::DELIVERY_FOLDER;
use super::constants::PENDING_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::delivery::Delivered;
use super::delivery_tests;
use super::delivery_tests::QUIET;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::index::EntryState;
use super::receipts::ReceiptResult;
use super::recovery;
use super::recovery::RecoveryStep;
use super::schedule::NoticeCondition;
use super::settlement::Terms;
use crate::identity::Priority;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::SubmitResult;

/// The file that shows that the text went to the recipient.
const WRITTEN_FILE: &str = "written";

fn recover(scene: &Scene, now: Timestamp, limit: usize) -> Result<RecoveryStep, MailboxError> {
    let terms = Terms {
        settings: &scene.settings,
        now,
        quiet: QUIET,
    };
    recovery::recover(&scene.mailbox, terms, limit, &mut fixture::budget())
}

fn change_file(path: &Path, change: impl FnOnce(&mut Value)) {
    let mut value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    change(&mut value);
    fs::write(path, value.to_string()).unwrap();
}

/// The file of the one claim.
fn claim_file(scene: &Scene) -> PathBuf {
    let folder = scene.mailbox.folder.join(DELIVERY_FOLDER);
    folder.join(format!("{}.json", scene.delivery()))
}

/// Gives a claim a state that has no submission.
fn set_state(claim: &mut Value, state: &str) {
    claim["state"] = json!(state);
    claim["checks_done"] = json!(0);
    for field in ["text_checksum", "route", "submitted_at", "remaining"] {
        claim[field] = Value::Null;
    }
}

/// Makes the last commit of `change` stop between the index and the schedule.
fn stop_before_schedule(scene: &Scene, change: impl FnOnce()) {
    let path = scene.mailbox.folder.join(SCHEDULE_FILE);
    let before = fs::read(&path).unwrap();
    change();
    fs::write(path, before).unwrap();
}

/// Completes the one delivery and leaves its claim, as a process does that stops before the last
/// step.
fn complete_and_keep_claim(scene: &Scene, now: Timestamp) {
    let path = claim_file(scene);
    let before = fs::read(&path).unwrap();
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let checked = scene.check(&transport, scene.delivery(), now).unwrap();
    assert!(matches!(checked, Delivered::Confirmed), "{checked:?}");
    fs::write(&path, before).unwrap();
    change_file(&path, |claim| set_state(claim, "confirmed"));
}

/// Makes each reservation and each claim the work of a process that stopped.
fn stop_writers(scene: &Scene) {
    let stopped = json!(delivery_tests::other_start());
    let folder = &scene.mailbox.folder;
    change_file(&folder.join(SCHEDULE_FILE), |schedule| {
        for reservation in schedule["reservations"].as_array_mut().unwrap() {
            reservation["writer"]["start"] = stopped.clone();
        }
    });
    for claim in fs::read_dir(folder.join(DELIVERY_FOLDER)).unwrap() {
        change_file(&claim.unwrap().path(), |claim| {
            claim["owner"]["start"] = stopped.clone();
        });
    }
}

/// The end of a message after a stop.
#[derive(Debug, PartialEq, Eq)]
enum Ending {
    /// The stop was before the message had its final file.
    NeverStored,
    Confirmed,
    /// The recipient has no text, and no process can know that.
    Uncertain,
}

/// Continues what a stopped process left. A check finds proof only for a text that went out. It
/// gives the end and the number of texts that go to the recipient.
fn finish(scene: &Scene, message: &StoredMessage, written: usize) -> (Ending, usize) {
    let submitting = matches!(scene.claims().first(), Some(StoredClaim::Submitting(_)));
    let proof = if submitting && written == 0 {
        ReceiptCheck::NotFound
    } else {
        ReceiptCheck::Confirmed
    };
    let transport = ScriptedTransport::with(&[], &[proof]);
    // The time is after each retry delay and each receipt deadline.
    let now = delivery_tests::due().plus(Duration::from_hours(1));
    let mut calls = 0;
    while recover(scene, now, 1).unwrap() == RecoveryStep::More {
        calls += 1;
        assert!(calls < 8);
    }
    let result = match scene.claims().first() {
        None if scene.receipt(message.id).is_some() => return (Ending::Confirmed, 0),
        None if scene.state().1.entries.is_empty() => return (Ending::NeverStored, 0),
        None => scene.deliver(&transport, &delivery_tests::select(&[message]), now),
        Some(StoredClaim::Rejected(claim)) => scene.retry(&transport, claim.facts.delivery, now),
        Some(claim) => scene.check(&transport, claim.facts().delivery, now),
    };
    let ending = match result {
        Ok(Delivered::Confirmed) => Ending::Confirmed,
        Ok(Delivered::Uncertain) => Ending::Uncertain,
        result => panic!("{result:?}"),
    };
    (ending, transport.count())
}

/// Stops one delivery at each of its flushes, from the reservation to the end.
fn stop_at_each_flush(submits: &[SubmitResult]) -> u32 {
    let fixture = Fixture::new();
    let copies = fixture::folder();
    let scene = Scene::open(fixture.root());
    let message = fixture::message("body");
    let written = fixture.root().join(WRITTEN_FILE);
    let write = || fs::write(&written, "").unwrap();
    let transport = ScriptedTransport {
        on_write: &write,
        ..ScriptedTransport::with(submits, &[ReceiptCheck::Confirmed])
    };
    let mode = FlushMode::Copied {
        state:  fixture.root().to_owned(),
        copies: copies.path().to_owned(),
    };
    let due = delivery_tests::due();
    let ((), flushes) = fixture::with_flushes(mode, || {
        scene.add(&message, delivery_tests::arrival());
        let selection = delivery_tests::select(&[&message]);
        let mut delivered = scene.deliver(&transport, &selection, due).unwrap();
        while matches!(delivered, Delivered::Rejected)
            && let NextAttempt::At(retry_at) = scene.next_attempt()
        {
            delivered = scene.retry(&transport, scene.delivery(), retry_at).unwrap();
        }
        assert!(matches!(delivered, Delivered::Confirmed), "{delivered:?}");
    });
    scene.assert_delivered(&[message.id]);

    let mut receipt_before_deletion = 0;
    let mut uncertain = 0;
    for flush in 1..=flushes {
        let copy = Scene::open(&copies.path().join(flush.to_string()));
        let written = usize::from(
            copies
                .path()
                .join(format!("{flush}/{WRITTEN_FILE}"))
                .exists(),
        );
        let body = copy.files(PENDING_FOLDER);
        let receipt = copy.receipt(message.id);
        if written == 1 {
            assert!(body == 1 || receipt.is_some(), "flush {flush}");
            receipt_before_deletion += usize::from(body == 1 && receipt.is_some());
        }
        stop_writers(&copy);
        let (ending, submitted) = finish(&copy, &message, written);
        match ending {
            Ending::Confirmed => {
                assert_eq!(written + submitted, 1, "flush {flush}");
                copy.assert_delivered(&[message.id]);
            },
            Ending::NeverStored => {
                assert_eq!((written, body), (0, 0), "flush {flush}");
                assert_eq!(copy.state().0.reservations, [], "flush {flush}");
            },
            Ending::Uncertain => {
                uncertain += 1;
                assert_eq!((written, submitted), (0, 0), "flush {flush}");
                assert_eq!(copy.files(PENDING_FOLDER), 1, "flush {flush}");
                assert_eq!(copy.state().0.notices.len(), 1, "flush {flush}");
            },
        }
        assert_eq!(recover(&copy, due, 8).unwrap(), RecoveryStep::Clean);
    }
    assert!(receipt_before_deletion > 0);
    assert!(uncertain > 0);
    flushes
}

#[test]
fn a_stop_at_each_point_gives_one_copy_at_most() {
    let flushes = stop_at_each_flush(&[]);
    assert!(flushes >= 16, "{flushes}");
}

#[test]
fn a_stop_at_each_point_of_a_retry_gives_one_copy_at_most() {
    let refused = SubmitResult::Rejected(RejectionReason::Refused);
    let flushes = stop_at_each_flush(&[refused]);
    assert!(flushes >= 16, "{flushes}");
}

/// A mailbox with one message and the claim of a stopped process in the state after `submits`.
fn stopped(fixture: &Fixture, submits: &[SubmitResult]) -> (Scene, StoredMessage) {
    let scene = Scene::open(fixture.root());
    let message = fixture::message("body");
    scene.add(&message, delivery_tests::arrival());
    let transport = ScriptedTransport::with(submits, &[]);
    let selection = delivery_tests::select(&[&message]);
    scene
        .deliver(&transport, &selection, delivery_tests::due())
        .unwrap();
    stop_writers(&scene);
    (scene, message)
}

#[test]
fn a_submission_of_a_stopped_process_is_only_checked() {
    let fixture = Fixture::new();
    let (scene, _) = stopped(&fixture, &[]);
    let due = delivery_tests::due();
    // The process stopped before its first check, and the schedule has no deadline.
    change_file(&claim_file(&scene), |claim| claim["checks_done"] = json!(0));
    change_file(&scene.mailbox.folder.join(SCHEDULE_FILE), |schedule| {
        schedule["deadlines"]["receipt_check"] = Value::Null;
    });
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    let expected = due.plus(scene.settings.delivery.timeout);
    assert_eq!(scene.state().0.deadlines.receipt_check, Some(expected));
    assert!(matches!(scene.claims()[..], [StoredClaim::Submitting(_)]));

    let transport = ScriptedTransport::new();
    let delivery = scene.delivery();
    let checked = scene.check(&transport, delivery, expected).unwrap();
    assert!(matches!(checked, Delivered::Submitted), "{checked:?}");
    assert!(scene.retry(&transport, delivery, expected).is_err());
    assert_eq!(transport.count(), 0);
}

#[test]
fn mail_of_a_stop_before_its_submission_keeps_its_due_time() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let messages = ["first", "second"].map(|body| {
        let message = fixture::message(body);
        scene.add(&message, delivery_tests::arrival());
        message
    });
    let due = delivery_tests::due();
    let selection = delivery_tests::select(&[&messages[0]]);
    scene
        .deliver(&ScriptedTransport::new(), &selection, due)
        .unwrap();
    assert_eq!(scene.state().0.deadlines.delivery, Some(due.plus(QUIET)));
    stop_writers(&scene);
    // The process stopped between the schedule and the claim of its submission.
    change_file(&claim_file(&scene), |claim| set_state(claim, "prepared"));
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.claims(), []);
    assert_eq!(scene.state().0.deadlines.delivery, Some(due));
}

#[test]
fn a_retry_of_a_stopped_process_keeps_its_attempt_count() {
    let fixture = Fixture::new();
    let refused = SubmitResult::Rejected(RejectionReason::Refused);
    let (scene, _) = stopped(&fixture, &[refused]);
    change_file(&claim_file(&scene), |claim| {
        claim["state"] = json!("prepared");
        claim["attempt"] = json!(2);
        claim["retry_at"] = Value::Null;
    });
    let now = delivery_tests::due().plus(Duration::from_mins(5));
    assert_eq!(recover(&scene, now, 8).unwrap(), RecoveryStep::Clean);
    let claims = scene.claims();
    let [StoredClaim::Rejected(claim)] = &claims[..] else {
        panic!("{claims:?}");
    };
    assert_eq!(
        (claim.facts.attempt.get(), claim.next_attempt),
        (1, NextAttempt::At(now))
    );
    assert_eq!(scene.state().0.deadlines.retry, Some(now));
}

#[test]
fn a_last_rejection_without_its_receipts_gets_them() {
    let fixture = Fixture::new();
    let refused = SubmitResult::Rejected(RejectionReason::Refused);
    let (scene, message) = stopped(&fixture, &[refused]);
    let delivery = scene.delivery();
    change_file(&claim_file(&scene), |claim| {
        claim["retry_at"] = Value::Null;
    });
    let due = delivery_tests::due();
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Failed));
    let (schedule, _) = scene.state();
    assert!(schedule.has_notice(NoticeCondition::Failed { delivery }));
    assert_eq!(schedule.deadlines.retry, None);
    assert_eq!(schedule.counts.receipts.entries, 1);
    assert_eq!(scene.files(PENDING_FOLDER), 1);
}

#[test]
fn a_clean_mailbox_and_a_live_writer_stay_as_they_are() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    scene.add(&fixture::message("body"), delivery_tests::arrival());
    let budget = &mut fixture::budget();
    let message = fixture::message("other");
    {
        let lock = scene.mailbox.lock(budget).unwrap();
        let (mut schedule, _) = scene.mailbox.read(&lock, budget).unwrap();
        let version = schedule.version;
        let reservation = fixture::reservation(message.id, 500, &scene.settings);
        schedule.reserve(reservation, QUIET, delivery_tests::arrival());
        schedule.commit(&lock, version, budget).unwrap();
    }
    let before = scene.state();
    let due = delivery_tests::due();
    assert_eq!(recover(&scene, due, 0).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.state(), before);

    stop_writers(&scene);
    assert_eq!(recover(&scene, due, 0).unwrap(), RecoveryStep::More);
    assert_eq!(recover(&scene, due, 1).unwrap(), RecoveryStep::Clean);
    let (schedule, index) = scene.state();
    assert_eq!(schedule.reservations, []);
    assert_eq!(schedule.counts.routine.messages, 1);
    assert_eq!(index.entries[0].state, EntryState::Pending);
    // The writer can have left a temporary file, which the cleanup removes at this time.
    let expires = fixture::reservation(message.id, 500, &scene.settings).expires;
    assert_eq!(schedule.deadlines.cleanup, Some(expires));
}

#[test]
fn an_index_older_than_the_schedule_is_not_repaired() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    scene.add(&fixture::message("body"), delivery_tests::arrival());
    scene.make_index_older();
    let refused = recover(&scene, delivery_tests::due(), 8);
    assert!(
        matches!(refused, Err(MailboxError::Inconsistent { index: 1, .. })),
        "{refused:?}"
    );
}

#[test]
fn a_damaged_mail_count_is_right_after_a_repair() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    scene.add(&fixture::message("body"), delivery_tests::arrival());
    let expected = scene.state().0.counts.routine;
    change_file(&scene.mailbox.folder.join(SCHEDULE_FILE), |schedule| {
        schedule["counts"]["routine"]["messages"] = json!(40);
        // The next commit stopped after the index.
        schedule["index_version"] = json!(1);
    });
    let due = delivery_tests::due();
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    let (schedule, index) = scene.state();
    assert_eq!(schedule.counts.routine, expected);
    assert!(index.oldest_unclaimed(Priority::Routine).is_some());
}

#[test]
fn a_first_attempt_keeps_its_deadline_while_urgent_mail_goes() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let due = delivery_tests::due();
    let routine = scene.add_new("routine", delivery_tests::arrival());
    scene.claim(&routine, due);
    let urgent = scene.add_urgent("urgent", due);
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let selection = delivery_tests::select(&[&urgent]);
    scene.deliver(&transport, &selection, due).unwrap();
    let end = due.plus(scene.settings.delivery.timeout);
    assert_eq!(scene.state().0.earliest_deadline(), Some(end));

    // The owner runs, so its claim continues.
    assert_eq!(recover(&scene, end, 8).unwrap(), RecoveryStep::Clean);
    assert!(matches!(scene.claims()[..], [StoredClaim::Prepared(_)]));

    stop_writers(&scene);
    assert_eq!(recover(&scene, end, 8).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.claims(), []);
    let (schedule, index) = scene.state();
    assert_eq!(index.entries[0].state, EntryState::Pending);
    assert_eq!(schedule.deadlines.delivery, Some(due));
}

#[test]
fn receipts_without_their_schedule_get_their_end() {
    let fixture = Fixture::new();
    let (scene, message) = stopped(&fixture, &[]);
    let now = delivery_tests::after(30);
    stop_before_schedule(&scene, || complete_and_keep_claim(&scene, now));
    assert_eq!(recover(&scene, now, 8).unwrap(), RecoveryStep::Clean);
    scene.assert_delivered(&[message.id]);
    let expires = now.plus(scene.settings.receipts.keep);
    assert_eq!(scene.state().0.deadlines.cleanup, Some(expires));
}

#[test]
fn the_receipts_of_a_claim_count_one_time() {
    let fixture = Fixture::new();
    let (scene, _) = stopped(&fixture, &[]);
    let now = delivery_tests::after(30);
    complete_and_keep_claim(&scene, now);
    assert_eq!(scene.state().0.counts.receipts.entries, 1);
    // An admission stops before the claim has its repair.
    stop_before_schedule(&scene, || {
        scene.add_new("other", now);
    });
    assert_eq!(recover(&scene, now, 8).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.state().0.counts.receipts.entries, 1);
}

/// A claim file that is not JSON, and one above its size.
fn damaged_contents() -> [String; 2] { ["{".to_owned(), " ".repeat(1_024 * 1_024)] }

#[test]
fn a_damaged_claim_stops_no_repair_and_no_delivery() {
    for content in damaged_contents() {
        let fixture = Fixture::new();
        let (scene, _) = stopped(&fixture, &[]);
        let due = delivery_tests::due();
        let (delivery, path) = (scene.delivery(), claim_file(&scene));
        fs::write(&path, &content).unwrap();
        let later = scene.add_new("later", due);
        for _ in 0..2 {
            assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
        }
        let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
        let selection = delivery_tests::select(&[&later]);
        scene
            .deliver(&transport, &selection, due.plus(QUIET))
            .unwrap();
        assert_eq!(scene.receipt(later.id), Some(ReceiptResult::Confirmed));

        let (schedule, index) = scene.state();
        assert_eq!(index.entries.len(), 1);
        assert_eq!(index.entries[0].state, EntryState::Claimed(delivery));
        assert_eq!(schedule.notices.len(), 1);
        assert!(schedule.has_notice(NoticeCondition::Uncertain { delivery }));
        assert_eq!(scene.files(DELIVERY_FOLDER), 1);
        assert_eq!(fs::read_to_string(path).unwrap(), content);
    }
}

#[test]
fn a_delivery_beside_a_damaged_claim_adds_one_claim_at_most() {
    for content in damaged_contents() {
        let fixture = Fixture::new();
        let (scene, _) = stopped(&fixture, &[]);
        let due = delivery_tests::due();
        fs::write(claim_file(&scene), &content).unwrap();
        let later = scene.add_new("later", due);
        let transport = ScriptedTransport::new();
        let selection = delivery_tests::select(&[&later]);
        let results = [0, 1].map(|_| scene.deliver(&transport, &selection, due.plus(QUIET)));
        assert_eq!(scene.files(DELIVERY_FOLDER), 2, "{results:?}");
        assert_eq!(transport.count(), 1);
    }
}

#[test]
fn a_claim_that_the_system_cannot_read_is_an_error() {
    let fixture = Fixture::new();
    let (scene, _) = stopped(&fixture, &[]);
    let path = claim_file(&scene);
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    let refused = recover(&scene, delivery_tests::due(), 8);
    assert!(
        matches!(refused, Err(MailboxError::Claim(ClaimError::Record(..)))),
        "{refused:?}"
    );
}
