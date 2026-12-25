//! Scenarios of the way of a message into a mailbox.

use std::array;
use std::env;
use std::fs;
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

use super::Mailbox;
use super::admission;
use super::admission::AdmitRefusal;
use super::admission::AdmitRequest;
use super::admission::Admitted;
use super::admission::Reserved;
use super::admission::StoreProgress;
use super::constants::INDEX_FILE;
use super::constants::PENDING_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::constants::TEMPORARY_FOLDER;
use super::delivery_tests;
use super::delivery_tests::QUIET;
use super::fixture;
use super::fixture::FAILS;
use super::fixture::Fixture;
use super::fixture::FlushMode;
use super::fixture::STARTS;
use super::index::Index;
use super::result::StoredResult;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::Writer;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Hold;
use crate::message::Protection;
use crate::message::QuietPeriod;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome::HandoffWait;
use crate::process::Pid;
use crate::process::ProcessStart;
use crate::wake::timer::ArmedWake;
use crate::wake::timer::TimerError;
use crate::wake::timer::Timers;

const MESSAGE_FILE: &str = "message.json";
const COPIES_FOLDER: &str = "copies";
const COPY_VARIABLE: &str = "COURIER_TEST_COPY_FOLDER";
const COPY_TEST: &str = "mailbox::admission_tests::copy_an_admission_for_the_other_test";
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
        self.admit_within(fixture::WAIT, request, now)
    }

    fn admit_within(
        &self,
        time: Duration,
        request: &AdmitRequest,
        now: Timestamp,
    ) -> Result<Admitted, AdmitRefusal> {
        let budget = &mut Budget {
            deadline: Deadline::after(time),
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
        self.mailbox.read(&lock, budget).unwrap()
    }

    /// Changes the stored schedule as another writer does.
    fn change(&self, change: impl FnOnce(&mut Schedule)) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        let (mut schedule, _) = self.mailbox.read(&lock, budget).unwrap();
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
    assert_eq!(file, [format!("{id}.json")]);
    assert_eq!(scene.files(TEMPORARY_FOLDER), [""; 0]);
    let folder = scene.mailbox.folder.join(PENDING_FOLDER);
    assert_eq!(fixture::stored(&folder, &file[0]), json!(request.message));
    let bytes = fs::metadata(folder.join(&file[0])).unwrap().len();
    let routine = schedule.counts.routine;
    assert_eq!((routine.messages, routine.bytes), (1, bytes));

    let unit = "cargo-courier-wake-staff-s0a1b2c3d4e5-2";
    assert_eq!(
        scene.calls(),
        [format!(
            "systemd-run --user --collect --unit={unit} --on-active=0.001000s \
             --timer-property=AccuracySec=1ms cargo-courier wake --mailbox staff-s0a1b2c3d4e5 \
             --version 2"
        )]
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
            json!([{ "condition": { "kind": "full" }, "state": "open" }])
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

#[test]
fn a_timer_program_that_does_not_end_leaves_time_for_the_withdrawal() {
    let scene = Scene::with_systemd_run("exec sleep 5");
    let refusal = scene
        .admit_within(
            Duration::from_millis(1_200),
            &batched(fixture::message("body")),
            start(),
        )
        .unwrap_err();
    assert!(
        matches!(refusal, AdmitRefusal::WakeFailed(TimerError::Deadline(_))),
        "{refusal}"
    );
    scene.assert_empty();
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
    assert!(calls[1].starts_with("systemd-run "), "{calls:?}");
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
fn only_an_earlier_deadline_starts_another_timer() {
    let scene = Scene::new();
    let quiet = Duration::from_mins(15);
    // The calendar time is in the future for the service manager.
    let start = Timestamp::now();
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
    assert_eq!(calls.len(), 1, "{calls:?}");
    let at = start.plus(quiet).to_string();
    let (day, time) = at.trim_end_matches('Z').split_once('T').unwrap();
    assert!(
        calls[0].contains(&format!(" --on-calendar={day} {time} UTC ")),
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
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(
        calls[1].contains(&format!("--unit={} ", wake.unit)),
        "{calls:?}"
    );
    assert_eq!(calls[2], format!("systemctl --user stop {old}.timer"));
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
            writer: Writer {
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
    let scene = Scene::new();
    let request = batched(fixture::message("body"));
    scene.stop_a_writer(request.message.id, QUIET);
    let now = start().plus(Duration::from_mins(20));
    assert_eq!(
        scene.admit(&request, now).unwrap(),
        Admitted::Stored {
            due:  now.plus(QUIET),
            wait: HandoffWait::Batch,
        }
    );
}

#[test]
fn a_message_outside_its_time_is_refused() {
    let scene = Scene::new();
    let settings = &scene.fixture.settings;
    let second = Duration::from_secs(1);
    let old = request(fixture::message("body"));
    let late = old.message.sent_at.plus(settings.receipts.keep + second);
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
fn a_full_receipt_page_refuses_its_message() {
    let mut scene = Scene::new();
    scene.fixture.settings.receipts.pages = 1;
    scene.fixture.settings.receipts.page_entries = 1;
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
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls[1].contains(&format!("--unit={} ", wake.unit)),
        "{calls:?}"
    );
    assert!(!calls[0].contains(&wake.unit), "{calls:?}");
}

#[test]
fn a_writer_keeps_the_later_wake_of_a_pass() {
    let scene = Scene::new();
    // The wake of the writer started a pass, which found the reservation.
    let of_pass = |version| ArmedWake {
        armed_for: start().plus(Duration::from_secs(1)),
        unit: "pass".to_owned(),
        version,
    };
    let mut stored = None;
    let unused = store_after(&scene, &urgent("body"), |schedule| {
        schedule.wake = Some(of_pass(schedule.version + 1));
        stored.clone_from(&schedule.wake);
    })
    .unwrap()
    .unwrap();
    assert_eq!(scene.state().0.wake, stored);
    let calls = scene.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls[0].contains(&format!("--unit={} ", unused.unit)),
        "{calls:?}"
    );
}

#[test]
fn a_wake_stays_while_a_reservation_needs_its_pass() {
    let scene = Scene::new();
    let pending = scene.mailbox.folder.join(PENDING_FOLDER);
    let first = request(fixture::message("first"));
    let published = pending.join(format!("{}.json", first.message.id));
    fs::write(&published, "{}").unwrap();
    let refusal = scene.admit(&first, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Unsettled), "{refusal}");
    assert_eq!(scene.state().0.reservations.len(), 1);
    assert_eq!(scene.calls().len(), 1);

    // With no final file the reservation goes away, and its wake with it.
    fs::remove_dir_all(&pending).unwrap();
    let refusal = scene
        .admit(&request(fixture::message("second")), start())
        .unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Storage(_)), "{refusal}");
    assert_eq!(scene.state().0.reservations.len(), 1);
    let calls = scene.calls();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[2].starts_with("systemctl --user stop "), "{calls:?}");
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
    let scene = scene_that_changes("mkdir tmp/schedule.json.$PPID.tmp");
    let request = request(fixture::message("body"));
    let refusal = scene.admit(&request, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Unsettled), "{refusal}");
    assert_eq!(scene.files(PENDING_FOLDER).len(), 1);
    // The wake of the message stays, because its pass completes the message.
    assert_eq!(scene.calls().len(), 1);
}

#[test]
fn a_stop_before_the_publication_gives_the_first_refusal() {
    let scene = scene_that_changes("rm index.json");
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
    let pending = scene.mailbox.folder.join(PENDING_FOLDER);
    fs::write(pending.join(format!("{id}.json")), "{}").unwrap();
    let refusal = scene.admit(&request, start()).unwrap_err();
    assert!(matches!(refusal, AdmitRefusal::Unsettled), "{refusal}");
    assert_eq!(scene.state().0.reservations.len(), 1);
}

/// One admission with each flush of the program. It prints the time of an admission on this
/// machine.
#[test]
#[ignore = "it waits for the disk, which can be busy"]
fn an_admission_with_real_flushes() {
    let scene = Scene::of(Fixture::on_disk(), STARTS);
    let request = request(fixture::message("body"));
    let before = Instant::now();
    let (result, flushes) =
        fixture::with_flushes(FlushMode::Real, || scene.admit(&request, start()));
    println!("one admission: {:?}", before.elapsed());
    result.unwrap();
    assert_eq!(flushes, 10);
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
        // The repeat record.
        Left::Nothing,
        Left::Nothing,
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
