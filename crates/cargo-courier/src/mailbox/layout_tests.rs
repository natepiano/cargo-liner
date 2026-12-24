//! Scenarios of the lock, the versions, the counts and the files of one mailbox.

use std::env;
use std::fs;
use std::io;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use serde_json::json;

use super::MailboxError;
use super::capacity;
use super::capacity::Admission;
use super::capacity::CapacityError;
use super::capacity::RebuildNext;
use super::constants::INDEX_FILE;
use super::constants::PENDING_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::constants::TEMPORARY_FOLDER;
use super::durable;
use super::durable::DurableError;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::fixture::WAIT;
use super::fixture::message;
use super::fixture::stored;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::LockError;
use super::lock::MailboxLock;
use super::pending;
use super::pending::PendingError;
use super::schedule::NoticeCondition;
use super::schedule::NoticeState;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::ScheduleError;
use crate::budget::Deadline;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::wake::timer::ArmedWake;

const HELD_FILE: &str = "held";
const LOCK_FOLDER: &str = "COURIER_TEST_LOCK_FOLDER";

#[test]
fn two_threads_never_hold_the_lock_together() {
    let folder = fixture::folder();
    let holders = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                for _ in 0..20 {
                    let _lock = MailboxLock::acquire(folder.path(), WAIT).unwrap();
                    assert_eq!(holders.fetch_add(1, Ordering::SeqCst), 0);
                    thread::yield_now();
                    assert_eq!(holders.fetch_sub(1, Ordering::SeqCst), 1);
                }
            });
        }
    });
}

/// The second process of `a_process_that_stops_releases_the_lock`. Without the variable of that
/// test it does nothing.
#[test]
fn hold_the_lock_for_the_other_test() {
    let Some(folder) = env::var_os(LOCK_FOLDER) else {
        return;
    };
    let folder = Path::new(&folder);
    let _lock = MailboxLock::acquire(folder, WAIT).unwrap();
    fs::write(folder.join(HELD_FILE), "").unwrap();
    // The other test stops this process. The end of the input also ends it.
    io::stdin().read_to_end(&mut Vec::new()).unwrap();
}

#[test]
fn a_process_that_stops_releases_the_lock() {
    let folder = fixture::folder();
    let mut child = Command::new(env::current_exe().unwrap())
        .args([
            "--exact",
            "mailbox::layout_tests::hold_the_lock_for_the_other_test",
        ])
        .env(LOCK_FOLDER, folder.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !folder.path().join(HELD_FILE).exists() && start.elapsed() < WAIT {
        thread::sleep(Duration::from_millis(1));
    }
    let second = MailboxLock::acquire(folder.path(), Duration::ZERO);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(second, Err(LockError::Busy)), "{second:?}");
    MailboxLock::acquire(folder.path(), WAIT).unwrap();
}

#[test]
fn a_replaced_schedule_admits_no_second_holder() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let (schedule, _) = mailbox.read(&lock, &mut fixture.budget).unwrap();
    let version = schedule.version;
    schedule
        .commit(&lock, version, &mut fixture.budget)
        .unwrap();
    assert!(matches!(
        MailboxLock::acquire(&mailbox.folder, Duration::ZERO),
        Err(LockError::Busy)
    ));
    drop(lock);
    MailboxLock::acquire(&mailbox.folder, WAIT).unwrap();
}

#[test]
fn a_new_mailbox_has_the_first_layout() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    assert_eq!(
        stored(&mailbox.folder, SCHEDULE_FILE),
        json!({
            "layout": 1, "version": 1, "index_version": 1, "writer_generation": 1,
            "batch_start": null, "last_user_prompt": null, "prompt_holds": [],
            "deadlines": {
                "delivery": null, "receipt_check": null, "retry": null, "notice": null,
                "cleanup": null,
            },
            "wake": null,
            "reservations": [],
            "counts": {
                "routine": { "messages": 0, "bytes": 0 },
                "urgent": { "messages": 0, "bytes": 0 },
                "receipts": { "entries": 0 },
                "allocated_bytes": 0,
            },
            "cleanup_position": null,
            "notices": [],
        })
    );
    assert_eq!(
        stored(&mailbox.folder, INDEX_FILE),
        json!({ "version": 1, "entries": [] })
    );
}

#[test]
fn a_stale_commit_keeps_the_stored_deadline() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (first, _) = mailbox.read(&lock, budget).unwrap();
    let read_version = first.version;
    let mut second = first.clone();

    let start = fixture::time("2026-02-28T10:00:00Z");
    let early = start.plus(Duration::from_secs(7));
    let mut first = first;
    first.deadlines.delivery = Some(early);
    let first = first.commit(&lock, read_version, budget).unwrap();
    assert_eq!(first.version, read_version + 1);

    second.deadlines.delivery = Some(start.plus(Duration::from_mins(15)));
    let error = second.commit(&lock, read_version, budget).unwrap_err();
    assert!(
        matches!(
            error,
            ScheduleError::Stale {
                read:   1,
                stored: 2,
            }
        ),
        "{error}"
    );
    let stored = Schedule::read(&mailbox.folder, budget).unwrap();
    assert_eq!(stored.earliest_deadline(), Some(early));
}

#[test]
fn the_index_and_the_schedule_change_together() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (mut schedule, mut index) = mailbox.read(&lock, budget).unwrap();
    for body in ["first", "second"] {
        index
            .entries
            .push(fixture::publish(&lock, &message(body), Priority::Routine));
        let version = schedule.version;
        (schedule, index) = schedule
            .commit_with_index(index, &lock, version, budget)
            .unwrap();
        assert_eq!(schedule.version, version + 1);
        assert_eq!(index.version, schedule.version);
        assert_eq!(
            mailbox.read(&lock, budget).unwrap(),
            (schedule.clone(), index.clone())
        );
    }

    // A change of the schedule alone leaves the index.
    let version = schedule.version;
    let schedule = schedule.commit(&lock, version, budget).unwrap();
    assert_eq!(
        mailbox.read(&lock, budget).unwrap(),
        (schedule.clone(), index.clone())
    );

    // The writer stops after the index and before the schedule.
    index.version = schedule.version + 1;
    let bytes = serde_json::to_vec(&index).unwrap();
    durable::replace(&lock, &mailbox.folder.join(INDEX_FILE), &bytes).unwrap();
    assert!(matches!(
        mailbox.read(&lock, budget),
        Err(MailboxError::Inconsistent { .. })
    ));
}

#[test]
fn a_transfer_refuses_the_earlier_writer() {
    let mut schedule = Schedule::first(1);
    let held = schedule.writer_generation;
    schedule.require_generation(held).unwrap();
    schedule.writer_generation += 1;
    assert!(matches!(
        schedule.require_generation(held),
        Err(ScheduleError::Superseded {
            held:   1,
            stored: 2,
        })
    ));
}

#[test]
fn a_newer_layout_is_refused_with_its_unknown_fields() {
    let mut fixture = Fixture::new();
    let folder = fixture.open().unwrap().folder;
    fs::write(folder.join(SCHEDULE_FILE), r#"{"layout":2,"other":{}}"#).unwrap();
    let error = fixture.open().unwrap_err();
    assert!(matches!(error, MailboxError::NewerLayout(2)), "{error}");
}

#[test]
fn an_index_with_mail_and_no_schedule_is_kept() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let index = Index {
        version: 4,
        entries: vec![fixture::publish(&lock, &message("body"), Priority::Routine)],
    };
    let bytes = serde_json::to_vec(&index).unwrap();
    durable::replace(&lock, &mailbox.folder.join(INDEX_FILE), &bytes).unwrap();
    durable::remove(&lock, &[mailbox.folder.join(SCHEDULE_FILE)]).unwrap();
    drop(lock);

    let error = fixture.open().unwrap_err();
    assert!(matches!(error, MailboxError::ScheduleMissing), "{error}");
    assert_eq!(mailbox.index(&mut fixture.budget).unwrap(), index);
}

#[test]
fn an_entry_has_a_fixed_form() {
    let delivery = DeliveryId::new();
    let message = message("body");
    let folder = fixture::folder();
    for name in [PENDING_FOLDER, TEMPORARY_FOLDER] {
        fs::create_dir(folder.path().join(name)).unwrap();
    }
    let lock = MailboxLock::acquire(folder.path(), WAIT).unwrap();
    let pending = fixture::publish(&lock, &message, Priority::Routine);
    let claimed = IndexEntry {
        state: EntryState::Claimed(delivery),
        ..pending.clone()
    };
    for (entry, state, delivery) in [
        (&pending, "pending", Value::Null),
        (&claimed, "claimed", json!(delivery)),
    ] {
        let value = json!({
            "id": message.id,
            "priority": "routine",
            "bytes": entry.bytes,
            "checksum": "sha256:230d8358dc8e8890b4c58deeb62912ee2f20357ae92a5cc861b98e68fe31acb5",
            "sent_at": "2026-02-28T10:00:00.000000Z",
            "sender": "session:a",
            "state": state,
            "delivery": delivery,
        });
        assert_eq!(serde_json::to_value(entry).unwrap(), value);
        assert_eq!(serde_json::from_value::<IndexEntry>(value).unwrap(), *entry);
    }
    let mut value = serde_json::to_value(&claimed).unwrap();
    value["delivery"] = Value::Null;
    assert!(serde_json::from_value::<IndexEntry>(value).is_err());

    let index = Index {
        version: 1,
        entries: vec![claimed, pending.clone()],
    };
    assert_eq!(index.oldest_unclaimed(Priority::Routine), Some(&pending));
    assert_eq!(index.oldest_unclaimed(Priority::Urgent), None);
    assert_eq!(index.find(MessageId::new()), None);
}

#[test]
fn a_published_message_is_never_replaced() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let message = message("First line.\nSecond \"line\".");
    let entry = fixture::publish(&lock, &message, Priority::Routine);
    let again = pending::write_temporary(&mailbox.folder, message.id, b"other").unwrap();
    assert!(matches!(
        again.publish(&lock),
        Err(PendingError::Durable(DurableError::Exists(_)))
    ));
    assert_eq!(
        pending::read(&mailbox.folder, entry.id, &mut fixture.budget).unwrap(),
        message
    );
}

#[test]
fn each_priority_has_its_own_room() {
    let settings = Fixture::new().settings;
    let admit = |messages: (u64, u64), bytes: (u64, u64), priority, size| {
        let mut schedule = Schedule::first(1);
        schedule.counts.routine.messages = messages.0;
        schedule.counts.urgent.messages = messages.1;
        schedule.counts.routine.bytes = bytes.0;
        schedule.counts.urgent.bytes = bytes.1;
        capacity::admission(&schedule, priority, size, &settings)
    };
    let (routine, urgent) = (2 * 1_024 * 1_024, 256 * 1_024);
    for (messages, bytes, size, routine_result, urgent_result) in [
        ((255, 7), (0, 0), 1, Admission::Fits, Admission::Fits),
        ((256, 7), (0, 0), 1, Admission::RoutineFull, Admission::Fits),
        (
            (0, 8),
            (0, 0),
            1,
            Admission::Fits,
            Admission::UrgentReserveFull,
        ),
        (
            (1, 1),
            (routine - 1, 0),
            1,
            Admission::Fits,
            Admission::Fits,
        ),
        (
            (1, 1),
            (routine, 0),
            1,
            Admission::RoutineFull,
            Admission::Fits,
        ),
        ((1, 1), (0, urgent - 1), 1, Admission::Fits, Admission::Fits),
        (
            (1, 1),
            (0, urgent),
            1,
            Admission::Fits,
            Admission::UrgentReserveFull,
        ),
        (
            (1, 1),
            (0, 0),
            u64::MAX,
            Admission::RoutineFull,
            Admission::UrgentReserveFull,
        ),
    ] {
        assert_eq!(
            admit(messages, bytes, Priority::Routine, size),
            routine_result
        );
        assert_eq!(
            admit(messages, bytes, Priority::Urgent, size),
            urgent_result
        );
    }
}

#[test]
fn a_recount_in_groups_gives_the_stored_counts() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (mut schedule, mut index) = mailbox.read(&lock, budget).unwrap();
    // One published file gives the form. The copies need no flush of the disk.
    let first = message("body");
    let entry = fixture::publish(&lock, &first, Priority::Routine);
    let pending = mailbox.folder.join(PENDING_FOLDER);
    let source = pending.join(format!("{}.json", first.id));
    index.entries.push(entry.clone());
    for count in 1..140 {
        let id = MessageId::new();
        fs::copy(&source, pending.join(format!("{id}.json"))).unwrap();
        let priority = if count % 20 == 0 {
            Priority::Urgent
        } else {
            Priority::Routine
        };
        index.entries.push(IndexEntry {
            id,
            priority,
            ..entry.clone()
        });
    }
    for entry in &index.entries {
        match entry.priority {
            Priority::Routine => schedule.counts.routine.add(entry.bytes),
            Priority::Urgent => schedule.counts.urgent.add(entry.bytes),
        }
    }
    schedule.reservations.push(Reservation {
        priority: Priority::Urgent,
        ..fixture::reservation(MessageId::new(), 500, &fixture.settings)
    });
    schedule.counts.urgent.add(500);
    let version = schedule.version;
    let (schedule, index) = schedule
        .commit_with_index(index, &lock, version, budget)
        .unwrap();
    assert_eq!(schedule.counts.urgent.messages, 7);

    let (mut routine, mut urgent) = ((0, 0), (0, 0));
    let (mut allocated, mut groups) = (0, 0);
    let mut after = None;
    loop {
        let step = capacity::rebuild(
            &lock,
            &schedule,
            &index,
            64,
            after.as_deref(),
            &budget.deadline,
        )
        .unwrap();
        routine.0 += step.routine.messages;
        routine.1 += step.routine.bytes;
        urgent.0 += step.urgent.messages;
        urgent.1 += step.urgent.bytes;
        allocated += step.allocated_bytes;
        groups += 1;
        match step.next {
            RebuildNext::After(file) => after = Some(file),
            RebuildNext::Done => break,
        }
    }
    let counts = &schedule.counts;
    assert_eq!(routine, (counts.routine.messages, counts.routine.bytes));
    assert_eq!(urgent, (counts.urgent.messages, counts.urgent.bytes));
    // 140 messages, the lock, the schedule and the index.
    assert_eq!(groups, 3);
    let files = fs::read_dir(&pending)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .chain([SCHEDULE_FILE, INDEX_FILE].map(|file| mailbox.folder.join(file)));
    let expected: u64 = files
        .map(|file| durable::allocated_bytes(&file).unwrap())
        .sum();
    assert_eq!(allocated, expected);
}

#[test]
fn a_recount_with_an_ended_deadline_stops() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let (schedule, index) = mailbox.read(&lock, &mut fixture.budget).unwrap();
    let ended = Deadline::after(Duration::ZERO);
    let error = capacity::rebuild(&lock, &schedule, &index, 64, None, &ended).unwrap_err();
    assert!(matches!(error, CapacityError::Deadline(_)), "{error}");
}

#[test]
fn a_damaged_size_does_not_overflow_a_count() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let (mut schedule, index) = mailbox.read(&lock, &mut fixture.budget).unwrap();
    let reservation = fixture::reservation(MessageId::new(), u64::MAX, &fixture.settings);
    schedule.reservations = vec![reservation.clone(), reservation];
    let deadline = &fixture.budget.deadline;
    let step = capacity::rebuild(&lock, &schedule, &index, 64, None, deadline).unwrap();
    assert_eq!((step.routine.messages, step.routine.bytes), (2, u64::MAX));
}

#[test]
fn each_change_of_a_file_is_flushed() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    // The new file, and then the folder with its name.
    let target = mailbox.folder.join(SCHEDULE_FILE);
    let (result, flushes) =
        fixture::with_flushes(FlushMode::Real, || durable::replace(&lock, &target, b"{}"));
    result.unwrap();
    assert_eq!(flushes, 2);
    assert_eq!(stored(&mailbox.folder, SCHEDULE_FILE), json!({}));
    let (_, flushes) = fixture::with_flushes(FlushMode::Real, || {
        fixture::publish(&lock, &message("body"), Priority::Routine)
    });
    assert_eq!(flushes, 2);
}

#[test]
fn a_notice_is_requested_one_time_until_its_condition_ends() {
    let mut schedule = Schedule::first(1);
    let now = fixture::time("2026-02-28T10:00:00Z");
    let delivery = DeliveryId::new();
    let failed = NoticeCondition::Failed { delivery };
    let uncertain = NoticeCondition::Uncertain { delivery };
    for condition in [failed, uncertain, failed] {
        schedule.request_notice(condition, now);
    }
    assert_eq!(schedule.deadlines.notice, Some(now));
    assert_eq!(
        serde_json::to_value(&schedule.notices).unwrap(),
        json!([
            { "condition": { "kind": "failed", "delivery": delivery }, "state": "open" },
            { "condition": { "kind": "uncertain", "delivery": delivery }, "state": "open" },
        ])
    );

    schedule.notices[1].state = NoticeState::Sent;
    schedule.clear_notice(failed);
    assert_eq!(schedule.notices.len(), 1);
    assert_eq!(schedule.deadlines.notice, None);
    // The condition continues and has its notice already.
    schedule.request_notice(uncertain, now);
    assert_eq!(schedule.deadlines.notice, None);
}

#[test]
fn a_later_writer_keeps_its_wake() {
    let mut schedule = Schedule::first(1);
    let early = fixture::time("2026-02-28T10:00:00Z");
    let late = early.plus(Duration::from_secs(1));
    let wake = |version, armed_for| ArmedWake {
        armed_for,
        unit: format!("wake-{version}"),
        version,
    };
    assert!(!schedule.has_wake_for(3, late, early));
    assert_eq!(schedule.keep_later_wake(wake(3, late)), None);
    // A wake of an earlier version covers only work that is not due before it.
    assert!(schedule.has_wake_for(4, late, early));
    assert!(!schedule.has_wake_for(4, early, early));
    assert_eq!(
        schedule.keep_later_wake(wake(4, early)),
        Some(wake(3, late))
    );
    // A pass armed its wake again after it read the work of version 3.
    assert_eq!(
        schedule.keep_later_wake(wake(3, early)),
        Some(wake(3, early))
    );
    assert_eq!(schedule.wake, Some(wake(4, early)));
    schedule.wake = Some(wake(5, late));
    assert!(schedule.has_wake_for(5, early, early));
    // The pass of a wake begins at its time or later, and it is over some time after that.
    assert!(schedule.has_wake_for(5, late, late));
    let later = late.plus(Duration::from_secs(1));
    assert!(!schedule.has_wake_for(5, later, later));
}

#[test]
fn a_prompt_moves_the_delivery_only_later() {
    let mut schedule = Schedule::first(1);
    let quiet = Duration::from_mins(15);
    let prompt = fixture::time("2026-02-28T10:12:00Z");
    schedule.record_prompt(prompt);
    assert_eq!(schedule.delivery_due(quiet), None);

    schedule.batch_start = Some(fixture::time("2026-02-28T10:00:00Z"));
    assert_eq!(
        schedule.delivery_due(quiet),
        Some(fixture::time("2026-02-28T10:27:00Z"))
    );
    schedule.record_prompt(fixture::time("2026-02-28T10:05:00Z"));
    assert_eq!(schedule.last_user_prompt, Some(prompt));

    // A prompt before the batch has no effect.
    schedule.batch_start = Some(fixture::time("2026-02-28T10:20:00Z"));
    assert_eq!(
        schedule.delivery_due(quiet),
        Some(fixture::time("2026-02-28T10:35:00Z"))
    );
}
