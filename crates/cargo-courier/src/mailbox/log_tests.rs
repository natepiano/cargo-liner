//! Scenarios of the log of the results.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::admission;
use super::admission::AdmitRefusal;
use super::admission::AdmitRequest;
use super::admission::Admitted;
use super::cleanup::CleanupStep;
use super::cleanup_tests;
use super::cleanup_tests::BODY;
use super::constants::LOCK_FILE;
use super::constants::LOG_FOLDER;
use super::delivery_tests;
use super::delivery_tests::REFUSED;
use super::delivery_tests::Scene;
use super::delivery_tests::ScriptedTransport;
use super::delivery_tests::WriterState;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::fixture::STARTS;
use super::lock::LockedFile;
use super::log;
use super::log::LogCommand;
use super::log::LogEvent;
use super::log::LogOutcome;
use super::log::LogSubject;
use super::recovery_tests;
use crate::message::Protection;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::transport::ReceiptCheck;
use crate::wake::timer::TimerError;
use crate::wake::timer::Timers;

/// The log file that moved `number` times. The file with the number zero gets the next line.
fn log_file(state_root: &Path, number: u64) -> PathBuf {
    state_root.join(LOG_FOLDER).join(log::file_name(number))
}

pub(super) fn log_text(state_root: &Path) -> String {
    fs::read_to_string(log_file(state_root, 0)).unwrap()
}

pub(super) fn log_lines(state_root: &Path) -> Vec<Value> {
    log_text(state_root)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The step and the outcome of each line.
pub(super) fn results(lines: &[Value]) -> Value {
    lines
        .iter()
        .map(|line| json!([line["command"], line["outcome"]]))
        .collect()
}

/// Stores `message` as a command with the timers `timers` does.
pub(super) fn admit(
    scene: &Scene,
    message: &StoredMessage,
    timers: Result<Timers, AdmitRefusal>,
    now: Timestamp,
) -> Result<Admitted, AdmitRefusal> {
    let request = AdmitRequest {
        message:    message.clone(),
        quiet:      scene.recipient.quiet,
        hold:       scene.recipient.hold,
        protection: Protection::Normal,
    };
    admission::admit_in(
        scene.mailbox.state_root(),
        &request,
        now,
        timers,
        &scene.settings,
        &mut fixture::budget(),
    )
}

#[test]
fn each_result_has_one_line_in_the_log() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (timers, _programs) = fixture::scripted(STARTS);
    let message = fixture::message(BODY);
    let admitted = admit(&scene, &message, Ok(timers), delivery_tests::arrival());
    assert!(
        matches!(admitted, Ok(Admitted::Stored { .. })),
        "{admitted:?}"
    );
    let checks = [ReceiptCheck::NotFound, ReceiptCheck::Confirmed];
    let transport = ScriptedTransport::with(&[REFUSED], &checks);
    let selection = delivery_tests::select(&[&message]);
    scene
        .deliver(&transport, &selection, delivery_tests::due())
        .unwrap();
    let delivery = scene.delivery();
    let retry_at = scene.state().0.deadlines.retry.unwrap();
    scene.retry(&transport, delivery, retry_at).unwrap();
    let check_at = scene.state().0.deadlines.receipt_check.unwrap();
    scene.check(&transport, delivery, check_at).unwrap();

    // Another writer stopped after it published a file with damaged content.
    scene.reserve_urgent(WriterState::Stopped, check_at);
    let lost = scene.state().0.reservations.remove(0).id;
    fs::write(scene.body_file(lost), BODY).unwrap();
    recovery_tests::recover(&scene, check_at, cleanup_tests::limit(&scene)).unwrap();
    assert_eq!(cleanup_tests::clean(&scene, check_at), CleanupStep::Done);

    let lines = log_lines(fixture.state_root());
    assert_eq!(
        results(&lines),
        json!([
            ["admission", "stored"],
            ["delivery", "rejected"],
            ["retry", "submitted"],
            ["check", "confirmed"],
            ["recovery", "lost"],
            ["cleanup", "finished"],
        ])
    );
    assert_eq!(lines[0]["message"], json!(message.id));
    for line in &lines[1..4] {
        assert_eq!(line["delivery"], json!(delivery), "{line}");
        assert_eq!(line["messages"], json!([message.id]), "{line}");
    }
    assert_eq!(
        lines[4],
        json!({
            "at": check_at,
            "command": "recovery",
            "mailbox": scene.mailbox.id,
            "message": lost,
            "bytes": BODY.len(),
            "outcome": "lost",
            "cause": "damaged",
            "place": "damaged",
        })
    );
}

#[test]
fn a_delivery_that_puts_a_message_back_logs_only_the_messages_that_it_sent() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    let messages = scene.add_group_above_its_size();
    let transport = ScriptedTransport::new();
    let selection = delivery_tests::select(&messages.each_ref());
    scene
        .deliver(&transport, &selection, delivery_tests::due())
        .unwrap();
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));

    let sent = [messages[0].id, messages[1].id];
    let sizes = sent.map(|id| fs::metadata(scene.body_file(id)).unwrap().len());
    let lines = log_lines(fixture.state_root());
    assert_eq!(results(&lines), json!([["delivery", "submitted"]]));
    assert_eq!(lines[0]["messages"], json!(sent));
    assert_eq!(lines[0]["bytes"], json!(sizes.iter().sum::<u64>()));
}

#[test]
fn an_admission_without_a_message_has_one_line_in_the_log() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (timers, _programs) = fixture::scripted(STARTS);
    let message = fixture::message(BODY);
    let now = delivery_tests::arrival();
    let expired = admit(
        &scene,
        &message,
        Ok(timers),
        now.plus(scene.settings.receipts.keep * 2),
    );
    assert!(matches!(expired, Err(AdmitRefusal::Expired)), "{expired:?}");
    let no_timers = Err(AdmitRefusal::WakeFailed(TimerError::RemoteNotBuilt));
    let failed = admit(&scene, &message, no_timers, now);
    assert!(
        matches!(failed, Err(AdmitRefusal::WakeFailed(_))),
        "{failed:?}"
    );
    assert_eq!(
        results(&log_lines(fixture.state_root())),
        json!([["admission", "expired"], ["admission", "failed"]])
    );
}

#[test]
fn a_busy_log_changes_no_result() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    scene.request_notice(delivery_tests::due());
    assert_eq!(
        cleanup_tests::clean(&scene, delivery_tests::due()),
        CleanupStep::Done
    );
    let log = log_text(fixture.state_root());
    let folder = fixture.state_root().join(LOG_FOLDER);
    let _busy = LockedFile::acquire(&folder, LOCK_FILE, Duration::ZERO).unwrap();
    assert_eq!(
        cleanup_tests::clean(&scene, delivery_tests::due()),
        CleanupStep::Done
    );
    assert_eq!(log_text(fixture.state_root()), log);
}

fn event(scene: &Scene) -> LogEvent {
    LogEvent {
        at:      delivery_tests::arrival(),
        command: LogCommand::Cleanup,
        mailbox: scene.mailbox.id.clone(),
        subject: LogSubject::Mailbox,
        outcome: LogOutcome::Finished,
    }
}

#[test]
fn the_first_line_of_the_log_flushes_the_name_of_a_new_state_root() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let event = event(&scene);
    let parent = fixture.state_root();
    let state_root = parent.join("absent");
    let append = || {
        fixture::with_flushes(FlushMode::Counted, || {
            log::append(&state_root, &event, &scene.settings);
        })
    };
    let ((), flushes) = append();
    assert_eq!(
        (flushes, fixture::flushed()),
        (1, vec![fixture::file_id(parent)])
    );
    let ((), flushes) = append();
    assert_eq!(flushes, 0);
    assert_eq!(log_lines(&state_root).len(), 2);
}

#[test]
fn the_log_keeps_the_last_files_inside_their_size() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let settings = &scene.settings;
    let files = settings.log.files;
    let file_bytes = usize::try_from(settings.log.file_bytes).unwrap();
    let state_root = fixture.state_root();
    let event = event(&scene);
    log::append(state_root, &event, settings);
    let line = log_text(state_root);
    // Each round starts with a full file that has the number of the round.
    let full = |round: u64| round.to_string().repeat(file_bytes);
    let rounds = files + 1;
    for round in 1..=rounds {
        fs::write(log_file(state_root, 0), full(round)).unwrap();
        log::append(state_root, &event, settings);
    }
    assert_eq!(log_text(state_root).len(), line.len());
    for number in 1..files {
        let text = fs::read_to_string(log_file(state_root, number)).unwrap();
        assert!(text == full(rounds + 1 - number), "{number}");
    }
    assert!(!log_file(state_root, files).exists());
}

#[test]
fn a_log_file_leaves_seven_days_after_its_last_line() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    scene.request_notice(delivery_tests::due());
    let state_root = fixture.state_root();
    fs::create_dir_all(state_root.join(LOG_FOLDER)).unwrap();
    let (young, old) = (log_file(state_root, 1), log_file(state_root, 2));
    let written = delivery_tests::arrival();
    fixture::write_at(&old, written);
    fixture::write_at(&young, written.plus(Duration::from_secs(1)));
    cleanup_tests::clean(&scene, written.plus(scene.settings.log.keep));
    assert_eq!([young, old].map(|file| file.exists()), [true, false]);
}
