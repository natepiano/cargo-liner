//! Scenarios of the lock, the versions, the counts and the files of one mailbox.

use std::env;
use std::fs;
use std::fs::OpenOptions;
use std::io;
use std::io::Read;
use std::num::NonZeroU64;
use std::path::Path;
use std::process::Command;
use std::process::Stdio;
use std::sync::Barrier;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use serde_json::json;

use super::Mailbox;
use super::MailboxError;
use super::capacity;
use super::capacity::Admission;
use super::capacity::CapacityError;
use super::capacity::RebuildNext;
use super::constants::DELIVERY_FOLDER;
use super::constants::INDEX_FILE;
use super::constants::MAILBOX_MESSAGES;
use super::constants::MAILBOXES_FOLDER;
use super::constants::PENDING_FOLDER;
use super::constants::RECEIPTS_FOLDER;
use super::constants::RECOUNT_FILES;
use super::constants::ROUTINE_RECEIPTS_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::constants::SCHEDULE_HEAD_BYTES;
use super::constants::SCHEDULE_LIMITS;
use super::constants::TEMPORARY_FOLDER;
use super::constants::URGENT_RECEIPTS_FOLDER;
use super::durable;
use super::durable::DurableError;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::fixture::MAILBOX;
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
use super::record;
use super::schedule::DeliveryCondition;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::ScheduleError;
use super::schedule::ScheduleHead;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::WakeState;

const HELD_FILE: &str = "held";
const LOCK_FOLDER: &str = "COURIER_TEST_LOCK_FOLDER";
/// More reservations than a schedule file can hold.
const MANY_RESERVATIONS: usize = 2 * MAILBOX_MESSAGES;
/// The longest wait for a read that must not wait.
const READ_WAIT: Duration = Duration::from_secs(1);
/// More messages than an index file can hold.
const TOO_MANY_MESSAGES: usize = 4 * MAILBOX_MESSAGES;

#[test]
fn two_threads_never_hold_the_lock_together() {
    let folder = fixture::folder();
    let barrier = Barrier::new(2);
    let released = AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(|| {
            let lock = MailboxLock::acquire(folder.path(), WAIT).unwrap();
            barrier.wait();
            // The other thread asks for the lock between the two meetings.
            barrier.wait();
            released.store(true, Ordering::SeqCst);
            drop(lock);
        });
        barrier.wait();
        let second = MailboxLock::acquire(folder.path(), Duration::ZERO);
        barrier.wait();
        assert!(matches!(second, Err(LockError::Busy)), "{second:?}");
        let _lock = MailboxLock::acquire(folder.path(), WAIT).unwrap();
        assert!(released.load(Ordering::SeqCst));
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
    // The end of the input also ends the process, so the input stays open until the process stops.
    let input = child.stdin.take();
    child.kill().unwrap();
    child.wait().unwrap();
    drop(input);
    assert!(matches!(second, Err(LockError::Busy)), "{second:?}");
    MailboxLock::acquire(folder.path(), WAIT).unwrap();
}

#[test]
fn a_replaced_schedule_admits_no_second_holder() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let (schedule, _) = Mailbox::read(&lock, &mut fixture.budget).unwrap();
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
            "receipt_pages": fixture.settings.receipts.pages,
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
            "delay": { "kind": "not_delayed" },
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
    let (first, _) = Mailbox::read(&lock, budget).unwrap();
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
fn the_start_of_a_long_schedule_has_each_field_of_its_head() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (mut schedule, _) = Mailbox::read(&lock, budget).unwrap();
    let version = schedule.version;
    // Each number has its longest form.
    schedule.writer_generation = u64::MAX;
    schedule.receipt_pages = NonZeroU64::MAX;
    for _ in 0..SCHEDULE_HEAD_BYTES {
        let condition = DeliveryCondition::Failed {
            delivery: DeliveryId::new(),
        };
        schedule.request_notice(condition, fixture::time("2026-02-28T10:00:00Z"));
    }
    schedule.commit(&lock, version, budget).unwrap();

    // The complete schedule does not fit in these bytes.
    let budget = &mut Budget {
        reads: ReadAllowance::new(SCHEDULE_HEAD_BYTES),
        ..fixture::budget()
    };
    let head = ScheduleHead::read(&mailbox.folder, budget).unwrap();
    assert_eq!(
        (head.writer_generation, head.receipt_pages),
        (u64::MAX, NonZeroU64::MAX)
    );
}

#[test]
fn the_index_and_the_schedule_change_together() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (mut schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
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
            Mailbox::read(&lock, budget).unwrap(),
            (schedule.clone(), index.clone())
        );
    }

    // A change of the schedule alone leaves the index.
    let version = schedule.version;
    let schedule = schedule.commit(&lock, version, budget).unwrap();
    assert_eq!(
        Mailbox::read(&lock, budget).unwrap(),
        (schedule.clone(), index.clone())
    );

    // The writer stops after the index and before the schedule.
    index.version = schedule.version + 1;
    durable::replace(&lock, INDEX_FILE, &index.to_bytes().unwrap()).unwrap();
    assert!(matches!(
        Mailbox::read(&lock, budget),
        Err(MailboxError::Inconsistent { .. })
    ));
}

#[test]
fn a_smaller_setting_leaves_the_index_readable() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let default = fixture.settings.mailbox.routine.messages;
    fixture.settings.mailbox.routine.messages = MAILBOX_MESSAGES as u64;
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
    index.entries = fixture::index_entries(MAILBOX_MESSAGES);
    let version = schedule.version;
    let stored = schedule
        .commit_with_index(index, &lock, version, budget)
        .unwrap();
    drop(lock);

    fixture.settings.mailbox.routine.messages = default;
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    assert_eq!(Mailbox::read(&lock, budget).unwrap(), stored);
}

#[test]
fn a_schedule_above_its_read_limit_is_not_stored() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let before = Mailbox::read(&lock, budget).unwrap();
    let version = before.0.version;
    let mut schedule = before.0.clone();
    let reservation = fixture::reservation(MessageId::new(), 500, &fixture.settings);
    schedule.reservations = vec![reservation; MANY_RESERVATIONS];
    assert!(schedule.commit(&lock, version, budget).is_err());
    assert_eq!(Mailbox::read(&lock, budget).unwrap(), before);
}

#[test]
fn an_index_above_its_read_limit_is_not_stored() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let before = Mailbox::read(&lock, budget).unwrap();
    let version = before.0.version;
    let index = Index {
        version,
        entries: fixture::index_entries(TOO_MANY_MESSAGES),
    };
    let refused = before
        .0
        .clone()
        .commit_with_index(index, &lock, version, budget);
    assert!(refused.is_err());
    assert_eq!(Mailbox::read(&lock, budget).unwrap(), before);
}

#[test]
fn the_last_version_has_no_next_one() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (schedule, index) = Mailbox::read(&lock, budget).unwrap();
    let schedule = schedule.store(&lock, u64::MAX).unwrap();
    let alone = schedule.clone().commit(&lock, u64::MAX, budget);
    assert!(alone.is_err(), "{alone:?}");
    let together = schedule
        .clone()
        .commit_with_index(index.clone(), &lock, u64::MAX, budget);
    assert!(together.is_err(), "{together:?}");
    assert_eq!(Mailbox::read(&lock, budget).unwrap(), (schedule, index));
}

#[test]
fn a_transfer_refuses_the_earlier_writer() {
    let mut schedule = fixture::first_schedule();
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
fn a_newer_layout_can_have_another_shape() {
    let mut fixture = Fixture::new();
    let folder = fixture.open().unwrap().folder;
    let depth = SCHEDULE_LIMITS.depth;
    let (start, end) = ("[".repeat(depth), "]".repeat(depth));
    let schedule = format!(r#"{{"layout":2,"other":{start}{end}}}"#);
    fs::write(folder.join(SCHEDULE_FILE), schedule).unwrap();
    let error = fixture.open().unwrap_err();
    assert!(matches!(error, MailboxError::NewerLayout(2)), "{error}");
}

#[test]
fn a_creation_that_starts_again_flushes_the_folders_that_exist() {
    // The folders have five parents: the parent of the state root, the state root, the folder of
    // all mailboxes, the mailbox and `receipts`.
    let parents = 5;
    // Each of the two files has a flush of its content and one of its name.
    let files = 2 * 2;

    let mut fixture = Fixture::new();
    let copies = fixture::folder();
    let mode = FlushMode::Copied {
        state:  fixture.state_root().to_owned(),
        copies: copies.path().to_owned(),
    };
    let (first, flushes) = fixture::with_flushes(mode, || fixture.open());
    first.unwrap();
    assert_eq!(flushes, parents + files);
    let (complete, flushes) = fixture::with_flushes(FlushMode::Counted, || fixture.open());
    complete.unwrap();
    assert_eq!(flushes, 0);

    // A creation that stopped at the flush of a parent left all folders and no file. At the
    // first of these stops, no flush is done.
    for stop in 1..=parents {
        let root = copies.path().join(stop.to_string()).join(MAILBOXES_FOLDER);
        let folder = root.join(MAILBOX);
        for name in [
            DELIVERY_FOLDER,
            PENDING_FOLDER,
            ROUTINE_RECEIPTS_FOLDER,
            TEMPORARY_FOLDER,
            URGENT_RECEIPTS_FOLDER,
        ] {
            let files = fs::read_dir(folder.join(name)).unwrap().count();
            assert_eq!(files, 0, "{name} at flush {stop}");
        }
        for file in [INDEX_FILE, SCHEDULE_FILE] {
            assert!(!folder.join(file).exists(), "{file} at flush {stop}");
        }
        let (again, flushes) = fixture::with_flushes(FlushMode::Counted, || {
            fixture::open_at(&root, &fixture.settings, &mut fixture::budget())
        });
        again.unwrap();
        assert_eq!(flushes, parents + files, "after flush {stop}");
        let state = root.parent().unwrap();
        let folders = [
            state.parent().unwrap(),
            state,
            &root,
            &folder,
            &folder.join(RECEIPTS_FOLDER),
        ];
        let ids = fixture::flushed();
        let (first_ids, _) = ids.split_at(folders.len());
        for parent in folders {
            assert!(
                first_ids.contains(&fixture::file_id(parent)),
                "{} after flush {stop}",
                parent.display()
            );
        }
    }
}

#[test]
fn a_folder_with_no_flush_still_has_a_flushed_base() {
    let state = fixture::folder();
    let base = state.path().join("base");
    let create = || {
        durable::create_unflushed_folder_below(&base, &base.join(MAILBOXES_FOLDER).join(MAILBOX))
    };
    // The one flush is for the name of the base.
    for expected in [1, 0] {
        let (created, flushes) = fixture::with_flushes(FlushMode::Counted, create);
        created.unwrap();
        assert_eq!(flushes, expected);
    }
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
    durable::replace(&lock, INDEX_FILE, &index.to_bytes().unwrap()).unwrap();
    durable::remove(&lock, &[SCHEDULE_FILE.to_owned()]).unwrap();
    drop(lock);

    let error = fixture.open().unwrap_err();
    assert!(matches!(error, MailboxError::ScheduleMissing), "{error}");
    let root = fixture.root().to_owned();
    let existing = Mailbox::existing(&root, &mailbox.id, &mut fixture.budget);
    assert!(
        matches!(existing, Err(MailboxError::ScheduleMissing)),
        "{existing:?}"
    );
    assert_eq!(
        Index::read(&mailbox.folder, &mut fixture.budget).unwrap(),
        index
    );

    // Without mail, the mailbox is only absent.
    let empty = Index {
        entries: Vec::new(),
        ..index
    };
    fs::write(mailbox.folder.join(INDEX_FILE), empty.to_bytes().unwrap()).unwrap();
    let existing = Mailbox::existing(&root, &mailbox.id, &mut fixture.budget);
    assert!(matches!(existing, Ok(None)), "{existing:?}");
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
        let mut schedule = fixture::first_schedule();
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
fn routine_mail_leaves_the_room_of_urgent_mail_free() {
    let mut settings = Fixture::new().settings;
    settings.mailbox.routine.messages = MAILBOX_MESSAGES as u64;
    let mut schedule = fixture::first_schedule();
    for priority in [Priority::Routine, Priority::Urgent] {
        while capacity::admission(&schedule, priority, 1, &settings) == Admission::Fits {
            schedule.usage(priority).add(1);
        }
    }
    let reserve = settings.mailbox.urgent.messages;
    assert_eq!(schedule.counts.urgent.messages, reserve);
    assert_eq!(
        schedule.counts.routine.messages,
        MAILBOX_MESSAGES as u64 - reserve
    );

    // Urgent mail from the time of a larger setting also has places below the fixed limit.
    settings.mailbox.urgent.messages = 1;
    schedule.usage(Priority::Routine).remove(1);
    assert_eq!(
        capacity::admission(&schedule, Priority::Routine, 1, &settings),
        Admission::Fits
    );
    schedule.usage(Priority::Routine).add(1);
    assert_eq!(
        capacity::admission(&schedule, Priority::Routine, 1, &settings),
        Admission::RoutineFull
    );
}

#[test]
fn a_recount_in_groups_gives_the_stored_counts() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (mut schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
    // One published file gives the form. The copies need no flush of the disk.
    let first = message("body");
    let entry = fixture::publish(&lock, &first, Priority::Routine);
    let source = pending::path(&mailbox.folder, first.id);
    index.entries.push(entry.clone());
    for count in 1..140 {
        let id = MessageId::new();
        fs::copy(&source, pending::path(&mailbox.folder, id)).unwrap();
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
            RECOUNT_FILES,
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
    assert_eq!(groups, index.entries.len().div_ceil(RECOUNT_FILES.get()));
    let expected: u64 = fs::read_dir(mailbox.folder.join(PENDING_FOLDER))
        .unwrap()
        .map(|entry| durable::allocated_bytes(&entry.unwrap().path()).unwrap())
        .sum();
    assert_eq!(allocated, expected);
}

#[test]
fn the_allocated_bytes_are_those_of_the_message_files() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (schedule, index) = Mailbox::read(&lock, budget).unwrap();
    let allocated = || {
        let deadline = &Deadline::after(WAIT);
        capacity::rebuild(&lock, &schedule, &index, RECOUNT_FILES, None, deadline)
            .unwrap()
            .allocated_bytes
    };
    assert_eq!(allocated(), 0);

    // The second message has only its temporary file.
    let (published, unpublished) = (message("first"), message("second"));
    fixture::publish(&lock, &published, Priority::Routine);
    let bytes = pending::to_bytes(&unpublished).unwrap();
    let temporary = pending::write_temporary(&mailbox.folder, unpublished.id, &bytes).unwrap();
    assert_eq!(
        allocated(),
        pending::allocated_bytes(&mailbox.folder, published.id).unwrap()
    );
    drop(temporary);
}

#[test]
fn a_recount_with_an_ended_deadline_stops() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let (schedule, index) = Mailbox::read(&lock, &mut fixture.budget).unwrap();
    let ended = Deadline::after(Duration::ZERO);
    let error =
        capacity::rebuild(&lock, &schedule, &index, RECOUNT_FILES, None, &ended).unwrap_err();
    assert!(matches!(error, CapacityError::Deadline(_)), "{error}");
}

#[test]
fn a_damaged_size_does_not_overflow_a_count() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let (mut schedule, index) = Mailbox::read(&lock, &mut fixture.budget).unwrap();
    let reservation = fixture::reservation(MessageId::new(), u64::MAX, &fixture.settings);
    schedule.reservations = vec![reservation.clone(), reservation];
    let deadline = &fixture.budget.deadline;
    let step = capacity::rebuild(&lock, &schedule, &index, RECOUNT_FILES, None, deadline).unwrap();
    assert_eq!((step.routine.messages, step.routine.bytes), (2, u64::MAX));
}

#[test]
fn each_change_of_a_file_is_flushed() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    // The new file, and then the folder with its name.
    let (result, flushes) = fixture::with_flushes(FlushMode::Real, || {
        durable::replace(&lock, SCHEDULE_FILE, b"{}")
    });
    result.unwrap();
    assert_eq!(flushes, 2);
    assert_eq!(stored(&mailbox.folder, SCHEDULE_FILE), json!({}));
    let (_, flushes) = fixture::with_flushes(FlushMode::Real, || {
        fixture::publish(&lock, &message("body"), Priority::Routine)
    });
    assert_eq!(flushes, 2);
}

#[test]
fn a_replacement_that_fails_leaves_no_temporary_file() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(&fixture.budget).unwrap();
    // A file cannot replace a folder.
    let refused = durable::replace(&lock, PENDING_FOLDER, b"{}");
    assert!(
        matches!(refused, Err(DurableError::Io { .. })),
        "{refused:?}"
    );
    let temporary = fs::read_dir(mailbox.folder.join(TEMPORARY_FOLDER)).unwrap();
    assert_eq!(temporary.count(), 0);
}

#[test]
fn a_record_that_is_a_named_pipe_does_not_stop_its_reader() {
    let folder = fixture::folder();
    let pipe = folder.path().join(INDEX_FILE);
    assert!(
        Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    let (sender, receiver) = mpsc::channel();
    let is_damaged = thread::scope(|scope| {
        scope.spawn(|| {
            let read = record::read_bytes(&pipe, SCHEDULE_LIMITS, &mut fixture::budget());
            let is_damaged = read.is_err_and(|error| error.is_damaged());
            sender.send(is_damaged).unwrap();
        });
        let is_damaged = receiver.recv_timeout(READ_WAIT);
        // A writer that opens and closes the pipe ends a read that waits.
        let writer = OpenOptions::new().read(true).write(true).open(&pipe);
        drop(writer.unwrap());
        is_damaged
    });
    assert_eq!(is_damaged, Ok(true));
}

#[test]
fn a_record_that_is_a_folder_is_damaged() {
    let folder = fixture::folder();
    let read = record::read_bytes(folder.path(), SCHEDULE_LIMITS, &mut fixture::budget());
    assert!(
        matches!(&read, Err(error) if error.is_damaged()),
        "{read:?}"
    );
}

#[test]
fn a_notice_is_requested_one_time_until_its_condition_ends() {
    let mut schedule = fixture::first_schedule();
    let now = fixture::time("2026-02-28T10:00:00Z");
    let delivery = DeliveryId::new();
    let failed = DeliveryCondition::Failed { delivery };
    let uncertain = DeliveryCondition::Uncertain { delivery };
    for condition in [failed, uncertain, failed] {
        schedule.request_notice(condition, now);
    }
    assert_eq!(schedule.deadlines.notice, Some(now));
    assert_eq!(
        serde_json::to_value(&schedule.notices).unwrap(),
        json!([
            {
                "condition": { "kind": "failed", "delivery": delivery },
                "since": now,
                "state": "open",
            },
            {
                "condition": { "kind": "uncertain", "delivery": delivery },
                "since": now,
                "state": "open",
            },
        ])
    );

    fixture::mark_sent(&mut schedule.notices[1]);
    schedule.clear_notice(failed);
    assert_eq!(schedule.notices.len(), 1);
    assert_eq!(schedule.deadlines.notice, None);
    // The condition continues and has its notice already.
    schedule.request_notice(uncertain, now);
    assert_eq!(schedule.deadlines.notice, None);
}

#[test]
fn a_later_writer_keeps_its_wake() {
    let mut schedule = fixture::first_schedule();
    let early = fixture::time("2026-02-28T10:00:00Z");
    let late = early.plus(Duration::from_secs(1));
    let wake = |version, armed_for| ArmedWake {
        armed_for,
        unit: format!("wake-{version}"),
        version,
        state: WakeState::Confirmed,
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
    let mut schedule = fixture::first_schedule();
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
