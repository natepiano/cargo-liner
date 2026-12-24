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
use tempfile::TempDir;

use super::Mailbox;
use super::MailboxError;
use super::capacity;
use super::capacity::Admission;
use super::capacity::RebuildNext;
use super::constants::INDEX_FILE;
use super::constants::PENDING_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::constants::TEMPORARY_FOLDER;
use super::durable;
use super::durable::DurableError;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::LockError;
use super::lock::MailboxLock;
use super::pending;
use super::pending::PendingError;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::ScheduleError;
use super::schedule::Writer;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::process;
use crate::process::Pid;

const HELD_FILE: &str = "held";
const LOCK_FOLDER: &str = "COURIER_TEST_LOCK_FOLDER";
const WAIT: Duration = Duration::from_secs(10);

/// A mailbox in its own state folder.
struct Fixture {
    root:     TempDir,
    settings: Settings,
    budget:   Budget,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        // A folder with no settings file gives the approved defaults.
        let settings = Settings::load(root.path());
        Self {
            root,
            settings,
            budget: budget(),
        }
    }

    fn open(&mut self) -> Result<Mailbox, MailboxError> {
        let id = MailboxId::try_from("staff-s0a1b2c3d4e5").unwrap();
        Mailbox::open_in(self.root.path(), &id, &self.settings, &mut self.budget)
    }
}

fn budget() -> Budget {
    Budget {
        reads:    ReadAllowance::new(64 * 1_024 * 1_024),
        deadline: Deadline::after(WAIT),
    }
}

fn time(text: &str) -> Timestamp { Timestamp::try_from(text).unwrap() }

fn message(body: &str) -> StoredMessage {
    serde_json::from_value(json!({
        "id": MessageId::new(),
        "from": { "name": "builder", "identity": { "kind": "session", "native_id": "session:a" } },
        "sender_family": "claude",
        "to": "director",
        "address_type": "name",
        "recipient": { "kind": "staff", "staff_id": "s0a1b2c3d4e5" },
        "reply_route": { "address": "session:a", "machine": "laptop" },
        "sent_at": "2026-02-28T10:00:00Z",
        "priority": "routine",
        "body": body,
    }))
    .unwrap()
}

/// Publishes `message` and gives its index entry.
fn publish(lock: &MailboxLock, message: &StoredMessage, priority: Priority) -> IndexEntry {
    let temporary = pending::write_temporary(lock.folder(), message).unwrap();
    let bytes = temporary.bytes;
    temporary.publish(lock).unwrap();
    IndexEntry {
        id: message.id,
        priority,
        bytes,
        checksum: pending::checksum(message),
        sent_at: time("2026-02-28T10:00:00Z"),
        sender: "builder".to_owned(),
        state: EntryState::Pending,
    }
}

fn stored(folder: &Path, file: &str) -> Value {
    serde_json::from_slice(&fs::read(folder.join(file)).unwrap()).unwrap()
}

#[test]
fn two_threads_never_hold_the_lock_together() {
    let folder = TempDir::new().unwrap();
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
    let folder = TempDir::new().unwrap();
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
            "alerts": { "full": "clear", "uncertain": [] },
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
    let budget = &mut budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (first, _) = mailbox.read(&lock, budget).unwrap();
    let read_version = first.version;
    let mut second = first.clone();

    let start = time("2026-02-28T10:00:00Z");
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
    let budget = &mut budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (mut schedule, mut index) = mailbox.read(&lock, budget).unwrap();
    for body in ["first", "second"] {
        index
            .entries
            .push(publish(&lock, &message(body), Priority::Routine));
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
        entries: vec![publish(&lock, &message("body"), Priority::Routine)],
    };
    let bytes = serde_json::to_vec(&index).unwrap();
    durable::replace(&lock, &mailbox.folder.join(INDEX_FILE), &bytes).unwrap();
    durable::remove(&lock, &mailbox.folder.join(SCHEDULE_FILE)).unwrap();
    drop(lock);

    let error = fixture.open().unwrap_err();
    assert!(matches!(error, MailboxError::ScheduleMissing), "{error}");
    assert_eq!(mailbox.index(&mut fixture.budget).unwrap(), index);
}

#[test]
fn an_entry_has_a_fixed_form() {
    let delivery = DeliveryId::new();
    let message = message("body");
    let folder = TempDir::new().unwrap();
    for name in [PENDING_FOLDER, TEMPORARY_FOLDER] {
        fs::create_dir(folder.path().join(name)).unwrap();
    }
    let lock = MailboxLock::acquire(folder.path(), WAIT).unwrap();
    let pending = publish(&lock, &message, Priority::Routine);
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
            "sender": "builder",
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
    let entry = publish(&lock, &message, Priority::Routine);
    let again = pending::write_temporary(&mailbox.folder, &message).unwrap();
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
    let budget = &mut budget();
    let mailbox = fixture.open().unwrap();
    let lock = mailbox.lock(budget).unwrap();
    let (mut schedule, mut index) = mailbox.read(&lock, budget).unwrap();
    // One published file gives the form. The copies need no flush of the disk.
    let first = message("body");
    let entry = publish(&lock, &first, Priority::Routine);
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
    let pid = Pid::from(std::process::id());
    schedule.reservations.push(Reservation {
        id:           MessageId::new(),
        priority:     Priority::Urgent,
        bytes:        500,
        receipt_page: 0,
        expires:      time("2026-02-28T10:15:00Z"),
        writer:       Writer {
            pid,
            start: process::process_start(pid, budget).unwrap(),
        },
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
        let step = capacity::rebuild(&lock, &schedule, &index, 64, after.as_deref()).unwrap();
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
fn a_prompt_moves_the_delivery_only_later() {
    let mut schedule = Schedule::first(1);
    let quiet = Duration::from_mins(15);
    let prompt = time("2026-02-28T10:12:00Z");
    schedule.record_prompt(prompt);
    assert_eq!(schedule.delivery_due(quiet), None);

    schedule.batch_start = Some(time("2026-02-28T10:00:00Z"));
    assert_eq!(
        schedule.delivery_due(quiet),
        Some(time("2026-02-28T10:27:00Z"))
    );
    schedule.record_prompt(time("2026-02-28T10:05:00Z"));
    assert_eq!(schedule.last_user_prompt, Some(prompt));

    // A prompt before the batch has no effect.
    schedule.batch_start = Some(time("2026-02-28T10:20:00Z"));
    assert_eq!(
        schedule.delivery_due(quiet),
        Some(time("2026-02-28T10:35:00Z"))
    );
}
