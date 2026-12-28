//! Scenarios of the bytes that one delivery attempt keeps for its later steps.

use std::fs;
use std::mem;
use std::slice;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::Mailbox;
use super::MailboxError;
use super::claim::StoredClaim;
use super::constants::DELIVERY_FOLDER;
use super::constants::INDEX_FILE;
use super::constants::LAST_READ_BYTES;
use super::constants::LAYOUT;
use super::constants::MAILBOX_MESSAGES;
use super::constants::PROCESS_BYTES;
use super::constants::ROUTE_BYTES;
use super::constants::SCHEDULE_FILE;
use super::constants::SCHEDULE_HEAD_BYTES;
use super::constants::WRITE_BYTES;
use super::delivery;
use super::delivery::Delivered;
use super::delivery::DeliveryError;
use super::delivery::Mail;
use super::delivery_tests;
use super::delivery_tests::Asks;
use super::delivery_tests::Proof;
use super::delivery_tests::REFUSED;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::delivery_tests::WRITTEN;
use super::fixture;
use super::fixture::Fixture;
use super::receipts;
use super::receipts::ReceiptResult;
use super::receipts_tests;
use super::recovery::RecoveryStep;
use super::recovery_tests;
use super::reserve;
use super::reserve::Reserve;
use super::schedule::DeliveryCondition;
use super::schedule::NoticeCondition;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::SubmitResult;
use crate::transport::claude;

/// The body of a message whose place in a group costs more bytes than a change of the group.
const LARGE_BODY_BYTES: usize = 8_000;
const NO_REQUEST: RejectionReason = RejectionReason::NoRequest(String::new());
/// A failure that can come from a read that did not fit.
const NOTHING_WRITTEN: RejectionReason = RejectionReason::NothingWritten(String::new());
/// The bytes of a settings file, which each process reads.
const SETTINGS_BYTES: u64 = 1_000;
/// What a group of small messages has at least for its checks.
const SMALL_GROUP_CHECK_BYTES: u64 = 1_600_000;
/// The processes that stop before the first store of a check.
const STOPS: u64 = 20;

/// A mailbox whose processes read a settings file.
fn open_scene(fixture: &Fixture) -> Scene {
    let mut scene = Scene::open(fixture.root());
    scene.settings.bytes_read = SETTINGS_BYTES;
    scene
}

/// Stores `count` messages that go in one group.
fn add_group(scene: &Scene, count: usize) -> Vec<StoredMessage> {
    (0..count)
        .map(|_| scene.add_new(&"a".repeat(2_000), delivery_tests::arrival()))
        .collect()
}

/// Stores a full group of the largest messages in a mailbox with `room` messages. Each record is as
/// large as this number of messages permits.
fn fill(scene: &mut Scene, room: usize) -> Vec<StoredMessage> {
    scene.settings.mailbox.routine.messages = scene.settings.batch.messages;
    let messages = receipts_tests::fill_with_batch(scene, &[], receipts_tests::ids(0));
    scene.add_failed(room - messages.len());
    messages
}

/// The mail of `messages`, which are the oldest group of the mailbox.
fn mail_of(messages: &[StoredMessage]) -> Mail {
    delivery_tests::select(&messages.iter().collect::<Vec<_>>())
}

fn ids_of(messages: &[StoredMessage]) -> Vec<MessageId> {
    messages.iter().map(|message| message.id).collect()
}

/// The reserve of a claim with `messages`.
fn reserve_of(scene: &Scene, messages: &[StoredMessage]) -> Reserve {
    let bodies = messages
        .iter()
        .map(|message| reserve::length(&scene.body_file(message.id)).unwrap())
        .sum();
    Reserve::of(
        &scene.mailbox.folder,
        messages.len(),
        bodies,
        &scene.settings,
    )
    .unwrap()
}

/// The bytes of the schedule and the index.
fn record_bytes(scene: &Scene) -> u64 {
    [SCHEDULE_FILE, INDEX_FILE]
        .iter()
        .map(|file| reserve::length(&scene.mailbox.folder.join(file)).unwrap())
        .sum()
}

/// Gives an attempt what the delivery of `messages` needs, and one small read more.
fn allow_only(scene: &mut Scene, messages: &[StoredMessage]) {
    let records = record_bytes(scene);
    let required = reserve_of(scene, messages).at_claim();
    scene.settings.delivery.read_bytes =
        scene.settings.bytes_read + records + required + PROCESS_BYTES;
}

/// What one read of the start of the schedule and of the one claim uses.
fn state_bytes(scene: &Scene) -> u64 {
    let schedule = reserve::length(&scene.mailbox.folder.join(SCHEDULE_FILE)).unwrap();
    let claim = reserve::length(&recovery_tests::claim_file(scene)).unwrap();
    schedule.min(SCHEDULE_HEAD_BYTES) + claim
}

/// Reads until `left` bytes stay in `budget`.
const fn leave(budget: &mut Budget, left: u64) {
    let read = budget.reads.remaining().saturating_sub(left);
    budget.reads.debit(read);
}

const fn read_all(_: &mut ProvenRoute, budget: &mut Budget) { leave(budget, 0); }

fn assert_refused(delivered: &Result<Delivered, DeliveryError>) {
    assert!(
        matches!(
            delivered,
            Ok(Delivered::RouteRefused(
                RouteError::ReadLimit { .. } | RouteError::ReadsTooLarge { .. }
            ))
        ),
        "{delivered:?}"
    );
}

fn assert_submitted(delivered: &Result<Delivered, DeliveryError>) {
    assert!(
        matches!(delivered, Ok(Delivered::Submitted)),
        "{delivered:?}"
    );
}

fn assert_uncertain(delivered: &Result<Delivered, DeliveryError>) {
    assert!(
        matches!(delivered, Ok(Delivered::Uncertain)),
        "{delivered:?}"
    );
}

/// The messages of the one claim.
fn claimed(scene: &Scene) -> Vec<MessageId> {
    let claims = scene.claims();
    assert_eq!(claims.len(), 1);
    claims[0].facts().messages.clone()
}

/// The number of notices about a claim with no proof.
fn doubts(scene: &Scene) -> usize {
    let (schedule, _) = scene.state();
    schedule
        .requested_notices()
        .filter(|notice| {
            matches!(
                notice.condition(),
                NoticeCondition::Delivery(DeliveryCondition::Uncertain { .. })
            )
        })
        .count()
}

/// Delivers one new message whose first check finds nothing.
fn submit_new(scene: &Scene) -> StoredMessage {
    let message = scene.add_new("body", delivery_tests::arrival());
    let transport = ScriptedTransport::with(&[WRITTEN], &[]);
    let mail = delivery_tests::select(&[&message]);
    let delivered = scene.deliver_in_attempt(&transport, &mail, delivery_tests::due());
    assert_submitted(&delivered);
    message
}

#[test]
fn all_processes_of_an_attempt_stay_in_its_bytes() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    // Each check can use all its bytes, and the last one still has some.
    scene.settings.receipts.check_bytes = claude::smallest_check(scene.settings.batch.bytes);
    let message = scene.add_new("body", delivery_tests::arrival());
    let limit = scene.settings.delivery.read_bytes;
    let stored_before = Mutex::new(limit);
    let check_reads = Mutex::new(Vec::new());
    let read_and_compare = |_: &mut ProvenRoute, budget: &mut Budget| {
        leave(budget, 0);
        let stored = scene.sent().read_bytes_left;
        assert!(stored < *stored_before.lock().unwrap(), "{stored}");
        let state = state_bytes(&scene);
        check_reads
            .lock()
            .unwrap()
            .push((budget.reads.used(), state));
    };
    let transport = ScriptedTransport {
        on_check: &read_and_compare,
        ..ScriptedTransport::with(&[WRITTEN], &[])
    };
    let budget = &mut scene.attempt_budget();
    let mail = delivery_tests::select(&[&message]);
    let delivered = scene.with_context(&transport, delivery_tests::due(), |context| {
        delivery::deliver(context, mail, budget)
    });
    assert_submitted(&delivered);

    let mut total = budget.reads.used();
    let reserve = reserve_of(&scene, &[message]);
    let delivery = scene.delivery();
    for now in scene.later_checks() {
        *stored_before.lock().unwrap() = scene.sent().read_bytes_left;
        let first_state = state_bytes(&scene);
        scene.check(&transport, delivery, now).unwrap();
        let (read, second_state) = *check_reads.lock().unwrap().last().unwrap();
        total += SETTINGS_BYTES + first_state + reserve.bodies() + read + second_state;
        let left = scene.sent().read_bytes_left;
        assert!(total + left <= limit, "{total} and {left}");
    }
    let checks = scene.settings.receipts.check_ages.len();
    assert_eq!(check_reads.lock().unwrap().len(), checks);
    // The last check also reads the records for its notice.
    assert_eq!(doubts(&scene), 1);
    assert!(total + reserve_of(&scene, &[]).end(0) <= limit, "{total}");
}

/// Stops the process of a check after its reads, and gives their number. The records stay as they
/// were during the check.
fn stop_in_check(scene: &Scene, delivery: DeliveryId, now: Timestamp) -> u64 {
    let claim_file = recovery_tests::claim_file(scene);
    let schedule_file = fixture::schedule_file(&scene.mailbox.folder);
    let during = Mutex::new((Vec::new(), Vec::new(), 0));
    let read_and_copy = |_: &mut ProvenRoute, budget: &mut Budget| {
        leave(budget, 0);
        *during.lock().unwrap() = (
            fs::read(&claim_file).unwrap(),
            fs::read(&schedule_file).unwrap(),
            budget.reads.used(),
        );
    };
    let transport = ScriptedTransport {
        on_check: &read_and_copy,
        ..ScriptedTransport::new()
    };
    scene.check(&transport, delivery, now).unwrap();
    let (claim, schedule, read) = mem::take(&mut *during.lock().unwrap());
    assert_ne!(read, 0);
    fs::write(&claim_file, claim).unwrap();
    fs::write(&schedule_file, schedule).unwrap();
    read
}

#[test]
fn a_check_that_stopped_starts_again_with_fewer_bytes() {
    let fixture = Fixture::new();
    let scene = open_scene(&fixture);
    let message = submit_new(&scene);
    let now = scene.later_checks()[0];
    let stopped = stop_in_check(&scene, scene.delivery(), now);

    let bytes = Mutex::new(0);
    let count_bytes = |_: &mut ProvenRoute, budget: &mut Budget| {
        *bytes.lock().unwrap() = budget.reads.remaining();
    };
    let transport = ScriptedTransport {
        on_check: &count_bytes,
        ..ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed])
    };
    let result = scene.check(&transport, scene.delivery(), now);
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
    let bytes = *bytes.lock().unwrap();
    assert!((1..stopped).contains(&bytes), "{bytes} and {stopped}");
    scene.assert_delivered(&[message.id]);
}

#[test]
fn a_claim_whose_checks_stop_until_its_bytes_end_is_uncertain() {
    let fixture = Fixture::new();
    let scene = open_scene(&fixture);
    submit_new(&scene);
    let now = scene.later_checks()[0];
    let delivery = scene.delivery();
    // The bytes of an attempt pay for two full checks.
    for _ in 0..2 {
        stop_in_check(&scene, delivery, now);
        assert!(matches!(scene.claims()[..], [StoredClaim::Submitting(_)]));
    }
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let result = scene.check(&transport, delivery, now);
    assert_uncertain(&result);
    assert_eq!(transport.checks.lock().unwrap().len(), 1);
    assert!(matches!(scene.claims()[..], [StoredClaim::Uncertain(_)]));
    recovery_tests::recover(&scene, now, 1).unwrap();
    assert_eq!(doubts(&scene), 1);
}

#[test]
fn processes_that_stop_before_their_first_store_add_only_their_small_reads() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    scene.settings.receipts.check_bytes = u64::MAX;
    let message = scene.add_new("body", delivery_tests::arrival());
    let mail = delivery_tests::select(&[&message]);
    let budget = &mut scene.attempt_budget();
    let transport = ScriptedTransport::with(&[WRITTEN], &[]);
    let delivered = scene.with_context(&transport, delivery_tests::due(), |context| {
        delivery::deliver(context, mail, budget)
    });
    assert_submitted(&delivered);

    let now = scene.later_checks()[0];
    let delivery = scene.delivery();
    let stored = scene.sent().read_bytes_left;
    let claims = scene.mailbox.folder.join(DELIVERY_FOLDER);
    for _ in 0..STOPS {
        let result = fixture::with_fixed_names(&claims, || scene.check(&transport, delivery, now));
        assert!(result.is_err(), "{result:?}");
        assert_eq!(scene.sent().read_bytes_left, stored);
    }

    let state = state_bytes(&scene);
    let reserve = reserve_of(&scene, &[message]);
    let read = Mutex::new(0);
    let read_and_count = |_: &mut ProvenRoute, budget: &mut Budget| {
        leave(budget, 0);
        *read.lock().unwrap() = budget.reads.used();
    };
    let transport = ScriptedTransport {
        on_check: &read_and_count,
        ..ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed])
    };
    let result = scene.check(&transport, delivery, now);
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
    let last = SETTINGS_BYTES + 2 * state + reserve.bodies() + *read.lock().unwrap();
    let total = budget.reads.used() + STOPS * (SETTINGS_BYTES + state) + last + reserve.end(0);
    let limit = scene.settings.delivery.read_bytes
        + STOPS * (SETTINGS_BYTES + reserve.claim() + SCHEDULE_HEAD_BYTES + 1);
    assert!(total <= limit, "{total} and {limit}");
}

#[test]
fn a_claim_with_fewer_bytes_than_the_settings_file_reads_no_message() {
    for left in [0, SETTINGS_BYTES - 1] {
        let fixture = Fixture::new();
        let scene = open_scene(&fixture);
        let message = submit_new(&scene);
        recovery_tests::change_file(&recovery_tests::claim_file(&scene), |claim| {
            claim["read_bytes_left"] = json!(left);
        });
        // A read of the message gives an error.
        fixture::make_unreadable(&scene.body_file(message.id));
        let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
        let result = scene.check(&transport, scene.delivery(), scene.later_checks()[0]);
        assert_uncertain(&result);
        assert_eq!(transport.checks.lock().unwrap().len(), 1);
        assert!(matches!(scene.claims()[..], [StoredClaim::Uncertain(_)]));
    }
}

#[test]
fn only_a_submission_has_its_bytes_in_the_claim_file() {
    let fixture = Fixture::new();
    let scene = open_scene(&fixture);
    submit_new(&scene);
    let file = recovery_tests::claim_file(&scene);
    let record: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    for (state, last_check) in [
        ("submitting", Value::Null),
        ("uncertain", json!({ "kind": "no_stop" })),
    ] {
        let mut record = record.clone();
        record["state"] = json!(state);
        record["last_check"] = last_check;
        record["read_bytes_left"] = json!(1);
        let claim: StoredClaim = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(serde_json::to_value(claim).unwrap(), record);

        // The bytes and the time of the form before this one.
        record["read_bytes_left"] = Value::Null;
        record["remaining"] = json!({ "read_bytes": 1, "milliseconds": 1 });
        assert!(serde_json::from_value::<StoredClaim>(record).is_err());
    }
    for state in ["prepared", "rejected", "confirmed"] {
        let mut record = record.clone();
        recovery_tests::set_state(&mut record, state);
        assert!(serde_json::from_value::<StoredClaim>(record.clone()).is_ok());
        record["read_bytes_left"] = json!(1);
        assert!(serde_json::from_value::<StoredClaim>(record).is_err());
    }
}

#[test]
fn a_newer_layout_refuses_the_store_of_a_check() {
    let fixture = Fixture::new();
    let scene = open_scene(&fixture);
    submit_new(&scene);
    let schedule_file = fixture::schedule_file(&scene.mailbox.folder);
    let claim_file = recovery_tests::claim_file(&scene);
    let during = Mutex::new(Vec::new());
    let change_layout = |_: &mut ProvenRoute, _: &mut Budget| {
        recovery_tests::change_file(&schedule_file, |schedule| {
            schedule["layout"] = json!(LAYOUT + 1);
        });
        *during.lock().unwrap() = fs::read(&claim_file).unwrap();
    };
    let transport = ScriptedTransport {
        on_check: &change_layout,
        ..ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed])
    };
    let result = scene.check(&transport, scene.delivery(), scene.later_checks()[0]);
    assert!(
        matches!(
            result,
            Err(DeliveryError::Mailbox(MailboxError::NewerLayout(_)))
        ),
        "{result:?}"
    );
    assert_eq!(fs::read(&claim_file).unwrap(), *during.lock().unwrap());
}

#[test]
fn a_full_mailbox_does_not_make_the_largest_group_smaller() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    // Each reserve grows with the records, so a mailbox with less room keeps its group too.
    let messages = fill(&mut scene, MAILBOX_MESSAGES);
    let transport = ScriptedTransport::with(&[WRITTEN], &[]);
    let delivered =
        scene.deliver_in_attempt(&transport, &mail_of(&messages), delivery_tests::due());
    assert_submitted(&delivered);
    assert_eq!(claimed(&scene), ids_of(&messages));
}

#[test]
fn a_group_that_becomes_smaller_after_the_proof_submits_only_its_messages() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    let bodies = ["a", "b", "c"].map(|letter| letter.repeat(LARGE_BODY_BYTES));
    let messages = bodies
        .each_ref()
        .map(|body| scene.add_new(body, delivery_tests::arrival()));
    allow_only(&mut scene, &messages);
    // The submission reads the records of the route again. The two reads use more than
    // `ROUTE_BYTES`, by more than the spare bytes of the attempt and by less than one message
    // costs.
    let transport = ScriptedTransport {
        proof_reads: ROUTE_BYTES / 2 + LARGE_BODY_BYTES as u64,
        ..ScriptedTransport::with(
            &[WRITTEN],
            &[ReceiptCheck::NotFound, ReceiptCheck::Confirmed],
        )
    };
    let delivered =
        scene.deliver_in_attempt(&transport, &mail_of(&messages), delivery_tests::due());
    assert_submitted(&delivered);

    let group = ids_of(&messages[..2]);
    assert_eq!(claimed(&scene), group);
    let text = transport.submitted.lock().unwrap()[0].text.clone();
    assert_eq!(bodies.map(|body| text.contains(&body)), [true, true, false]);

    let result = scene.check(&transport, scene.delivery(), scene.later_checks()[0]);
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
    assert_eq!(transport.count(), 1);
    assert_eq!(
        messages.each_ref().map(|message| scene.receipt(message.id)),
        [
            Some(ReceiptResult::Confirmed),
            Some(ReceiptResult::Confirmed),
            None
        ]
    );
    assert_eq!(scene.unclaimed(), 1);
}

/// Gives an attempt the bytes of the schedule and the index, but not the byte that shows their end.
fn allow_no_records(scene: &mut Scene) {
    scene.settings.delivery.read_bytes = scene.settings.bytes_read + record_bytes(scene);
}

pub(super) fn assert_too_large(delivered: &Result<Delivered, DeliveryError>) {
    assert!(
        matches!(
            delivered,
            Ok(Delivered::RouteRefused(RouteError::ReadsTooLarge { .. }))
        ),
        "{delivered:?}"
    );
}

#[test]
fn too_few_bytes_for_the_records_refuse_the_mail_before_the_first_read() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    let message = scene.add_new("body", delivery_tests::arrival());
    scene.add_failed(MAILBOX_MESSAGES - 1);
    allow_no_records(&mut scene);
    // A read of a record gives an error.
    for file in [SCHEDULE_FILE, INDEX_FILE] {
        fixture::make_unreadable(&scene.mailbox.folder.join(file));
    }
    let transport = ScriptedTransport::new();
    let mail = delivery_tests::select(&[&message]);
    let delivered = scene.deliver_in_attempt(&transport, &mail, delivery_tests::due());
    assert_too_large(&delivered);
    assert_eq!(scene.claims(), []);
    assert_eq!(transport.count(), 0);
}

#[test]
fn a_retry_with_too_few_bytes_for_the_records_waits_and_uses_no_attempt() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    let messages = add_group(&scene, 2);
    let due = delivery_tests::due();
    let refused = ScriptedTransport::with(&[REFUSED], &[]);
    scene
        .deliver_in_attempt(&refused, &mail_of(&messages), due)
        .unwrap();
    let retry_at = due.plus(scene.settings.delivery.retry_delays[0]);
    scene.assert_first_attempt(retry_at);

    scene.add_failed(MAILBOX_MESSAGES - messages.len());
    allow_no_records(&mut scene);
    // A read of the index gives an error.
    fixture::make_unreadable(&scene.mailbox.folder.join(INDEX_FILE));
    let transport = ScriptedTransport::new();
    let budget = &mut scene.attempt_budget();
    let retried = scene.with_context(&transport, retry_at, |context| {
        delivery::retry(context, scene.delivery(), budget)
    });
    assert_too_large(&retried);
    // The retry reads only the start of the schedule.
    let schedule = reserve::length(&scene.mailbox.folder.join(SCHEDULE_FILE)).unwrap();
    assert!(budget.reads.used() < schedule, "{schedule}");
    assert_eq!(transport.count(), 0);
    assert_eq!(claimed(&scene), ids_of(&messages));
    scene.assert_first_attempt(retry_at.plus(scene.settings.repair_interval));
}

/// The step before the write in which an attempt has too few bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shortage {
    Proof,
    Begin,
}

#[test]
fn mail_that_does_not_fit_before_the_write_goes_back() {
    for shortage in [Shortage::Proof, Shortage::Begin] {
        for group in [1, usize::MAX] {
            let fixture = Fixture::new();
            let mut scene = open_scene(&fixture);
            let messages = fill(&mut scene, MAILBOX_MESSAGES);
            allow_only(&mut scene, &messages);
            let group = &messages[..group.min(messages.len())];
            let reserve = reserve_of(&scene, group);
            // The question to write can read its records, but it has no bytes for the write.
            let records = reserve.schedule_change() + reserve.claim() + 2 * PROCESS_BYTES;
            let leave_records = |budget: &mut Budget| leave(budget, records);
            let mut transport = ScriptedTransport::new();
            match shortage {
                Shortage::Proof => transport.proof_reads = ROUTE_BYTES,
                Shortage::Begin => transport.on_submit = &leave_records,
            }
            let budget = &mut scene.attempt_budget();
            let delivered = scene.with_context(&transport, delivery_tests::due(), |context| {
                delivery::deliver(context, mail_of(group), budget)
            });
            assert_refused(&delivered);
            assert_eq!(transport.count(), 0);
            // The return of the mail is in the bytes of the attempt.
            assert_eq!(scene.claims(), [], "{shortage:?}");
            assert_eq!(scene.unclaimed(), messages.len());
            assert!(budget.reads.used() <= scene.settings.delivery.read_bytes);
        }
    }
}

#[test]
fn the_first_check_can_use_each_byte_that_the_store_of_its_result_does_not_need() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    scene.settings.receipts.check_bytes = u64::MAX;
    let message = scene.add_new("body", delivery_tests::arrival());
    let reserve = reserve_of(&scene, slice::from_ref(&message));
    let before = Mutex::new(0);
    let count_before = |budget: &mut Budget| *before.lock().unwrap() = budget.reads.remaining();
    let during = Mutex::new((0, 0));
    let count_during = |_: &mut ProvenRoute, budget: &mut Budget| {
        let bytes = budget.reads.remaining() + budget.reads.used();
        *during.lock().unwrap() = (bytes, scene.sent().read_bytes_left);
    };
    let transport = ScriptedTransport {
        on_submit: &count_before,
        on_check: &count_during,
        ..ScriptedTransport::with(&[WRITTEN], &[])
    };
    let mail = delivery_tests::select(&[&message]);
    let delivered = scene.deliver_in_attempt(&transport, &mail, delivery_tests::due());
    assert_submitted(&delivered);
    let (bytes, stored) = *during.lock().unwrap();
    assert_eq!(stored, reserve.hard());
    // Only the records that the question to write reads are absent.
    let records = reserve.schedule_change() + 2 * reserve.claim() + 2 * PROCESS_BYTES;
    let before = *before.lock().unwrap();
    assert!((before - records..=before).contains(&bytes), "{bytes}");
}

#[test]
fn a_transport_that_reads_all_its_bytes_before_the_write_uses_no_attempt() {
    // A transport can also find the limit itself. Then it does not ask to write.
    for asks in [Asks::Once, Asks::Never] {
        // In a full mailbox, the return of the mail needs more bytes than the store of a result.
        // The claim makes the index longer, so the return needs more bytes than before the claim.
        for failed in [0, MAILBOX_MESSAGES - 1] {
            let fixture = Fixture::new();
            let scene = open_scene(&fixture);
            let message = scene.add_new("body", delivery_tests::arrival());
            scene.add_failed(failed);
            let mail = delivery_tests::select(&[&message]);
            let read_too_much = || ScriptedTransport {
                on_submit: &|budget: &mut Budget| leave(budget, 0),
                asks,
                ..ScriptedTransport::with(&[SubmitResult::Rejected(NOTHING_WRITTEN)], &[])
            };
            let due = delivery_tests::due();
            let delivered = scene.deliver_in_attempt(&read_too_much(), &mail, due);
            assert_refused(&delivered);
            assert_eq!(scene.claims(), [], "{asks:?} with {failed}");
            assert_eq!(scene.unclaimed(), 1);

            // The next attempt is the first one, and its retry does not count either.
            let refused = ScriptedTransport::with(&[REFUSED], &[]);
            scene.deliver_in_attempt(&refused, &mail, due).unwrap();
            let retry_at = due.plus(scene.settings.delivery.retry_delays[0]);
            scene.assert_first_attempt(retry_at);
            let retried = scene.with_context(&read_too_much(), retry_at, |context| {
                delivery::retry(context, scene.delivery(), &mut scene.attempt_budget())
            });
            assert_refused(&retried);
            scene.assert_first_attempt(retry_at.plus(scene.settings.repair_interval));
        }
    }
}

/// How an attempt ends whose transport did not ask to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unasked {
    /// The mail goes back and has no attempt.
    ReadLimit,
    /// The attempt counts, and a retry follows.
    Rejected,
}

#[test]
fn only_a_failure_with_almost_no_bytes_left_ends_at_the_read_limit() {
    let most = LAST_READ_BYTES - 1;
    for (reason, left, unasked) in [
        (NOTHING_WRITTEN, 1, Unasked::ReadLimit),
        (NOTHING_WRITTEN, most, Unasked::ReadLimit),
        (NOTHING_WRITTEN, LAST_READ_BYTES, Unasked::Rejected),
        (NO_REQUEST, most, Unasked::ReadLimit),
        (RejectionReason::Refused, 1, Unasked::Rejected),
        (RejectionReason::Refused, most, Unasked::Rejected),
    ] {
        let fixture = Fixture::new();
        let scene = open_scene(&fixture);
        let message = scene.add_new("body", delivery_tests::arrival());
        let read = |budget: &mut Budget| leave(budget, left);
        let rejection = SubmitResult::Rejected(reason.clone());
        let transport = ScriptedTransport {
            on_submit: &read,
            asks: Asks::Never,
            ..ScriptedTransport::with(slice::from_ref(&rejection), &[])
        };
        let mail = delivery_tests::select(&[&message]);
        let due = delivery_tests::due();
        let delivered = scene.deliver_in_attempt(&transport, &mail, due);
        match unasked {
            Unasked::ReadLimit => {
                assert!(
                    matches!(
                        delivered,
                        Ok(Delivered::RouteRefused(RouteError::ReadLimit { .. }))
                    ),
                    "{rejection:?} with {left}: {delivered:?}"
                );
                assert_eq!(scene.claims(), []);
                assert_eq!(scene.unclaimed(), 1);
            },
            Unasked::Rejected => {
                assert!(
                    matches!(delivered, Ok(Delivered::Rejected(_))),
                    "{rejection:?} with {left}: {delivered:?}"
                );
                let retry_at = due.plus(scene.settings.delivery.retry_delays[0]);
                scene.assert_first_attempt_after(&reason, retry_at);
            },
        }
    }
}

#[test]
fn a_refused_proof_with_no_bytes_left_keeps_its_cause() {
    let fixture = Fixture::new();
    let scene = open_scene(&fixture);
    let message = scene.add_new("body", delivery_tests::arrival());
    let transport = ScriptedTransport {
        proof: Proof::Refused,
        proof_reads: u64::MAX,
        ..ScriptedTransport::new()
    };
    let mail = delivery_tests::select(&[&message]);
    let delivered = scene.deliver_in_attempt(&transport, &mail, delivery_tests::due());
    assert!(
        matches!(delivered, Ok(Delivered::RouteRefused(RouteError::NoServer))),
        "{delivered:?}"
    );
    assert_eq!(scene.claims(), []);
    assert_eq!(scene.unclaimed(), 1);
}

#[test]
fn the_recovery_gives_back_mail_whose_return_does_not_fit() {
    let fixture = Fixture::new();
    let scene = open_scene(&fixture);
    let message = scene.add_new("body", delivery_tests::arrival());
    let grow_and_read = |budget: &mut Budget| {
        scene.add_failed(MAILBOX_MESSAGES - 1);
        leave(budget, 0);
    };
    let transport = ScriptedTransport {
        on_submit: &grow_and_read,
        ..ScriptedTransport::new()
    };
    let mail = delivery_tests::select(&[&message]);
    let due = delivery_tests::due();
    let delivered = scene.deliver_in_attempt(&transport, &mail, due);
    assert_refused(&delivered);
    assert!(matches!(scene.claims()[..], [StoredClaim::Prepared(_)]));

    recovery_tests::stop_writers(&scene);
    let recovered = recovery_tests::recover(&scene, due, 1);
    assert_eq!(recovered.unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.claims(), []);
    assert_eq!(scene.unclaimed(), 1);
    assert_eq!(transport.count(), 0);
}

#[test]
fn a_write_without_a_question_is_never_submitted_again() {
    // The schedule of a full mailbox does not fit in the bytes that stay.
    for new in [0, MAILBOX_MESSAGES - 1] {
        let fixture = Fixture::new();
        let scene = open_scene(&fixture);
        let message = scene.add_new("body", delivery_tests::arrival());
        let grow_and_read = |budget: &mut Budget| {
            scene.add_failed(new);
            leave(budget, 0);
        };
        let transport = ScriptedTransport {
            on_submit: &grow_and_read,
            asks: Asks::Never,
            ..ScriptedTransport::with(&[WRITTEN], &[])
        };
        let mail = delivery_tests::select(&[&message]);
        let due = delivery_tests::due();
        let delivered = scene.deliver_in_attempt(&transport, &mail, due);
        assert_submitted(&delivered);
        assert!(matches!(scene.claims()[..], [StoredClaim::Submitting(_)]));

        // The steps of the next pass.
        recovery_tests::recover(&scene, due, 1).unwrap();
        let check_at = due.plus(scene.settings.delivery.timeout);
        assert_eq!(scene.state().0.deadlines.receipt_check, Some(check_at));
        let delivery = scene.delivery();
        scene.check(&transport, delivery, check_at).unwrap();
        // The quiet period after the submission must not hide a second submission.
        let again = scene.deliver(&transport, &mail, due.plus(delivery_tests::QUIET));
        delivery_tests::assert_not_waiting(&again);
        let again = scene.retry(&transport, delivery, check_at);
        assert!(again.is_err(), "{again:?}");
        assert_eq!(transport.count(), 1);
    }
}

#[test]
fn a_retry_keeps_its_group_or_waits() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    let messages = add_group(&scene, 3);
    let refused = ScriptedTransport::with(&[REFUSED], &[]);
    let due = delivery_tests::due();
    scene.deliver(&refused, &mail_of(&messages), due).unwrap();
    let mut now = due.plus(scene.settings.delivery.retry_delays[0]);
    scene.assert_first_attempt(now);

    allow_only(&mut scene, &messages);
    // A retry reads its claim two times before the size test.
    scene.settings.delivery.read_bytes += 2 * reserve_of(&scene, &messages).claim();
    let enough = scene.settings.delivery.read_bytes;
    let too_few = reserve_of(&scene, &messages).at_claim() - 1;
    let retry = |scene: &Scene, transport: &ScriptedTransport<'_>, now: Timestamp| {
        scene.with_context(transport, now, |context| {
            delivery::retry(context, scene.delivery(), &mut scene.attempt_budget())
        })
    };
    for (read_bytes, proof_reads) in [(too_few, 0), (enough, ROUTE_BYTES)] {
        scene.settings.delivery.read_bytes = read_bytes;
        let transport = ScriptedTransport {
            proof_reads,
            ..ScriptedTransport::new()
        };
        assert_refused(&retry(&scene, &transport, now));
        assert_eq!(transport.count(), 0);
        assert_eq!(claimed(&scene), ids_of(&messages));
        now = now.plus(scene.settings.repair_interval);
        scene.assert_first_attempt(now);
    }
    let transport = ScriptedTransport::with(&[WRITTEN], &[]);
    assert_submitted(&retry(&scene, &transport, now));
    assert_eq!(claimed(&scene), ids_of(&messages));
}

#[test]
fn new_mail_before_the_write_does_not_hold_the_group() {
    let fixture = Fixture::new();
    let scene = open_scene(&fixture);
    let messages = add_group(&scene, 3);
    let due = delivery_tests::due();
    let add_new = |_: &mut Budget| {
        scene.add_new("new", due);
    };
    let transport = ScriptedTransport {
        on_submit: &add_new,
        ..ScriptedTransport::with(&[WRITTEN], &[])
    };
    let delivered = scene.deliver_in_attempt(&transport, &mail_of(&messages), due);
    assert_submitted(&delivered);
    assert_eq!(claimed(&scene), ids_of(&messages));
    assert_eq!(scene.unclaimed(), 1);
}

#[test]
fn too_few_bytes_for_a_group_leave_its_newest_messages_or_make_no_claim() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    let messages = add_group(&scene, 3);
    let due = delivery_tests::due();
    let transport = ScriptedTransport::with(&[WRITTEN], &[]);
    scene.settings.delivery.read_bytes = reserve_of(&scene, &messages[..1]).at_claim() - 1;
    let delivered = scene.deliver_in_attempt(&transport, &mail_of(&messages), due);
    assert_refused(&delivered);
    assert_eq!(scene.claims(), []);
    assert_eq!(transport.count(), 0);

    let (group, _) = messages.split_at(2);
    allow_only(&mut scene, group);
    let delivered = scene.deliver_in_attempt(&transport, &mail_of(&messages), due);
    assert_submitted(&delivered);
    assert_eq!(claimed(&scene), ids_of(group));
    assert_eq!(scene.unclaimed(), 1);
}

#[test]
fn a_group_of_small_messages_keeps_most_bytes_for_its_checks() {
    let fixture = Fixture::new();
    let scene = open_scene(&fixture);
    let count = usize::try_from(scene.settings.batch.messages).unwrap();
    let messages: Vec<_> = (0..count)
        .map(|_| scene.add_new("body", delivery_tests::arrival()))
        .collect();
    let during = Mutex::new(0);
    let count_bytes = |_: &mut ProvenRoute, budget: &mut Budget| {
        let check = budget.reads.remaining() + budget.reads.used();
        *during.lock().unwrap() = check + scene.sent().read_bytes_left;
    };
    let transport = ScriptedTransport {
        on_check: &count_bytes,
        ..ScriptedTransport::with(&[WRITTEN], &[])
    };
    let delivered =
        scene.deliver_in_attempt(&transport, &mail_of(&messages), delivery_tests::due());
    assert_submitted(&delivered);
    assert_eq!(claimed(&scene), ids_of(&messages));
    let left = *during.lock().unwrap() - reserve_of(&scene, &messages).hard();
    assert!(left >= SMALL_GROUP_CHECK_BYTES, "{left}");
}

#[test]
fn a_group_with_only_the_bytes_of_its_checks_starts_each_of_them() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    let messages = add_group(&scene, 3);
    let smallest_check = claude::smallest_check(scene.settings.batch.bytes);
    scene.settings.receipts.check_bytes = smallest_check;
    allow_only(&mut scene, &messages);
    // The transport uses all bytes of the route, and the first check uses all its bytes.
    let part = ROUTE_BYTES / 2;
    let read_part = |budget: &mut Budget| budget.reads.debit(part);
    let transport = ScriptedTransport {
        proof_reads: part,
        on_submit: &read_part,
        on_check: &read_all,
        ..ScriptedTransport::with(&[WRITTEN], &[])
    };
    let delivered =
        scene.deliver_in_attempt(&transport, &mail_of(&messages), delivery_tests::due());
    assert_submitted(&delivered);
    assert_eq!(claimed(&scene), ids_of(&messages));

    let checks = scene.later_checks();
    let reserve = reserve_of(&scene, &messages);
    let exact = reserve.hard() + checks.len() as u64 * reserve.start();
    assert!(scene.sent().read_bytes_left >= exact);
    recovery_tests::change_file(&recovery_tests::claim_file(&scene), |claim| {
        claim["read_bytes_left"] = json!(exact);
    });
    let (last, others) = checks.split_last().unwrap();
    let mut answers = vec![ReceiptCheck::NotFound; others.len()];
    answers.push(ReceiptCheck::Confirmed);
    let transport = ScriptedTransport::with(&[], &answers);
    let delivery = scene.delivery();
    for now in others {
        assert_submitted(&scene.check(&transport, delivery, *now));
    }
    let result = scene.check(&transport, delivery, *last);
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
    scene.assert_delivered(&ids_of(&messages));
}

#[test]
fn only_a_group_keeps_bytes_for_each_check_age() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    let messages = add_group(&scene, 2);
    let required = |scene: &Scene| {
        [&messages[..], &messages[..1]].map(|group| reserve_of(scene, group).at_write())
    };
    let [group, single] = required(&scene);
    let last = *scene.settings.receipts.check_ages.last().unwrap();
    let age = last + Duration::from_mins(1);
    scene.settings.receipts.check_ages.push(age);
    let start = reserve_of(&scene, &messages).start();
    assert_eq!(required(&scene), [group + start, single]);
}

/// The record that another program makes larger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Growth {
    Index,
    Schedule,
    Page,
}

/// Makes a record larger than the bytes that a check leaves for the store of its result.
fn grow(scene: &Scene, growth: Growth, message: MessageId) {
    let settings = &scene.settings;
    let count = usize::try_from(settings.mailbox.routine.messages).unwrap();
    match growth {
        Growth::Index => {
            let budget = &mut fixture::budget();
            let lock = scene.mailbox.lock(budget).unwrap();
            let (mut schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
            let version = schedule.version;
            for entry in fixture::index_entries(count) {
                schedule.counts.routine.add(entry.bytes);
                index.entries.push(entry);
            }
            schedule
                .commit_with_index(index, &lock, version, budget)
                .unwrap();
        },
        Growth::Schedule => scene.add_failed_notices(count),
        Growth::Page => {
            let budget = &mut fixture::budget();
            let lock = scene.mailbox.lock(budget).unwrap();
            receipts_tests::fill_page(&lock, message, settings, budget);
        },
    }
}

/// Checks that the next pass completes the one confirmed claim, which has only `message`.
fn assert_next_pass_completes(scene: &Scene, message: MessageId, now: Timestamp) {
    assert!(matches!(scene.claims()[..], [StoredClaim::Confirmed(_)]));
    assert_eq!(scene.receipt(message), None);
    let recovered = recovery_tests::recover(scene, now, 1);
    assert_eq!(recovered.unwrap(), RecoveryStep::Clean);
    assert_one_receipt(scene, message);
}

fn assert_one_receipt(scene: &Scene, message: MessageId) {
    assert_eq!(scene.claims(), []);
    assert_eq!(scene.receipt(message), Some(ReceiptResult::Confirmed));
    let (schedule, index) = scene.state();
    assert_eq!(schedule.counts.receipts.entries, 1);
    assert!(index.find(message).is_none());
}

#[test]
fn a_proof_stays_when_a_record_is_too_large_for_the_end_of_its_claim() {
    for growth in [Growth::Index, Growth::Schedule, Growth::Page] {
        let fixture = Fixture::new();
        let mut scene = open_scene(&fixture);
        scene.settings.receipts.check_bytes = u64::MAX;
        let message = scene.add_new("body", delivery_tests::arrival());
        let grow_record = || grow(&scene, growth, message.id);
        let transport = ScriptedTransport {
            on_permission: &grow_record,
            on_check: &read_all,
            ..ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Confirmed])
        };
        let mail = delivery_tests::select(&[&message]);
        let due = delivery_tests::due();
        let delivered = scene.deliver_in_attempt(&transport, &mail, due);
        assert!(
            matches!(delivered, Ok(Delivered::ConfirmedOpen)),
            "{growth:?}: {delivered:?}"
        );
        assert_next_pass_completes(&scene, message.id, due);
        assert_eq!(transport.count(), 1);
    }
}

#[test]
fn the_end_of_a_claim_needs_exactly_the_bytes_of_its_records() {
    for growth in [Growth::Index, Growth::Schedule, Growth::Page] {
        for missing in [0, 1] {
            let fixture = Fixture::new();
            let scene = open_scene(&fixture);
            let message = submit_new(&scene);
            grow(&scene, growth, message.id);
            let pages = receipts::page_bytes(
                &scene.mailbox.folder,
                &[message.id],
                Priority::Routine,
                fixture::receipt_pages(&scene.settings),
            );
            let reserve = reserve_of(&scene, slice::from_ref(&message));
            // The check of the script reads one byte.
            let before_end = reserve.bodies() + 1 + state_bytes(&scene);
            let bytes = before_end + reserve.end(pages.unwrap()) - missing;
            let budget = &mut Budget {
                reads: ReadAllowance::new(bytes),
                ..fixture::budget()
            };
            let claim = scene.claims().remove(0);
            let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
            let now = scene.later_checks()[0];
            let result = scene.with_context(&transport, now, |context| {
                context.check_claim(
                    claim,
                    scene.generation(),
                    context.settings.waits.fast.clone().unwrap(),
                    budget,
                )
            });
            if missing == 0 {
                assert!(
                    matches!(result, Ok(Delivered::Confirmed)),
                    "{growth:?}: {result:?}"
                );
                assert_one_receipt(&scene, message.id);
            } else {
                assert!(
                    matches!(result, Ok(Delivered::ConfirmedOpen)),
                    "{growth:?}: {result:?}"
                );
                assert_next_pass_completes(&scene, message.id, now);
            }
        }
    }
}

#[test]
fn a_last_check_whose_end_does_not_fit_gives_one_notice_in_the_next_pass() {
    for growth in [Growth::Index, Growth::Schedule] {
        let fixture = Fixture::new();
        let mut scene = open_scene(&fixture);
        scene.settings.receipts.check_bytes = u64::MAX;
        let message = submit_new(&scene);
        let grow_and_read = |route: &mut ProvenRoute, budget: &mut Budget| {
            grow(&scene, growth, message.id);
            read_all(route, budget);
        };
        let transport = ScriptedTransport {
            on_check: &grow_and_read,
            ..ScriptedTransport::new()
        };
        let last = scene.later_checks().pop().unwrap();
        assert_uncertain(&scene.check(&transport, scene.delivery(), last));
        assert!(matches!(scene.claims()[..], [StoredClaim::Uncertain(_)]));
        assert_eq!(doubts(&scene), 0);
        // A second pass adds no notice.
        for _ in 0..2 {
            recovery_tests::recover(&scene, last, 1).unwrap();
            assert_eq!(doubts(&scene), 1);
        }
    }
}

#[test]
fn a_rejection_whose_end_does_not_fit_has_its_retry() {
    let fixture = Fixture::new();
    let mut scene = open_scene(&fixture);
    let message = scene.add_new("body", delivery_tests::arrival());
    let group = [message];
    allow_only(&mut scene, &group);
    let reserve = reserve_of(&scene, &group);
    let records = reserve.schedule_change() + 2 * reserve.claim() + 2 * PROCESS_BYTES;
    let leave_the_write =
        |budget: &mut Budget| leave(budget, records + SCHEDULE_HEAD_BYTES + WRITE_BYTES);
    let fill_mailbox = || scene.add_failed(MAILBOX_MESSAGES - 1);
    let transport = ScriptedTransport {
        on_submit: &leave_the_write,
        on_permission: &fill_mailbox,
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    let due = delivery_tests::due();
    let delivered = scene.deliver_in_attempt(&transport, &mail_of(&group), due);
    assert!(
        matches!(delivered, Ok(Delivered::Rejected(_))),
        "{delivered:?}"
    );
    let retry_at = due.plus(scene.settings.delivery.retry_delays[0]);
    scene.assert_first_attempt(retry_at);
    assert_eq!(scene.state().0.deadlines.retry, None);

    recovery_tests::recover(&scene, due, 1).unwrap();
    assert_eq!(scene.state().0.deadlines.retry, Some(retry_at));
    let transport = ScriptedTransport::with(&[WRITTEN], &[]);
    let retried = scene.retry(&transport, scene.delivery(), retry_at);
    assert_submitted(&retried);
    assert_eq!(transport.count(), 1);
}
