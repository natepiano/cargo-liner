//! Scenarios of a stop inside a change, and of its repair.

use std::env;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::Mailbox;
use super::MailboxError;
use super::claim::Cause;
use super::claim::ClaimError;
use super::claim::NextAttempt;
use super::claim::StoredClaim;
use super::constants::DAMAGED_FOLDER;
use super::constants::DAMAGED_ITEMS;
use super::constants::DELIVERY_FOLDER;
use super::constants::INDEX_FILE;
use super::constants::MAILBOX_MESSAGES;
use super::constants::PENDING_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::constants::SCHEDULE_FILE;
use super::damaged;
use super::delivery::Delivered;
use super::delivery_tests;
use super::delivery_tests::QUIET;
use super::delivery_tests::REFUSED;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::index::EntryState;
use super::pending;
use super::receipts::ReceiptResult;
use super::recovery;
use super::recovery::RecoveryStep;
use super::schedule::DeliveryCondition;
use super::schedule::DeliveryNoticeState;
use super::settlement::Books;
use super::settlement::Terms;
use crate::constants::PROGRAM;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::SubmitResult;

const LOST_FILE_TEST: &str = "mailbox::recovery_tests::recover_a_lost_file_for_the_other_test";
const LOST_FILE_VARIABLE: &str = "COURIER_TEST_LOST_FILE_FOLDER";
/// The file that shows that the text went to the recipient.
const WRITTEN_FILE: &str = "written";

pub(super) fn recover(
    scene: &Scene,
    now: Timestamp,
    limit: usize,
) -> Result<RecoveryStep, MailboxError> {
    let terms = Terms {
        settings: &scene.settings,
        now,
        quiet: QUIET,
    };
    recovery::recover(&scene.mailbox, terms, limit, &mut fixture::budget())
}

pub(super) fn change_file(path: &Path, change: impl FnOnce(&mut Value)) {
    let mut value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    change(&mut value);
    fs::write(path, value.to_string()).unwrap();
}

/// The file of the one claim.
pub(super) fn claim_file(scene: &Scene) -> PathBuf {
    let folder = scene.mailbox.folder.join(DELIVERY_FOLDER);
    folder.join(format!("{}{RECORD_SUFFIX}", scene.delivery()))
}

/// Gives a claim a state that has no submission.
pub(super) fn set_state(claim: &mut Value, state: &str) {
    claim["state"] = json!(state);
    claim["checks_done"] = json!(0);
    for field in [
        "text_checksum",
        "route",
        "submitted_at",
        "read_bytes_left",
        "last_check",
    ] {
        claim[field] = Value::Null;
    }
    claim["cause"] = json!((state == "rejected").then_some("refused"));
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
pub(super) fn complete_and_keep_claim(scene: &Scene, now: Timestamp) {
    let path = claim_file(scene);
    let before = fs::read(&path).unwrap();
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let checked = scene.check(&transport, scene.delivery(), now).unwrap();
    assert!(matches!(checked, Delivered::Confirmed), "{checked:?}");
    fs::write(&path, before).unwrap();
    change_file(&path, |claim| set_state(claim, "confirmed"));
}

/// Makes each reservation and each claim the work of a process that stopped.
pub(super) fn stop_writers(scene: &Scene) {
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
        while matches!(delivered, Delivered::Rejected(_))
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
pub(super) fn stopped(fixture: &Fixture, submits: &[SubmitResult]) -> (Scene, StoredMessage) {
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
fn a_retry_of_a_stopped_process_keeps_its_attempt_count_and_its_cause() {
    // A prepared retry without a cause gets the cause of a stop.
    for (stored, cause) in [
        (Value::Null, RejectionReason::Stopped),
        (
            json!("the recipient refused the message"),
            RejectionReason::Refused,
        ),
    ] {
        let fixture = Fixture::new();
        let refused = SubmitResult::Rejected(RejectionReason::Refused);
        let (scene, _) = stopped(&fixture, &[refused]);
        change_file(&claim_file(&scene), |claim| {
            claim["state"] = json!("prepared");
            claim["attempt"] = json!(2);
            claim["retry_at"] = Value::Null;
            claim["cause"] = stored;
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
        assert_eq!(claim.cause, Cause::new(cause));
        assert_eq!(scene.state().0.deadlines.retry, Some(now));
    }
}

#[test]
fn a_rejection_before_the_index_commit_keeps_the_failure_of_the_damaged_message() {
    for (split, retry) in [(false, false), (true, false), (false, true), (true, true)] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let message = scene.add_new("body", delivery_tests::arrival());
        let now = delivery_tests::due();
        let claim = if retry {
            let transport = ScriptedTransport::with(&[REFUSED], &[]);
            scene
                .deliver(&transport, &delivery_tests::select(&[&message]), now)
                .unwrap();
            let Some(StoredClaim::Rejected(first)) = scene.claims().pop() else {
                panic!("the first attempt was not rejected");
            };
            let facts = first.facts.clone();
            let claim = first.retry(facts.destination, facts.owner);
            let lock = scene.mailbox.lock(&fixture::budget()).unwrap();
            StoredClaim::from(claim.clone()).save(&lock).unwrap();
            claim
        } else {
            scene.claim(&message, now)
        };
        let original = claim.facts.delivery;
        fs::remove_file(scene.body_file(message.id)).unwrap();
        {
            let budget = &mut fixture::budget();
            let lock = scene.mailbox.lock(budget).unwrap();
            let terms = Terms {
                settings: &scene.settings,
                now,
                quiet: QUIET,
            };
            let mut books = Books::open(&scene.mailbox, &lock, terms, budget).unwrap();
            let error = pending::read(lock.folder(), message.id, budget).unwrap_err();
            assert!(
                books
                    .set_aside(claim, &[(message.id, error)], budget)
                    .unwrap()
                    .is_none()
            );
            // The process stops before it commits the index.
        }
        assert_eq!(
            scene.state().1.entries[0].state,
            EntryState::Claimed(original)
        );
        let rejected = scene
            .claims()
            .into_iter()
            .find(|claim| matches!(claim, StoredClaim::Rejected(_)))
            .unwrap();
        let delivery = rejected.facts().delivery;
        stop_writers(&scene);
        if split {
            assert_eq!(recover(&scene, now, 1).unwrap(), RecoveryStep::More);
            assert_eq!(
                scene.state().1.entries[0].state,
                EntryState::Claimed(delivery)
            );
        }
        assert_eq!(recover(&scene, now, 8).unwrap(), RecoveryStep::Clean);
        assert_eq!(
            scene.state().1.entries[0].state,
            EntryState::Claimed(delivery)
        );
        assert!(
            scene
                .claims()
                .iter()
                .any(|claim| claim.facts().delivery == delivery)
        );
        assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Failed));
        assert_eq!(scene.claims().len(), 1);
        let (schedule, _) = scene.state();
        assert_eq!(schedule.deadlines.retry, None);
        assert_eq!(schedule.deadlines.receipt_check, None);
        assert_eq!(schedule.deadlines.delivery, None);
        assert_eq!(schedule.notices.len(), 1);
        assert!(
            scene
                .state()
                .0
                .has_notice(DeliveryCondition::Failed { delivery })
        );
    }
}

#[test]
fn a_retry_after_a_stop_keeps_the_damaged_message_in_its_own_failed_claim() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let [lost, kept] =
        ["damaged text", "valid text"].map(|body| scene.add_new(body, delivery_tests::arrival()));
    let group = delivery_tests::select(&[&lost, &kept]);
    let refusal = ScriptedTransport::with(&[REFUSED], &[]);
    scene
        .deliver(&refusal, &group, delivery_tests::due())
        .unwrap();
    let delivery = scene.delivery();
    let NextAttempt::At(now) = scene.next_attempt() else {
        panic!("the delivery has no retry");
    };
    fs::write(scene.body_file(lost.id), "{").unwrap();
    let copies = fixture::folder();
    let mode = FlushMode::Copied {
        state:  fixture.root().to_owned(),
        copies: copies.path().to_owned(),
    };
    let (_, flushes) = fixture::with_flushes(mode, || {
        scene
            .retry(&ScriptedTransport::new(), delivery, now)
            .unwrap()
    });
    // The new rejection reached the disk before the shorter retry and the index.
    let copy = (1..=flushes)
        .map(|step| Scene::open(&copies.path().join(step.to_string())))
        .find(|copy| {
            let claims = copy.claims();
            claims.iter().any(|claim| matches!(claim, StoredClaim::Prepared(attempt)
                if attempt.facts.delivery == delivery && attempt.facts.messages.len() == 2))
                && claims.iter().any(|claim| matches!(claim, StoredClaim::Rejected(failed)
                    if failed.facts.messages == [lost.id] && failed.next_attempt == NextAttempt::Never))
        })
        .unwrap();
    assert_eq!(
        copy.state().1.find(lost.id).unwrap().state,
        EntryState::Claimed(delivery)
    );
    stop_writers(&copy);
    assert_eq!(recover(&copy, now, 8).unwrap(), RecoveryStep::Clean);
    // Even a readable text belongs to the failed claim now.
    fs::write(copy.body_file(lost.id), serde_json::to_vec(&lost).unwrap()).unwrap();
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let result = copy.retry(&transport, delivery, now).unwrap();
    assert!(matches!(result, Delivered::Confirmed), "{result:?}");
    let submissions = transport.submitted.lock().unwrap();
    assert_eq!(submissions.len(), 1);
    assert!(submissions[0].text.contains(&kept.body));
    assert!(!submissions[0].text.contains(&lost.body));
    drop(submissions);
    assert_eq!(copy.receipt(kept.id), Some(ReceiptResult::Confirmed));
    copy.assert_failed_alone(lost.id, now, &DeliveryNoticeState::Open);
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
    assert!(schedule.has_notice(DeliveryCondition::Failed { delivery }));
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
        let (mut schedule, _) = Mailbox::read(&lock, budget).unwrap();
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

/// Leaves the reservation and the final file of a writer that stopped. It gives the file.
fn stop_after_publication(scene: &Scene, content: &str) -> PathBuf {
    let id = MessageId::new();
    let reservation = fixture::reservation(id, 500, &scene.settings);
    scene.change(|schedule| {
        schedule.reserve(reservation, QUIET, delivery_tests::arrival());
    });
    stop_writers(scene);
    let published = scene.body_file(id);
    fs::write(&published, content).unwrap();
    published
}

/// The message of the file `published`.
fn message_of(published: &Path) -> MessageId {
    MessageId::try_from(published.file_stem().unwrap().to_str().unwrap()).unwrap()
}

/// The place of the item of `published` in `damaged/`.
fn kept_file(scene: &Scene, published: &Path) -> PathBuf {
    damaged::path(&scene.mailbox.folder, message_of(published))
}

/// Checks that the one notice is open since the recovery at `due`, and tells that the item of
/// `published` is at `place`.
fn assert_damaged_notice(scene: &Scene, published: &Path, place: &str) {
    let condition = json!({
        "kind": "damaged",
        "message": message_of(published),
        "place": place,
    });
    assert_eq!(
        scene.schedule()["notices"],
        json!([{ "condition": condition, "since": delivery_tests::due(), "state": "open" }])
    );
}

/// Marks each notice as sent.
fn send_notices(scene: &Scene) {
    scene.change(|schedule| {
        for notice in &mut schedule.notices {
            fixture::mark_sent(notice);
        }
    });
}

/// Delivers `message` and finds its receipt.
fn assert_delivers(scene: &Scene, message: &StoredMessage, now: Timestamp) {
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let selection = delivery_tests::select(&[message]);
    scene.deliver(&transport, &selection, now).unwrap();
    assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
}

#[test]
fn a_published_file_that_the_system_cannot_read_stays() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let published = stop_after_publication(&scene, "{}");
    fixture::make_unreadable(&published);
    let refused = recover(&scene, delivery_tests::due(), 8);
    assert!(
        matches!(refused, Err(MailboxError::Pending(_))),
        "{refused:?}"
    );
    assert!(published.exists());
    assert_eq!(scene.state().0.reservations.len(), 1);
}

#[test]
fn a_published_file_that_is_damaged_is_kept_and_ends_its_reservation() {
    let other = json!(fixture::message("other")).to_string();
    for content in ["{}", other.as_str()] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let published = stop_after_publication(&scene, content);
        let later = scene.add_new("later", delivery_tests::arrival());
        let due = delivery_tests::due();
        assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
        assert!(!published.exists());
        let kept = kept_file(&scene, &published);
        assert_eq!(fs::read_to_string(&kept).unwrap(), content);
        assert_damaged_notice(&scene, &published, "damaged");
        let (schedule, index) = scene.state();
        assert_eq!(schedule.reservations, []);
        assert_eq!(schedule.counts.routine.messages, 1);
        assert_eq!(index.entries.len(), 1);

        assert_delivers(&scene, &later, due);
        assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
        assert_eq!(fs::read_to_string(&kept).unwrap(), content);
        assert_damaged_notice(&scene, &published, "damaged");
    }
}

#[test]
fn a_stop_after_the_move_of_a_damaged_file_gives_one_notice() {
    // The process stops before the index, and then between the index and the schedule.
    for unchanged in [&[INDEX_FILE, SCHEDULE_FILE][..], &[SCHEDULE_FILE]] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let published = stop_after_publication(&scene, "{}");
        let expires = scene.state().0.reservations[0].expires;
        let due = delivery_tests::due();
        let before: Vec<_> = unchanged
            .iter()
            .map(|file| scene.mailbox.folder.join(file))
            .map(|path| (fs::read(&path).unwrap(), path))
            .collect();
        assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
        for (content, path) in before {
            fs::write(path, content).unwrap();
        }

        assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
        assert_damaged_notice(&scene, &published, "damaged");
        let after = scene.state();
        assert_eq!(after.0.reservations, []);
        assert_eq!(after.0.counts.routine.messages, 0);
        // The writer can have left a temporary file too.
        assert_eq!(after.0.deadlines.cleanup, Some(expires));
        let kept = kept_file(&scene, &published);
        assert_eq!(fs::read_to_string(kept).unwrap(), "{}");
        assert_eq!(scene.files(DAMAGED_FOLDER), 1);
        assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
        assert_eq!(scene.state(), after);
    }
}

/// Puts another item at the place `kept`.
fn take_place(kept: &Path) { fs::write(kept, "first").unwrap(); }

/// Puts the largest number of items in the folder of `kept`, with other names.
fn fill_folder(kept: &Path) {
    for item in 0..DAMAGED_ITEMS {
        fs::write(kept.with_file_name(item.to_string()), "first").unwrap();
    }
}

#[test]
fn a_damaged_file_with_no_place_stays_with_its_reservation() {
    let cases: [fn(&Path); 2] = [take_place, fill_folder];
    for occupy in cases {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let published = stop_after_publication(&scene, "{}");
        let later = scene.add_new("later", delivery_tests::arrival());
        let folder = scene.mailbox.folder.join(DAMAGED_FOLDER);
        fs::create_dir(&folder).unwrap();
        occupy(&kept_file(&scene, &published));
        let items = scene.files(DAMAGED_FOLDER);

        let due = delivery_tests::due();
        assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
        assert_damaged_notice(&scene, &published, "pending");
        let before = scene.state();
        assert_eq!(before.0.reservations.len(), 1);
        // With no repair left, another repair of the message gives `RecoveryStep::More`.
        assert_eq!(recover(&scene, due, 0).unwrap(), RecoveryStep::Clean);
        assert_eq!(scene.state(), before);

        assert_delivers(&scene, &later, due);
        assert_eq!(fs::read_to_string(&published).unwrap(), "{}");
        assert_eq!(scene.files(DAMAGED_FOLDER), items);
        for item in fs::read_dir(&folder).unwrap() {
            assert_eq!(fs::read_to_string(item.unwrap().path()).unwrap(), "first");
        }

        // The reservation that stays is no part of the quiet period of new mail.
        let now = delivery_tests::after(60);
        scene.add_new("last", now);
        let deadline = scene.state().0.deadlines.delivery;
        assert_eq!(deadline, Some(now.plus(QUIET)));

        // The owner removes each item after the notice.
        send_notices(&scene);
        fs::remove_file(&published).unwrap();
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
        let (schedule, _) = scene.state();
        assert_eq!(schedule.notices, []);
        assert_eq!(schedule.reservations, []);
    }
}

#[test]
fn a_published_file_that_goes_away_gives_a_notice() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let published = stop_after_publication(&scene, "{}");
    let removed = published.clone();
    fixture::at_read_of(published.clone(), move || fs::remove_file(removed).unwrap());
    let due = delivery_tests::due();
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    assert_damaged_notice(&scene, &published, "absent");
    assert_eq!(scene.state().0.reservations, []);
    assert!(!scene.mailbox.folder.join(DAMAGED_FOLDER).exists());

    send_notices(&scene);
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.state().0.notices, []);
}

#[test]
fn only_a_sent_notice_ends_when_its_item_is_gone() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let due = delivery_tests::due();
    let published = stop_after_publication(&scene, "{}");
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    let open = scene.state().0.notices;
    send_notices(&scene);
    let sent = scene.state();
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.state(), sent);

    fs::remove_file(kept_file(&scene, &published)).unwrap();
    scene.change(|schedule| schedule.notices = open);
    let before = scene.state();
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.state(), before);

    send_notices(&scene);
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.state().0.notices, []);
}

/// The process of `a_lost_message_has_one_line_in_the_error_output`. Without the variable of that
/// test it does nothing.
#[test]
fn recover_a_lost_file_for_the_other_test() {
    let Some(folder) = env::var_os(LOST_FILE_VARIABLE) else {
        return;
    };
    let scene = Scene::open(Path::new(&folder));
    let recovered = recover(&scene, delivery_tests::due(), 8);
    assert_eq!(recovered.unwrap(), RecoveryStep::Clean);
}

#[test]
fn a_lost_message_has_one_line_in_the_error_output() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let published = stop_after_publication(&scene, "{}");
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", LOST_FILE_TEST])
        .env(LOST_FILE_VARIABLE, fixture.root())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let id = published.file_stem().unwrap().to_str().unwrap();
    let errors = String::from_utf8(output.stderr).unwrap();
    let lines: Vec<_> = errors.lines().filter(|line| line.contains(id)).collect();
    let [line] = lines[..] else {
        panic!("{errors}");
    };
    let start = format!("{PROGRAM}: a stored message is lost: message {id} cannot be read: ");
    let cause = line.strip_prefix(&start).unwrap();
    assert_ne!(cause, "");
}

#[test]
fn a_folder_in_the_place_of_a_published_file_moves_and_stops_no_mail() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let published = stop_after_publication(&scene, "{}");
    fs::remove_file(&published).unwrap();
    fs::create_dir(&published).unwrap();
    fs::write(published.join("inner"), "text").unwrap();
    let later = scene.add_new("later", delivery_tests::arrival());
    let due = delivery_tests::due();
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    assert!(!published.exists());
    let inner = kept_file(&scene, &published).join("inner");
    assert_eq!(fs::read_to_string(&inner).unwrap(), "text");
    assert_damaged_notice(&scene, &published, "damaged");
    let (schedule, _) = scene.state();
    assert_eq!(schedule.reservations, []);
    assert_eq!(schedule.counts.routine.messages, 1);
    let blocks = pending::allocated_bytes(&scene.mailbox.folder, later.id).unwrap();
    assert_eq!(schedule.counts.allocated_bytes, blocks);

    assert_delivers(&scene, &later, due);

    // Another repair counts the files again with a folder there.
    fs::create_dir(&published).unwrap();
    stop_after_publication(&scene, "{}");
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    let (schedule, index) = scene.state();
    assert_eq!(schedule.reservations, []);
    assert_eq!(index.entries, []);
    assert_eq!(schedule.counts.routine.messages, 0);
    assert_eq!(schedule.counts.allocated_bytes, 0);
    assert!(published.exists());
    assert!(inner.exists());
}

#[test]
fn a_mailbox_at_its_fixed_limit_recovers_and_delivers_each_message() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings.mailbox.routine.messages = u64::MAX;
    scene.settings.mailbox.routine.bytes = u64::MAX;
    scene.settings.batch.messages = MAILBOX_MESSAGES as u64;
    scene.settings.batch.bytes = MAILBOX_MESSAGES as u64 * scene.settings.body_bytes;
    scene.settings.receipts.pages = 8;
    let messages: Vec<_> = (0..MAILBOX_MESSAGES)
        .map(|_| fixture::message("body"))
        .collect();
    {
        let budget = &mut fixture::budget();
        let lock = scene.mailbox.lock(budget).unwrap();
        let (mut schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
        let version = schedule.version;
        schedule.receipt_pages = fixture::receipt_pages(&scene.settings);
        schedule.batch_start = Some(delivery_tests::arrival());
        for message in &messages {
            let entry = fixture::write_published(&lock, message);
            schedule.counts.routine.add(entry.bytes);
            index.entries.push(entry);
        }
        // The writer of the last message stopped after the publication.
        let last = index.entries.pop().unwrap();
        schedule
            .reservations
            .push(fixture::reservation(last.id, last.bytes, &scene.settings));
        schedule
            .commit_with_index(index, &lock, version, budget)
            .unwrap();
    }
    let due = delivery_tests::due();
    assert_eq!(recover(&scene, due, 8).unwrap(), RecoveryStep::Clean);
    let schedule = scene.schedule();
    assert_eq!(schedule["reservations"], json!([]));
    assert_eq!(
        schedule["counts"]["routine"]["messages"],
        json!(messages.len())
    );

    // Each batch reads and writes the full index again, so one batch has each message.
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let selection = delivery_tests::select(&messages.iter().collect::<Vec<_>>());
    let delivered = scene.deliver(&transport, &selection, due).unwrap();
    assert!(matches!(delivered, Delivered::Confirmed), "{delivered:?}");
    assert_eq!(scene.files(PENDING_FOLDER), 0);
    for message in messages.first().into_iter().chain(messages.last()) {
        assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
    }
    let (schedule, index) = scene.state();
    assert_eq!(index.entries, []);
    assert_eq!(schedule.counts.receipts.entries, messages.len() as u64);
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
        assert!(schedule.has_notice(DeliveryCondition::Uncertain { delivery }));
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
    fixture::make_unreadable(&claim_file(&scene));
    let refused = recover(&scene, delivery_tests::due(), 8);
    assert!(
        matches!(refused, Err(MailboxError::Claim(ClaimError::Record(..)))),
        "{refused:?}"
    );
}
