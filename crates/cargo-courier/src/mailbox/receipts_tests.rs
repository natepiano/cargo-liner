//! Scenarios of the receipt pages and of the answers for one message ID.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::slice;
use std::thread;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use super::Mailbox;
use super::constants::INDEX_ENTRY_BYTES;
use super::constants::INDEX_FILE;
use super::constants::RECEIPT_ENTRY_BYTES;
use super::constants::ROUTINE_RECEIPTS_FOLDER;
use super::durable;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::message;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::receipts;
use super::receipts::PageNumber;
use super::receipts::ReceiptEntry;
use super::receipts::ReceiptError;
use super::receipts::ReceiptResult;
use super::receipts::Room;
use super::result;
use super::result::MessageFacts;
use super::result::ResultQuery;
use super::result::Sameness;
use super::result::StoredResult;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::Writer;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::constants::CONVERSATION_LENGTH;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::process;
use crate::process::Pid;

/// IDs in the order of their number, without an end.
fn ids(first: u32) -> impl Iterator<Item = MessageId> {
    (first..).map(|number| {
        MessageId::try_from(format!("01900000-0000-7000-8000-{number:012x}").as_str()).unwrap()
    })
}

/// The IDs of one page, without an end.
fn ids_of(page: PageNumber, first: u32, settings: &Settings) -> impl Iterator<Item = MessageId> {
    ids(first).filter(move |id| receipts::page_of(*id, settings) == page)
}

/// The time of each receipt.
fn end() -> Timestamp { fixture::time("2026-02-28T10:01:00Z") }

fn receipt(message: &IndexEntry, result: ReceiptResult, settings: &Settings) -> ReceiptEntry {
    let recipient = MailboxId::try_from("staff-s0a1b2c3d4e5").unwrap();
    ReceiptEntry::new(
        message,
        &recipient,
        DeliveryId::new(),
        result,
        end(),
        settings,
    )
}

/// The receipts of messages that have only another ID.
fn receipts_of(ids: impl IntoIterator<Item = MessageId>, settings: &Settings) -> Vec<ReceiptEntry> {
    let entry = receipt(
        &fixture::index_entry(&message("body")),
        ReceiptResult::Confirmed,
        settings,
    );
    ids.into_iter()
        .map(|id| ReceiptEntry {
            id,
            ..entry.clone()
        })
        .collect()
}

/// The size of an entry in its file, with the comma after it.
fn entry_bytes(entry: &impl Serialize) -> usize { serde_json::to_vec(entry).unwrap().len() + 1 }

#[test]
fn the_largest_entries_fit_their_shares() {
    let settings = &Fixture::new().settings;
    let conversation = "a".repeat(CONVERSATION_LENGTH);
    let name = Checksum::of("builder");
    for sender in [format!("session:{conversation}"), format!("name:{name}")] {
        let entry = IndexEntry {
            bytes: u64::MAX,
            sender: SenderKey::try_from(sender.as_str()).unwrap(),
            state: EntryState::Claimed(DeliveryId::new()),
            ..fixture::index_entry(&message("body"))
        };
        assert!(entry_bytes(&entry) <= INDEX_ENTRY_BYTES);
        let receipt = ReceiptEntry {
            recipient: MailboxId::try_from(format!("session-{conversation}").as_str()).unwrap(),
            ..receipt(&entry, ReceiptResult::Confirmed, settings)
        };
        assert!(entry_bytes(&receipt) <= RECEIPT_ENTRY_BYTES);
    }
}

fn index_of(entries: Vec<IndexEntry>) -> Index {
    Index {
        entries,
        ..Index::first()
    }
}

fn store_index(lock: &MailboxLock, mailbox: &Mailbox, index: &Index) {
    let bytes = serde_json::to_vec(index).unwrap();
    durable::replace(lock, &mailbox.folder.join(INDEX_FILE), &bytes).unwrap();
}

/// The receipt pages of the routine mail by file name.
fn pages(folder: &Path, settings: &Settings) -> BTreeMap<String, Value> {
    let folder = folder.join(ROUTINE_RECEIPTS_FOLDER);
    fs::read_dir(&folder)
        .unwrap()
        .map(|file| {
            let file = file.unwrap();
            assert!(file.metadata().unwrap().len() <= settings.receipts.page_bytes);
            let name = file.file_name().into_string().unwrap();
            let page = fixture::stored(&folder, &name);
            (name, page)
        })
        .collect()
}

#[test]
fn a_day_of_receipts_keeps_each_page_inside_its_limits() {
    let mut fixture = Fixture::new();
    // Small pages, with the proportion of the default limits. The time of the test grows with the
    // square of the IDs in a page.
    let page_entries = 16;
    fixture.settings.receipts.pages = 4;
    fixture.settings.receipts.page_entries = page_entries as u64;
    fixture.settings.receipts.page_bytes = (page_entries * RECEIPT_ENTRY_BYTES) as u64;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let schedule = Schedule::first(1);
    let body = fixture::index_entry(&message("body"));

    // Each page gets about 6 IDs. One page gets 32 more.
    let (spread, additional) = (24, 32);
    let busy = receipts::page_of(ids(0).next().unwrap(), settings);
    let mut waiting: BTreeMap<PageNumber, Vec<MessageId>> = BTreeMap::new();
    for id in ids(0)
        .take(spread)
        .chain(ids_of(busy, 24, settings).take(additional))
    {
        let page = receipts::page_of(id, settings);
        waiting.entry(page).or_default().push(id);
    }
    let page_count = usize::try_from(settings.receipts.pages).unwrap();
    assert_eq!(waiting.len(), page_count);

    let mut stored = 0;
    // The first round starts from empty pages. The second round uses the free part of each page.
    for _ in 0..2 {
        let mut accepted = Vec::new();
        for ids in waiting.values_mut() {
            let mut index = index_of(Vec::new());
            ids.retain(|id| {
                let mail = (&schedule, &index);
                let priority = Priority::Routine;
                let room = receipts::has_room(&lock, mail, *id, priority, settings, budget);
                let fits = room.unwrap() == Room::Fits;
                if fits {
                    index.entries.push(IndexEntry {
                        id: *id,
                        ..body.clone()
                    });
                }
                !fits
            });
            accepted.extend(index.entries.into_iter().map(|entry| entry.id));
        }
        let entries = receipts_of(accepted, settings);
        let added = receipts::record(&lock, &entries, settings, budget).unwrap();
        assert_eq!(added, entries.len());
        stored += added;
    }

    let refused: usize = waiting.values().map(Vec::len).sum();
    assert_eq!(stored + refused, spread + additional);
    // The page with the additional IDs has no place for each of them.
    assert_ne!(refused, 0);
    let counts: Vec<_> = pages(&mailbox.folder, settings)
        .values()
        .map(|page| page["entries"].as_array().unwrap().len())
        .collect();
    assert_eq!(counts.len(), page_count);
    assert_eq!(counts.iter().sum::<usize>(), stored);
    assert!(counts.iter().all(|count| *count <= page_entries));
}

#[test]
fn stored_and_reserved_messages_keep_their_places() {
    let mut fixture = Fixture::new();
    fixture.settings.receipts.page_entries = 3;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let page = receipts::page_of(ids(0).next().unwrap(), settings);
    let ids: Vec<_> = ids_of(page, 0, settings).take(4).collect();
    let [with_receipt, stored, reserved, new] = ids.try_into().unwrap();
    let entries = receipts_of([with_receipt], settings);
    receipts::record(&lock, &entries, settings, budget).unwrap();

    let pid = Pid::from(std::process::id());
    let reservation = |priority| Reservation {
        id: reserved,
        priority,
        bytes: 500,
        receipt_page: page,
        expires: end(),
        writer: Writer {
            pid,
            start: process::process_start(pid, &mut fixture::budget()).unwrap(),
        },
    };
    let entry = |priority| IndexEntry {
        id: stored,
        priority,
        ..fixture::index_entry(&message("body"))
    };
    let (routine, urgent) = (Priority::Routine, Priority::Urgent);
    for (reservation_priority, entry_priority, room) in [
        (routine, routine, Room::Full),
        (routine, urgent, Room::Fits),
        (urgent, routine, Room::Fits),
    ] {
        let mut schedule = Schedule::first(1);
        schedule
            .reservations
            .push(reservation(reservation_priority));
        let index = index_of(vec![entry(entry_priority)]);
        let mail = (&schedule, &index);
        assert_eq!(
            receipts::has_room(&lock, mail, new, routine, settings, budget).unwrap(),
            room
        );
    }
}

#[test]
fn a_receipt_has_a_fixed_form_and_one_place() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let message = message("body");
    let failed = receipt(
        &fixture::index_entry(&message),
        ReceiptResult::Failed,
        settings,
    );
    let confirmed = ReceiptEntry {
        result: ReceiptResult::Confirmed,
        ..failed.clone()
    };
    assert_eq!(
        receipts::record(&lock, &[failed], settings, budget).unwrap(),
        1
    );
    let again = receipts::record(&lock, slice::from_ref(&confirmed), settings, budget);
    assert_eq!(again.unwrap(), 0);

    let page = json!({ "entries": [{
        "id": message.id,
        "sender": "session:a",
        "recipient": "staff-s0a1b2c3d4e5",
        "priority": "routine",
        "checksum": "sha256:230d8358dc8e8890b4c58deeb62912ee2f20357ae92a5cc861b98e68fe31acb5",
        "sent_at": "2026-02-28T10:00:00.000000Z",
        "delivery": confirmed.delivery,
        "result": "confirmed",
        "at": "2026-02-28T10:01:00.000000Z",
        "expires": "2026-03-01T10:01:00.000000Z",
    }] });
    assert_eq!(
        pages(&mailbox.folder, settings)
            .into_values()
            .collect::<Vec<_>>(),
        [page]
    );
    let found = receipts::find(&mailbox.folder, message.id, settings, budget);
    assert_eq!(found.unwrap(), Some(confirmed));
}

#[test]
fn a_damaged_page_with_two_equal_receipts_gets_one_again() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let entries = receipts_of(ids(0).take(1), settings);
    receipts::record(&lock, &entries, settings, budget).unwrap();
    let (name, mut page) = pages(&mailbox.folder, settings).pop_first().unwrap();
    let whole = page.clone();
    let entry = page["entries"][0].clone();
    page["entries"].as_array_mut().unwrap().push(entry);
    let path = mailbox.folder.join(ROUTINE_RECEIPTS_FOLDER).join(name);
    fs::write(path, page.to_string()).unwrap();

    let added = receipts::record(&lock, &entries, settings, budget);
    assert_eq!(added.unwrap(), 0);
    let stored = pages(&mailbox.folder, settings).pop_first().unwrap();
    assert_eq!(stored.1, whole);
}

#[test]
fn the_last_receipt_of_one_id_in_a_batch_stays() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let first = receipts_of(ids(0).take(2), settings);
    let last = ReceiptEntry {
        result: ReceiptResult::Failed,
        ..first[0].clone()
    };
    let batch = [first[0].clone(), first[1].clone(), last.clone()];
    let added = receipts::record(&lock, &batch, settings, budget);
    assert_eq!(added.unwrap(), 2);
    for entry in [last, first[1].clone()] {
        let found = receipts::find(&mailbox.folder, entry.id, settings, budget);
        assert_eq!(found.unwrap(), Some(entry));
    }
    let stored: usize = pages(&mailbox.folder, settings)
        .values()
        .map(|page| page["entries"].as_array().unwrap().len())
        .sum();
    assert_eq!(stored, 2);
}

#[test]
fn a_batch_with_a_full_page_changes_no_page() {
    let mut fixture = Fixture::new();
    fixture.settings.receipts.page_entries = 2;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let page = receipts::page_of(ids(0).next().unwrap(), settings);
    let other = ids(0)
        .find(|id| receipts::page_of(*id, settings) != page)
        .unwrap();
    let batch = receipts_of(ids_of(page, 0, settings).take(3).chain([other]), settings);
    assert!(matches!(
        receipts::record(&lock, &batch, settings, budget),
        Err(ReceiptError::PageFull(_))
    ));
    assert_eq!(pages(&mailbox.folder, settings), BTreeMap::new());
}

#[test]
fn an_answer_reads_one_page() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let first = ids(0).next().unwrap();
    let second = ids(0)
        .find(|id| receipts::page_of(*id, settings) != receipts::page_of(first, settings))
        .unwrap();
    // The two pages together have more bytes than the answer can read.
    for id in [first, second] {
        let page = receipts::page_of(id, settings);
        let entries = receipts_of(ids_of(page, 0, settings).take(32), settings);
        receipts::record(&lock, &entries, settings, &mut fixture.budget).unwrap();
    }
    let query = ResultQuery {
        id:        first,
        sender:    SenderKey::try_from("session:a").unwrap(),
        recipient: mailbox.id.clone(),
    };
    let mut budget = fixture::budget();
    budget.reads = ReadAllowance::new(settings.receipts.page_bytes);
    let answer = result::lookup(&mailbox, &query, settings, &mut budget).unwrap();
    assert_eq!(answer, StoredResult::Confirmed { at: end() });
}

#[test]
fn only_an_expired_receipt_without_a_reference_leaves() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let page = receipts::page_of(ids(0).next().unwrap(), settings);
    let ids: Vec<_> = ids_of(page, 0, settings).take(3).collect();
    let [plain, referenced, later] = ids.try_into().unwrap();
    let mut entries = receipts_of([plain, referenced, later], settings);
    let expires = end().plus(Duration::from_hours(24));
    entries[2].expires = expires.plus(Duration::from_micros(1));
    receipts::record(&lock, &entries, settings, budget).unwrap();

    let routine = Priority::Routine;
    for (now, removed, stored) in [
        (end(), 0, vec![plain, referenced, later]),
        (expires, 1, vec![referenced, later]),
        (expires, 0, vec![referenced, later]),
    ] {
        let kept = [referenced];
        let count = receipts::expire(&lock, page, routine, now, &kept, settings, budget);
        assert_eq!(count.unwrap(), removed);
        for id in [plain, referenced, later] {
            let found = receipts::find(&mailbox.folder, id, settings, budget).unwrap();
            assert_eq!(found.is_some(), stored.contains(&id));
        }
    }
}

#[test]
fn two_writers_of_one_page_lose_no_receipt() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let page = receipts::page_of(ids(0).next().unwrap(), settings);
    let entries = receipts_of(ids_of(page, 0, settings).take(12), settings);
    thread::scope(|scope| {
        for part in entries.chunks(6) {
            let mailbox = &mailbox;
            scope.spawn(move || {
                let budget = &mut fixture::budget();
                for entry in part.chunks(1) {
                    let lock = mailbox.lock(budget).unwrap();
                    receipts::record(&lock, entry, settings, budget).unwrap();
                }
            });
        }
    });
    for entry in entries {
        let found = receipts::find(&mailbox.folder, entry.id, settings, &mut fixture.budget);
        assert_eq!(found.unwrap(), Some(entry));
    }
}

#[test]
fn only_the_sender_learns_the_state_of_a_message() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let delivery = DeliveryId::new();
    let entries: Vec<_> = [
        "saved",
        "claimed",
        "confirmed",
        "failed",
        "rejected",
        "urgent",
        "new",
    ]
    .iter()
    .map(|body| fixture::index_entry(&message(body)))
    .collect();
    let [saved, claimed, confirmed, failed, rejected, urgent, unknown] =
        entries.try_into().unwrap();
    let urgent = IndexEntry {
        priority: Priority::Urgent,
        ..urgent
    };
    let claimed = IndexEntry {
        state: EntryState::Claimed(delivery),
        ..claimed
    };
    // The index still has a confirmed message when its delivery stops after the receipt.
    let index = index_of(vec![saved.clone(), claimed.clone(), confirmed.clone()]);
    store_index(&lock, &mailbox, &index);
    let batch = [
        (&confirmed, ReceiptResult::Confirmed),
        (&failed, ReceiptResult::Failed),
        (&rejected, ReceiptResult::Rejected),
        (&urgent, ReceiptResult::Confirmed),
    ]
    .map(|(entry, result)| receipt(entry, result, settings));
    receipts::record(&lock, &batch, settings, budget).unwrap();

    let at = end();
    for (entry, answer) in [
        (saved, StoredResult::Saved),
        (claimed, StoredResult::Claimed { delivery }),
        (confirmed, StoredResult::Confirmed { at }),
        (failed, StoredResult::Failed { at }),
        (rejected, StoredResult::Failed { at }),
        (urgent, StoredResult::Confirmed { at }),
        (unknown, StoredResult::Unknown),
    ] {
        let query = ResultQuery {
            id:        entry.id,
            sender:    entry.sender,
            recipient: mailbox.id.clone(),
        };
        let other_sender = ResultQuery {
            sender: SenderKey::try_from("session:b").unwrap(),
            ..query.clone()
        };
        let other_recipient = ResultQuery {
            recipient: MailboxId::try_from("codex-a").unwrap(),
            ..query.clone()
        };
        for (query, answer) in [
            (query, answer),
            (other_sender, StoredResult::Unknown),
            (other_recipient, StoredResult::Unknown),
        ] {
            let found = result::lookup(&mailbox, &query, settings, budget).unwrap();
            assert_eq!(found, answer, "{query:?}");
        }
    }
}

#[test]
fn an_id_belongs_to_one_message() {
    let settings = Fixture::new().settings;
    let first = message("body");
    let with_id = |mut message: StoredMessage| {
        message.id = first.id;
        message
    };
    let entry = fixture::index_entry(&first);
    let receipt = receipt(&entry, ReceiptResult::Confirmed, &settings);
    for stored in [
        MessageFacts::from_index(entry, first.mailbox()),
        MessageFacts::from(receipt),
    ] {
        for (message, sameness) in [
            (first.clone(), Sameness::Same),
            (message("body"), Sameness::Different),
            (with_id(message("other")), Sameness::Different),
            (
                with_id(fixture::message_from("session:b", "body")),
                Sameness::Different,
            ),
        ] {
            assert_eq!(result::same_message(&stored, &message), sameness);
        }
    }
}
