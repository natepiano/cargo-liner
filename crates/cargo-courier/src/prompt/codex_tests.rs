//! History proofs with a private staff record and an ample deadline.

use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;
use uuid::Uuid;

use super::Action;
use super::History;
use super::SettlementWake;
use super::TurnPrompt;
use super::TurnSettlement;
use super::settle_pass_from;
use crate::budget::tests;
use crate::identity::Checksum;
use crate::mailbox::arming;
use crate::mailbox::delivery_tests;
use crate::mailbox::delivery_tests::QUIET;
use crate::mailbox::delivery_tests::REFUSED;
use crate::mailbox::delivery_tests::Scene;
use crate::mailbox::delivery_tests::ScriptedTransport;
use crate::mailbox::direct;
use crate::mailbox::direct::QueueRow;
use crate::mailbox::direct::UnprovenMail;
use crate::mailbox::fixture;
use crate::mailbox::schedule::TurnProof;
use crate::mailbox::schedule::WakeChange;
use crate::mailbox::settlement::Terms;
use crate::message::Hold;
use crate::message::Timestamp;
use crate::shared_fixture;
use crate::transport::Destination;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::Submission;
use crate::wake::Machine;

const COMPLETED: &str = include_str!("../../tests/fixtures/codex_history/completed.jsonl");
const DELIVERY: &str = "00000000-0000-7000-8000-000000000001";
const STAFF_ID: &str = "s0a1b2c3d4e5";
const STARTED: &str = include_str!("../../tests/fixtures/codex_history/started.jsonl");
const TEXT: &str = "Read \"one\".\n\nDelivery ID: 00000000-0000-7000-8000-000000000001";
const THREAD: &str = "01900000-0000-7000-8000-000000000001";
const TURN: &str = "turn-1";

fn destination() -> Destination {
    serde_json::from_value(json!({
        "native_id": format!("codex:{THREAD}"),
        "owner": {"kind": "staff", "staff_id": STAFF_ID}
    }))
    .unwrap()
}

fn route() -> ProvenRoute {
    serde_json::from_str(include_str!(
        "../../tests/fixtures/codex_history/route.json"
    ))
    .unwrap()
}

struct Conversation {
    machine: Machine,
    scene:   Scene,
    staff:   PathBuf,
    history: PathBuf,
}

impl Conversation {
    fn new() -> Self {
        let machine = Machine::new();
        let root = machine.fixture.root();
        let scene = Scene::open(root);
        scene.add_new("Routine report", delivery_tests::arrival());
        let home = root.join("account");
        let archive = home.join("archived_sessions");
        fs::create_dir_all(&archive).unwrap();
        let history = archive.join(format!("rollout-example-{THREAD}.jsonl"));
        let staff = home.join("staff.json");
        let row = json!({
            "id": STAFF_ID, "kind": "unit", "name": "builder",
            "family": "codex", "current_session": THREAD, "home": home
        });
        shared_fixture::write_staff(&staff, &[row], &scene.settings);
        Self {
            machine,
            scene,
            staff,
            history,
        }
    }

    fn folder(&self) -> PathBuf { self.machine.fixture.root().join(fixture::MAILBOX) }

    fn hold(&self, turn: &str, at: Timestamp, text: &str) {
        self.scene
            .mailbox
            .hold_prompt(THREAD, turn, at, &Checksum::of(text), &mut tests::ample())
            .unwrap();
    }

    fn claim(&self) -> PathBuf {
        let claim = json!({
            "delivery": DELIVERY, "state": "submitting", "messages": [Uuid::now_v7()],
            "priority": "urgent", "destination": destination(),
            "attempt": 1, "owner": {"pid": 1, "start": "1"},
            "text_checksum": Checksum::of(TEXT), "route": route(),
            "submitted_at": delivery_tests::arrival(), "checks_done": 0, "read_bytes_left": 100_000,
            "retry_at": null, "cause": null, "last_check": null
        });
        let path = self.folder().join(format!("delivery/{DELIVERY}.json"));
        fs::write(&path, claim.to_string()).unwrap();
        path
    }

    fn settle(&self, records: &str) -> WakeChange {
        fs::write(&self.history, records).unwrap();
        let mut budget = tests::ample();
        let mut history = History::new(Ok(self.staff.clone()), budget.deadline);
        let mailbox = &self.scene.mailbox;
        let schedule = serde_json::from_value(self.scene.schedule()).unwrap();
        mailbox
            .settle_turn(
                schedule,
                THREAD,
                TURN,
                QUIET,
                |thread, turn, digest| history.proof(thread, turn, digest),
                &mut budget,
            )
            .unwrap()
    }

    fn assert_queue_end(&self) {
        let schedule = self.scene.schedule();
        assert_eq!(schedule["prompt_holds"], json!([]));
        assert_eq!(schedule["last_user_prompt"], Value::Null);
    }
}

#[test]
fn a_queue_turn_restores_the_earlier_wake() -> anyhow::Result<()> {
    let prompt = TurnPrompt {
        thread: THREAD.to_owned(),
        turn:   TURN.to_owned(),
        action: Action::Settle,
    };
    for (hold, timer) in [
        (Hold::Active, fixture::STARTS),
        (Hold::Active, fixture::FAILS),
        (Hold::Paused, fixture::STARTS),
    ] {
        let conversation = Conversation::new();
        let scene = &conversation.scene;
        let at = delivery_tests::arrival().plus(Duration::from_mins(9));
        conversation.hold(TURN, at, TEXT);
        let (timers, programs) = fixture::scripted(fixture::STARTS);
        let later = at.plus(QUIET);
        arming::wake_again(
            &scene.mailbox,
            later,
            &timers,
            &scene.settings,
            &mut tests::ample(),
        )
        .unwrap();
        let mut waiting = scene.schedule();
        waiting["deadlines"]["delivery"] = json!(later);
        fs::write(
            fixture::schedule_file(&conversation.folder()),
            waiting.to_string(),
        )
        .unwrap();
        conversation.claim();
        fs::write(&conversation.history, format!("{STARTED}{COMPLETED}"))?;
        fixture::write_programs(programs.path(), timer);
        let mut budget = tests::ample();
        let mut history = History::new(Ok(conversation.staff.clone()), budget.deadline);
        let settlement = TurnSettlement {
            mailbox: &scene.mailbox,
            snapshot: serde_json::from_value(waiting.clone())?,
            quiet: QUIET,
            hold,
            settings: &scene.settings,
        };
        let find_timers = || {
            if hold == Hold::Paused {
                anyhow::bail!("a paused recipient needs no timer lookup");
            }
            Ok(timers)
        };
        let result = prompt.settle_recipient(settlement, find_timers, &mut history, &mut budget)?;
        conversation.assert_queue_end();
        let settled = scene.schedule();
        assert_eq!(
            settled["deadlines"]["delivery"],
            json!(delivery_tests::due())
        );
        if timer == fixture::FAILS {
            let SettlementWake::TimerFailed(error) = result else {
                anyhow::bail!("settlement did not report the timer failure")
            };
            assert!(format!("{error:#}").contains("no manager"), "{error:#}");
        } else {
            assert!(matches!(result, SettlementWake::Complete), "{result:?}");
        }
        if hold == Hold::Active && timer == fixture::STARTS {
            assert_eq!(settled["wake"]["armed_for"], json!(delivery_tests::due()));
        } else {
            assert_eq!(settled["wake"], waiting["wake"]);
        }
        assert_eq!(settled["wake"]["state"], "confirmed");
        let calls = fixture::calls(programs.path());
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.starts_with("systemd-run "))
                .count(),
            if hold == Hold::Paused { 1 } else { 2 },
            "{calls:?}"
        );
    }
    Ok(())
}

#[test]
fn a_queue_turn_keeps_a_newer_prompt_and_another_hold() {
    let conversation = Conversation::new();
    let scene = &conversation.scene;
    conversation.claim();
    conversation.hold("other", delivery_tests::due(), TEXT);
    scene.record_prompt(delivery_tests::due());
    let before = scene.schedule();
    conversation.hold(TURN, delivery_tests::arrival(), TEXT);
    let extra = COMPLETED.replace("Read", "Write");
    let change = conversation.settle(&format!("{STARTED}{COMPLETED}{extra}"));
    assert!(matches!(change, WakeChange::Keep));
    let after = scene.schedule();
    assert_eq!(after["last_user_prompt"], json!(delivery_tests::due()));
    assert_eq!(after["prompt_holds"], before["prompt_holds"]);
}

#[test]
fn a_user_prompt_includes_a_pasted_copy_of_a_delivery() {
    let user = STARTED.replace("queue", "user");
    let mut paste: Value = serde_json::from_str(COMPLETED).unwrap();
    paste["payload"]["item"]["client_id"] = json!(Uuid::now_v7());
    for (text, records) in [
        ("Read this.", user.clone()),
        (TEXT, format!("{user}{paste}\n")),
    ] {
        let conversation = Conversation::new();
        conversation.claim();
        conversation.hold(TURN, delivery_tests::arrival(), text);
        conversation.settle(&records);
        let after = conversation.scene.schedule();
        assert_eq!(after["last_user_prompt"], json!(delivery_tests::arrival()));
        assert_eq!(after["prompt_holds"], json!([]));
    }
}

#[test]
fn incomplete_queue_proof_keeps_the_hold() {
    let conversation = Conversation::new();
    conversation.hold(TURN, delivery_tests::arrival(), TEXT);
    let path = conversation.claim();
    let before = conversation.scene.schedule();
    let other = Uuid::now_v7().to_string();
    let history = format!("{STARTED}{COMPLETED}");
    let mut unrelated: Value = serde_json::from_str(COMPLETED).unwrap();
    unrelated["payload"]["item"]["client_id"] = json!(other);
    for records in [
        COMPLETED.to_owned(),
        STARTED.to_owned(),
        history.replace(THREAD, &other),
        format!("{STARTED}{}", COMPLETED.replace(TURN, "other")),
        history.replace("Read", "Write"),
        format!("{STARTED}{unrelated}\n"),
    ] {
        conversation.settle(&records);
        let after = conversation.scene.schedule();
        assert_eq!(after["prompt_holds"], before["prompt_holds"], "{records}");
        assert_eq!(after["last_user_prompt"], Value::Null);
    }
    let mut claim: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    claim["destination"]["native_id"] = json!(format!("codex:{other}"));
    claim["route"]["thread"] = json!(format!("codex:{other}"));
    fs::write(path, claim.to_string()).unwrap();
    conversation.settle(&history);
    assert_eq!(
        conversation.scene.schedule()["prompt_holds"],
        before["prompt_holds"]
    );
    conversation.claim();
    conversation.settle(&history);
    conversation.assert_queue_end();
}

#[test]
fn only_a_direct_record_for_this_thread_proves_a_queue_turn() {
    let conversation = Conversation::new();
    let scene = &conversation.scene;
    let (timers, programs) = fixture::scripted(fixture::STARTS);
    let message = fixture::message(TEXT);
    let submission = Submission {
        delivery: DELIVERY.try_into().unwrap(),
        checksum: Checksum::of(TEXT),
        text:     TEXT.to_owned(),
    };
    let mail = UnprovenMail {
        message:         &message,
        destination:     &destination(),
        submission:      &submission,
        route:           route(),
        queue_row:       QueueRow::NotSeen,
        submitted_at:    delivery_tests::arrival(),
        read_bytes_left: 100_000,
    };
    direct::keep(
        conversation.machine.fixture.root(),
        &mail,
        delivery_tests::arrival(),
        &timers,
        tests::ample().deadline,
        &scene.settings,
    )
    .unwrap();
    drop(programs);
    let path = conversation
        .folder()
        .join(format!("delivery/{DELIVERY}.json"));
    let original = fs::read(&path).unwrap();
    let mut other: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(other["state"], "direct");
    other["destination"]["native_id"] = json!(format!("codex:{}", Uuid::now_v7()));
    fs::write(&path, other.to_string()).unwrap();
    conversation.hold(TURN, delivery_tests::arrival(), TEXT);
    let before = scene.schedule();
    let records = format!("{STARTED}{COMPLETED}");
    conversation.settle(&records);
    assert_eq!(scene.schedule()["prompt_holds"], before["prompt_holds"]);
    fs::write(path, original).unwrap();
    conversation.settle(&records);
    conversation.assert_queue_end();
}

#[test]
fn a_receipt_cannot_replace_an_ended_claim() {
    let conversation = Conversation::new();
    let scene = &conversation.scene;
    scene.add_urgent("Urgent report", delivery_tests::arrival());
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    conversation
        .machine
        .pass(scene, &transport, delivery_tests::arrival());
    assert_eq!(transport.count(), 1);
    let submission = transport.submitted.lock().unwrap()[0].clone();
    let page = fs::read_dir(conversation.folder().join("receipts/urgent"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let stored: Value = serde_json::from_slice(&fs::read(&page).unwrap()).unwrap();
    assert_eq!(stored["entries"][0]["delivery"], json!(submission.delivery));
    let mut input: Value = serde_json::from_str(COMPLETED).unwrap();
    input["payload"]["item"]["client_id"] = json!(submission.delivery);
    input["payload"]["item"]["content"][0]["text"] = json!(submission.text);
    let records = format!("{STARTED}{input}\n");
    fs::write(&conversation.history, &records).unwrap();
    let digest = Checksum::of(&submission.text);
    let proof = History::new(Ok(conversation.staff.clone()), tests::ample().deadline)
        .proof(THREAD, TURN, &digest);
    assert!(matches!(proof, TurnProof::Queue(ids) if ids == [submission.delivery]));
    conversation.hold(TURN, delivery_tests::arrival(), &submission.text);
    let before = scene.schedule();
    let read = Rc::new(Cell::new(false));
    let observed = Rc::clone(&read);
    fixture::at_read_of(page, move || observed.set(true));
    conversation.settle(&records);
    assert!(!read.get());
    let schedule = scene.schedule();
    assert_eq!(schedule["prompt_holds"], before["prompt_holds"]);
    assert_eq!(
        schedule["prompt_holds"][0]["at"],
        json!(delivery_tests::arrival())
    );
    conversation.machine.pass(
        scene,
        &transport,
        delivery_tests::due().plus(Duration::from_secs(1)),
    );
    conversation.assert_queue_end();
}

#[test]
fn a_pass_settles_a_user_turn_even_when_urgent_delivery_fails() {
    let conversation = Conversation::new();
    let scene = &conversation.scene;
    conversation.hold(TURN, delivery_tests::arrival(), TEXT);
    fs::write(&conversation.history, STARTED.replace("queue", "user")).unwrap();
    scene.add_urgent("Urgent report", delivery_tests::arrival());
    let terms = Terms {
        settings: &scene.settings,
        now:      delivery_tests::arrival(),
        quiet:    QUIET,
    };
    let mut budget = tests::ample();
    let mut history = History::new(Ok(conversation.staff), budget.deadline);
    settle_pass_from(&scene.mailbox, terms, &mut history, &mut budget).unwrap();
    assert_eq!(scene.schedule()["prompt_holds"], json!([]));
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    conversation
        .machine
        .pass(scene, &transport, delivery_tests::arrival());
    let schedule = scene.schedule();
    assert_eq!(schedule["prompt_holds"], json!([]));
    assert_eq!(
        schedule["last_user_prompt"],
        json!(delivery_tests::arrival())
    );
    assert_eq!(schedule["counts"]["urgent"]["messages"], 1);
    assert_eq!(transport.count(), 1);
}
