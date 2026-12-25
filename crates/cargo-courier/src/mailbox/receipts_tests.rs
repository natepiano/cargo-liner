//! Scenarios of the receipt pages and of the answers for one message ID.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::mem;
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
use super::constants::MAILBOX_MESSAGES;
use super::constants::PROCESS_BYTES;
use super::constants::RECEIPT_ENTRY_BYTES;
use super::constants::RECEIPT_PAGE_ENTRIES;
use super::constants::ROUTINE_RECEIPTS_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::constants::SCHEDULE_MESSAGE_BYTES;
use super::delivery::Delivered;
use super::delivery::Mail;
use super::delivery_tests;
use super::delivery_tests::QUIET;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::delivery_tests::WRITTEN;
use super::durable;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::message;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::pending;
use super::receipts;
use super::receipts::PageNumber;
use super::receipts::ReceiptEntry;
use super::receipts::ReceiptError;
use super::receipts::ReceiptResult;
use super::receipts::Room;
use super::recovery;
use super::recovery::RecoveryStep;
use super::recovery_tests;
use super::reserve;
use super::reserve::Reserve;
use super::reserve_tests;
use super::result;
use super::result::MessageFacts;
use super::result::ResultQuery;
use super::result::Sameness;
use super::result::StoredResult;
use super::schedule::Notice;
use super::schedule::NoticeCondition;
use super::schedule::NoticeState;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::Writer;
use super::settlement::Terms;
use crate::budget::Budget;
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
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;

/// The receipts that the default pages must hold.
const RECEIPTS_OF_A_DAY: usize = 3_072;

/// IDs in the order of their number, without an end.
pub(super) fn ids(first: u32) -> impl Iterator<Item = MessageId> {
    (first..).map(|number| {
        MessageId::try_from(format!("01900000-0000-7000-8000-{number:012x}").as_str()).unwrap()
    })
}

fn page_of(id: MessageId, settings: &Settings) -> PageNumber {
    receipts::page_of(id, fixture::receipt_pages(settings))
}

fn record(
    lock: &MailboxLock,
    entries: &[ReceiptEntry],
    settings: &Settings,
    budget: &mut Budget,
) -> Result<usize, ReceiptError> {
    let pages = fixture::receipt_pages(settings);
    receipts::record(lock, entries, pages, budget)
}

fn find(
    folder: &Path,
    id: MessageId,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Option<ReceiptEntry>, ReceiptError> {
    let pages = fixture::receipt_pages(settings);
    receipts::find(folder, id, pages, budget)
}

/// The IDs of one page, without an end.
fn ids_of(page: PageNumber, first: u32, settings: &Settings) -> impl Iterator<Item = MessageId> {
    ids(first).filter(move |id| page_of(*id, settings) == page)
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

    let reservation = Reservation {
        receipt_page: serde_json::from_value(json!(u64::MAX)).unwrap(),
        ..fixture::reservation(MessageId::new(), u64::MAX, settings)
    };
    assert!(entry_bytes(&reservation) <= SCHEDULE_MESSAGE_BYTES);
    let delivery = DeliveryId::new();
    for condition in [
        NoticeCondition::Failed { delivery },
        NoticeCondition::Uncertain { delivery },
    ] {
        let state = NoticeState::Open;
        assert!(entry_bytes(&Notice { condition, state }) <= SCHEDULE_MESSAGE_BYTES);
    }
}

fn index_of(entries: Vec<IndexEntry>) -> Index {
    Index {
        entries,
        ..Index::first()
    }
}

fn store_index(lock: &MailboxLock, index: &Index) {
    durable::replace(lock, INDEX_FILE, &index.to_bytes().unwrap()).unwrap();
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
    let schedule = Schedule::first(1, fixture::receipt_pages(settings));
    let body = fixture::index_entry(&message("body"));

    // Each page gets about 6 IDs. One page gets 32 more.
    let (spread, additional) = (24_u32, 32);
    let busy = page_of(ids(0).next().unwrap(), settings);
    let mut waiting: BTreeMap<PageNumber, Vec<MessageId>> = BTreeMap::new();
    for id in ids(0)
        .take(spread as usize)
        .chain(ids_of(busy, spread, settings).take(additional))
    {
        let page = page_of(id, settings);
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
        let added = record(&lock, &entries, settings, budget).unwrap();
        assert_eq!(added, entries.len());
        stored += added;
    }

    let refused: usize = waiting.values().map(Vec::len).sum();
    assert_eq!(stored + refused, spread as usize + additional);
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
fn the_default_pages_hold_the_receipts_of_a_day() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let lock = mailbox.lock(&fixture.budget).unwrap();
    let entries = receipts_of(ids(0).take(RECEIPTS_OF_A_DAY), settings);
    let added = record(&lock, &entries, settings, &mut fixture.budget).unwrap();
    assert_eq!(added, RECEIPTS_OF_A_DAY);
    let stored: usize = pages(&mailbox.folder, settings)
        .values()
        .map(|page| page["entries"].as_array().unwrap().len())
        .sum();
    assert_eq!(stored, RECEIPTS_OF_A_DAY);
}

/// Fills a mailbox with `receipts` and with the largest batch. Each message of the batch has an
/// equal part of its bytes, an ID of `ids` and a receipt page of its own.
pub(super) fn fill_with_batch(
    scene: &Scene,
    receipts: &[ReceiptEntry],
    ids: impl Iterator<Item = MessageId>,
) -> Vec<StoredMessage> {
    let settings = &scene.settings;
    let count = usize::try_from(settings.batch.messages).unwrap();
    let share = usize::try_from(settings.batch.bytes).unwrap() / count;
    let empty = pending::to_bytes(&message("")).unwrap().len();
    let body = "a".repeat(share - empty);
    let mut batch_pages = BTreeSet::new();
    let messages: Vec<_> = ids
        .filter(|id| batch_pages.insert(page_of(*id, settings)))
        .take(count)
        .map(|id| {
            let mut message = message(&body);
            message.id = id;
            message
        })
        .collect();

    let budget = &mut fixture::budget();
    let lock = scene.mailbox.lock(budget).unwrap();
    record(&lock, receipts, settings, budget).unwrap();
    let (mut schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
    let version = schedule.version;
    schedule.receipt_pages = fixture::receipt_pages(settings);
    let batch = messages
        .iter()
        .map(|message| fixture::publish(&lock, message, message.priority));
    index.entries.extend(batch);
    // The other messages make the index as large as the default room permits.
    let room = usize::try_from(settings.mailbox.routine.messages).unwrap();
    index.entries.extend(fixture::index_entries(room - count));
    for entry in &index.entries {
        schedule.counts.routine.add(entry.bytes);
    }
    schedule.batch_start = Some(delivery_tests::arrival());
    schedule
        .commit_with_index(index, &lock, version, budget)
        .unwrap();
    messages
}

/// Fills the receipt page of `id` and leaves one free place.
pub(super) fn fill_page(
    lock: &MailboxLock,
    id: MessageId,
    settings: &Settings,
    budget: &mut Budget,
) {
    let places = usize::try_from(settings.receipts.page_entries).unwrap() - 1;
    let page = page_of(id, settings);
    let receipts = receipts_of(ids_of(page, 0, settings).take(places), settings);
    record(lock, &receipts, settings, budget).unwrap();
}

/// Fills a mailbox with the largest batch. The receipt page of each message has one free place.
fn fill_with_full_pages(scene: &Scene) -> Vec<StoredMessage> {
    let settings = &scene.settings;
    let count = usize::try_from(settings.batch.messages).unwrap();
    let places = usize::try_from(settings.receipts.page_entries).unwrap() - 1;
    let mut ids = ids(0);
    let mut counts: BTreeMap<PageNumber, usize> = BTreeMap::new();
    let batch: Vec<_> = ids
        .by_ref()
        .filter(|id| counts.insert(page_of(*id, settings), 0).is_none())
        .take(count)
        .collect();
    let full = ids
        .filter(|id| {
            counts.get_mut(&page_of(*id, settings)).is_some_and(|used| {
                *used += 1;
                *used <= places
            })
        })
        .take(count * places);
    let receipts = receipts_of(full, settings);
    fill_with_batch(scene, &receipts, batch.into_iter())
}

/// Pages with the largest number of receipts.
const fn use_largest_pages(settings: &mut Settings) {
    settings.receipts.pages = 32;
    settings.receipts.page_bytes = (RECEIPT_PAGE_ENTRIES * RECEIPT_ENTRY_BYTES) as u64;
    settings.receipts.page_entries = RECEIPT_PAGE_ENTRIES as u64;
}

/// Delivers the oldest group. Its check finds the proof with its last byte, so the claim stays.
fn leave_confirmed(scene: &Scene, now: Timestamp) {
    let read_all = |_: &mut ProvenRoute, budget: &mut Budget| budget.reads.debit(u64::MAX);
    let transport = ScriptedTransport {
        on_check: &read_all,
        ..ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Confirmed])
    };
    let delivered = scene.deliver_in_attempt(&transport, &Mail::Oldest(Priority::Routine), now);
    assert!(
        matches!(delivered, Ok(Delivered::ConfirmedOpen)),
        "{delivered:?}"
    );
}

/// Delivers the messages in one attempt with its usual budget.
fn assert_attempt_confirms(scene: &Scene, messages: &[StoredMessage]) {
    let mail = delivery_tests::select(&messages.iter().collect::<Vec<_>>());
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let delivered = scene.deliver_in_attempt(&transport, &mail, delivery_tests::due());
    assert!(
        matches!(delivered, Ok(Delivered::Confirmed)),
        "{delivered:?}"
    );
    for message in messages {
        assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
    }
}

#[test]
fn a_full_batch_with_a_page_for_each_message_stays_in_the_budget_of_an_attempt() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let mut ids = ids(0);
    let receipts = receipts_of(ids.by_ref().take(RECEIPTS_OF_A_DAY), &scene.settings);
    let messages = fill_with_batch(&scene, &receipts, ids);
    assert_attempt_confirms(&scene, &messages);
}

#[test]
fn a_batch_ends_when_its_full_pages_have_more_bytes_than_an_attempt_can_read() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    // The batch uses each page.
    let pages = 8;
    scene.settings.receipts.pages = pages;
    scene.settings.batch.messages = pages;
    let settings = &scene.settings;
    // Each page has one free place.
    let stored = usize::try_from(settings.receipts.page_entries).unwrap() - 1;
    let page_count = usize::try_from(pages).unwrap();
    let mut counts: BTreeMap<PageNumber, usize> = BTreeMap::new();
    let mut ids = ids(0);
    let full = ids
        .by_ref()
        .filter(|id| {
            let count = counts.entry(page_of(*id, settings)).or_default();
            *count += 1;
            *count <= stored
        })
        .take(stored * page_count);
    let receipts = receipts_of(full, settings);
    let messages = fill_with_batch(&scene, &receipts, ids);

    let bytes = |file: &Path| fs::metadata(file).unwrap().len();
    let folder = &scene.mailbox.folder;
    let mut read = bytes(&folder.join(INDEX_FILE));
    for page in fs::read_dir(folder.join(ROUTINE_RECEIPTS_FOLDER)).unwrap() {
        let page = bytes(&page.unwrap().path());
        assert!(page + RECEIPT_ENTRY_BYTES as u64 <= settings.receipts.page_bytes);
        read += page;
    }
    // The check leaves too few bytes for the index and the pages.
    let reserve = Reserve::of(folder, messages.len(), 0, settings).unwrap();
    assert!(read > reserve.hard());
    scene.settings.receipts.check_bytes = u64::MAX;
    let due = delivery_tests::due();
    leave_confirmed(&scene, due);
    let recovered = recovery_tests::recover(&scene, due, 1);
    assert_eq!(recovered.unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.claims(), []);
    for message in &messages {
        assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
    }
}

#[test]
fn confirmed_claims_with_full_pages_recover_in_one_pass() {
    let claims = 3;
    let changes: [fn(&mut Settings); 2] = [|_| (), use_largest_pages];
    for change in changes {
        let fixture = Fixture::new();
        let mut scene = Scene::open(fixture.root());
        change(&mut scene.settings);
        scene.settings.receipts.check_bytes = u64::MAX;
        let group = 2;
        scene.settings.batch.messages = claims * group;
        scene.settings.mailbox.routine.messages = scene.settings.batch.messages;
        let messages = fill_with_full_pages(&scene);
        scene.settings.batch.messages = group;
        let mut now = delivery_tests::due();
        for _ in 0..claims {
            leave_confirmed(&scene, now);
            now = now.plus(QUIET);
        }
        let limit = usize::try_from(claims).unwrap();
        assert_eq!(scene.claims().len(), limit);

        // The budget of the pass pays for the schedule and the index, but not for the pages.
        let folder = &scene.mailbox.folder;
        let bytes = |file: &Path| reserve::length(file).unwrap();
        let records = bytes(&folder.join(SCHEDULE_FILE)) + bytes(&folder.join(INDEX_FILE));
        let pages: u64 = fs::read_dir(folder.join(ROUTINE_RECEIPTS_FOLDER))
            .unwrap()
            .map(|page| bytes(&page.unwrap().path()))
            .sum();
        let pass_bytes = 2 * records;
        assert!(pass_bytes < pages, "{pass_bytes} and {pages}");
        let terms = Terms {
            settings: &scene.settings,
            now,
            quiet: QUIET,
        };
        let budget = &mut Budget {
            reads: ReadAllowance::new(pass_bytes),
            ..scene.attempt_budget()
        };
        let recovered = recovery::recover(&scene.mailbox, terms, limit, budget);
        assert_eq!(recovered.unwrap(), RecoveryStep::Clean);
        assert_eq!(scene.claims(), []);
        for message in &messages {
            assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
        }
        let (schedule, _) = scene.state();
        assert_eq!(schedule.counts.receipts.entries, messages.len() as u64);
    }
}

#[test]
fn a_lost_message_does_not_stop_the_largest_group() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings.mailbox.routine.messages = scene.settings.batch.messages;
    let messages = fill_with_full_pages(&scene);
    scene.add_failed(MAILBOX_MESSAGES - messages.len());
    let (lost, others) = messages.split_first().unwrap();
    fs::remove_file(scene.body_file(lost.id)).unwrap();
    let transport = ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Confirmed]);
    let mail = Mail::Oldest(Priority::Routine);
    let delivered = scene.deliver_in_attempt(&transport, &mail, delivery_tests::due());
    assert!(
        matches!(delivered, Ok(Delivered::Confirmed)),
        "{delivered:?}"
    );
    assert_eq!(transport.count(), 1);
    assert_eq!(scene.receipt(lost.id), Some(ReceiptResult::Failed));
    for message in others {
        assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
    }
}

#[test]
fn lost_messages_that_do_not_fit_end_in_the_next_passes() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    use_largest_pages(&mut scene.settings);
    scene.settings.batch.messages = 16;
    scene.settings.mailbox.routine.messages = scene.settings.batch.messages;
    let messages = fill_with_full_pages(&scene);
    let folder = &scene.mailbox.folder;
    let bodies = scene.settings.batch.bytes;
    let reserve = Reserve::of(folder, messages.len(), bodies, &scene.settings).unwrap();
    let index = reserve::length(&folder.join(INDEX_FILE)).unwrap();
    // The attempt pays for its group, but not for the page of each lost message.
    scene.settings.delivery.read_bytes =
        reserve.at_claim() + reserve.schedule_change() + index + PROCESS_BYTES;
    let (lost, others) = messages.split_at(12);
    for message in lost {
        fs::remove_file(scene.body_file(message.id)).unwrap();
    }
    let failed = |scene: &Scene| {
        let failed =
            |message: &&StoredMessage| scene.receipt(message.id) == Some(ReceiptResult::Failed);
        lost.iter().filter(failed).count()
    };

    let transport = ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Confirmed]);
    let mail = Mail::Oldest(Priority::Routine);
    let due = delivery_tests::due();
    let mut ended = 0;
    while ended < lost.len() {
        let delivered = scene.deliver_in_attempt(&transport, &mail, due);
        let before = mem::replace(&mut ended, failed(&scene));
        assert!(before < ended, "{delivered:?}");
        if ended < lost.len() {
            assert!(
                matches!(delivered, Ok(Delivered::Postponed)),
                "{delivered:?}"
            );
        } else {
            // The first pass did not end each of them.
            assert_ne!(before, 0);
            // This pass read the pages of the last ones, so its other bytes permit no delivery.
            reserve_tests::assert_too_large(&delivered);
        }
        assert_eq!(transport.count(), 0);
    }
    assert_eq!(scene.unclaimed(), others.len());

    // The next pass has no lost message, so the delivery has all its bytes.
    let next = due.plus(scene.settings.repair_interval);
    let delivered = scene.deliver_in_attempt(&transport, &mail, next);
    assert!(
        matches!(delivered, Ok(Delivered::Confirmed)),
        "{delivered:?}"
    );
    assert_eq!(transport.count(), 1);
    for message in others {
        assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
    }
    let (schedule, _) = scene.state();
    assert_eq!(schedule.counts.receipts.entries, messages.len() as u64);
}

#[test]
fn a_smaller_page_setting_stops_no_delivery_that_has_its_place() {
    let changes: [fn(&mut Settings); 2] = [
        |settings| settings.receipts.page_entries = 1,
        |settings| settings.receipts.page_bytes = 1,
    ];
    for make_smaller in changes {
        let fixture = Fixture::new();
        let mut scene = Scene::open(fixture.root());
        let first = scene.add_new("first", delivery_tests::arrival());
        {
            let settings = &scene.settings;
            let page = page_of(first.id, settings);
            let receipts = receipts_of(ids_of(page, 0, settings).take(4), settings);
            let budget = &mut fixture::budget();
            let lock = scene.mailbox.lock(budget).unwrap();
            record(&lock, &receipts, settings, budget).unwrap();
        }
        make_smaller(&mut scene.settings);

        let due = delivery_tests::due();
        assert_attempt_confirms(&scene, &[first]);
        let recovered = recovery_tests::recover(&scene, due, 8);
        assert_eq!(recovered.unwrap(), RecoveryStep::Clean);
        let later = scene.add_new("later", delivery_tests::arrival());
        assert_attempt_confirms(&scene, &[later]);
    }
}

#[test]
fn a_page_setting_above_the_fixed_limit_gives_no_more_room() {
    let mut fixture = Fixture::new();
    fixture.settings.receipts.pages = 1;
    fixture.settings.receipts.page_entries = u64::MAX;
    fixture.settings.receipts.page_bytes = u64::MAX;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let mut ids = ids(0);
    let new = ids.next().unwrap();
    let schedule = Schedule::first(1, fixture::receipt_pages(settings));
    let mail = (&schedule, &index_of(Vec::new()));
    for (added, room) in [(RECEIPT_PAGE_ENTRIES - 1, Room::Fits), (1, Room::Full)] {
        let entries = receipts_of(ids.by_ref().take(added), settings);
        record(&lock, &entries, settings, budget).unwrap();
        let found = receipts::has_room(&lock, mail, new, Priority::Routine, settings, budget);
        assert_eq!(found.unwrap(), room);
    }
}

#[test]
fn stored_and_reserved_messages_keep_their_places() {
    let mut fixture = Fixture::new();
    fixture.settings.receipts.page_entries = 3;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let page = page_of(ids(0).next().unwrap(), settings);
    let ids: Vec<_> = ids_of(page, 0, settings).take(4).collect();
    let [with_receipt, stored, reserved, new] = ids.try_into().unwrap();
    let entries = receipts_of([with_receipt], settings);
    record(&lock, &entries, settings, budget).unwrap();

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
        let mut schedule = Schedule::first(1, fixture::receipt_pages(settings));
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
fn a_message_with_a_receipt_keeps_one_place() {
    let mut fixture = Fixture::new();
    fixture.settings.receipts.page_entries = 3;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let page = page_of(ids(0).next().unwrap(), settings);
    let ids: Vec<_> = ids_of(page, 0, settings).take(3).collect();
    let [failed, stored, new] = ids.try_into().unwrap();
    // A failed message stays in the index, and it has a receipt already.
    record(&lock, &receipts_of([failed], settings), settings, budget).unwrap();
    let body = fixture::index_entry(&message("body"));
    let index = index_of(
        [failed, stored]
            .map(|id| IndexEntry { id, ..body.clone() })
            .into(),
    );
    let schedule = Schedule::first(1, fixture::receipt_pages(settings));
    let mail = (&schedule, &index);
    let room = receipts::has_room(&lock, mail, new, Priority::Routine, settings, budget);
    assert_eq!(room.unwrap(), Room::Fits);
}

#[test]
fn a_page_above_a_smaller_limit_still_changes_its_receipts() {
    let mut fixture = Fixture::new();
    fixture.settings.receipts.pages = 1;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    // The page is full to its fixed limit.
    let mut entries = receipts_of(ids(0).take(RECEIPT_PAGE_ENTRIES + 1), settings);
    let new = entries.pop().unwrap();
    for entry in &mut entries {
        entry.result = ReceiptResult::Failed;
    }
    record(&lock, &entries, settings, budget).unwrap();

    let mut fewer_entries = fixture::settings(fixture.root());
    fewer_entries.receipts.pages = 1;
    fewer_entries.receipts.page_entries = 2;
    let mut fewer_bytes = fixture::settings(fixture.root());
    fewer_bytes.receipts.pages = 1;
    fewer_bytes.receipts.page_bytes = RECEIPT_ENTRY_BYTES as u64;
    let other_delivery = ReceiptEntry {
        delivery: DeliveryId::new(),
        ..entries[0].clone()
    };
    let confirmed = ReceiptEntry {
        result: ReceiptResult::Confirmed,
        ..entries[0].clone()
    };
    for (settings, changed) in [
        (&fewer_bytes, other_delivery),
        (&fewer_bytes, confirmed.clone()),
        (&fewer_entries, confirmed),
    ] {
        let added = record(&lock, slice::from_ref(&changed), settings, budget);
        assert_eq!(added.unwrap(), 0);
        let found = find(&mailbox.folder, changed.id, settings, budget);
        assert_eq!(found.unwrap(), Some(changed));
        let added = record(&lock, slice::from_ref(&new), settings, budget);
        assert!(matches!(added, Err(ReceiptError::PageFull(_))), "{added:?}");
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
    assert_eq!(record(&lock, &[failed], settings, budget).unwrap(), 1);
    let again = record(&lock, slice::from_ref(&confirmed), settings, budget);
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
    let found = find(&mailbox.folder, message.id, settings, budget);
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
    record(&lock, &entries, settings, budget).unwrap();
    let (name, mut page) = pages(&mailbox.folder, settings).pop_first().unwrap();
    let whole = page.clone();
    let entry = page["entries"][0].clone();
    page["entries"].as_array_mut().unwrap().push(entry);
    let path = mailbox.folder.join(ROUTINE_RECEIPTS_FOLDER).join(name);
    fs::write(path, page.to_string()).unwrap();

    let added = record(&lock, &entries, settings, budget);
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
    let added = record(&lock, &batch, settings, budget);
    assert_eq!(added.unwrap(), 2);
    for entry in [last, first[1].clone()] {
        let found = find(&mailbox.folder, entry.id, settings, budget);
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
    fixture.settings.receipts.pages = 2;
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let page = page_of(ids(0).next().unwrap(), settings);
    let other = ids(0).find(|id| page_of(*id, settings) != page).unwrap();
    let too_many = ids_of(page, 0, settings).take(RECEIPT_PAGE_ENTRIES + 1);
    let batch = receipts_of(too_many.chain([other]), settings);
    assert!(matches!(
        record(&lock, &batch, settings, budget),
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
        .find(|id| page_of(*id, settings) != page_of(first, settings))
        .unwrap();
    // The two pages together have more bytes than the answer can read.
    for id in [first, second] {
        let page = page_of(id, settings);
        let entries = receipts_of(ids_of(page, 0, settings).take(32), settings);
        record(&lock, &entries, settings, &mut fixture.budget).unwrap();
    }
    let query = ResultQuery {
        id:        first,
        sender:    SenderKey::try_from("session:a").unwrap(),
        recipient: mailbox.id.clone(),
    };
    let mut budget = fixture::budget();
    let schedule = fs::metadata(mailbox.folder.join(SCHEDULE_FILE)).unwrap();
    budget.reads = ReadAllowance::new(settings.receipts.page_bytes + schedule.len());
    let answer = result::lookup(&mailbox, &query, &mut budget).unwrap();
    assert_eq!(answer, StoredResult::Confirmed { at: end() });
}

#[test]
fn another_page_count_does_not_hide_a_receipt() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let mut one_page = fixture::settings(fixture.root());
    one_page.receipts.pages = 1;
    let id = ids(0)
        .find(|id| page_of(*id, settings) != page_of(*id, &one_page))
        .unwrap();
    let lock = mailbox.lock(budget).unwrap();
    record(&lock, &receipts_of([id], settings), settings, budget).unwrap();
    drop(lock);

    let mailbox = fixture::open_at(fixture.root(), &one_page, budget).unwrap();
    let query = ResultQuery {
        id,
        sender: SenderKey::try_from("session:a").unwrap(),
        recipient: mailbox.id.clone(),
    };
    let answer = result::lookup(&mailbox, &query, budget).unwrap();
    assert_eq!(answer, StoredResult::Confirmed { at: end() });
}

#[test]
fn a_mailbox_with_no_schedule_has_no_result() {
    let mut fixture = Fixture::new();
    let budget = &mut fixture::budget();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let id = MessageId::new();
    let lock = mailbox.lock(budget).unwrap();
    record(&lock, &receipts_of([id], settings), settings, budget).unwrap();
    fs::remove_file(mailbox.folder.join(SCHEDULE_FILE)).unwrap();
    let query = ResultQuery {
        id,
        sender: SenderKey::try_from("session:a").unwrap(),
        recipient: mailbox.id.clone(),
    };
    let answer = result::lookup(&mailbox, &query, budget).unwrap();
    assert_eq!(answer, StoredResult::Unknown);
}

#[test]
fn a_receipt_stays_as_long_as_its_message_is_accepted() {
    let settings = &Fixture::new().settings;
    let keep = settings.receipts.keep;
    let early = fixture::index_entry(&message("body"));
    let late = IndexEntry {
        sent_at: end().plus(Duration::from_secs(5)),
        ..early.clone()
    };
    for (message, expires) in [(&early, end().plus(keep)), (&late, late.sent_at.plus(keep))] {
        let receipt = receipt(message, ReceiptResult::Confirmed, settings);
        assert_eq!(receipt.expires, expires);
    }
}

#[test]
fn only_an_expired_receipt_without_a_reference_leaves() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let page = page_of(ids(0).next().unwrap(), settings);
    let ids: Vec<_> = ids_of(page, 0, settings).take(3).collect();
    let [plain, referenced, later] = ids.try_into().unwrap();
    let mut entries = receipts_of([plain, referenced, later], settings);
    let expires = end().plus(Duration::from_hours(24));
    entries[2].expires = expires.plus(Duration::from_micros(1));
    record(&lock, &entries, settings, budget).unwrap();

    let routine = Priority::Routine;
    for (now, removed, stored) in [
        (end(), 0, vec![plain, referenced, later]),
        (expires, 1, vec![referenced, later]),
        (expires, 0, vec![referenced, later]),
    ] {
        let kept = [referenced];
        let count = receipts::expire(&lock, page, routine, now, &kept, budget);
        assert_eq!(count.unwrap(), removed);
        for id in [plain, referenced, later] {
            let found = find(&mailbox.folder, id, settings, budget).unwrap();
            assert_eq!(found.is_some(), stored.contains(&id));
        }
    }
}

#[test]
fn two_writers_of_one_page_lose_no_receipt() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let page = page_of(ids(0).next().unwrap(), settings);
    let entries = receipts_of(ids_of(page, 0, settings).take(12), settings);
    thread::scope(|scope| {
        for part in entries.chunks(6) {
            let mailbox = &mailbox;
            scope.spawn(move || {
                let budget = &mut fixture::budget();
                for entry in part.chunks(1) {
                    let lock = mailbox.lock(budget).unwrap();
                    record(&lock, entry, settings, budget).unwrap();
                }
            });
        }
    });
    for entry in entries {
        let found = find(&mailbox.folder, entry.id, settings, &mut fixture.budget);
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
    store_index(&lock, &index);
    let batch = [
        (&confirmed, ReceiptResult::Confirmed),
        (&failed, ReceiptResult::Failed),
        (&rejected, ReceiptResult::Rejected),
        (&urgent, ReceiptResult::Confirmed),
    ]
    .map(|(entry, result)| receipt(entry, result, settings));
    record(&lock, &batch, settings, budget).unwrap();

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
            let found = result::lookup(&mailbox, &query, budget).unwrap();
            assert_eq!(found, answer, "{query:?}");
        }
    }
}

#[test]
fn a_delivery_that_ends_during_an_answer_gives_its_receipt() {
    let mut fixture = Fixture::new();
    let mailbox = fixture.open().unwrap();
    let settings = &fixture.settings;
    let budget = &mut fixture::budget();
    let lock = mailbox.lock(budget).unwrap();
    let entry = fixture::index_entry(&message("body"));
    let confirmed = receipt(&entry, ReceiptResult::Confirmed, settings);
    record(&lock, &[confirmed], settings, budget).unwrap();
    // The answer begins before the delivery stores the receipt and removes the entry.
    let (name, page) = pages(&mailbox.folder, settings).pop_first().unwrap();
    let page_file = mailbox.folder.join(ROUTINE_RECEIPTS_FOLDER).join(name);
    fs::remove_file(&page_file).unwrap();
    store_index(&lock, &index_of(vec![entry.clone()]));
    let index_file = mailbox.folder.join(INDEX_FILE);
    fixture::at_read_of(index_file.clone(), move || {
        fs::write(page_file, page.to_string()).unwrap();
        fs::write(index_file, Index::first().to_bytes().unwrap()).unwrap();
    });
    let query = ResultQuery {
        id:        entry.id,
        sender:    entry.sender,
        recipient: mailbox.id.clone(),
    };
    let answer = result::lookup(&mailbox, &query, budget).unwrap();
    assert_eq!(answer, StoredResult::Confirmed { at: end() });
}

#[test]
fn an_id_belongs_to_one_message() {
    let settings = Fixture::new().settings;
    let first = message("body");
    let with_id = |mut message: StoredMessage| {
        message.id = first.id;
        message
    };
    let changed = |field: &str, value: Value| {
        let mut message = serde_json::to_value(&first).unwrap();
        message[field] = value;
        serde_json::from_value::<StoredMessage>(message).unwrap()
    };
    let other_staff = json!({ "kind": "staff", "staff_id": "s0a1b2c3d4e6" });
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
            (
                changed("sent_at", json!("2026-02-28T10:00:01Z")),
                Sameness::Different,
            ),
            (
                changed("recipient", other_staff.clone()),
                Sameness::Different,
            ),
        ] {
            assert_eq!(result::same_message(&stored, &message), sameness);
        }
    }
}
