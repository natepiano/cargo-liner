//! Scenarios of the cleanup of a mailbox.

use std::collections::BTreeMap;
use std::fs;
use std::iter;
use std::num::NonZeroU64;
use std::os::unix;
use std::path::Path;
use std::process;
use std::process::Command;
use std::slice;
use std::time::Duration;

use serde_json::json;

use super::Mailbox;
use super::admission::Admitted;
use super::arming;
use super::arming::Replacement;
use super::claim::StoredClaim;
use super::cleanup;
use super::cleanup::CleanupError;
use super::cleanup::CleanupStep;
use super::constants::DAMAGED_FOLDER;
use super::constants::DELIVERY_FOLDER;
use super::constants::INDEX_FILE;
use super::constants::PENDING_FOLDER;
use super::constants::RECEIPTS_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::constants::REPEAT_FILE;
use super::constants::TEMPORARY_FOLDER;
use super::constants::TEMPORARY_SUFFIX;
use super::constants::URGENT_RECEIPTS_FOLDER;
use super::delivery::Delivered;
use super::delivery_tests;
use super::delivery_tests::QUIET;
use super::delivery_tests::REFUSED;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::delivery_tests::WriterState;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::fixture::STARTS;
use super::index::IndexEntry;
use super::lock::MailboxLock;
use super::log_tests;
use super::receipts;
use super::receipts::ReceiptEntry;
use super::receipts::ReceiptResult;
use super::repeat;
use super::schedule::MailboxCondition;
use super::schedule::Notice;
use super::schedule::Schedule;
use super::settlement::Terms;
use crate::budget::Budget;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Protection;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::transport::ReceiptCheck;

/// The text of each message. No line of the log can have it.
pub(super) const BODY: &str = "a text for the recipient only";
/// A file in the folder of the damaged items.
const ITEM: &str = "item";
const TWO_DAYS: Duration = Duration::from_hours(48);

/// A change after which a mailbox keeps its schedule.
type Keep = fn(&Scene);

/// Makes an entry at the path. The other path is a folder with an item outside the mailbox.
type MakeEntry = fn(&Path, &Path);

/// The entries that one call inspects with the settings of `scene`.
pub(super) fn limit(scene: &Scene) -> usize {
    usize::try_from(scene.settings.wake.cleanup_entries).unwrap()
}

/// Runs one call of the cleanup, and checks that the log has no text of a message.
pub(super) fn clean(scene: &Scene, now: Timestamp) -> CleanupStep {
    clean_entries(scene, now, limit(scene))
}

/// The same as `clean` for a call that inspects at most `limit` entries.
fn clean_entries(scene: &Scene, now: Timestamp, limit: usize) -> CleanupStep {
    try_clean(scene, now, limit).unwrap()
}

/// The same as `clean_entries` for a call that can fail.
pub(super) fn try_clean(
    scene: &Scene,
    now: Timestamp,
    limit: usize,
) -> Result<CleanupStep, CleanupError> {
    let terms = Terms {
        settings: &scene.settings,
        now,
        quiet: QUIET,
    };
    let step = cleanup::clean(&scene.mailbox, terms, limit, &mut fixture::budget());
    let log = log_tests::log_text(scene.mailbox.state_root());
    assert!(!log.contains(BODY), "{log}");
    step
}

/// Removes the messages from the index, as the end of their claim does.
fn clear_index(scene: &Scene) {
    let budget = &mut fixture::budget();
    let lock = scene.mailbox.lock(budget).unwrap();
    let (schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
    let version = schedule.version;
    index.entries.clear();
    schedule
        .commit_with_index(index, &lock, version, budget)
        .unwrap();
}

/// One new message ID for each of `count` receipt pages, in the order of the pages.
fn ids_in_pages(count: usize, scene: &Scene) -> Vec<MessageId> {
    let pages = fixture::receipt_pages(&scene.settings);
    let mut ids = BTreeMap::new();
    while ids.len() < count {
        let id = MessageId::new();
        ids.entry(receipts::page_of(id, pages)).or_insert(id);
    }
    ids.into_values().collect()
}

/// Stores a receipt of the time `at` for each ID.
pub(super) fn record(scene: &Scene, ids: &[MessageId], priority: Priority, at: Timestamp) {
    let message = fixture::index_entry(&fixture::message(BODY));
    let entries: Vec<_> = ids
        .iter()
        .map(|id| {
            let message = IndexEntry {
                id: *id,
                priority,
                ..message.clone()
            };
            ReceiptEntry::new(
                &message,
                &scene.mailbox.id,
                DeliveryId::new(),
                ReceiptResult::Confirmed,
                at,
                &scene.settings,
            )
        })
        .collect();
    let budget = &mut fixture::budget();
    let pages = fixture::receipt_pages(&scene.settings);
    let lock = scene.mailbox.lock(budget).unwrap();
    let added = receipts::record(&lock, &entries, pages, budget).unwrap();
    drop(lock);
    scene.change(|schedule| schedule.counts.receipts.entries += added as u64);
}

/// The end of a receipt of the time `at`.
pub(super) fn end_of(scene: &Scene, at: Timestamp) -> Timestamp {
    at.plus(scene.settings.receipts.keep)
}

/// The time when the cleanup looks again at an entry that it could not remove at `now`.
fn repair_after(scene: &Scene, now: Timestamp) -> Timestamp {
    now.plus(scene.settings.repair_interval)
}

fn cleanup_deadline(scene: &Scene) -> Option<Timestamp> { scene.state().0.deadlines.cleanup }

fn assert_only_lock(scene: &Scene) {
    assert_eq!(scene.files(""), 1);
    assert!(fixture::lock_file(&scene.mailbox.folder).exists());
}

/// Checks that a cleanup changes no claim, no index entry and no message file.
fn assert_mail_stays(scene: &Scene, messages: &[StoredMessage], now: Timestamp) {
    let mail = || {
        let files: Vec<_> = messages
            .iter()
            .map(|message| fs::read(scene.body_file(message.id)).unwrap())
            .collect();
        (scene.claims(), scene.state().1.entries, files)
    };
    let before = mail();
    assert_eq!(clean(scene, now), CleanupStep::Done);
    assert_eq!(mail(), before);
}

#[test]
fn receipts_in_69_pages_leave_in_calls_of_64_and_5() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let ids = ids_in_pages(69, &scene);
    record(&scene, &ids, Priority::Routine, delivery_tests::due());
    let end = end_of(&scene, delivery_tests::due());
    let stored = || {
        let found = ids.iter().filter(|id| scene.receipt(**id).is_some());
        (
            found.count(),
            scene.state().0.counts.receipts.entries,
            cleanup_deadline(&scene),
        )
    };

    let early = clean_entries(&scene, delivery_tests::due(), ids.len());
    assert_eq!(early, CleanupStep::Done);
    assert_eq!(stored(), (69, 69, Some(end)));

    assert_eq!(clean(&scene, end), CleanupStep::More);
    assert_eq!(stored(), (5, 5, Some(end)));
    assert_eq!(clean(&scene, end), CleanupStep::Emptied);
    assert_only_lock(&scene);
}

#[test]
fn a_smaller_setting_hides_no_expired_receipt() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    let ids = ids_in_pages(8, &scene);
    let (routine, urgent) = ids.split_at(4);
    record(&scene, routine, Priority::Routine, delivery_tests::due());
    record(&scene, urgent, Priority::Urgent, delivery_tests::due());
    // The open notice keeps the files of the mailbox.
    scene.request_notice(delivery_tests::due());
    let pages = scene.settings.receipts.pages;
    scene.settings.receipts.pages = NonZeroU64::MIN.get();
    let end = end_of(&scene, delivery_tests::due());
    assert_eq!(clean(&scene, end), CleanupStep::Done);

    scene.settings.receipts.pages = pages;
    for id in ids {
        assert_eq!(scene.receipt(id), None);
    }
    let (schedule, _) = scene.state();
    assert_eq!(schedule.counts.receipts.entries, 0);
    assert_eq!(schedule.deadlines.cleanup, Some(end_of(&scene, end)));
}

#[test]
fn a_call_continues_after_the_last_entry_of_the_call_before() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let ids = ids_in_pages(2, &scene);
    let (first, second) = (ids[0], ids[1]);
    let later = delivery_tests::after(60);
    record(&scene, &[first], Priority::Routine, delivery_tests::due());
    record(&scene, &[second], Priority::Routine, later);
    let first_end = end_of(&scene, delivery_tests::due());
    assert_eq!(clean_entries(&scene, later, 1), CleanupStep::More);
    assert_eq!(cleanup_deadline(&scene), Some(later));

    // Both receipts are at their end now. This call sees only the second one, and the deadline
    // comes from the call before.
    let end = end_of(&scene, later);
    assert_eq!(clean(&scene, end), CleanupStep::Done);
    assert_eq!(scene.receipt(first), Some(ReceiptResult::Confirmed));
    assert_eq!(scene.receipt(second), None);
    assert_eq!(cleanup_deadline(&scene), Some(first_end));

    assert_eq!(clean(&scene, end), CleanupStep::Emptied);
}

#[test]
fn a_stop_at_each_flush_leaves_a_mailbox_that_opens_and_ends_empty() {
    let fixture = Fixture::new();
    let copies = fixture::folder();
    let scene = Scene::open(fixture.root());
    let ids = ids_in_pages(3, &scene);
    record(&scene, &ids, Priority::Routine, delivery_tests::due());
    scene.reserve_urgent(WriterState::Stopped, delivery_tests::due());
    let end = end_of(&scene, delivery_tests::due());
    let mode = FlushMode::Copied {
        state:  fixture.root().to_owned(),
        copies: copies.path().to_owned(),
    };
    let (step, flushes) = fixture::with_flushes(mode, || clean(&scene, end));
    assert_eq!(step, CleanupStep::Emptied);
    // Each receipt page has a flush, and the end of the mailbox has one too.
    assert!(usize::try_from(flushes).unwrap() > ids.len(), "{flushes}");
    for flush in 1..=flushes {
        let copy = Scene::open(&copies.path().join(flush.to_string()));
        // The writer of a temporary file is this process. It did not stop, so the file would stay.
        for file in fs::read_dir(copy.mailbox.folder.join(TEMPORARY_FOLDER)).unwrap() {
            fs::remove_file(file.unwrap().path()).unwrap();
        }
        assert_eq!(clean(&copy, end), CleanupStep::Emptied, "{flush}");
        assert_only_lock(&copy);
    }
}

#[test]
fn a_receipt_stays_while_a_message_with_its_id_waits() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new(BODY, delivery_tests::arrival());
    record(
        &scene,
        &[message.id],
        Priority::Routine,
        delivery_tests::arrival(),
    );
    let end = end_of(&scene, delivery_tests::arrival());
    // While a message waits, an unknown entry gives no error and sets no time.
    let unknown = scene.mailbox.folder.join(TEMPORARY_FOLDER).join(ITEM);
    fs::write(&unknown, BODY).unwrap();
    assert_mail_stays(&scene, slice::from_ref(&message), end);
    assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
    assert_eq!(cleanup_deadline(&scene), Some(end_of(&scene, end)));
    fs::remove_file(unknown).unwrap();

    clear_index(&scene);
    assert_eq!(clean(&scene, end), CleanupStep::Done);
    assert_eq!(scene.receipt(message.id), None);
    // The file of the message is still there, so the mailbox is not empty.
    assert!(scene.body_file(message.id).exists());
}

#[test]
fn a_receipt_stays_while_only_a_claim_has_its_message() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let start = delivery_tests::arrival();
    let message = scene.add_new(BODY, start);
    scene.claim(&message, start);
    record(&scene, &[message.id], Priority::Routine, start);
    clear_index(&scene);
    let end = end_of(&scene, start);
    assert_eq!(clean(&scene, end), CleanupStep::Done);
    assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Confirmed));
    assert_eq!(cleanup_deadline(&scene), Some(end_of(&scene, end)));
}

#[test]
fn a_damaged_receipt_page_stops_no_other_page() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let ids = ids_in_pages(2, &scene);
    let page = receipts::page_of(ids[0], fixture::receipt_pages(&scene.settings));
    let damaged = scene
        .mailbox
        .folder
        .join(receipts::file_name(page, Priority::Routine));
    fs::write(&damaged, "{").unwrap();
    record(&scene, &ids[1..], Priority::Routine, delivery_tests::due());
    let end = end_of(&scene, delivery_tests::due());

    assert_eq!(clean(&scene, end), CleanupStep::Done);
    assert!(
        scene
            .state()
            .0
            .has_notice(MailboxCondition::DamagedReceiptPage {
                page,
                priority: Priority::Routine,
            })
    );
    assert_eq!(scene.receipt(ids[1]), None);
    assert_eq!(fs::read_to_string(damaged).unwrap(), "{");
    assert_eq!(cleanup_deadline(&scene), Some(end_of(&scene, end)));
}

#[test]
fn one_damaged_page_has_a_notice_until_a_cleanup_reads_it() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let now = delivery_tests::due();
    let ids = ids_in_pages(2, &scene);
    record(&scene, &ids, Priority::Routine, now);
    let pages = [ids[0], ids[1]].map(|id| {
        let page = receipts::page_of(id, fixture::receipt_pages(&scene.settings));
        let file = receipts::file_name(page, Priority::Routine);
        let path = scene.mailbox.folder.join(file);
        let content = fs::read_to_string(&path).unwrap();
        (page, path, content)
    });
    // The pages that are damaged, and the one that has the notice.
    for (damaged, noticed) in [
        ([true, true], Some(0)),
        ([false, true], Some(1)),
        ([true, false], Some(0)),
        ([false, false], None),
    ] {
        for ((_, path, content), is_damaged) in pages.iter().zip(damaged) {
            fs::write(path, if is_damaged { "{" } else { content.as_str() }).unwrap();
        }
        assert_eq!(clean(&scene, now), CleanupStep::Done);
        let notice = noticed.map(|number: usize| {
            let condition = MailboxCondition::DamagedReceiptPage {
                page:     pages[number].0,
                priority: Priority::Routine,
            };
            Notice::open(condition, now)
        });
        assert_eq!(
            scene.state().0.notices,
            Vec::from_iter(notice),
            "{damaged:?}"
        );
        scene.change(|schedule| {
            for notice in &mut schedule.notices {
                fixture::mark_sent(notice);
            }
        });
    }
}

#[test]
fn a_cleanup_in_more_calls_keeps_the_notice_about_a_damaged_page() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let now = delivery_tests::due();
    let ids = ids_in_pages(3, &scene);
    record(&scene, &ids, Priority::Routine, now);
    let page = receipts::page_of(ids[0], fixture::receipt_pages(&scene.settings));
    let file = receipts::file_name(page, Priority::Routine);
    fs::write(scene.mailbox.folder.join(file), "{").unwrap();
    let condition = MailboxCondition::DamagedReceiptPage {
        page,
        priority: Priority::Routine,
    };
    // Only the first call reads the damaged page, and the last page needs one more call.
    let mut calls = 1;
    while clean_entries(&scene, now, 1) == CleanupStep::More {
        assert!(scene.state().0.has_notice(condition), "{calls}");
        calls += 1;
    }
    assert!(calls > 1);
    assert!(scene.state().0.has_notice(condition));
}

#[test]
fn a_file_in_the_place_of_a_page_folder_has_the_notice_of_a_damaged_page() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let path = scene.mailbox.folder.join(URGENT_RECEIPTS_FOLDER);
    fs::remove_dir(&path).unwrap();
    fs::write(&path, BODY).unwrap();
    let files = scene.files("");
    let now = delivery_tests::due();
    let mut notice = Notice::open(
        MailboxCondition::DamagedReceiptPage {
            page:     serde_json::from_value(json!(0)).unwrap(),
            priority: Priority::Urgent,
        },
        now,
    );
    assert_eq!(clean(&scene, now), CleanupStep::Done);
    assert_eq!(scene.state().0.notices, [notice.clone()]);

    // The file stays also after the owner got the alert.
    scene.change(|schedule| fixture::mark_sent(&mut schedule.notices[0]));
    fixture::mark_sent(&mut notice);
    assert_eq!(clean(&scene, now), CleanupStep::Done);
    assert_eq!(scene.state().0.notices, [notice]);
    assert_eq!(fs::read_to_string(&path).unwrap(), BODY);
    assert_eq!(scene.files(""), files);
    assert_eq!(cleanup_deadline(&scene), Some(end_of(&scene, now)));
    // The cleanup did its work each time, so its log lines name no failure.
    assert_eq!(
        log_tests::results(&log_tests::log_lines(fixture.state_root())),
        json!([["cleanup", "finished"], ["cleanup", "finished"]])
    );
}

#[test]
fn a_refused_delivery_keeps_its_mail_and_its_receipts() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings.delivery.retry_delays = Vec::new();
    let messages = [(); 2].map(|()| scene.add_new(BODY, delivery_tests::arrival()));
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    let selection = delivery_tests::select(&messages.each_ref());
    let result = scene.deliver(&transport, &selection, delivery_tests::due());
    assert!(matches!(result, Ok(Delivered::Rejected(_))), "{result:?}");

    let now = delivery_tests::due().plus(TWO_DAYS);
    assert_mail_stays(&scene, &messages, now);
    for message in &messages {
        assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Failed));
    }
    assert_eq!(cleanup_deadline(&scene), Some(end_of(&scene, now)));
}

#[test]
fn an_uncertain_delivery_keeps_its_mail_after_48_hours() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let messages = [(); 2].map(|()| scene.add_new(BODY, delivery_tests::arrival()));
    let transport = ScriptedTransport::new();
    let selection = delivery_tests::select(&messages.each_ref());
    scene
        .deliver(&transport, &selection, delivery_tests::due())
        .unwrap();
    for offset in &scene.settings.receipts.check_offsets[1..] {
        let at = delivery_tests::due().plus(*offset);
        scene.check(&transport, scene.delivery(), at).unwrap();
    }
    let claims = scene.claims();
    assert!(
        matches!(claims[..], [StoredClaim::Uncertain(_)]),
        "{claims:?}"
    );
    assert_mail_stays(&scene, &messages, delivery_tests::due().plus(TWO_DAYS));
}

/// The ID of a process that stopped.
fn stopped_pid() -> u32 {
    let mut child = Command::new("true").spawn().unwrap();
    child.wait().unwrap();
    child.id()
}

/// Writes a temporary file of a writer that stopped at `at`.
pub(super) fn write_abandoned(scene: &Scene, at: Timestamp) {
    let name = format!("file.{}{TEMPORARY_SUFFIX}", stopped_pid());
    fixture::write_at(&scene.mailbox.folder.join(TEMPORARY_FOLDER).join(name), at);
}

#[test]
fn a_temporary_file_that_comes_between_two_calls_leaves_later() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let ids = ids_in_pages(2, &scene);
    record(&scene, &ids, Priority::Routine, delivery_tests::due());
    let end = end_of(&scene, delivery_tests::due());
    assert_eq!(clean_entries(&scene, end, 1), CleanupStep::More);

    // The next call continues after the temporary files, so it does not see this one.
    write_abandoned(&scene, end);
    assert_eq!(clean(&scene, end), CleanupStep::Done);
    let next = end_of(&scene, end);
    assert_eq!(cleanup_deadline(&scene), Some(next));
    assert_eq!(clean(&scene, next), CleanupStep::Emptied);
}

#[test]
fn a_page_above_the_limit_waits_for_a_call_of_its_own() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let pages = fixture::receipt_pages(&scene.settings);
    let first = MessageId::new();
    let second = iter::repeat_with(MessageId::new)
        .find(|id| receipts::page_of(*id, pages) == receipts::page_of(first, pages))
        .unwrap();
    let ids = [first, second];
    record(&scene, &ids, Priority::Routine, delivery_tests::due());
    let end = end_of(&scene, delivery_tests::due());
    write_abandoned(&scene, end);

    // The temporary file is the one entry of this call.
    assert_eq!(clean_entries(&scene, end, 1), CleanupStep::More);
    let confirmed = Some(ReceiptResult::Confirmed);
    assert_eq!(ids.map(|id| scene.receipt(id)), [confirmed; 2]);
    assert_eq!(clean_entries(&scene, end, 1), CleanupStep::Done);
    assert_eq!(ids.map(|id| scene.receipt(id)), [None; 2]);
    let expires = end.plus(scene.settings.temporary_expiry);
    assert_eq!(cleanup_deadline(&scene), Some(expires));
}

#[test]
fn only_an_old_temporary_file_of_a_stopped_writer_leaves() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let folder = scene.mailbox.folder.join(TEMPORARY_FOLDER);
    let file = |name: &str, pid: u32| folder.join(format!("{name}.{pid}{TEMPORARY_SUFFIX}"));
    let stopped = stopped_pid();
    let live = file("live", process::id());
    let old = file("old", stopped);
    let young = file("young", stopped);
    let written = delivery_tests::arrival();
    let minute = Duration::from_mins(1);
    fixture::write_at(&live, written);
    fixture::write_at(&old, written);
    fixture::write_at(&young, written.plus(minute));
    let left = || [&live, &old, &young].map(|file| file.exists());

    let now = written.plus(scene.settings.temporary_expiry);
    assert_eq!(clean(&scene, now), CleanupStep::Done);
    assert_eq!(left(), [true, false, true]);
    assert_eq!(cleanup_deadline(&scene), Some(now.plus(minute)));

    let now = now.plus(minute);
    assert_eq!(clean(&scene, now), CleanupStep::Done);
    assert_eq!(left(), [true, false, false]);
    assert_eq!(cleanup_deadline(&scene), Some(repair_after(&scene, now)));

    // The reservation shows that another process had this ID when it wrote the file.
    scene.reserve_urgent(WriterState::Stopped, now);
    clean(&scene, now);
    assert_eq!(left(), [false; 3]);
}

#[test]
fn a_reservation_stays_before_its_end_or_with_a_writer_or_a_file() {
    let removes_nothing = |scene: &Scene, now: Timestamp, deadline: Timestamp| {
        let before = scene.state().0.reservations;
        assert_eq!(clean(scene, now), CleanupStep::Done);
        assert_eq!(scene.state().0.reservations, before);
        assert_eq!(cleanup_deadline(scene), Some(deadline));
    };

    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    scene.reserve_urgent(WriterState::Stopped, delivery_tests::arrival());
    let held = scene.state().0.reservations.remove(0);
    let end = held.expires;
    removes_nothing(&scene, delivery_tests::arrival(), end);
    let file = scene.body_file(held.id);
    fs::write(&file, BODY).unwrap();
    removes_nothing(&scene, end, repair_after(&scene, end));
    assert!(file.exists());
    fs::remove_file(file).unwrap();
    assert_eq!(clean(&scene, end), CleanupStep::Emptied);

    let scene = Scene::open(fixture.root());
    scene.reserve_urgent(WriterState::Running, delivery_tests::arrival());
    removes_nothing(&scene, end, repair_after(&scene, end));
}

#[test]
fn an_empty_mailbox_has_only_its_lock_and_no_work() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (timers, programs) = fixture::scripted(STARTS);
    let message = scene.add_new(BODY, delivery_tests::arrival());
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let selection = delivery_tests::select(&[&message]);
    let result = scene.deliver(&transport, &selection, delivery_tests::due());
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
    let end = cleanup_deadline(&scene).unwrap();
    // An earlier mailbox with more pages can leave this one.
    let more_pages = fixture::receipt_pages(&scene.settings).saturating_add(1);
    let page = receipts::pages(more_pages).last().unwrap();
    let file = receipts::file_name(page, Priority::Urgent);
    fs::write(scene.mailbox.folder.join(file), r#"{"entries":[]}"#).unwrap();
    assert_eq!(clean(&scene, end), CleanupStep::Emptied);

    let budget = &mut fixture::budget();
    let (mailbox, settings) = (&scene.mailbox, &scene.settings);
    let existing = Mailbox::existing(fixture.root(), &mailbox.id, budget).unwrap();
    assert!(existing.is_none(), "{existing:?}");
    arming::wake_again(mailbox, end, &timers, settings, budget).unwrap();
    let next_wake = |_: &MailboxLock, _: &Schedule, _: &mut Budget| Some(end);
    let replaced = arming::replace_wake(mailbox, None, next_wake, &timers, settings, budget);
    assert_eq!(replaced.unwrap(), Replacement::NotNeeded);
    assert_eq!(fixture::calls(programs.path()), [""; 0]);
    assert_only_lock(&scene);

    let scene = Scene::open(fixture.root());
    scene.add_new(BODY, end);
    assert_eq!(scene.unclaimed(), 1);
}

#[test]
fn a_schedule_that_cannot_be_removed_is_an_error() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let before = scene.schedule();
    let result = fixture::with_fixed_names(&scene.mailbox.folder, || {
        try_clean(&scene, delivery_tests::due(), limit(&scene))
    });
    assert!(result.is_err(), "{result:?}");
    assert_eq!(scene.schedule(), before);
}

#[test]
fn an_open_notice_a_damaged_item_or_a_moved_writer_keeps_the_schedule() {
    let add_damaged_item = |scene: &Scene| {
        let folder = fixture::damaged_folder(&scene.mailbox.folder);
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join(ITEM), BODY).unwrap();
        // The item ends the search, so the unknown entry in another folder is no error.
        fs::write(scene.mailbox.folder.join(PENDING_FOLDER).join(ITEM), BODY).unwrap();
    };
    let now = delivery_tests::due().plus(TWO_DAYS);
    let later = Some(now.plus(Fixture::new().settings.receipts.keep));
    let kept: [(&str, Keep, Option<Timestamp>); 3] = [
        (
            "notice",
            |scene| scene.request_notice(delivery_tests::due()),
            later,
        ),
        ("item", add_damaged_item, later),
        (
            "writer",
            |scene| scene.change(|schedule| schedule.writer_generation += 1),
            None,
        ),
    ];
    for (name, keep, next) in kept {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        keep(&scene);
        let (before, _) = scene.state();
        let item = fixture::damaged_folder(&scene.mailbox.folder).join(ITEM);
        let had_item = item.exists();
        assert_eq!(clean(&scene, now), CleanupStep::Done, "{name}");
        let (schedule, _) = scene.state();
        assert_eq!(schedule.notices, before.notices, "{name}");
        assert_eq!(
            schedule.writer_generation, before.writer_generation,
            "{name}"
        );
        assert_eq!(schedule.deadlines.cleanup, next, "{name}");
        assert_eq!(item.exists(), had_item, "{name}");
    }
}

#[test]
fn an_unknown_entry_keeps_the_files_of_an_empty_mailbox() {
    let file = |path: &Path, _: &Path| fs::write(path, BODY).unwrap();
    let folder = |path: &Path, _: &Path| {
        fs::create_dir(path).unwrap();
        fs::write(path.join(ITEM), BODY).unwrap();
    };
    let link = |path: &Path, outside: &Path| unix::fs::symlink(outside, path).unwrap();
    let receipts_item = format!("{RECEIPTS_FOLDER}/{ITEM}");
    let page_item = format!("{URGENT_RECEIPTS_FOLDER}/{ITEM}");
    // The name of a page has three digits when its number is small.
    let no_page = format!("{URGENT_RECEIPTS_FOLDER}/0001{RECORD_SUFFIX}");
    let pending_item = format!("{PENDING_FOLDER}/{ITEM}");
    let message = format!("{PENDING_FOLDER}/{}{RECORD_SUFFIX}", MessageId::new());
    let delivery_item = format!("{DELIVERY_FOLDER}/{ITEM}");
    let claim = format!("{DELIVERY_FOLDER}/{}{RECORD_SUFFIX}", DeliveryId::new());
    let no_writer = format!("{TEMPORARY_FOLDER}/{ITEM}{TEMPORARY_SUFFIX}");
    let temporary = format!("{TEMPORARY_FOLDER}/{ITEM}.1{TEMPORARY_SUFFIX}");
    let cases: [(&str, MakeEntry); 19] = [
        (ITEM, file),
        (ITEM, folder),
        (&receipts_item, file),
        (&receipts_item, folder),
        (&page_item, file),
        (&no_page, file),
        (REPEAT_FILE, folder),
        (REPEAT_FILE, link),
        (DAMAGED_FOLDER, file),
        (DAMAGED_FOLDER, link),
        (&pending_item, file),
        (&message, folder),
        (&message, link),
        (&delivery_item, file),
        (&claim, folder),
        (&claim, link),
        (&no_writer, file),
        (&temporary, folder),
        (&temporary, link),
    ];
    for (number, (name, make)) in cases.into_iter().enumerate() {
        let fixture = Fixture::new();
        let outside = fixture::folder();
        let outside_item = outside.path().join(ITEM);
        fs::write(&outside_item, BODY).unwrap();
        let scene = Scene::open(fixture.root());
        let path = scene.mailbox.folder.join(name);
        make(&path, outside.path());
        let file_type = || fs::symlink_metadata(&path).unwrap().file_type();
        let (before, files) = (file_type(), scene.files(""));
        let had_item = path.join(ITEM).exists();
        let now = delivery_tests::due();

        let result = try_clean(&scene, now, limit(&scene));
        let text = format!("{:#}", anyhow::Error::from(result.unwrap_err()));
        assert!(text.contains(path.to_str().unwrap()), "{number}: {text}");
        assert_eq!((file_type(), scene.files("")), (before, files), "{number}");
        assert_eq!(path.join(ITEM).exists(), had_item, "{number}");
        assert!(outside_item.exists(), "{number}");
        assert_eq!(
            cleanup_deadline(&scene),
            Some(end_of(&scene, now)),
            "{number}"
        );
        assert_eq!(
            log_tests::results(&log_tests::log_lines(fixture.state_root())),
            json!([["cleanup", "failed"]]),
            "{number}"
        );
    }
}

#[test]
fn a_sent_notice_does_not_keep_the_files() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    scene.request_notice(delivery_tests::due());
    scene.change(|schedule| fixture::mark_sent(&mut schedule.notices[0]));
    let step = clean(&scene, delivery_tests::due());
    assert_eq!(step, CleanupStep::Emptied);
}

#[test]
fn a_repeated_text_keeps_the_files_until_its_window_ends() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let start = delivery_tests::arrival();
    let budget = &mut fixture::budget();
    let lock = scene.mailbox.lock(budget).unwrap();
    let message = fixture::message(BODY);
    let protection = Protection::Normal;
    repeat::count(&lock, &message, protection, start, &scene.settings, budget).unwrap();
    drop(lock);
    let end = start.plus(scene.settings.repeats.window);
    assert_eq!(clean(&scene, start), CleanupStep::Done);
    assert_eq!(cleanup_deadline(&scene), Some(end));
    assert_eq!(clean(&scene, end), CleanupStep::Emptied);
    assert_only_lock(&scene);
}

#[test]
fn a_message_enters_after_a_cleanup_removed_the_files_before_its_lock() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (timers, _programs) = fixture::scripted(STARTS);
    scene.record_prompt(delivery_tests::arrival());
    let schedule = fixture::schedule_file(&scene.mailbox.folder);
    let files = [schedule.clone(), scene.mailbox.folder.join(INDEX_FILE)];
    let remove = move || {
        for file in files {
            fs::remove_file(file).unwrap();
        }
    };
    // The first read opens the mailbox, and the second one has the lock of the admission.
    fixture::at_read_of(schedule.clone(), move || {
        fixture::at_read_of(schedule, remove);
    });
    let message = fixture::message(BODY);
    let admitted = log_tests::admit(&scene, &message, Ok(timers), delivery_tests::arrival());
    assert!(
        matches!(admitted, Ok(Admitted::Stored { .. })),
        "{admitted:?}"
    );
    assert_eq!(scene.unclaimed(), 1);
    // The files are new, so the prompt of the removed schedule is absent.
    assert_eq!(scene.state().0.last_user_prompt, None);
    assert_eq!(
        log_tests::results(&log_tests::log_lines(fixture.state_root())),
        json!([["admission", "stored"]])
    );
}
