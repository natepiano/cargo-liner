//! Scenarios of the way of a message into a mailbox.

use std::array;
use std::env;
use std::fs;
use std::mem;
use std::path::Path;
use std::process;
use std::process::Command;
use std::process::Stdio;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;

use super::IdTrace;
use super::Mailbox;
use super::MailboxError;
use super::admission;
use super::admission::AdmitRefusal;
use super::admission::AdmitRequest;
use super::admission::Admitted;
use super::admission::Reserved;
use super::admission::StoreProgress;
use super::admission::Withdrawn;
use super::arming::PreparedWake;
use super::constants::DAMAGED_FOLDER;
use super::constants::INDEX_FILE;
use super::constants::PENDING_FOLDER;
use super::constants::RECORD_SUFFIX;
use super::constants::REPEAT_FILE;
use super::constants::SCHEDULE_FILE;
use super::constants::SETTLEMENT_TIME;
use super::constants::TEMPORARY_FOLDER;
use super::damaged;
use super::damaged::ItemPlace;
use super::delivery_tests;
use super::delivery_tests::QUIET;
use super::fixture;
use super::fixture::FAILS;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::fixture::STARTS;
use super::index::Index;
use super::pending;
use super::record::RecordError;
use super::recovery;
use super::recovery::RecoveryStep;
use super::result::StoredResult;
use super::schedule::MailboxCondition;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::settlement::Terms;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::budget::ReadAllowance;
use crate::budget::tests;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox;
use crate::message::Hold;
use crate::message::Protection;
use crate::message::QuietPeriod;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome::HandoffWait;
use crate::process::Pid;
use crate::process::ProcessIdentity;
use crate::process::ProcessStart;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::TimerError;
use crate::wake::timer::Timers;
use crate::wake::timer::WakeState;

/// Enough for the small records of one admission.
const FEW_BYTES: u64 = 100_000;
const MESSAGE_FILE: &str = "message.json";
const COPIES_FOLDER: &str = "copies";
const COPY_VARIABLE: &str = "COURIER_TEST_COPY_FOLDER";
const COPY_TEST: &str = "mailbox::admission_tests::copy_an_admission_for_the_other_test";
const REMOTE_TEST: &str = "mailbox::admission_tests::admit_without_programs_for_the_other_test";
const REMOTE_VARIABLE: &str = "COURIER_TEST_REMOTE_FOLDER";
const STATE_FOLDER: &str = "state";

/// A mailbox with its own service manager.
struct Scene {
    fixture:  Fixture,
    mailbox:  Mailbox,
    programs: TempDir,
    timers:   Timers,
}

impl Scene {
    fn new() -> Self { Self::with_systemd_run(STARTS) }

    fn with_systemd_run(systemd_run: &str) -> Self { Self::of(Fixture::new(), systemd_run) }

    fn of(mut fixture: Fixture, systemd_run: &str) -> Self {
        let (timers, programs) = fixture::scripted(systemd_run);
        Self {
            mailbox: fixture.open().unwrap(),
            fixture,
            timers,
            programs,
        }
    }

    fn admit(&self, request: &AdmitRequest, now: Timestamp) -> Result<Admitted, AdmitRefusal> {
        self.admit_within(Deadline::after(fixture::WAIT), request, now)
    }

    fn admit_within(
        &self,
        deadline: Deadline,
        request: &AdmitRequest,
        now: Timestamp,
    ) -> Result<Admitted, AdmitRefusal> {
        let budget = &mut Budget {
            deadline,
            ..fixture::budget()
        };
        let settings = &self.fixture.settings;
        admission::admit(&self.mailbox, request, now, &self.timers, settings, budget)
    }

    /// The calls of the service manager.
    fn calls(&self) -> Vec<String> { fixture::calls(self.programs.path()) }

    fn state(&self) -> (Schedule, Index) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        Mailbox::read(&lock, budget).unwrap()
    }

    /// Changes the stored schedule as another writer does.
    fn change(&self, change: impl FnOnce(&mut Schedule)) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        let (mut schedule, _) = Mailbox::read(&lock, budget).unwrap();
        let version = schedule.version;
        change(&mut schedule);
        schedule.commit(&lock, version, budget).unwrap();
    }

    /// Leaves the reservation of message `id` that a writer made at `start` before it stopped.
    fn stop_a_writer(&self, id: MessageId, quiet: Duration) {
        let mut reservation = fixture::reservation(id, 500, &self.fixture.settings);
        reservation.writer.start = delivery_tests::other_start();
        self.change(|schedule| {
            schedule.reserve(reservation, quiet, start());
        });
    }

    fn files(&self, folder: &str) -> Vec<String> { files(&self.mailbox.folder.join(folder)) }

    /// Checks that the mailbox has no trace of a message.
    fn assert_empty(&self) {
        let (schedule, index) = self.state();
        assert_eq!(schedule.reservations, []);
        assert_eq!(schedule.counts.routine.messages, 0);
        assert_eq!(schedule.counts.routine.bytes, 0);
        assert_eq!(schedule.batch_start, None);
        assert_eq!(schedule.earliest_deadline(), None);
        assert_eq!(index.entries, []);
        assert_eq!(self.files(PENDING_FOLDER), [""; 0]);
        assert_eq!(self.files(TEMPORARY_FOLDER), [""; 0]);
    }
}

fn files(folder: &Path) -> Vec<String> {
    fs::read_dir(folder)
        .unwrap()
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn start() -> Timestamp { fixture::time("2026-02-28T10:00:00Z") }

/// Routine mail that goes at once to an active recipient.
fn request(message: StoredMessage) -> AdmitRequest {
    AdmitRequest {
        message,
        quiet: QuietPeriod::None,
        hold: Hold::Active,
        protection: Protection::Normal,
    }
}

fn batched(message: StoredMessage) -> AdmitRequest {
    AdmitRequest {
        quiet: QuietPeriod::Minutes(15.0),
        ..request(message)
    }
}

fn urgent(body: &str) -> AdmitRequest {
    let mut message = fixture::message(body);
    message.priority = Priority::Urgent;
    request(message)
}

#[test]
fn a_message_enters_with_its_index_entry_and_its_wake() {
    let scene = Scene::new();
    let request = request(fixture::message("body"));
    let id = request.message.id;
    let admitted = scene.admit(&request, start()).unwrap();
    assert_eq!(
        admitted,
        Admitted::Stored {
            due:  start(),
            wait: HandoffWait::Nothing,
        }
    );

    let (schedule, index) = scene.state();
    assert_eq!(index.version, schedule.version);
    assert_eq!(schedule.reservations, []);
    assert_eq!(index.entries.len(), 1);
    assert_eq!(index.entries[0].id, id);
    let file = scene.files(PENDING_FOLDER);
    assert_eq!(file, [format!("{id}{RECORD_SUFFIX}")]);
    assert_eq!(scene.files(TEMPORARY_FOLDER), [""; 0]);
    let folder = scene.mailbox.folder.join(PENDING_FOLDER);
    assert_eq!(fixture::stored(&folder, &file[0]), json!(request.message));
    let bytes = fs::metadata(folder.join(&file[0])).unwrap().len();
    let routine = schedule.counts.routine;
    assert_eq!((routine.messages, routine.bytes), (1, bytes));

    let owner = &scene.fixture.settings.machines.timer;
    let unit = format!("cargo-courier-wake-{owner}-staff-s0a1b2c3d4e5-2");
    let repair = format!("cargo-courier-repair@{owner}:staff-s0a1b2c3d4e5:2.service");
    assert_eq!(
        scene.calls(),
        [
            format!("systemctl --user show --property=Id --property=LoadState {repair}"),
            format!(
                "systemd-run --user --collect --unit={unit} --on-active=0.001000s \
                 --timer-property=AccuracySec=1ms --property=OnFailure={repair} \
                 --property=Restart=on-failure --property=RestartMode=direct \
                 --property=StartLimitIntervalSec=infinity --property=StartLimitBurst=4 \
                 --property=RestartSec=30 --property=RestartSteps=2 \
                 --property=RestartMaxDelaySec=120 cargo-courier wake \
                 --mailbox staff-s0a1b2c3d4e5 --version 2"
            )
        ]
    );
    assert_eq!(schedule.wake.unwrap().unit, unit);
}

#[test]
fn an_id_enters_one_time() {
    let scene = Scene::new();
    let first = request(fixture::message("body"));
    scene.admit(&first, start()).unwrap();
    assert_eq!(
        scene.admit(&first, start()).unwrap(),
        Admitted::AlreadyStored(StoredResult::Saved)
    );
    let mut other_text = first.clone();
    "other".clone_into(&mut other_text.message.body);
    let mut other_priority = first;
    other_priority.message.priority = Priority::Urgent;
    for other in [other_text, other_priority] {
        let refusal = scene.admit(&other, start()).unwrap_err();
        assert!(matches!(refusal, AdmitRefusal::IdReused), "{refusal}");
    }
    assert_eq!(scene.state().1.entries.len(), 1);
}

#[test]
fn a_full_routine_mailbox_still_takes_urgent_mail() {
    let scene = Scene::new();
    let messages = scene.fixture.settings.mailbox.routine.messages;
    scene.change(|schedule| schedule.counts.routine.messages = messages - 1);
    scene
        .admit(&batched(fixture::message("last")), start())
        .unwrap();
    for body in ["refused", "refused again"] {
        let refusal = scene
            .admit(&request(fixture::message(body)), start())
            .unwrap_err();
        assert!(matches!(refusal, AdmitRefusal::RoutineFull), "{refusal}");
        let (schedule, _) = scene.state();
        assert_eq!(
            json!(schedule.notices),
            json!([{ "condition": { "kind": "full" }, "since": start(), "state": "open" }])
        );
        // The notice goes before the batch.
        assert_eq!(schedule.wake.unwrap().armed_for, start());
    }
    assert!(matches!(
        scene.admit(&urgent("urgent"), start()),
        Ok(Admitted::Stored { .. })
    ));
    assert_eq!(scene.state().0.counts.routine.messages, messages);

    let reserve = scene.fixture.settings.mailbox.urgent.messages;
    scene.change(|schedule| schedule.counts.urgent.messages = reserve);
    let refusal = scene.admit(&urgent("one more"), start()).unwrap_err();
    assert!(
        matches!(refusal, AdmitRefusal::UrgentReserveFull),
        "{refusal}"
    );
}

#[test]
fn a_failed_wake_leaves_the_mailbox_as_it_was() {
    let scene = Scene::with_systemd_run(FAILS);
    let refusal = scene
        .admit(&batched(fixture::message("body")), start())
        .unwrap_err();
    let AdmitRefusal::WakeFailed(TimerError::Refused { text, .. }) = refusal else {
        panic!("{refusal}");
    };
    assert_eq!(text, "no manager");
    scene.assert_empty();

    let mut other_machine = Scene::new();
    other_machine.fixture.settings.machines.this = None;
    let refusal = other_machine.admit(&request(fixture::message("body")), start());
    assert!(matches!(
        refusal,
        Err(AdmitRefusal::WakeFailed(TimerError::RemoteNotBuilt))
    ));
    other_machine.assert_empty();
    assert_eq!(other_machine.calls(), [""; 0]);
}

/// The process of `a_machine_without_timers_needs_no_timer_program`. Without the variable of that
/// test it does nothing.
#[test]
fn admit_without_programs_for_the_other_test() {
    let Some(folder) = env::var_os(REMOTE_VARIABLE) else {
        return;
    };
    let mut settings = fixture::settings(Path::new(&folder));
    settings.machines.this = None;
    let request = request(fixture::message("body"));
    let refusal = mailbox::admit(&request, start(), &settings, &mut fixture::budget());
    assert!(
        matches!(
            refusal,
            Err(AdmitRefusal::WakeFailed(TimerError::RemoteNotBuilt))
        ),
        "{refusal:?}"
    );
}

#[test]
fn a_machine_without_timers_needs_no_timer_program() {
    let folder = fixture::folder();
    // This process can find the programs. The other one has no `PATH` and no state folder.
    let other = Command::new(env::current_exe().unwrap())
        .args(["--exact", REMOTE_TEST])
        .env_clear()
        .env(REMOTE_VARIABLE, folder.path())
        .output()
        .unwrap();
    assert!(other.status.success(), "{other:?}");
}

#[test]
fn a_timer_program_that_does_not_end_leaves_time_for_the_withdrawal() {
    let scene = Scene::with_systemd_run(tests::STOP);
    let time = Duration::from_millis(1_200);
    let deadline = tests::controlled(time);
    let refusal = tests::after_signal(scene.programs.path(), deadline, time / 2, || {
        scene.admit_within(deadline, &batched(fixture::message("body")), start())
    })
    .unwrap_err();
    assert!(
        matches!(refusal, AdmitRefusal::WakeFailed(TimerError::Deadline(_))),
        "{refusal}"
    );
    scene.assert_empty();
}

/// The point where the request uses the last of its settlement time.
#[derive(Clone, Copy)]
enum SettlementEnds {
    AfterWithdrawal,
    DuringWithdrawal,
    DuringReservation,
}

fn slow_reservation(deadline: Deadline, end: SettlementEnds) -> (Scene, AdmitRequest) {
    let scene = Scene::new();
    let request = batched(fixture::message("body"));
    let repeat = scene.mailbox.folder.join(REPEAT_FILE);
    let time = tests::end(deadline).saturating_duration_since(deadline.clock.now());
    let slow_write = move || {
        deadline.clock.advance(time + SETTLEMENT_TIME / 2);
        let pass_end = move || deadline.clock.advance(SETTLEMENT_TIME * 3 / 4);
        match end {
            SettlementEnds::AfterWithdrawal => {},
            SettlementEnds::DuringWithdrawal => fixture::at_read_of(repeat, pass_end),
            SettlementEnds::DuringReservation => pass_end(),
        }
    };
    fixture::at_next_flush(slow_write);
    let refusal = scene.admit_within(deadline, &request, start()).unwrap_err();
    assert!(
        matches!(refusal, AdmitRefusal::WakeFailed(TimerError::Deadline(_))),
        "{refusal}"
    );
    (scene, request)
}

fn assert_no_copies(scene: &Scene) {
    let record = fixture::stored(&scene.mailbox.folder, REPEAT_FILE);
    assert_eq!(record["entries"], json!([]));
}

fn assert_only_copy(scene: &Scene, id: MessageId) {
    let record = fixture::stored(&scene.mailbox.folder, REPEAT_FILE);
    let entries = &record["entries"];
    assert_eq!(entries.as_array().map(Vec::len), Some(1));
    assert_eq!(entries[0]["count"], 1);
    assert_eq!(entries[0]["copies"], json!([{ "id": id, "at": start() }]));
}

fn assert_reservation(scene: &Scene, id: MessageId) {
    let (schedule, index) = scene.state();
    assert_eq!(schedule.reservations.len(), 1);
    assert_eq!(schedule.reservations[0].id, id);
    assert_eq!(index.entries, []);
    assert_eq!(scene.files(PENDING_FOLDER), [""; 0]);
    assert_only_copy(scene, id);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoveryOrder {
    RetryOnly,
    PassThenRetry,
    RetryThenPass,
}

fn assert_stored_once(scene: &Scene, id: MessageId) {
    let (schedule, index) = scene.state();
    assert_eq!(schedule.reservations, []);
    assert_eq!(index.entries.len(), 1);
    assert_eq!(index.entries[0].id, id);
    assert_eq!(scene.files(PENDING_FOLDER).len(), 1);
    assert_only_copy(scene, id);
}

#[test]
fn a_late_first_copy_leaves_no_repeat_record() {
    let scene = Scene::new();
    let request = request(fixture::message("body"));
    let repeat = scene.mailbox.folder.join(REPEAT_FILE);
    assert!(!repeat.try_exists().unwrap());
    let limit = scene.fixture.settings.delivery.timeout;
    let deadline = tests::controlled(limit).settled_within(SETTLEMENT_TIME);
    fixture::at_read_of(repeat.clone(), move || {
        deadline.clock.advance(limit + SETTLEMENT_TIME * 2);
    });

    let refusal = scene.admit_within(deadline, &request, start()).unwrap_err();
    assert!(
        matches!(
            refusal,
            AdmitRefusal::Storage(MailboxError::Repeat(RecordError::Read(
                ReadError::Deadline(_)
            )))
        ),
        "{refusal}"
    );
    assert!(!repeat.try_exists().unwrap());
    scene.assert_empty();

    scene.admit(&request, start()).unwrap();
    assert_stored_once(&scene, request.message.id);
}

/// Use the deadline of a real received request for each independent store.
pub(crate) fn assert_received_withdrawals(request_deadline: impl Fn() -> Deadline) {
    let (scene, _) = slow_reservation(request_deadline(), SettlementEnds::AfterWithdrawal);
    scene.assert_empty();
    assert_no_copies(&scene);

    let (scene, request) = slow_reservation(request_deadline(), SettlementEnds::DuringWithdrawal);
    assert_reservation(&scene, request.message.id);

    for order in [
        RecoveryOrder::RetryOnly,
        RecoveryOrder::PassThenRetry,
        RecoveryOrder::RetryThenPass,
    ] {
        let (scene, request) =
            slow_reservation(request_deadline(), SettlementEnds::DuringReservation);
        assert_reservation(&scene, request.message.id);
        scene.change(|schedule| {
            schedule.reservations[0].writer.start = delivery_tests::other_start();
        });
        let pass = || {
            let terms = Terms {
                settings: &scene.fixture.settings,
                now:      start(),
                quiet:    request.quiet.into(),
            };
            let step = recovery::recover(&scene.mailbox, terms, 1, &mut fixture::budget());
            assert_eq!(step.unwrap(), RecoveryStep::Clean);
        };
        if order == RecoveryOrder::PassThenRetry {
            pass();
            let (schedule, index) = scene.state();
            assert_eq!(schedule.reservations, []);
            assert_eq!(index.entries, []);
            assert_eq!(scene.files(PENDING_FOLDER), [""; 0]);
            assert_no_copies(&scene);
        }
        let admitted = scene.admit(&request, start()).unwrap();
        assert!(matches!(admitted, Admitted::Stored { .. }));
        assert_stored_once(&scene, request.message.id);
        if order == RecoveryOrder::RetryThenPass {
            pass();
            assert_stored_once(&scene, request.message.id);
        }
    }
}

#[test]
fn a_withdrawal_gets_no_time_after_the_end_of_its_caller() {
    let scene = Scene::new();
    let request = batched(fixture::message("body"));
    let settings = &scene.fixture.settings;
    let reserve = || {
        let budget = &mut fixture::budget();
        match admission::reserve(
            &scene.mailbox,
            &request,
            start(),
            &scene.timers,
            settings,
            budget,
        ) {
            Ok(Reserved::Place(place)) => place,
            Ok(Reserved::AlreadyStored(result)) => panic!("{result:?}"),
            Err(refusal) => panic!("{refusal}"),
        }
    };
    let withdraw =
        |deadline| admission::withdraw(&scene.mailbox, &reserve(), &request, settings, deadline);
    let over = Deadline::after(Duration::ZERO);
    assert_eq!(withdraw(over).unwrap(), Withdrawn::Removed);
    scene.assert_empty();

    withdraw(over.settled_within(Duration::ZERO)).unwrap_err();
    let (schedule, index) = scene.state();
    assert_eq!(schedule.reservations.len(), 1);
    assert_eq!(index.entries, []);

    // The reservation of a writer that ended keeps no room.
    scene.change(|schedule| {
        schedule.reservations[0].writer.start = delivery_tests::other_start();
    });
    scene.admit(&request, start()).unwrap();
    let (schedule, index) = scene.state();
    assert_eq!(schedule.reservations, []);
    assert_eq!(index.entries.len(), 1);
}

#[test]
fn a_withdrawn_message_leaves_the_deadline_of_a_first_attempt() {
    let scene = Scene::with_systemd_run(FAILS);
    let other = delivery_tests::Scene::open(scene.fixture.root());
    let routine = other.add_new("routine", start());
    let now = delivery_tests::due();
    other.claim(&routine, now);
    let refusal = scene.admit(&urgent("urgent"), now).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::WakeFailed(_)), "{refusal}");
    let end = now.plus(scene.fixture.settings.delivery.timeout);
    assert_eq!(scene.state().0.earliest_deadline(), Some(end));
}

#[test]
fn a_wake_whose_time_is_over_is_no_wake_for_a_new_message() {
    let scene = Scene::new();
    scene
        .admit(&request(fixture::message("first")), start())
        .unwrap();
    let later = start().plus(Duration::from_hours(1));
    scene
        .admit(&request(fixture::message("second")), later)
        .unwrap();
    assert_eq!(scene.state().0.wake.unwrap().armed_for, later);
    let calls = scene.calls();
    assert!(calls[3].starts_with("systemd-run "), "{calls:?}");
}

#[test]
fn a_wake_whose_time_is_over_is_no_wake_for_a_new_notice() {
    let scene = Scene::new();
    scene
        .admit(&request(fixture::message("first")), start())
        .unwrap();
    let messages = scene.fixture.settings.mailbox.routine.messages;
    scene.change(|schedule| schedule.counts.routine.messages = messages);
    let later = start().plus(Duration::from_hours(1));
    let refusal = scene
        .admit(&request(fixture::message("refused")), later)
        .unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::RoutineFull), "{refusal}");
    assert_eq!(scene.state().0.wake.unwrap().armed_for, later);
}

#[test]
fn an_earlier_wake_does_not_let_a_late_message_start_its_write() {
    let scene = Scene::new();
    let first = batched(fixture::message("first"));
    scene.admit(&first, start()).unwrap();
    let calls = scene.calls();
    let second = batched(fixture::message("second"));
    let limit = scene.fixture.settings.delivery.timeout;
    let deadline = tests::controlled(limit).settled_within(SETTLEMENT_TIME);
    fixture::at_next_flush(move || {
        // The folder flush ends the reservation.
        fixture::at_next_flush(move || deadline.clock.advance(limit + SETTLEMENT_TIME * 2));
    });
    let (result, flushes) = fixture::with_flushes(FlushMode::Counted, || {
        scene.admit_within(deadline, &second, start())
    });
    let refusal = result.unwrap_err();
    assert!(
        matches!(refusal, AdmitRefusal::Storage(MailboxError::Deadline(_))),
        "{refusal}"
    );
    // Only the reservation flushes its file and folder.
    assert_eq!(flushes, 2);
    assert_eq!(scene.calls(), calls);
    assert_eq!(
        scene.files(PENDING_FOLDER),
        [format!("{}{RECORD_SUFFIX}", first.message.id)]
    );
    assert_eq!(scene.files(TEMPORARY_FOLDER), [""; 0]);
}

#[test]
fn only_an_earlier_deadline_starts_another_timer() {
    let scene = Scene::new();
    let quiet = Duration::from_mins(15);
    // The calendar time is in the future for the service manager.
    let start = fixture::time("2100-01-01T00:00:00Z");
    for (seconds, body) in [(0, "first"), (60, "second")] {
        let mut request = batched(fixture::message(body));
        request.message.sent_at = start;
        let now = start.plus(Duration::from_secs(seconds));
        assert_eq!(
            scene.admit(&request, now).unwrap(),
            Admitted::Stored {
                due:  start.plus(quiet),
                wait: HandoffWait::Batch,
            }
        );
    }
    let calls = scene.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    let at = start.plus(quiet).to_string();
    let (day, time) = at.trim_end_matches('Z').split_once('T').unwrap();
    assert!(
        calls[1].contains(&format!(" --on-calendar={day} {time} UTC ")),
        "{calls:?}"
    );
    let old = scene.state().0.wake.unwrap().unit;

    let now = start.plus(Duration::from_mins(2));
    let mut urgent = urgent("urgent");
    urgent.message.sent_at = start;
    assert_eq!(
        scene.admit(&urgent, now).unwrap(),
        Admitted::Stored {
            due:  now,
            wait: HandoffWait::Nothing,
        }
    );
    let wake = scene.state().0.wake.unwrap();
    assert_eq!(wake.armed_for, now);
    let calls = scene.calls();
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert!(
        calls[3].contains(&format!("--unit={} ", wake.unit)),
        "{calls:?}"
    );
    assert_eq!(calls[4], format!("systemctl --user stop {old}.timer"));
}

#[test]
fn twelve_threads_store_one_message() {
    let scene = Scene::new();
    let request = request(fixture::message("body"));
    let results = thread::scope(|scope| {
        let threads: [_; 12] = array::from_fn(|_| scope.spawn(|| scene.admit(&request, start())));
        threads.map(|thread| thread.join().unwrap())
    });
    let mut stored = 0;
    for result in results {
        match result {
            Ok(Admitted::Stored { .. }) => stored += 1,
            Ok(Admitted::AlreadyStored(StoredResult::Saved)) | Err(AdmitRefusal::InProgress) => {},
            result => panic!("{result:?}"),
        }
    }
    assert_eq!(stored, 1);
    let (schedule, index) = scene.state();
    assert_eq!(index.entries.len(), 1);
    assert_eq!(schedule.counts.routine.messages, 1);
    assert_eq!(schedule.reservations, []);
}

#[test]
fn a_reservation_belongs_to_its_writer_while_it_runs() {
    let scene = Scene::new();
    let request = request(fixture::message("body"));
    let id = request.message.id;
    let reservation = fixture::reservation(id, 500, &scene.fixture.settings);
    scene.change(|schedule| {
        schedule.reserve(reservation.clone(), Duration::ZERO, start());
    });
    let refusal = scene.admit(&request, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::InProgress), "{refusal}");

    let start_of_other = serde_json::from_value::<ProcessStart>(json!("another start")).unwrap();
    scene.change(|schedule| {
        schedule.reservations = vec![Reservation {
            writer: ProcessIdentity {
                pid:   Pid::from(process::id()),
                start: start_of_other,
            },
            ..reservation
        }];
    });
    assert!(matches!(
        scene.admit(&request, start()),
        Ok(Admitted::Stored { .. })
    ));
    let (schedule, index) = scene.state();
    assert_eq!(schedule.reservations, []);
    let routine = schedule.counts.routine;
    assert_eq!(
        (routine.messages, routine.bytes),
        (1, index.entries[0].bytes)
    );
}

#[test]
fn a_batch_after_a_stopped_writer_has_a_new_start() {
    let request = batched(fixture::message("body"));
    let damaged = MailboxCondition::Damaged {
        message: request.message.id,
        place:   ItemPlace::Pending,
    };
    // The writer left no file. Or its damaged file stayed in `pending/`, and the owner removed it.
    for notice in [None, Some(damaged)] {
        let scene = Scene::new();
        scene.stop_a_writer(request.message.id, QUIET);
        if let Some(notice) = notice {
            scene.change(|schedule| {
                schedule.request_notice(notice, start());
            });
        }
        let now = start().plus(Duration::from_mins(20));
        assert_eq!(
            scene.admit(&request, now).unwrap(),
            Admitted::Stored {
                due:  now.plus(QUIET),
                wait: HandoffWait::Batch,
            }
        );
        assert_eq!(scene.state().0.notices, []);
    }
}

#[test]
fn a_message_outside_its_time_is_refused() {
    let scene = Scene::new();
    let settings = &scene.fixture.settings;
    let second = Duration::from_secs(1);
    let old = request(fixture::message("body"));
    let late = old.message.sent_at.plus(settings.receipts.keep);
    let refusal = scene.admit(&old, late).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Expired), "{refusal}");

    let mut early = fixture::message("body");
    early.sent_at = start().plus(settings.clock_skew + second);
    let refusal = scene.admit(&request(early.clone()), start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::ClockSkew), "{refusal}");
    scene.assert_empty();
    scene.admit(&request(early), start().plus(second)).unwrap();
}

#[test]
fn a_repeat_of_an_old_message_gives_its_stored_result() {
    let scene = Scene::new();
    let waits = request(fixture::message("body"));
    let late = waits
        .message
        .sent_at
        .plus(scene.fixture.settings.receipts.keep);
    scene.admit(&waits, start()).unwrap();
    assert_eq!(
        scene.admit(&waits, late).unwrap(),
        Admitted::AlreadyStored(StoredResult::Saved)
    );

    let unknown = request(fixture::message("other"));
    let refusal = scene.admit(&unknown, late).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Expired), "{refusal}");
    assert_eq!(scene.state().1.entries.len(), 1);
}

#[test]
fn the_third_copy_of_a_text_is_held() {
    let scene = Scene::new();
    for _ in 0..2 {
        scene
            .admit(&request(fixture::message("body")), start())
            .unwrap();
    }
    let third = request(fixture::message("body"));
    let refusal = scene.admit(&third, start()).unwrap_err();
    assert!(
        matches!(refusal, AdmitRefusal::RepeatHeld { copy: 3 }),
        "{refusal}"
    );
    let protected = AdmitRequest {
        protection: Protection::Protected,
        ..third
    };
    scene.admit(&protected, start()).unwrap();
    assert_eq!(scene.state().1.entries.len(), 3);
}

#[test]
fn a_held_copy_starts_the_window_again() {
    let scene = Scene::new();
    let window = scene.fixture.settings.repeats.window;
    let almost = window.checked_sub(Duration::from_secs(1)).unwrap();
    let copy = |now| scene.admit(&request(fixture::message("body")), now);
    let second = start().plus(Duration::from_secs(1));
    for now in [start(), second] {
        copy(now).unwrap();
    }
    // The fourth copy is outside the window of the second one.
    let third = second.plus(almost);
    let fourth = third.plus(almost);
    for (number, now) in [(3, third), (4, fourth)] {
        let refusal = copy(now).unwrap_err();
        assert!(
            matches!(refusal, AdmitRefusal::RepeatHeld { copy } if copy == number),
            "{refusal}"
        );
    }
}

/// Refuses all copies of one text before the copy that the repeat rule holds. Each one has the
/// refusal of `is_expected`.
fn refuse_copies(
    scene: &Scene,
    admit: impl Fn(&AdmitRequest) -> Result<Admitted, AdmitRefusal>,
    is_expected: impl Fn(&AdmitRefusal) -> bool,
) {
    for copy in 1..scene.fixture.settings.repeats.count {
        let refusal = admit(&request(fixture::message("refused"))).unwrap_err();
        assert!(is_expected(&refusal), "copy {copy}: {refusal}");
    }
}

/// Stores one more copy after `refuse_copies`. It is the first copy, because a refused message is
/// no copy.
fn assert_next_is_first_copy(scene: &Scene) {
    let result = scene.admit(&request(fixture::message("refused")), start());
    assert!(matches!(result, Ok(Admitted::Stored { .. })), "{result:?}");
    let record = fixture::stored(&scene.mailbox.folder, REPEAT_FILE);
    let newest = record["entries"].as_array().unwrap().last().unwrap();
    assert_eq!(newest["count"], 1);
}

/// Leaves the reservation and the counted copy of a writer that stopped, and gives its request.
fn stop_a_counted_writer(scene: &Scene) -> AdmitRequest {
    let request = request(fixture::message("refused"));
    let reserved = admission::reserve(
        &scene.mailbox,
        &request,
        start(),
        &scene.timers,
        &scene.fixture.settings,
        &mut fixture::budget(),
    );
    assert!(matches!(reserved, Ok(Reserved::Place(_))));
    scene.change(|schedule| {
        for held in &mut schedule.reservations {
            held.writer.start = delivery_tests::other_start();
        }
    });
    request
}

/// Checks that recovery ends the reservations of stopped writers and takes their copies back.
/// `leave` makes what each writer leaves in the place of its final file.
fn assert_stopped_writers_leave_no_copy(leave: impl Fn(&Path)) {
    let scene = Scene::new();
    let settings = &scene.fixture.settings;
    for _ in 1..settings.repeats.count {
        let request = stop_a_counted_writer(&scene);
        leave(&pending::path(&scene.mailbox.folder, request.message.id));
    }
    let terms = Terms {
        settings,
        now: start(),
        quiet: Duration::ZERO,
    };
    let recovered = recovery::recover(&scene.mailbox, terms, 8, &mut fixture::budget());
    assert_eq!(recovered.unwrap(), RecoveryStep::Clean);
    assert_eq!(scene.state().0.reservations, []);
    assert_next_is_first_copy(&scene);
}

#[test]
fn a_message_of_a_stopped_writer_is_no_copy() { assert_stopped_writers_leave_no_copy(|_| ()); }

#[test]
fn a_message_whose_published_file_is_lost_is_no_copy() {
    assert_stopped_writers_leave_no_copy(|published| fs::write(published, "{}").unwrap());
}

/// Checks that the refusal of a full mailbox takes back the copy of a stopped writer. `leave` makes
/// what the writer leaves in the place of its final file.
fn assert_full_mailbox_leaves_no_copy(leave: impl Fn(&Path)) {
    let mut scene = Scene::new();
    let request = stop_a_counted_writer(&scene);
    leave(&pending::path(&scene.mailbox.folder, request.message.id));
    // The commit of the notice also stores the end of the reservation.
    let room = mem::take(&mut scene.fixture.settings.mailbox.routine.messages);
    let refusal = scene.admit(&request, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::RoutineFull), "{refusal}");
    assert_eq!(scene.state().0.reservations, []);
    scene.fixture.settings.mailbox.routine.messages = room;
    assert_next_is_first_copy(&scene);
}

#[test]
fn a_message_of_a_stopped_writer_that_a_full_mailbox_refuses_is_no_copy() {
    assert_full_mailbox_leaves_no_copy(|_| ());
}

#[test]
fn a_lost_message_that_a_full_mailbox_refuses_is_no_copy() {
    assert_full_mailbox_leaves_no_copy(|published| fs::write(published, "{}").unwrap());
}

#[test]
fn a_lost_message_keeps_its_number_after_later_copies() {
    let scene = Scene::new();
    let first = stop_a_counted_writer(&scene);
    let limit = scene.fixture.settings.repeats.count;
    let copy = || scene.admit(&request(fixture::message("refused")), start());
    for _ in 2..limit {
        copy().unwrap();
    }
    let refusal = copy().unwrap_err();
    assert!(
        matches!(refusal, AdmitRefusal::RepeatHeld { copy } if copy == limit),
        "{refusal}"
    );
    let published = pending::path(&scene.mailbox.folder, first.message.id);
    fs::write(published, "{}").unwrap();
    // A new number would be the number of a held copy.
    let result = scene.admit(&first, start());
    assert!(matches!(result, Ok(Admitted::Stored { .. })), "{result:?}");
}

#[test]
fn a_repeat_record_that_cannot_be_stored_refuses_no_message() {
    let scene = Scene::new();
    fs::create_dir(scene.mailbox.folder.join(REPEAT_FILE)).unwrap();
    let result = scene.admit(&request(fixture::message("body")), start());
    assert!(matches!(result, Ok(Admitted::Stored { .. })), "{result:?}");
}

/// The retry replaces the reservation before the wake fails.
fn assert_failed_retry_leaves_no_copy(leave: impl Fn(&Path)) {
    let scene = Scene::with_systemd_run(FAILS);
    let request = stop_a_counted_writer(&scene);
    leave(&pending::path(&scene.mailbox.folder, request.message.id));
    let refusal = scene.admit(&request, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::WakeFailed(_)), "{refusal}");
    assert_eq!(scene.state().0.reservations, []);
    fixture::write_programs(scene.programs.path(), STARTS);
    assert_next_is_first_copy(&scene);
}

#[test]
fn a_message_with_no_wake_is_no_copy() {
    let scene = Scene::with_systemd_run(FAILS);
    refuse_copies(
        &scene,
        |copy| scene.admit(copy, start()),
        |refusal| matches!(refusal, AdmitRefusal::WakeFailed(_)),
    );
    fixture::write_programs(scene.programs.path(), STARTS);
    assert_next_is_first_copy(&scene);

    assert_failed_retry_leaves_no_copy(|_| ());
    assert_failed_retry_leaves_no_copy(|published| fs::write(published, "{}").unwrap());
}

#[test]
fn a_message_with_no_room_is_no_copy() {
    let scene = Scene::new();
    let messages = scene.fixture.settings.mailbox.routine.messages;
    scene.change(|schedule| schedule.counts.routine.messages = messages);
    refuse_copies(
        &scene,
        |copy| scene.admit(copy, start()),
        |refusal| matches!(refusal, AdmitRefusal::RoutineFull),
    );
    scene.change(|schedule| schedule.counts.routine.messages = 0);
    assert_next_is_first_copy(&scene);
}

#[test]
fn a_message_with_no_receipt_place_is_no_copy() {
    let mut fixture = Fixture::new();
    fixture.settings.receipts.pages = 1;
    fixture.settings.receipts.page_entries = 1;
    let mut scene = Scene::of(fixture, STARTS);
    scene
        .admit(&request(fixture::message("first")), start())
        .unwrap();
    refuse_copies(
        &scene,
        |copy| scene.admit(copy, start()),
        |refusal| matches!(refusal, AdmitRefusal::ReceiptPageFull),
    );
    scene.fixture.settings.receipts.page_entries = 2;
    assert_next_is_first_copy(&scene);
}

#[test]
fn a_message_of_a_writer_that_lost_the_mailbox_is_no_copy() {
    // Each run adds a digit to the generation.
    let scene = scene_that_changes(&format!(
        "sed 's/\"writer_generation\":/&1/' {SCHEDULE_FILE} > changed && mv changed {SCHEDULE_FILE}"
    ));
    refuse_copies(
        &scene,
        |copy| scene.admit(copy, start()),
        |refusal| matches!(refusal, AdmitRefusal::StaleGeneration),
    );
    fixture::write_programs(scene.programs.path(), STARTS);
    assert_next_is_first_copy(&scene);
}

#[test]
fn a_message_whose_file_cannot_be_published_is_no_copy() {
    let scene = scene_that_changes(&format!("rm -rf {PENDING_FOLDER}"));
    refuse_copies(
        &scene,
        |copy| scene.admit(copy, start()),
        |refusal| matches!(refusal, AdmitRefusal::Storage(_)),
    );
    fs::create_dir(scene.mailbox.folder.join(PENDING_FOLDER)).unwrap();
    fixture::write_programs(scene.programs.path(), STARTS);
    assert_next_is_first_copy(&scene);
}

/// Checks that a message is no copy when `change` damages the index before the publication. The
/// admission can read `FEW_BYTES`. The index is whole again at the start of each run.
fn assert_no_copy_after(change: &str) {
    let scene = scene_that_changes(change);
    let path = scene.mailbox.folder.join(INDEX_FILE);
    let index = fs::read(&path).unwrap();
    refuse_copies(
        &scene,
        |copy| {
            fs::write(&path, &index).unwrap();
            let budget = &mut Budget {
                reads: ReadAllowance::new(FEW_BYTES),
                ..fixture::budget()
            };
            let settings = &scene.fixture.settings;
            admission::admit(
                &scene.mailbox,
                copy,
                start(),
                &scene.timers,
                settings,
                budget,
            )
        },
        |refusal| matches!(refusal, AdmitRefusal::Storage(_)),
    );
    fs::write(&path, &index).unwrap();
    fixture::write_programs(scene.programs.path(), STARTS);
    assert_next_is_first_copy(&scene);
}

#[test]
fn a_message_in_a_mailbox_that_cannot_be_read_is_no_copy() {
    assert_no_copy_after(&format!("rm {INDEX_FILE}"));
}

#[test]
fn a_message_that_used_its_reads_is_no_copy() {
    // The withdrawal has a budget of its own, so it can read these spaces.
    let spaces = 2 * FEW_BYTES;
    assert_no_copy_after(&format!("printf '%{spaces}s' '' >> {INDEX_FILE}"));
}

#[test]
fn a_full_receipt_page_refuses_its_message() {
    let mut fixture = Fixture::new();
    fixture.settings.receipts.pages = 1;
    fixture.settings.receipts.page_entries = 1;
    let scene = Scene::of(fixture, STARTS);
    scene
        .admit(&request(fixture::message("first")), start())
        .unwrap();
    let refusal = scene
        .admit(&request(fixture::message("second")), start())
        .unwrap_err();
    assert!(
        matches!(refusal, AdmitRefusal::ReceiptPageFull),
        "{refusal}"
    );
    assert_eq!(scene.state().0.counts.routine.messages, 1);
}

#[test]
fn a_held_recipient_gets_its_mail_after_it_resumes() {
    let scene = Scene::new();
    for (hold, body) in [(Hold::Paused, "paused"), (Hold::Exited, "exited")] {
        let request = AdmitRequest {
            hold,
            ..request(fixture::message(body))
        };
        let Admitted::Stored { wait, .. } = scene.admit(&request, start()).unwrap() else {
            panic!("the message was not new");
        };
        assert_eq!(wait, HandoffWait::Resume);
    }
}

/// Reserves `request`, lets another writer make `change`, and then stores the message. It gives the
/// wake that has no use after that.
fn store_after(
    scene: &Scene,
    request: &AdmitRequest,
    change: impl FnOnce(&mut Schedule),
) -> Result<Option<ArmedWake>, AdmitRefusal> {
    let Scene {
        fixture,
        mailbox,
        timers,
        ..
    } = scene;
    let budget = &mut fixture::budget();
    let settings: &Settings = &fixture.settings;
    let reserved = admission::reserve(mailbox, request, start(), timers, settings, budget)?;
    let Reserved::Place(place) = reserved else {
        panic!("the message was not new");
    };
    scene.change(change);
    admission::store(
        mailbox,
        &place,
        &mut StoreProgress::default(),
        start(),
        timers,
        settings,
        budget,
    )
}

#[test]
fn a_transfer_between_the_two_locks_refuses_the_writer() {
    let scene = Scene::new();
    let result = store_after(&scene, &request(fixture::message("body")), |schedule| {
        schedule.writer_generation += 1;
    });
    assert!(matches!(result, Err(AdmitRefusal::StaleGeneration)));
    assert_eq!(scene.files(PENDING_FOLDER), [""; 0]);
    assert_eq!(scene.files(TEMPORARY_FOLDER), [""; 0]);
}

#[test]
fn a_wake_that_a_pass_used_is_armed_again() {
    let scene = Scene::new();
    scene
        .admit(&request(fixture::message("first")), start())
        .unwrap();
    store_after(&scene, &request(fixture::message("second")), |schedule| {
        schedule.wake = None;
    })
    .unwrap();
    let wake = scene.state().0.wake.unwrap();
    assert_eq!(wake.armed_for, start());
    let calls = scene.calls();
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert!(
        calls[3].contains(&format!("--unit={} ", wake.unit)),
        "{calls:?}"
    );
    assert!(!calls[1].contains(&wake.unit), "{calls:?}");
}

/// Stores a message whose wake started a pass. The pass found the reservation and left a wake with
/// `state`. It gives the wake of the message when that wake has no use.
fn store_after_a_pass(scene: &Scene, state: WakeState) -> Option<ArmedWake> {
    let mut stored = None;
    let unused = store_after(scene, &urgent("body"), |schedule| {
        schedule.wake = Some(ArmedWake {
            armed_for: start().plus(Duration::from_secs(1)),
            unit: "pass".to_owned(),
            version: schedule.version + 1,
            state,
        });
        stored.clone_from(&schedule.wake);
    })
    .unwrap();
    assert_eq!(scene.state().0.wake, stored);
    unused
}

#[test]
fn a_writer_keeps_the_later_wake_of_a_pass() {
    let scene = Scene::new();
    let unused = store_after_a_pass(&scene, WakeState::Confirmed).unwrap();
    let calls = scene.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls[1].contains(&format!("--unit={} ", unused.unit)),
        "{calls:?}"
    );
}

#[test]
fn a_writer_keeps_its_timer_while_a_later_wake_can_fail() {
    let scene = Scene::new();
    assert_eq!(store_after_a_pass(&scene, WakeState::Starting), None);
}

/// Stores a wake whose timer does not start yet, and gives the name of its timer too.
fn prepare(scene: &Scene) -> (PreparedWake, String) {
    let mut prepared = None;
    scene.change(|schedule| {
        let settings = &scene.fixture.settings;
        let stored = PreparedWake::store_in(schedule, &scene.mailbox, start(), settings);
        prepared = Some(stored.unwrap());
    });
    (prepared.unwrap(), stored_unit(scene))
}

/// The name of the timer in the schedule.
fn stored_unit(scene: &Scene) -> String { scene.state().0.wake.unwrap().unit }

/// Starts the timer of a wake that is in the schedule already.
fn start_prepared(scene: &Scene, prepared: PreparedWake) -> Result<(), MailboxError> {
    prepared.start(
        &scene.mailbox,
        &scene.timers,
        &scene.fixture.settings,
        &mut fixture::budget(),
    )
}

/// The names of the timers that stopped, in this order.
fn stopped_units(scene: &Scene) -> Vec<String> {
    scene
        .calls()
        .iter()
        .filter_map(|call| {
            call.strip_prefix("systemctl --user stop ")?
                .strip_suffix(".timer")
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_later_start_that_fails_gives_back_a_wake_whose_timer_runs() {
    let scene = Scene::new();
    scene
        .admit(&request(fixture::message("body")), start())
        .unwrap();
    let confirmed = stored_unit(&scene);
    let (first, first_unit) = prepare(&scene);
    let (second, _) = prepare(&scene);
    start_prepared(&scene, first).unwrap();
    assert_eq!(stopped_units(&scene), [confirmed]);

    fixture::write_programs(scene.programs.path(), FAILS);
    let refused = start_prepared(&scene, second);
    assert!(
        matches!(refused, Err(MailboxError::Wake(TimerError::Refused { .. }))),
        "{refused:?}"
    );
    assert_eq!(stored_unit(&scene), first_unit);
    let calls = scene.calls();
    let started = format!("--unit={first_unit} ");
    assert!(
        calls.iter().any(|call| call.contains(&started)),
        "{calls:?}"
    );
    assert!(!stopped_units(&scene).contains(&first_unit), "{calls:?}");
}

#[test]
fn a_later_start_leaves_one_timer() {
    // The writer of the later wake starts its timer last, and then first.
    for first_starts_first in [true, false] {
        let scene = Scene::new();
        let (first, first_unit) = prepare(&scene);
        let (second, second_unit) = prepare(&scene);
        let order = if first_starts_first {
            [first, second]
        } else {
            [second, first]
        };
        for prepared in order {
            start_prepared(&scene, prepared).unwrap();
        }
        let wake = scene.state().0.wake.unwrap();
        assert_eq!((wake.unit, wake.state), (second_unit, WakeState::Confirmed));
        let stopped = stopped_units(&scene);
        assert_eq!(stopped.last(), Some(&first_unit));
        assert!(
            stopped.iter().all(|unit| *unit == first_unit),
            "{stopped:?}"
        );
    }
}

#[test]
fn a_wake_stays_while_a_reservation_needs_its_pass() {
    let scene = Scene::new();
    let pending = scene.mailbox.folder.join(PENDING_FOLDER);
    let first = request(fixture::message("first"));
    let published = pending::path(&scene.mailbox.folder, first.message.id);
    fs::write(&published, "{}").unwrap();
    let refusal = scene.admit(&first, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Unsettled), "{refusal}");
    assert_eq!(scene.state().0.reservations.len(), 1);
    assert_eq!(scene.calls().len(), 2);

    // With no final file the reservation goes away, and its wake with it.
    fs::remove_dir_all(&pending).unwrap();
    let refusal = scene
        .admit(&request(fixture::message("second")), start())
        .unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Storage(_)), "{refusal}");
    assert_eq!(scene.state().0.reservations.len(), 1);
    let calls = scene.calls();
    assert_eq!(calls.len(), 5, "{calls:?}");
    assert!(calls[4].starts_with("systemctl --user stop "), "{calls:?}");
}

/// A mailbox whose files change after the reservation and before the publication. `change` is a
/// command in the folder of the mailbox.
fn scene_that_changes(change: &str) -> Scene {
    let scene = Scene::new();
    let folder = scene.mailbox.folder.display();
    let script = format!("cd '{folder}' && {change}");
    fixture::write_programs(scene.programs.path(), &script);
    scene
}

#[test]
fn a_stop_after_the_publication_began_is_no_failure() {
    // The index is stored and the schedule is not, so nothing can take the message back.
    let scene = scene_that_changes(&format!(
        "mkdir {TEMPORARY_FOLDER}/{SCHEDULE_FILE}.$PPID.tmp"
    ));
    let request = request(fixture::message("body"));
    let refusal = scene.admit(&request, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Unsettled), "{refusal}");
    assert_eq!(scene.files(PENDING_FOLDER).len(), 1);
    // The wake of the message stays, because its pass completes the message.
    assert_eq!(scene.calls().len(), 2);
}

#[test]
fn a_stop_before_the_publication_gives_the_first_refusal() {
    let scene = scene_that_changes(&format!("rm {INDEX_FILE}"));
    let refusal = scene
        .admit(&request(fixture::message("body")), start())
        .unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Storage(_)), "{refusal}");
    assert_eq!(scene.files(PENDING_FOLDER), [""; 0]);
}

#[test]
fn a_file_that_cannot_be_completed_stays_unsettled() {
    let scene = Scene::new();
    let request = request(fixture::message("body"));
    let id = request.message.id;
    scene.stop_a_writer(id, Duration::ZERO);
    let published = pending::path(&scene.mailbox.folder, id);
    fs::write(&published, "{}").unwrap();
    fixture::make_unreadable(&published);
    let refusal = scene.admit(&request, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Unsettled), "{refusal}");
    assert!(published.exists());
    assert_eq!(scene.state().0.reservations.len(), 1);
}

#[test]
fn a_damaged_file_of_a_stopped_writer_makes_room_for_its_message() {
    let scene = Scene::new();
    let request = request(fixture::message("body"));
    let id = request.message.id;
    scene.stop_a_writer(id, Duration::ZERO);
    let published = pending::path(&scene.mailbox.folder, id);
    fs::write(&published, "{}").unwrap();
    assert!(matches!(
        scene.admit(&request, start()),
        Ok(Admitted::Stored { .. })
    ));
    let bytes = pending::to_bytes(&request.message).unwrap();
    assert_eq!(fs::read(published).unwrap(), bytes);
    let (schedule, index) = scene.state();
    assert_eq!(schedule.reservations, []);
    assert_eq!(schedule.counts.routine.messages, 1);
    assert_eq!(index.entries.len(), 1);
}

#[test]
fn a_new_send_leaves_the_kept_item_of_its_id_and_ends_the_notice_about_the_other_one() {
    let scene = Scene::new();
    let request = request(fixture::message("body"));
    let id = request.message.id;
    let kept = damaged::path(&scene.mailbox.folder, id);
    fs::create_dir(scene.mailbox.folder.join(DAMAGED_FOLDER)).unwrap();
    fs::write(&kept, "first").unwrap();
    // A writer of the same ID stopped, and its damaged file finds no place beside the kept item.
    scene.stop_a_writer(id, Duration::ZERO);
    let published = pending::path(&scene.mailbox.folder, id);
    fs::write(&published, "{}").unwrap();
    let terms = Terms {
        settings: &scene.fixture.settings,
        now:      start(),
        quiet:    Duration::ZERO,
    };
    recovery::recover(&scene.mailbox, terms, 8, &mut fixture::budget()).unwrap();
    assert_eq!(scene.state().0.notices.len(), 1);

    let result = scene.admit(&request, start());
    assert!(matches!(result, Ok(Admitted::Stored { .. })), "{result:?}");
    let bytes = pending::to_bytes(&request.message).unwrap();
    assert_eq!(fs::read(published).unwrap(), bytes);
    assert_eq!(fs::read_to_string(kept).unwrap(), "first");
    let (schedule, index) = scene.state();
    let blocks = pending::allocated_bytes(&scene.mailbox.folder, id).unwrap();
    assert_eq!(schedule.counts.allocated_bytes, blocks);
    assert_eq!(schedule.notices, []);
    assert_eq!(schedule.reservations, []);
    assert_eq!(index.entries.len(), 1);
}

/// One admission with each flush of the program. It prints the time of an admission on this
/// machine.
#[test]
#[ignore = "it waits for the disk, which can be busy"]
fn an_admission_with_real_flushes() {
    let scene = Scene::of(Fixture::new(), STARTS);
    let request = request(fixture::message("body"));
    let before = Instant::now();
    let (result, flushes) =
        fixture::with_flushes(FlushMode::Real, || scene.admit(&request, start()));
    println!("one admission: {:?}", before.elapsed());
    result.unwrap();
    assert_eq!(flushes, 8);
    let (schedule, _) = scene.state();
    assert!(schedule.counts.allocated_bytes > 0);
}

/// The process of `a_stop_at_each_flush_leaves_a_known_state`. Without the variable of that test it
/// does nothing.
#[test]
fn copy_an_admission_for_the_other_test() {
    let Some(folder) = env::var_os(COPY_VARIABLE) else {
        return;
    };
    let folder = Path::new(&folder);
    let state = folder.join(STATE_FOLDER);
    let settings = fixture::settings(&state);
    let budget = &mut fixture::budget();
    let mailbox = fixture::open_at(&state, &settings, budget).unwrap();
    let timers = Timers::in_folders(folder.as_os_str()).unwrap();
    let request = request(serde_json::from_value(fixture::stored(folder, MESSAGE_FILE)).unwrap());
    let copies = folder.join(COPIES_FOLDER);
    fixture::with_flushes(FlushMode::Copied { state, copies }, || {
        admission::admit(&mailbox, &request, start(), &timers, &settings, budget)
    })
    .0
    .unwrap();
}

/// What a stopped writer left.
#[derive(Debug, PartialEq, Eq)]
enum Left {
    Nothing,
    Reservation,
    /// The final file with its reservation.
    FinalFile,
    /// The index already has the message, and the schedule does not.
    IndexAhead,
    Message,
}

fn left(folder: &Path) -> Left {
    let schedule = fixture::stored(folder, SCHEDULE_FILE);
    let index = fixture::stored(folder, INDEX_FILE);
    let count = |list: &Value| list.as_array().unwrap().len();
    let reservations = count(&schedule["reservations"]);
    let entries = count(&index["entries"]);
    let published = files(&folder.join(PENDING_FOLDER)).len();
    let same_version = schedule["index_version"] == index["version"];
    match (reservations, published, entries, same_version) {
        (0, 0, 0, true) => Left::Nothing,
        (1, 0, 0, true) => Left::Reservation,
        (1, 1, 0, true) => Left::FinalFile,
        (1, 1, 1, false) => Left::IndexAhead,
        (0, 1, 1, true) => Left::Message,
        state => panic!("{state:?}"),
    }
}

#[test]
fn a_stop_at_each_flush_leaves_a_known_state() {
    let fixture = Fixture::new();
    let folder = fixture.root();
    let request = request(fixture::message("body"));
    fixture::write_programs(folder, STARTS);
    fs::write(
        folder.join(MESSAGE_FILE),
        json!(request.message).to_string(),
    )
    .unwrap();
    // Another process makes the copies, so the writer in each copy is not alive.
    let writer = Command::new(env::current_exe().unwrap())
        .args(["--exact", COPY_TEST])
        .env(COPY_VARIABLE, folder)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(writer.success());

    let states = [
        // The schedule with the reservation.
        Left::Nothing,
        Left::Reservation,
        // The temporary file and its final name.
        Left::Reservation,
        Left::FinalFile,
        // The index and then the schedule.
        Left::FinalFile,
        Left::IndexAhead,
        Left::IndexAhead,
        Left::Message,
    ];
    let copies = folder.join(COPIES_FOLDER);
    assert_eq!(files(&copies).len(), states.len());
    let timers = Timers::in_folders(folder.as_os_str()).unwrap();
    let settings = &fixture.settings;
    for (expected, flush) in states.into_iter().zip(1..) {
        let budget = &mut fixture::budget();
        let copy = copies.join(flush.to_string());
        let mailbox = fixture::open_at(&copy, settings, budget).unwrap();
        assert_eq!(left(&mailbox.folder), expected, "flush {flush}");

        let trace =
            mailbox::id_trace(&mailbox, request.message.id, &mut fixture::budget()).unwrap();
        let expected_trace = match expected {
            Left::Nothing => IdTrace::Absent,
            Left::Reservation | Left::FinalFile | Left::IndexAhead | Left::Message => {
                IdTrace::Present
            },
        };
        assert_eq!(trace, expected_trace, "flush {flush}");

        // The same message again finishes each state with one version of the records.
        let again = admission::admit(&mailbox, &request, start(), &timers, settings, budget);
        let known = match expected {
            Left::Nothing | Left::Reservation => matches!(again, Ok(Admitted::Stored { .. })),
            Left::IndexAhead => matches!(again, Err(AdmitRefusal::Inconsistent)),
            Left::FinalFile | Left::Message => {
                matches!(again, Ok(Admitted::AlreadyStored(StoredResult::Saved)))
            },
        };
        assert!(known, "flush {flush}, {expected:?}: {again:?}");
    }
}
