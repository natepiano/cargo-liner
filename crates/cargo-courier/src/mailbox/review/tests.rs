//! Scenarios of a delivery that its owner ends or restarts, also with a stop inside the change.

use std::fs;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::Refusal;
use super::ReviewError;
use super::evidence;
use super::restart;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::mailbox::admission;
use crate::mailbox::admission::AdmitRequest;
use crate::mailbox::admission::Admitted;
use crate::mailbox::claim::NextAttempt;
use crate::mailbox::claim::StoredClaim;
use crate::mailbox::constants::CLAIM_LIMITS;
use crate::mailbox::constants::DELIVERY_FOLDER;
use crate::mailbox::constants::INDEX_FILE;
use crate::mailbox::constants::MESSAGE_LIMITS;
use crate::mailbox::constants::PENDING_FOLDER;
use crate::mailbox::delivery::Delivered;
use crate::mailbox::delivery::Retry;
use crate::mailbox::delivery_tests;
use crate::mailbox::delivery_tests::REFUSED;
use crate::mailbox::delivery_tests::Scene;
use crate::mailbox::delivery_tests::ScriptedTransport;
use crate::mailbox::fixture;
use crate::mailbox::fixture::FAILS;
use crate::mailbox::fixture::Fixture;
use crate::mailbox::fixture::FlushMode;
use crate::mailbox::fixture::STARTS;
use crate::mailbox::index::EntryState;
use crate::mailbox::index::Index;
use crate::mailbox::receipts;
use crate::mailbox::receipts::ReceiptResult;
use crate::mailbox::recovery::RecoveryStep;
use crate::mailbox::recovery_tests;
use crate::mailbox::result;
use crate::mailbox::result::ResultQuery;
use crate::mailbox::result::StoredResult;
use crate::mailbox::schedule::DeliveryCondition;
use crate::mailbox::transfer_tests;
use crate::message::Protection;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::routing::CurrentDestination;
use crate::transport::ReceiptCheck;
use crate::wake::constants::SYSTEMD_RUN;
use crate::wake::timer::Timers;

/// The conversation of the recipient.
const CONVERSATION: &str = "00000000-0000-4000-8000-000000000001";
/// The record of a conversation in a file of its owner.
const EVIDENCE_FILE: &str = "record.json";
const OTHER_CONVERSATION: &str = "00000000-0000-4000-8000-000000000002";

/// The time of the restart in each scenario.
fn restarted_at() -> Timestamp { delivery_tests::after(60) }

/// A mailbox with one message whose only attempt was refused.
fn failed(fixture: &Fixture) -> (Scene, StoredMessage) {
    let mut scene = Scene::open(fixture.root());
    scene.settings.delivery.retry_delays = Vec::new();
    let message = scene.add_new("body", delivery_tests::arrival());
    refuse(&scene, &message, delivery_tests::due());
    (scene, message)
}

/// Refuses the only attempt of a new delivery of `message`.
fn refuse(scene: &Scene, message: &StoredMessage, now: Timestamp) {
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    let selection = delivery_tests::select(&[message]);
    let delivered = scene.deliver(&transport, &selection, now).unwrap();
    assert!(
        matches!(delivered, Delivered::Rejected(Retry::OwnerReview)),
        "{delivered:?}"
    );
    assert_eq!(scene.next_attempt(), NextAttempt::Never);
}

/// Delivers `message` with one text and its proof.
fn deliver(scene: &Scene, message: &StoredMessage) {
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let selection = delivery_tests::select(&[message]);
    let delivered = scene
        .deliver(&transport, &selection, restarted_at())
        .unwrap();
    let folder = &scene.mailbox.folder;
    assert!(
        matches!(delivered, Delivered::Confirmed),
        "{delivered:?} in {}",
        folder.display()
    );
    assert_eq!(transport.count(), 1);
    scene.assert_delivered(&[message.id]);
}

fn restart(
    scene: &Scene,
    delivery: DeliveryId,
    timers: &Timers,
) -> Result<Vec<MessageId>, ReviewError> {
    restart::restart(
        &scene.mailbox,
        delivery,
        restarted_at(),
        timers,
        &scene.settings,
        &mut fixture::budget(),
    )
}

/// Give a second failed message to a new delivery in the same mailbox.
pub(in crate::mailbox) fn restart_another(scene: &Scene, message: &StoredMessage, timers: &Timers) {
    scene.add(message, delivery_tests::arrival());
    refuse(scene, message, delivery_tests::due());
    assert_eq!(scene.state().0.counts.receipts.entries, 1);
    assert_eq!(
        restart(scene, scene.delivery(), timers).unwrap(),
        [message.id]
    );
    assert_eq!(scene.state().0.counts.receipts.entries, 0);
    assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Failed));
}

/// A message that the owner gave to a new delivery after the last attempt failed.
pub(in crate::mailbox) fn restarted(fixture: &Fixture) -> (Scene, StoredMessage) {
    let (scene, message) = failed(fixture);
    let (timers, _programs) = fixture::scripted(STARTS);
    restart(&scene, scene.delivery(), &timers).unwrap();
    assert_waits_again(&scene, &message);
    (scene, message)
}

/// Checks that `message` waits as if no delivery had it before.
fn assert_waits_again(scene: &Scene, message: &StoredMessage) {
    let (schedule, index) = scene.state();
    assert_eq!(index.entries[0].state, EntryState::Pending);
    assert_eq!(schedule.notices.len(), 0);
    assert_eq!(schedule.counts.receipts.entries, 0);
    assert_eq!(schedule.deadlines.cleanup, Some(restarted_at()));
    assert!(schedule.deadlines.delivery.is_some());
    assert_eq!(scene.files(DELIVERY_FOLDER), 0);
    assert_eq!(scene.files(PENDING_FOLDER), 1);
    // The old receipt stays until the new delivery ends.
    assert_eq!(scene.receipt(message.id), Some(ReceiptResult::Failed));
}

#[test]
fn a_restarted_message_gets_one_wake_and_can_arrive() {
    let fixture = Fixture::new();
    let (scene, message) = failed(&fixture);
    let (timers, programs) = fixture::scripted(STARTS);
    let delivery = scene.delivery();
    assert_eq!(restart(&scene, delivery, &timers).unwrap(), [message.id]);
    assert_waits_again(&scene, &message);
    assert!(scene.state().0.wake.is_some());
    let starts = || {
        let calls = fixture::calls(programs.path());
        calls
            .iter()
            .filter(|call| call.starts_with(SYSTEMD_RUN))
            .count()
    };
    assert_eq!(starts(), 1);

    let again = restart(&scene, delivery, &timers);
    assert!(
        matches!(again, Err(ReviewError::Refused(Refusal::NoDelivery(_)))),
        "{again:?}"
    );
    assert_eq!(starts(), 1);
    deliver(&scene, &message);
}

#[test]
fn a_restarted_message_that_fails_again_gives_one_new_notice() {
    let fixture = Fixture::new();
    let (scene, message) = failed(&fixture);
    let (timers, _programs) = fixture::scripted(STARTS);
    let first = scene.delivery();
    restart(&scene, first, &timers).unwrap();
    refuse(&scene, &message, restarted_at());

    let second = scene.delivery();
    assert_ne!(second, first);
    let (schedule, _) = scene.state();
    assert!(schedule.has_notice(DeliveryCondition::Failed { delivery: second }));
    assert_eq!(schedule.notices.len(), 1);
    assert_eq!(schedule.counts.receipts.entries, 1);
}

/// Checks both ways the sender can ask for the result.
fn assert_result(scene: &Scene, message: &StoredMessage, timers: &Timers, expected: StoredResult) {
    let query = ResultQuery::from(message);
    let budget = &mut fixture::budget();
    let answer = result::lookup(&scene.mailbox, &query, budget).unwrap();
    assert_eq!(answer, expected);
    let request = AdmitRequest {
        message:    message.clone(),
        quiet:      scene.recipient.quiet,
        hold:       scene.recipient.hold,
        protection: Protection::Normal,
    };
    let repeat = admission::admit(
        &scene.mailbox,
        &request,
        restarted_at(),
        timers,
        &scene.settings,
        budget,
    )
    .unwrap();
    assert!(
        matches!(repeat, Admitted::AlreadyStored(found) if found == expected),
        "{repeat:?}"
    );
}

#[test]
fn the_sender_sees_the_result_of_the_new_delivery() {
    let fixture = Fixture::new();
    let (scene, message) = failed(&fixture);
    let (timers, _programs) = fixture::scripted(STARTS);
    let check = |expected| assert_result(&scene, &message, &timers, expected);
    let first = scene.delivery();
    restart(&scene, first, &timers).unwrap();
    check(StoredResult::Saved);
    refuse(&scene, &message, restarted_at());
    check(StoredResult::Failed { at: restarted_at() });

    let second = scene.delivery();
    restart(&scene, second, &timers).unwrap();
    let checks = [ReceiptCheck::NotFound, ReceiptCheck::Confirmed];
    let transport = ScriptedTransport::with(&[], &checks);
    let selection = delivery_tests::select(&[&message]);
    let submitted = scene
        .deliver(&transport, &selection, restarted_at())
        .unwrap();
    assert!(matches!(submitted, Delivered::Submitted), "{submitted:?}");
    let delivery = scene.delivery();
    assert_ne!(delivery, second);
    check(StoredResult::Claimed { delivery });
    let at = delivery_tests::after(90);
    let confirmed = scene.check(&transport, delivery, at).unwrap();
    assert!(matches!(confirmed, Delivered::Confirmed), "{confirmed:?}");
    check(StoredResult::Confirmed { at });
}

#[test]
fn confirmation_during_lookup_replaces_the_old_failure() {
    let fixture = Fixture::new();
    let (scene, message) = failed(&fixture);
    let (timers, _programs) = fixture::scripted(STARTS);
    restart(&scene, scene.delivery(), &timers).unwrap();
    let query = ResultQuery::from(&message);
    let reader = Scene::open(fixture.root());
    fixture::at_read_of(scene.mailbox.folder.join(INDEX_FILE), move || {
        deliver(&scene, &message);
    });
    let answer = result::lookup(&reader.mailbox, &query, &mut fixture::budget()).unwrap();
    assert_eq!(answer, StoredResult::Confirmed { at: restarted_at() });
}

#[test]
fn a_restart_without_a_timer_keeps_the_due_time() {
    let fixture = Fixture::new();
    let (scene, message) = failed(&fixture);
    let (timers, _programs) = fixture::scripted(FAILS);
    let result = restart(&scene, scene.delivery(), &timers);
    assert!(matches!(result, Err(ReviewError::Wake(_))), "{result:?}");
    assert_waits_again(&scene, &message);
}

#[test]
fn a_delivery_with_more_attempts_is_not_restarted() {
    let fixture = Fixture::new();
    let refused = [REFUSED];
    let (scene, _) = recovery_tests::stopped(&fixture, &refused);
    let (timers, programs) = fixture::scripted(STARTS);
    let before = scene.state();
    let result = restart(&scene, scene.delivery(), &timers);
    assert!(
        matches!(result, Err(ReviewError::Refused(Refusal::NotOver(_)))),
        "{result:?}"
    );
    assert_eq!(scene.state(), before);
    assert_eq!(fixture::calls(programs.path()).len(), 0);

    let fixture = Fixture::new();
    let (scene, _) = failed(&fixture);
    transfer_tests::list(&scene);
    let before = (scene.state(), scene.claims());
    let result = restart(&scene, scene.delivery(), &timers);
    assert!(
        matches!(result, Err(ReviewError::Refused(Refusal::Stopped))),
        "{result:?}"
    );
    assert_eq!((scene.state(), scene.claims()), before);
    assert_eq!(fixture::calls(programs.path()).len(), 0);
}

/// Runs `work` on the mailbox of `fixture` and gives the copies that a stop at each flush leaves.
fn copies_of_each_stop(fixture: &Fixture, work: impl FnOnce()) -> (TempDir, u32) {
    let copies = fixture::folder();
    let mode = FlushMode::Copied {
        state:  fixture.root().to_owned(),
        copies: copies.path().to_owned(),
    };
    let ((), flushes) = fixture::with_flushes(mode, work);
    (copies, flushes)
}

/// The mailbox after the repair of a stop at the flush `flush`.
fn repaired(copies: &TempDir, flush: u32) -> Scene {
    let scene = Scene::open(&copies.path().join(flush.to_string()));
    recovery_tests::stop_writers(&scene);
    let step = recovery_tests::recover(&scene, restarted_at(), 8).unwrap();
    assert_eq!(step, RecoveryStep::Clean, "flush {flush}");
    scene
}

#[test]
fn a_stop_at_each_point_of_a_restart_keeps_the_message_in_one_place() {
    let fixture = Fixture::new();
    let (scene, message) = failed(&fixture);
    let (timers, _programs) = fixture::scripted(STARTS);
    let delivery = scene.delivery();
    let (copies, flushes) = copies_of_each_stop(&fixture, || {
        restart(&scene, delivery, &timers).unwrap();
    });

    let mut released = 0;
    let mut recovered_release = false;
    for flush in 1..=flushes {
        let snapshot = Scene::open(&copies.path().join(flush.to_string()));
        let index = Index::read(&snapshot.mailbox.folder, &mut fixture::budget()).unwrap();
        let interrupted =
            index.entries[0].state == EntryState::Pending && !snapshot.claims().is_empty();
        let copy = repaired(&copies, flush);
        if interrupted {
            recovered_release = true;
            assert!(copy.claims().is_empty(), "flush {flush}");
        }
        if copy.claims().is_empty() {
            released += 1;
            assert_waits_again(&copy, &message);
        } else {
            // The restart did not begin, so its owner can repeat it.
            assert_eq!(copy.delivery(), delivery, "flush {flush}");
            let (schedule, _) = copy.state();
            assert!(schedule.has_notice(DeliveryCondition::Failed { delivery }));
            assert_eq!(schedule.counts.receipts.entries, 1, "flush {flush}");
            restart(&copy, delivery, &timers).unwrap();
        }
        deliver(&copy, &message);
    }
    assert!(recovered_release);
    assert!(released > 0);
    assert!(released < flushes);
}

#[test]
fn a_stop_at_each_point_of_the_new_delivery_keeps_the_count_of_results() {
    let fixture = Fixture::new();
    let (scene, message) = failed(&fixture);
    let (timers, _programs) = fixture::scripted(STARTS);
    restart(&scene, scene.delivery(), &timers).unwrap();
    let (copies, flushes) = copies_of_each_stop(&fixture, || deliver(&scene, &message));

    let mut ended = 0;
    for flush in 1..=flushes {
        let copy = repaired(&copies, flush);
        if copy.receipt(message.id) == Some(ReceiptResult::Confirmed) {
            ended += 1;
            copy.assert_delivered(&[message.id]);
        } else {
            let (schedule, index) = copy.state();
            assert_eq!(copy.receipt(message.id), Some(ReceiptResult::Failed));
            assert_eq!(schedule.counts.receipts.entries, 0, "flush {flush}");
            assert_eq!(index.entries.len(), 1, "flush {flush}");
        }
    }
    assert!(ended > 0);
    assert!(ended < flushes);
}

/// A mailbox with a group of two messages that `conversation` can have, and the text of the group.
fn unproved(fixture: &Fixture, conversation: &str) -> (Scene, [MessageId; 2], String) {
    let mut scene = Scene::open(fixture.root());
    let conversation = delivery_tests::destination(conversation);
    scene.recipient.destination = CurrentDestination::Known(conversation);
    let messages = ["first", "second"].map(|body| scene.add_new(body, delivery_tests::arrival()));
    let transport = ScriptedTransport::new();
    let selection = delivery_tests::select(&messages.each_ref());
    scene
        .deliver(&transport, &selection, delivery_tests::due())
        .unwrap();
    let last = scene.later_checks().pop().unwrap();
    let checked = scene.check(&transport, scene.delivery(), last).unwrap();
    assert!(matches!(checked, Delivered::Uncertain), "{checked:?}");
    let text = transport.submitted.lock().unwrap()[0].text.clone();
    (scene, messages.map(|message| message.id), text)
}

/// The record of the conversation `session` that shows `text` as an input.
fn record(session: &str, text: &str) -> Value {
    json!({
        "type": "user",
        "sessionId": session,
        "isSidechain": false,
        "message": {
            "content": format!("<cross-session-message>\n{text}\n</cross-session-message>"),
        },
        "origin": { "kind": "peer" },
    })
}

fn close(
    scene: &Scene,
    delivery: DeliveryId,
    evidence: &str,
) -> Result<Vec<MessageId>, ReviewError> {
    let folder = fixture::folder();
    let file = folder.path().join(EVIDENCE_FILE);
    fs::write(&file, evidence).unwrap();
    let budget = &mut fixture::budget();
    evidence::close(&scene.mailbox, delivery, &file, &scene.settings, budget)
}

#[test]
fn the_record_of_the_input_ends_the_delivery() {
    for stopped in [false, true] {
        let fixture = Fixture::new();
        let (scene, messages, text) = unproved(&fixture, &format!("session:{CONVERSATION}"));
        if stopped {
            transfer_tests::list(&scene);
        }
        let delivery = scene.delivery();
        let evidence = format!("{}\n", record(CONVERSATION, &text));
        assert_eq!(close(&scene, delivery, &evidence).unwrap(), messages);
        scene.assert_delivered(&messages);
        assert!(scene.state().0.deadlines.cleanup.is_some());

        let again = close(&scene, delivery, &evidence);
        assert!(
            matches!(again, Err(ReviewError::Refused(Refusal::NoDelivery(_)))),
            "{again:?}"
        );
    }
}

#[test]
fn a_record_that_does_not_prove_the_input_changes_nothing() {
    let fixture = Fixture::new();
    let (scene, _, text) = unproved(&fixture, &format!("session:{CONVERSATION}"));
    let delivery = scene.delivery();
    let before = (scene.state(), scene.claims());
    let proof = record(CONVERSATION, &text);
    let queued = json!({
        "type": "queue-operation",
        "operation": "enqueue",
        "sessionId": CONVERSATION,
        "content": proof["message"]["content"],
    });
    for evidence in [
        record(CONVERSATION, &text.replace("first", "First")).to_string(),
        record(OTHER_CONVERSATION, &text).to_string(),
        queued.to_string(),
        format!("{proof}\n{proof}\n"),
        String::new(),
    ] {
        let result = close(&scene, delivery, &evidence);
        assert!(
            matches!(result, Err(ReviewError::Refused(Refusal::NoProof))),
            "{evidence}: {result:?}"
        );
        assert_eq!((scene.state(), scene.claims()), before);
    }
}

#[test]
fn a_record_for_a_codex_conversation_is_no_proof_yet() {
    let fixture = Fixture::new();
    let (scene, _, text) = unproved(&fixture, &format!("codex:{CONVERSATION}"));
    let before = (scene.state(), scene.claims());
    let result = close(
        &scene,
        scene.delivery(),
        &record(CONVERSATION, &text).to_string(),
    );
    assert!(
        matches!(result, Err(ReviewError::Refused(Refusal::NoProof))),
        "{result:?}"
    );
    assert_eq!((scene.state(), scene.claims()), before);
}

#[test]
fn a_stop_at_each_point_of_an_end_keeps_the_proof() {
    let fixture = Fixture::new();
    let (scene, messages, text) = unproved(&fixture, &format!("session:{CONVERSATION}"));
    let delivery = scene.delivery();
    let evidence = record(CONVERSATION, &text).to_string();
    let (copies, flushes) = copies_of_each_stop(&fixture, || {
        close(&scene, delivery, &evidence).unwrap();
    });

    let mut open = 0;
    for flush in 1..=flushes {
        let copy = repaired(&copies, flush);
        if let [claim] = &copy.claims()[..] {
            // No proof was stored before the stop, so its owner can repeat the command.
            assert!(matches!(claim, StoredClaim::Uncertain(_)), "{claim:?}");
            open += 1;
            close(&copy, delivery, &evidence).unwrap();
        }
        copy.assert_delivered(&messages);
    }
    assert!(open > 0);
    assert!(open < flushes);
}

#[test]
fn the_readme_has_the_default_read_limits_for_evidence() {
    let fixture = Fixture::new();
    let settings = &fixture.settings;
    let general = settings.delivery.read_bytes;
    let evidence = settings.receipts.check_bytes;
    let messages = settings.batch.messages;
    let body = MESSAGE_LIMITS.bytes as u64;
    let page = receipts::claim_budget(1, fixture.budget.deadline)
        .reads
        .remaining();
    let claim = CLAIM_LIMITS.bytes as u64 + 1;
    let searches = 2 * messages;
    let total = general + evidence + messages * body + (searches + messages) * page + 2 * claim;
    let readme = include_str!("../../../README.md").replace(',', "");
    for part in [
        format!("one `review --evidence` reads at most {total} bytes"),
        format!("{general} for general reads + {evidence} for evidence"),
        format!("{messages} × {body} for message files"),
        format!("{searches} × {page} to find receipts"),
        format!("{messages} × {page} to store receipts"),
        format!("2 × {claim} for the claim"),
    ] {
        assert!(readme.contains(&part), "{part}");
    }
}
