//! Tests of a move and of its recovery.

use std::env;
use std::fs;
use std::os::unix;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::AdmitRefusal;
use super::AdmitRequest;
use super::Admitted;
use super::MailboxError;
use super::admission;
use super::claim::StoredClaim;
use super::cleanup;
use super::cleanup::CleanupStep;
use super::cleanup_tests;
use super::constants::INDEX_FILE;
use super::constants::MOVE_TIME;
use super::constants::MOVED_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::delivery::Delivered;
use super::delivery::Mail;
use super::delivery::Retry;
use super::delivery_tests;
use super::delivery_tests::Asks;
use super::delivery_tests::REFUSED;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::delivery_tests::WRITTEN;
use super::direct;
use super::direct::KeepError;
use super::direct::QueueRow;
use super::direct::UnprovenMail;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::fixture::STARTS;
use super::index::Index;
use super::index::IndexEntry;
use super::pending;
use super::receipts;
use super::receipts::ReceiptEntry;
use super::receipts::ReceiptResult;
use super::receipts_tests;
use super::recovery_tests;
use super::review;
use super::schedule::DeliveryNoticeState;
use super::schedule::Reservation;
use super::schedule::WriterState;
use super::settlement::Terms;
use super::transfer::Started;
use super::transfer::Stopped;
use super::transfer::Transfer;
use crate::address::Address;
use crate::budget::Deadline;
use crate::budget::DeadlineError;
use crate::budget::tests;
use crate::constants::PROGRAM;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Protection;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::routing;
use crate::routing::MailService;
use crate::routing::RoutingError;
use crate::shared_fixture;
use crate::transport::ReceiptCheck;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::wake;
use crate::wake::pass;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::WakeState;

fn transfer(scene: &Scene) -> Transfer<'_> { transfer_until(scene, Deadline::after(MOVE_TIME)) }

fn transfer_until(scene: &Scene, deadline: Deadline) -> Transfer<'_> {
    Transfer {
        root: scene.mailbox.folder.parent().unwrap(),
        mailbox: scene.mailbox.id(),
        find_service: &|_, _, _| Err(RoutingError::NoIndex),
        settings: &scene.settings,
        now: delivery_tests::due(),
        deadline,
    }
}

pub(crate) fn list(scene: &Scene) -> Vec<Value> {
    let stopped = transfer(scene).stop().unwrap();
    assert!(matches!(stopped, Stopped::Listed(_)), "{stopped:?}");
    let Stopped::Listed(list) = stopped else {
        return Vec::new();
    };
    list.to_text()
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn start(scene: &Scene, moved: usize) {
    assert_eq!(
        transfer(scene).start().unwrap(),
        Started::TakingMail { moved }
    );
}

#[test]
fn a_late_rejection_stays_failed_after_the_start() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", delivery_tests::arrival());
    let stop = || {
        let delivery = scene.delivery();
        assert!(matches!(transfer(&scene).stop().unwrap(), Stopped::Attempt(id) if id == delivery));
        assert_eq!(
            transfer(&scene).start().unwrap(),
            Started::Attempt(delivery)
        );
    };
    let transport = ScriptedTransport {
        on_prove: &stop,
        asks: Asks::Never,
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    let result = scene
        .deliver(
            &transport,
            &delivery_tests::select(&[&message]),
            delivery_tests::due(),
        )
        .unwrap();
    assert!(matches!(result, Delivered::Rejected(Retry::OwnerReview)));
    let lines = list(&scene);
    assert_eq!(lines[0]["failed"], 1);
    assert_eq!(lines[1]["kind"], "failed");
    assert_eq!(lines[1]["id"], json!(message.id));
    start(&scene, 0);
    scene.assert_failed_alone(
        message.id,
        delivery_tests::due(),
        &DeliveryNoticeState::Open,
    );
}

#[test]
fn a_rejection_after_the_restart_never_retries_the_uncertain_message() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", delivery_tests::arrival());
    let restart = || {
        let lines = list(&scene);
        assert_eq!(lines[0]["uncertain"], 1);
        assert_eq!(lines[1]["id"], json!(message.id));
        start(&scene, 0);
    };
    let transport = ScriptedTransport {
        on_permission: &restart,
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    let result = scene
        .deliver(
            &transport,
            &delivery_tests::select(&[&message]),
            delivery_tests::due(),
        )
        .unwrap();
    assert!(matches!(result, Delivered::Rejected(Retry::OwnerReview)));
    assert_eq!(scene.generation(), 3);
    scene.assert_failed_alone(
        message.id,
        delivery_tests::due(),
        &DeliveryNoticeState::Open,
    );
    assert_eq!(scene.state().0.deadlines.retry, None);
}

#[test]
fn repeated_moves_flush_the_schedule_folder() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let first = list(&scene);
    let (second, stops) = fixture::with_flushes(FlushMode::Counted, || list(&scene));
    assert_eq!(first, second);
    assert!(stops > 0);
    start(&scene, 0);
    let ((), starts) = fixture::with_flushes(FlushMode::Counted, || start(&scene, 0));
    assert!(starts > 0);
}

fn assert_moved(scene: &Scene, ids: &[MessageId; 2], texts: &[Vec<u8>; 2]) {
    let (schedule, _) = scene.state();
    assert_eq!(schedule.writer_state(), WriterState::Taking);
    assert_eq!(schedule.counts.routine.messages, 0);
    assert_eq!(schedule.counts.routine.bytes, 0);
    for (&id, bytes) in ids.iter().zip(texts) {
        assert!(!scene.body_file(id).exists());
        let path = moved_path(scene, id);
        assert_eq!(fs::metadata(&path).unwrap().nlink(), 1);
        assert_eq!(&fs::read(path).unwrap(), bytes);
    }
}

fn expire_during_recovery(scene: &Scene) -> Transfer<'_> {
    let deadline = tests::controlled(MOVE_TIME);
    let half = MOVE_TIME / 2;
    fixture::at_read_of(fixture::schedule_file(&scene.mailbox.folder), move || {
        deadline.clock.advance(half);
        fixture::at_next_flush(move || deadline.clock.advance(half));
    });
    transfer_until(scene, deadline)
}

#[test]
fn stop_uses_the_command_deadline_for_recovery() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings.wake.cleanup_entries = 1;
    for _ in 0..2 {
        scene.reserve_urgent(
            delivery_tests::WriterState::Stopped,
            delivery_tests::arrival(),
        );
    }
    let error = expire_during_recovery(&scene).stop().unwrap_err();
    assert_eq!(error.to_string(), DeadlineError::Passed.to_string());
    assert_eq!(scene.state().0.reservations.len(), 1);
}

fn stop_with_two_reservations(scene: &mut Scene, ids: [MessageId; 2]) -> [Vec<u8>; 2] {
    scene.settings.wake.cleanup_entries = 1;
    for _ in 0..2 {
        scene.reserve_urgent(
            delivery_tests::WriterState::Running,
            delivery_tests::arrival(),
        );
    }
    assert_eq!(list(scene)[0]["waiting"], ids.len());
    recovery_tests::stop_writers(scene);
    ids.map(|id| fs::read(scene.body_file(id)).unwrap())
}

#[test]
fn start_uses_the_command_deadline_for_recovery() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    let ids = ["first", "second"].map(|body| scene.add_new(body, delivery_tests::arrival()).id);
    let texts = stop_with_two_reservations(&mut scene, ids);

    let error = expire_during_recovery(&scene).start().unwrap_err();
    assert_eq!(error.to_string(), DeadlineError::Passed.to_string());
    assert_eq!(scene.state().0.reservations.len(), 1);
    transfer(&scene).start().unwrap();
    assert_eq!(scene.state().0.reservations, Vec::<Reservation>::new());
    assert_moved(&scene, &ids, &texts);
}

fn expire_at_flush(deadline: Deadline, flush: u32) {
    fixture::at_next_flush(move || {
        if flush == 1 {
            deadline.clock.advance(MOVE_TIME);
        } else {
            expire_at_flush(deadline, flush - 1);
        }
    });
}

#[test]
fn a_second_start_finishes_when_the_deadline_passes_at_each_flush() {
    for flush in 1.. {
        let fixture = Fixture::new();
        let mut scene = Scene::open(fixture.root());
        let ids = [
            rejected(&scene).id,
            scene.add_new("waiting", delivery_tests::arrival()).id,
        ];
        let texts = stop_with_two_reservations(&mut scene, ids);

        let deadline = tests::controlled(MOVE_TIME);
        expire_at_flush(deadline, flush);
        let result = transfer_until(&scene, deadline).start();
        assert_eq!(deadline.remaining(), Err(DeadlineError::Passed));
        match result {
            Ok(started) => {
                assert!(matches!(started, Started::TakingMail { .. }), "{started:?}");
                assert!(flush > 1);
                assert_moved(&scene, &ids, &texts);
                break;
            },
            Err(error) => {
                let error = anyhow::Error::from(error);
                assert_eq!(
                    error.root_cause().to_string(),
                    DeadlineError::Passed.to_string()
                );
                transfer(&scene).start().unwrap();
                assert_moved(&scene, &ids, &texts);
            },
        }
    }
}

#[test]
fn a_second_start_finishes_each_interrupted_move() {
    enum After {
        Links,
        Index,
        Schedule,
        FirstRemoval,
    }

    for step in [
        After::Links,
        After::Index,
        After::Schedule,
        After::FirstRemoval,
    ] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let ids = ["first", "second"].map(|body| scene.add_new(body, delivery_tests::arrival()).id);
        assert_eq!(list(&scene)[0]["waiting"], ids.len());
        let texts = ids.map(|id| fs::read(scene.body_file(id)).unwrap());
        let index = scene.mailbox.folder.join(INDEX_FILE);
        let schedule = fixture::schedule_file(&scene.mailbox.folder);
        let old_index = fs::read(&index).unwrap();
        let old_schedule = fs::read(&schedule).unwrap();
        start(&scene, ids.len());
        assert_eq!(scene.state().0.counts.allocated_bytes, 0);

        // Restore the names and records that the interrupted start did not change.
        if matches!(step, After::Links) {
            fs::write(index, old_index).unwrap();
        }
        if matches!(step, After::Links | After::Index) {
            fs::write(schedule, old_schedule).unwrap();
        }
        let removed = usize::from(matches!(step, After::FirstRemoval));
        for &id in &ids[removed..] {
            fs::hard_link(moved_path(&scene, id), scene.body_file(id)).unwrap();
        }
        for count in [ids.len() - removed, 0] {
            start(&scene, count);
            assert_moved(&scene, &ids, &texts);
        }
    }
}

/// A start left the old name in pending/ before the new message arrived.
fn mail_after_interrupted_start(scene: &Scene) -> (MessageId, MessageId) {
    let old = scene.add_new("old", delivery_tests::arrival()).id;
    assert_eq!(list(scene)[0]["waiting"], 1);
    start(scene, 1);
    fs::hard_link(moved_path(scene, old), scene.body_file(old)).unwrap();
    let waiting = scene.add_new("waiting", delivery_tests::arrival()).id;
    (old, waiting)
}

#[test]
fn a_start_moves_old_and_new_texts_and_counts_only_the_file_that_stays() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (old, waiting) = mail_after_interrupted_start(&scene);
    let retained = fixture::message("retained");
    let file = scene.body_file(retained.id);
    let bytes = pending::to_bytes(&retained).unwrap();
    fs::write(&file, &bytes).unwrap();
    let blocks = |id| pending::allocated_bytes(&scene.mailbox.folder, id).unwrap();
    let expected = blocks(retained.id);
    scene.change(|schedule| {
        schedule.counts.allocated_bytes = expected + blocks(waiting);
    });
    assert_eq!(list(&scene)[0]["waiting"], 1);
    assert_eq!(
        scene.state().0.counts.allocated_bytes,
        expected + blocks(waiting)
    );
    start(&scene, 2);
    let (schedule, index) = scene.state();
    assert_eq!(schedule.counts.allocated_bytes, expected);
    assert_eq!(schedule.counts.routine.messages, 0);
    assert_eq!(index.entries, Vec::<IndexEntry>::new());
    assert_eq!(fs::read(file).unwrap(), bytes);
    for id in [old, waiting] {
        assert!(!scene.body_file(id).exists());
        assert_eq!(moved_body(&scene, id).id, id);
    }
}

#[test]
fn a_start_releases_all_routine_usage_when_a_waiting_text_grows() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (old, waiting) = mail_after_interrupted_start(&scene);
    assert_eq!(list(&scene)[0]["waiting"], 1);
    let file = scene.body_file(waiting);
    let mut changed: StoredMessage = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    changed.body.push_str(" for a reply");
    fs::write(file, serde_json::to_vec(&changed).unwrap()).unwrap();

    start(&scene, 2);
    let (schedule, _) = scene.state();
    assert_eq!(schedule.counts.routine.messages, 0);
    assert_eq!(schedule.counts.routine.bytes, 0);
    assert_eq!(moved_body(&scene, old).id, old);
    assert_eq!(moved_body(&scene, waiting), changed);
    for id in [old, waiting] {
        assert!(!scene.body_file(id).exists());
    }
}

#[test]
fn a_second_start_removes_the_old_name_without_changing_the_schedule_or_index() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (old, waiting) = mail_after_interrupted_start(&scene);
    let blocks = |id| pending::allocated_bytes(&scene.mailbox.folder, id).unwrap();
    let expected = blocks(waiting);
    let due = delivery_tests::due();
    scene.change(|schedule| {
        schedule.counts.allocated_bytes = expected + blocks(old);
        schedule.wake = Some(ArmedWake {
            armed_for: due,
            unit:      "pass".to_owned(),
            version:   schedule.version + 1,
            state:     WakeState::Confirmed,
        });
    });
    let folder = &scene.mailbox.folder;
    let records = || {
        [
            fs::read(fixture::schedule_file(folder)).unwrap(),
            fs::read(folder.join(INDEX_FILE)).unwrap(),
        ]
    };
    let before = records();
    start(&scene, 1);
    assert!(!scene.body_file(old).exists());
    assert!(scene.body_file(waiting).is_file());
    assert_eq!(records(), before);
}

#[test]
fn a_start_with_no_linked_text_needs_no_index() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let waiting = scene.add_new("waiting", delivery_tests::arrival()).id;
    fs::create_dir(scene.mailbox.folder.join(MOVED_FOLDER)).unwrap();
    fs::write(scene.mailbox.folder.join(INDEX_FILE), b"{").unwrap();
    start(&scene, 0);
    assert!(scene.body_file(waiting).is_file());
}

#[test]
fn a_start_keeps_unrelated_and_protected_pending_files() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let indexed = scene.add_new("indexed", delivery_tests::arrival()).id;
    scene.reserve_urgent(
        delivery_tests::WriterState::Running,
        delivery_tests::arrival(),
    );
    let reserved = scene.state().0.reservations[0].id;
    let moved = scene.mailbox.folder.join(MOVED_FOLDER);
    fs::create_dir(&moved).unwrap();
    let alone = scene.body_file(MessageId::new());
    let copy = MessageId::new();
    let unknown = scene.body_file(indexed).with_file_name("unknown.json");
    let files = [
        &alone,
        &scene.body_file(copy),
        &scene.body_file(reserved),
        &unknown,
    ];
    for file in files {
        fs::write(file, b"x").unwrap();
    }
    fs::copy(scene.body_file(copy), moved_path(&scene, copy)).unwrap();
    for id in [indexed, reserved] {
        fs::hard_link(scene.body_file(id), moved_path(&scene, id)).unwrap();
    }
    fs::hard_link(&unknown, moved.join("unknown.json")).unwrap();
    let finished = MessageId::new();
    fs::write(moved_path(&scene, finished), b"moved").unwrap();
    fs::hard_link(moved_path(&scene, finished), scene.body_file(finished)).unwrap();
    start(&scene, 1);
    assert!(!scene.body_file(finished).exists());
    assert_eq!(fs::read(moved_path(&scene, finished)).unwrap(), b"moved");
    assert!(scene.body_file(indexed).is_file());
    for file in files {
        assert_eq!(fs::read(file).unwrap(), b"x");
    }
}

#[test]
fn a_move_keeps_unreadable_and_changed_texts_without_delivering_them() {
    let machine = wake::Machine::new();
    let scene = Scene::open(machine.fixture.root());
    let unreadable = scene.add_new("unreadable", delivery_tests::arrival());
    let mut changed = scene.add_new("original", delivery_tests::arrival());
    let good = scene.add_new("waiting", delivery_tests::arrival());
    let permissions = fs::metadata(scene.body_file(unreadable.id))
        .unwrap()
        .permissions();
    fixture::make_unreadable(&scene.body_file(unreadable.id));
    changed.body = "changed".to_owned();
    fs::write(
        scene.body_file(changed.id),
        serde_json::to_vec(&changed).unwrap(),
    )
    .unwrap();
    let lines = list(&scene);
    assert_eq!(lines[0]["waiting"], 1);
    assert_eq!(lines[0]["failed"], 2);
    assert_eq!(lines[1]["message"], json!(good));
    for message in [&unreadable, &changed] {
        let id = message.id;
        let line = lines.iter().find(|line| line["id"] == json!(id)).unwrap();
        assert_eq!(line["kind"], "failed");
        assert_eq!(line.get("from"), Some(&Value::Null));
        assert_eq!(line["sender_key"], json!(SenderKey::from(message)));
    }
    // The other service has the good text before the file loses its read permission.
    fixture::make_unreadable(&scene.body_file(good.id));
    start(&scene, 3);
    assert_eq!(scene.state().1.entries, Vec::<IndexEntry>::new());
    for id in [unreadable.id, good.id] {
        fs::set_permissions(moved_path(&scene, id), permissions.clone()).unwrap();
    }
    let transport = ScriptedTransport::new();
    machine.pass(
        &scene,
        &transport,
        delivery_tests::due().plus(Duration::from_hours(1)),
    );
    assert_eq!(transport.count(), 0);
    for message in [changed, unreadable, good] {
        assert!(!scene.body_file(message.id).exists());
        assert_eq!(moved_body(&scene, message.id), message);
    }
}

#[test]
fn a_missing_text_stays_for_the_pass_and_a_link_conflict_stops_the_start() {
    let machine = wake::Machine::new();
    let scene = Scene::open(machine.fixture.root());
    let absent = scene.add_new("absent", delivery_tests::arrival());
    let waiting = scene.add_new("waiting", delivery_tests::arrival());
    assert_eq!(list(&scene)[0]["waiting"], 2);
    fs::remove_file(scene.body_file(absent.id)).unwrap();
    fs::create_dir(scene.mailbox.folder.join(MOVED_FOLDER)).unwrap();
    let conflict = moved_path(&scene, waiting.id);
    fs::write(&conflict, "other text").unwrap();
    let before = scene.state();
    assert!(transfer(&scene).start().is_err());
    assert_eq!(scene.state(), before);
    assert_eq!(fs::read_to_string(&conflict).unwrap(), "other text");
    fs::remove_file(conflict).unwrap();
    start(&scene, 1);
    assert!(scene.state().1.find(absent.id).is_some());
    let transport = ScriptedTransport::new();
    machine.pass(
        &scene,
        &transport,
        delivery_tests::due().plus(Duration::from_hours(1)),
    );
    assert_eq!(transport.count(), 0);
    assert_eq!(scene.receipt(absent.id), Some(ReceiptResult::Failed));
    assert_eq!(moved_body(&scene, waiting.id), waiting);
}

#[test]
fn a_late_write_stays_uncertain_until_a_receipt_check() {
    for (answer, restart) in [
        (WRITTEN, false),
        (WRITTEN, true),
        (SubmitResult::Submitted, false),
        (SubmitResult::Submitted, true),
    ] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let message = scene.add_new("body", delivery_tests::arrival());
        let stop = || {
            assert!(matches!(
                transfer(&scene).stop().unwrap(),
                Stopped::Attempt(_)
            ));
        };
        let transport = ScriptedTransport {
            on_write: &stop,
            asks: Asks::Never,
            ..ScriptedTransport::with(&[answer], &[])
        };
        let result = scene
            .deliver(
                &transport,
                &delivery_tests::select(&[&message]),
                delivery_tests::due(),
            )
            .unwrap();
        assert!(matches!(result, Delivered::Submitted));
        assert!(matches!(scene.claims()[..], [StoredClaim::Submitting(_)]));
        let lines = list(&scene);
        assert_eq!(lines[0]["uncertain"], 1);
        assert_eq!(lines[1]["kind"], "uncertain");
        assert_eq!(lines[1]["from"], json!(message.from));
        if restart {
            start(&scene, 0);
        }
        let proof = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
        let checked = scene
            .check(&proof, scene.delivery(), scene.next_checks()[0].1)
            .unwrap();
        assert!(matches!(checked, Delivered::Confirmed));
        assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
    }
}

fn rejected(scene: &Scene) -> StoredMessage {
    let message = scene.add_new("retry", delivery_tests::arrival());
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    let result = scene
        .deliver(
            &transport,
            &delivery_tests::select(&[&message]),
            delivery_tests::due(),
        )
        .unwrap();
    let retry_at = delivery_tests::due().plus(scene.settings.delivery.retry_delays[0]);
    assert!(matches!(result, Delivered::Rejected(Retry::AfterRefusal(at)) if at == retry_at));
    message
}

#[test]
fn a_stop_prevents_a_selected_batch_an_immediate_delivery_and_a_retry() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let retry = rejected(&scene);
    let delivery = scene.delivery();
    let first = scene.add_urgent("urgent", delivery_tests::arrival());
    let selected = [
        Mail::Oldest(Priority::Urgent),
        delivery_tests::select(&[&first]),
    ];
    let lines = list(&scene);
    assert_eq!(lines[0]["waiting"], 2);
    let mut ordered = [&retry, &first];
    ordered.sort_by_key(|message| message.id);
    assert_eq!(lines[1]["message"], json!(ordered[0]));
    assert_eq!(lines[2]["message"], json!(ordered[1]));
    let transport = ScriptedTransport::new();
    let later = delivery_tests::due().plus(Duration::from_hours(1));
    for mail in selected {
        assert!(matches!(
            scene.deliver(&transport, &mail, later),
            Ok(Delivered::Postponed)
        ));
    }
    assert!(matches!(
        scene.retry(&transport, delivery, later),
        Ok(Delivered::Postponed)
    ));
    assert_eq!(transport.count(), 0);
    assert_eq!(list(&scene), lines);
    start(&scene, 2);
    assert_eq!(scene.generation(), 3);
    assert_eq!(scene.claims(), Vec::<StoredClaim>::new());
    let (schedule, index) = scene.state();
    assert_eq!(index.entries, Vec::<IndexEntry>::new());
    assert_eq!(schedule.counts.urgent.messages, 0);
    assert_eq!(schedule.counts.routine.messages, 0);
    for message in [first, retry] {
        assert_eq!(moved_body(&scene, message.id), message);
        assert!(!scene.body_file(message.id).exists());
    }
}

#[test]
fn an_old_pass_and_an_immediate_delivery_cannot_send_moved_mail() {
    // The immediate delivery reads the state folder and timer programs from its environment.
    let now = delivery_tests::due().plus(Duration::from_hours(1));
    if let Some(body) = env::var_os("COURIER_TEST_MOVED_BODY") {
        let root = super::root().unwrap();
        let body = Path::new(&body);
        assert!(body.starts_with(&root));
        let message = serde_json::from_slice(&fs::read(body).unwrap()).unwrap();
        let transport = ScriptedTransport::new();
        let result = super::deliver_now(
            &message,
            &transport,
            &|_, _| Ok(delivery_tests::active_recipient()),
            now,
            &fixture::settings(&root),
            &mut fixture::budget(),
        );
        delivery_tests::assert_not_waiting(&result);
        assert_eq!(transport.count(), 0);
        return;
    }
    let machine = wake::Machine::new();
    let scene = Scene::open(machine.fixture.root());
    let message = rejected(&scene);
    let transport = ScriptedTransport::new();
    let claim = recovery_tests::claim_file(&scene);
    let before = fs::read(&claim).unwrap();
    pass::retry_across_move(&scene, &transport, now, || {
        list(&scene);
        start(&scene, 1);
        // The index and schedule reached the disk before the removal of the old names.
        fs::write(&claim, &before).unwrap();
        let body = scene.body_file(message.id);
        fs::hard_link(moved_path(&scene, message.id), body).unwrap();
    });
    assert_eq!(fs::read(&claim).unwrap(), before);
    let home = fixture::folder();
    let state = home.path().join(PROGRAM);
    unix::fs::symlink(machine.fixture.state_root(), &state).unwrap();
    let body = scene.body_file(message.id);
    let relative = body.strip_prefix(machine.fixture.state_root()).unwrap();
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "mailbox::transfer_tests::an_old_pass_and_an_immediate_delivery_cannot_send_moved_mail",
        ])
        .env("XDG_STATE_HOME", home.path())
        .env("PATH", machine.programs.path())
        .env("COURIER_TEST_MOVED_BODY", state.join(relative))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("1 passed")
    );
    assert_eq!(transport.count(), 0);
    machine.pass(&scene, &transport, now);
    assert_eq!(transport.count(), 0);
    assert_eq!(scene.claims(), Vec::<StoredClaim>::new());
    assert_eq!(moved_body(&scene, message.id), message);
}

fn moved_path(scene: &Scene, id: MessageId) -> PathBuf {
    scene
        .mailbox
        .folder
        .join(MOVED_FOLDER)
        .join(format!("{id}{RECORD_SUFFIX}"))
}

fn moved_body(scene: &Scene, id: MessageId) -> StoredMessage {
    serde_json::from_slice(&fs::read(moved_path(scene, id)).unwrap()).unwrap()
}

fn copies(root: &Path, folder: &Path, step: impl FnOnce()) -> u32 {
    let mode = FlushMode::Copied {
        state:  root.to_owned(),
        copies: folder.to_owned(),
    };
    let ((), flushes) = fixture::with_flushes(mode, step);
    assert!(flushes > 0);
    flushes
}

/// The fixture copies each name to a separate file. Restore the link after checking both texts.
fn restore_link(scene: &Scene, message: &StoredMessage) {
    let pending = scene.body_file(message.id);
    let moved = moved_path(scene, message.id);
    if pending.exists() && moved.exists() {
        assert_eq!(fs::read(&pending).unwrap(), fs::read(&moved).unwrap());
        fs::remove_file(&pending).unwrap();
        fs::hard_link(moved, pending).unwrap();
    }
}

#[test]
fn a_move_removes_only_failures_and_keeps_an_empty_page() {
    for result in [
        ReceiptResult::Confirmed,
        ReceiptResult::Failed,
        ReceiptResult::Rejected,
    ] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let message = scene.add_new("body", delivery_tests::arrival());
        let (schedule, index) = scene.state();
        let pages = schedule.receipt_pages;
        let file = receipts::file_name(receipts::page_of(message.id, pages), message.priority);
        let entry = ReceiptEntry::new(
            &index.entries[0],
            scene.mailbox.id(),
            DeliveryId::new(),
            result,
            delivery_tests::due(),
            &scene.settings,
        );
        let budget = &mut fixture::budget();
        let lock = scene.mailbox.lock(budget).unwrap();
        receipts::record(&lock, &[entry], pages, budget).unwrap();
        let remove = || {
            receipts::remove_failures(&lock, index.entries.iter(), pages, &mut fixture::budget())
                .unwrap();
        };
        let ((), writes) = fixture::with_flushes(FlushMode::Counted, remove);
        assert_eq!(writes == 0, result == ReceiptResult::Confirmed);
        assert!(lock.folder().join(file).is_file());
        assert_eq!(
            scene.receipt(message.id),
            (result == ReceiptResult::Confirmed).then_some(result)
        );
        let ((), repeated) = fixture::with_flushes(FlushMode::Counted, remove);
        assert_eq!(repeated, 0);
    }
}

#[test]
fn a_move_after_an_owner_retry_refuses_the_id_and_keeps_the_other_receipt() {
    for (damaged, two_pages) in [(false, false), (true, false), (false, true)] {
        let fixture = Fixture::new();
        let (scene, message) = review::restarted(&fixture);
        let pages = scene.state().0.receipt_pages;
        let page = receipts::page_of(message.id, pages);
        let neighbour = receipts_tests::ids(0)
            .find(|id| receipts::page_of(*id, pages) == page)
            .unwrap();
        let (timers, _programs) = fixture::scripted(STARTS);
        let mut messages = vec![message.clone()];
        if two_pages {
            assert!(pages.get() > 1);
            let mut second = fixture::message("second");
            second.id = receipts_tests::ids(0)
                .find(|id| receipts::page_of(*id, pages) != page)
                .unwrap();
            review::restart_another(&scene, &second, &timers);
            messages.push(second);
        }
        let now = delivery_tests::due();
        let later = now.plus(Duration::from_hours(1));
        cleanup_tests::record(&scene, &[neighbour], message.priority, later);
        assert_eq!(list(&scene)[0]["waiting"], messages.len());
        let repeat = |copy: &Scene, message: &StoredMessage| {
            let request = AdmitRequest {
                message:    message.clone(),
                quiet:      scene.recipient.quiet,
                hold:       scene.recipient.hold,
                protection: Protection::Normal,
            };

            admission::admit(
                &copy.mailbox,
                &request,
                now,
                &timers,
                &copy.settings,
                &mut fixture::budget(),
            )
        };
        if damaged {
            let file = scene
                .mailbox
                .folder
                .join(receipts::file_name(page, message.priority));
            let before = scene.state().0.counts.receipts.entries;
            fs::write(&file, b"{").unwrap();
            start(&scene, messages.len());
            assert_eq!(fs::read(&file).unwrap(), b"{");
            assert_eq!(moved_body(&scene, message.id), message);
            assert!(
                matches!(repeat(&scene, &message), Err(AdmitRefusal::Storage(MailboxError::Receipt(error))) if error.is_damaged())
            );
            let (schedule, index) = scene.state();
            assert_eq!(schedule.counts.receipts.entries, before);
            assert_eq!(index.entries, Vec::<IndexEntry>::new());
            assert!(!scene.body_file(message.id).exists());
            continue;
        }
        check_move_at_each_flush(&fixture, &scene, &messages, neighbour, &repeat);
        for (time, count) in [(now, 1), (later, 0)] {
            cleanup_tests::clean(&scene, cleanup_tests::end_of(&scene, time));
            assert_eq!(scene.state().0.counts.receipts.entries, count);
            for moved in &messages {
                assert_eq!(scene.receipt(moved.id), None);
            }
            assert_eq!(
                scene.receipt(neighbour),
                (count == 1).then_some(ReceiptResult::Confirmed)
            );
        }
    }
}

fn check_move_at_each_flush(
    fixture: &Fixture,
    scene: &Scene,
    messages: &[StoredMessage],
    neighbour: MessageId,
    repeat: &impl Fn(&Scene, &StoredMessage) -> Result<Admitted, AdmitRefusal>,
) {
    let now = delivery_tests::due();
    let two_pages = messages.len() == 2;
    let snapshots = fixture::folder();
    let flushes = copies(fixture.root(), snapshots.path(), || {
        start(scene, messages.len());
    });
    for moved in messages {
        assert!(matches!(repeat(scene, moved), Err(AdmitRefusal::IdReused)));
    }
    let mut removed_before_commit = false;
    let mut between_pages = false;
    for flush in 1..=flushes {
        let copy = Scene::open(&snapshots.path().join(flush.to_string()));
        for moved in messages {
            restore_link(&copy, moved);
        }
        let remaining = messages
            .iter()
            .filter(|m| copy.receipt(m.id) == Some(ReceiptResult::Failed))
            .count();
        between_pages |= two_pages && remaining == 1;
        recovery_tests::recover(&copy, now, cleanup_tests::limit(&copy)).unwrap();
        let (schedule, index) = copy.state();
        assert_eq!(schedule.counts.receipts.entries, 1);
        assert_eq!(copy.receipt(neighbour), Some(ReceiptResult::Confirmed));
        for moved in messages {
            let result = repeat(&copy, moved);
            if index.find(moved.id).is_some() {
                removed_before_commit |= copy.receipt(moved.id).is_none();
                assert!(matches!(result, Ok(Admitted::AlreadyStored(_))));
            } else {
                match schedule.writer_state() {
                    WriterState::Stopped => {
                        assert!(matches!(result, Err(AdmitRefusal::StaleGeneration)));
                    },
                    WriterState::Taking => assert!(matches!(result, Err(AdmitRefusal::IdReused))),
                }
            }
        }
        assert_eq!(copy.state().1, index);
        let unfinished = messages
            .iter()
            .filter(|message| copy.body_file(message.id).exists())
            .count();
        start(&copy, unfinished);
        for moved in messages {
            assert_eq!(moved_body(&copy, moved.id), *moved);
            assert_eq!(copy.receipt(moved.id), None);
            assert!(matches!(repeat(&copy, moved), Err(AdmitRefusal::IdReused)));
        }
        assert_eq!(copy.state().1.entries, Vec::<IndexEntry>::new());
        assert_eq!(copy.receipt(neighbour), Some(ReceiptResult::Confirmed));
        assert_eq!(copy.state().0.counts.receipts.entries, 1);
    }
    assert!(removed_before_commit);
    assert_eq!(between_pages, two_pages);
}

#[test]
fn each_flush_keeps_the_waiting_text_and_the_direct_check() {
    let machine = wake::Machine::new();
    let fixture = &machine.fixture;
    let scene = Scene::open(fixture.root());
    let message = rejected(&scene);
    let mut direct = fixture::message("direct");
    direct.priority = Priority::Urgent;
    let native = "codex:11111111-1111-4111-8111-111111111111";
    let (timers, programs) = fixture::scripted(STARTS);
    let store = || {
        let mail = UnprovenMail {
            message:         &direct,
            destination:     &delivery_tests::destination(native),
            submission:      &Submission {
                delivery: DeliveryId::new(),
                checksum: Checksum::of(&direct.body),
                text:     direct.body.clone(),
            },
            route:           delivery_tests::route(native),
            queue_row:       QueueRow::NotSeen,
            submitted_at:    delivery_tests::due(),
            read_bytes_left: scene.settings.delivery.read_bytes,
        };
        direct::keep(
            fixture.root(),
            &mail,
            delivery_tests::due(),
            &timers,
            fixture::budget().deadline,
            &scene.settings,
        )
    };
    store().unwrap();
    assert_ne!(fixture::calls(programs.path()), Vec::<String>::new());
    let record = scene
        .claims()
        .into_iter()
        .find(|claim| matches!(claim, StoredClaim::Direct(_)))
        .unwrap();
    let before = fixture::folder();
    let stops = copies(fixture.root(), before.path(), || {
        assert_eq!(list(&scene)[0]["waiting"], 1);
    });
    assert!(matches!(
        store(),
        Err(KeepError::NoRecord(MailboxError::Stopped))
    ));
    let after = fixture::folder();
    let starts = copies(fixture.root(), after.path(), || start(&scene, 1));
    let mut recovered_move = false;
    for (folder, count, repeat_stop) in [(before, stops, true), (after, starts, false)] {
        for flush in 1..=count {
            let copy = Scene::open(&folder.path().join(flush.to_string()));
            restore_link(&copy, &message);
            if repeat_stop {
                assert_eq!(list(&copy)[1]["message"], json!(message));
            }
            let index = Index::read(&copy.mailbox.folder, &mut fixture::budget()).unwrap();
            if index.entries.is_empty()
                && copy
                    .claims()
                    .iter()
                    .any(|claim| matches!(claim, StoredClaim::Rejected(_)))
            {
                recovered_move = true;
                recovery_tests::recover(&copy, delivery_tests::due(), cleanup_tests::limit(&copy))
                    .unwrap();
                assert_eq!(copy.claims().as_slice(), std::slice::from_ref(&record));
            }
            start(&copy, usize::from(copy.body_file(message.id).exists()));
            recovery_tests::recover(&copy, delivery_tests::due(), cleanup_tests::limit(&copy))
                .unwrap();
            assert_eq!(moved_body(&copy, message.id), message);
            assert_eq!(copy.claims().as_slice(), std::slice::from_ref(&record));
            let (schedule, index) = copy.state();
            assert_eq!(schedule.writer_generation, 3);
            assert_eq!(index.entries, Vec::<IndexEntry>::new());
            assert!(schedule.deadlines.receipt_check.is_some());
            assert_eq!(schedule.deadlines.retry, None);
        }
    }
    assert!(recovered_move);
    let last = delivery_tests::due().plus(*scene.settings.receipts.check_ages.last().unwrap());
    let transport = ScriptedTransport::new();
    machine.pass(&scene, &transport, last);
    assert_eq!(transport.count(), 0);
    assert_eq!(scene.claims(), Vec::<StoredClaim>::new());
    let alerts = wake::alerts(&machine);
    assert_eq!(alerts.len(), 1);
    assert!(alerts[0].contains(&format!("Direct message {}", direct.id)));
    assert!(alerts[0].contains("The last check did not end"));
}

#[test]
fn cleanup_keeps_a_stopped_mailbox_without_a_staff_index() {
    let Some(folder) = env::var_os("COURIER_TEST_CLEANUP_FOLDER") else {
        let folder = fixture::folder();
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "mailbox::transfer_tests::cleanup_keeps_a_stopped_mailbox_without_a_staff_index",
            ])
            .env("COURIER_TEST_CLEANUP_FOLDER", folder.path())
            .env("STAFF_FILE", folder.path().join("staff.json"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("1 passed")
        );
        return;
    };
    let folder = Path::new(&folder);
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings = shared_fixture::settings(folder);
    let record = json!({"rows": [{
        "id": fixture::MAILBOX.strip_prefix("staff-").unwrap(),
        "kind": "unit",
        "name": "builder",
        "family": "claude",
        "worktree": {"machine": shared_fixture::SERVER},
    }]});
    fs::write(folder.join("staff.json"), record.to_string()).unwrap();
    let index = folder.join("staff.index.json");
    list(&scene);
    let before = scene.state().0;
    assert_eq!(before.writer_state(), WriterState::Stopped);
    let clean = |now| {
        let terms = Terms {
            settings: &scene.settings,
            now,
            quiet: Duration::ZERO,
        };
        cleanup::clean(
            &scene.mailbox,
            terms,
            cleanup_tests::limit(&scene),
            &mut fixture::budget(),
        )
        .unwrap()
    };
    assert!(!index.exists());
    let result = clean(before.cleanup_due().unwrap());
    assert!(!index.exists(), "cleanup built the staff index");
    assert_eq!(result, CleanupStep::Done);
    let after = scene.state().0;
    assert_eq!(after.writer_generation, before.writer_generation);
    assert_eq!(after.writer_state(), before.writer_state());

    let address = Address::from(scene.mailbox.id());
    let recipient =
        routing::resolve_here(&address, &scene.settings, &mut fixture::budget()).unwrap();
    assert_eq!(recipient.mail_service, MailService::Old);
    assert!(index.is_file());
    assert_eq!(clean(after.cleanup_due().unwrap()), CleanupStep::Emptied);
}

#[test]
fn cleanup_needs_the_old_route_and_an_empty_archive() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    list(&scene);
    let now = scene.state().0.cleanup_due().unwrap();
    let clean = |service: Result<MailService, RoutingError>| {
        let terms = Terms {
            settings: &scene.settings,
            now,
            quiet: Duration::ZERO,
        };
        cleanup::clean_with_service(
            &scene.mailbox,
            terms,
            cleanup_tests::limit(&scene),
            &mut fixture::budget(),
            &|_, _, _| service.as_ref().copied().map_err(|_| RoutingError::NoIndex),
        )
        .unwrap()
    };
    assert_eq!(clean(Ok(MailService::Courier)), CleanupStep::Done);
    assert!(scene.state().0.cleanup_due().unwrap() > now);
    assert_eq!(clean(Err(RoutingError::NoIndex)), CleanupStep::Done);
    let moved = scene.mailbox.folder.join(MOVED_FOLDER);
    fs::create_dir(&moved).unwrap();
    let file = moved.join("builder");
    fs::write(&file, "text").unwrap();
    assert_eq!(clean(Ok(MailService::Old)), CleanupStep::Done);
    assert_eq!(fs::read_to_string(&file).unwrap(), "text");
    fs::remove_file(file).unwrap();
    assert_eq!(clean(Ok(MailService::Old)), CleanupStep::Emptied);
    assert!(moved.is_dir());
}
