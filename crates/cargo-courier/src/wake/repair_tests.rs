//! Scenarios of the repair of a wake.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix;
use std::path::PathBuf;

use serde_json::json;

use super::constants::CALENDAR_MARGIN;
use super::constants::ERROR_TEXT_BYTES;
use super::constants::REPAIR_WAKE_PREFIX;
use super::constants::SERVICE_SUFFIX;
use super::constants::SYSTEMD_RUN;
use super::constants::TIMER_SUFFIX;
use super::pass::WakeVersion;
use super::pass_tests;
use super::pass_tests::Machine;
use super::repair::AlertState;
use super::repair::LastError;
use super::repair::Repair;
use super::repair::RepairError;
use super::repair::RepairRequest;
use super::repair::RequestFile;
use super::state_file::StateError;
use super::state_file::StoredState;
use super::timer;
use super::timer::TimerError;
use super::timer::Timers;
use super::timer::WakeRequest;
use super::timer::WakeState;
use crate::budget::tests;
use crate::config::Settings;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::mailbox::MailboxError;
use crate::mailbox::delivery_tests;
use crate::mailbox::delivery_tests::REFUSED;
use crate::mailbox::delivery_tests::Scene;
use crate::mailbox::delivery_tests::ScriptedTransport;
use crate::mailbox::durable::DurableError;
use crate::mailbox::fixture;
use crate::mailbox::fixture::FAILS;
use crate::mailbox::fixture::MAILBOX;
use crate::mailbox::fixture::STARTS;
use crate::mailbox::transfer_tests;
use crate::message::Hold;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::routing::RoutingError;

/// The version that the timer of the failed pass has. No schedule of these scenarios has a wake
/// with this version.
const FAILED: WakeVersion = WakeVersion::Known(1);
pub(super) const OTHER_MACHINE: &str = "laptop";
/// Two machines that can have the same mailbox.
pub(super) const OWNERS: [&str; 2] = [OTHER_MACHINE, "desktop"];
const STATE_FOLDER: &str = "state";

/// A mailbox with one routine message, whose pass failed on its machine.
pub(super) struct Failed {
    pub(super) machine: Machine,
    pub(super) scene:   Scene,
    owner:              MachineName,
    pub(super) mailbox: MailboxId,
    message:            StoredMessage,
}

impl Failed {
    pub(super) fn new() -> Self {
        let machine = Machine::new();
        let scene = machine.mailbox();
        Self {
            message: scene.add_new("body", delivery_tests::arrival()),
            owner: scene.settings.machines.this.clone().unwrap(),
            mailbox: id(MAILBOX),
            scene,
            machine,
        }
    }

    /// The same mailbox on the machine `owner`.
    fn on_machine(owner: &str) -> Self {
        let mut failed = Self::new();
        set_machine(&mut failed.scene.settings, owner);
        failed.owner = MachineName::try_from(owner).unwrap();
        failed
    }

    /// Runs `repair` after the pass `version` failed.
    fn repair(&self, version: WakeVersion, now: Timestamp) -> Result<(), RepairError> {
        self.with_repair(version, now, |repair| repair.run(self.timers()))
    }

    /// Runs the repair after a pass failed that no timer started.
    fn repair_after_pass(&self, now: Timestamp) -> Result<(), RepairError> {
        self.with_repair(WakeVersion::Unknown, now, |repair| {
            repair.run_after_pass(self.timers())
        })
    }

    /// Gives `work` the repair after the pass `version` failed.
    fn with_repair<T>(
        &self,
        version: WakeVersion,
        now: Timestamp,
        work: impl FnOnce(&Repair<'_>) -> T,
    ) -> T {
        work(&Repair {
            state_root: &state_root(&self.machine),
            mailboxes: self.machine.fixture.root(),
            owner: &self.owner,
            mailbox: &self.mailbox,
            version,
            read_facts: &|_, _, _| Ok(self.scene.recipient.clone()),
            // No agent has the alert duty, so an open alert stays open.
            find_owner: &|settings, _| Err(RoutingError::Unknown(settings.alert_duty.clone())),
            settings: &self.scene.settings,
            now,
        })
    }

    /// Runs `repair` at `now` with an owner that gets the alert. `on_search` runs during the
    /// search for the owner.
    fn repair_with_owner(&self, now: Timestamp, on_search: &dyn Fn()) {
        self.with_repair(FAILED, now, |repair| {
            Repair {
                find_owner: &|_, _| {
                    on_search();
                    Ok(pass_tests::owner())
                },
                ..*repair
            }
            .run(self.timers())
        })
        .unwrap();
    }

    fn timers(&self) -> Result<Timers, TimerError> {
        Timers::in_folders(self.machine.programs.path().as_os_str())
    }

    fn request_file(&self) -> RequestFile<'_> {
        RequestFile::new(&state_root(&self.machine), &self.owner, &self.mailbox)
    }

    /// The path of the repair request.
    fn request_path(&self) -> PathBuf { self.request_file().file.path() }

    fn request(&self) -> Option<RepairRequest> {
        let stored = self.request_file().read(&mut tests::ample()).unwrap();
        assert!(!matches!(stored, StoredState::Damaged(_)), "{stored:?}");
        match stored {
            StoredState::Present(request) => Some(request),
            _ => None,
        }
    }

    fn record_failure(&self, version: WakeVersion, text: &str, now: Timestamp) {
        self.request_file()
            .record_failure(version, text, now, &mut tests::ample())
            .unwrap();
    }

    fn store_request(&self, request: &RepairRequest) {
        fs::write(self.request_path(), json!(request).to_string()).unwrap();
    }

    /// Ends the request, as a pass with no failure does.
    fn end_request(&self) { self.request_file().end(&tests::ample()).unwrap(); }

    /// The first request of the mailbox, which `repair` made at `now`.
    fn open_request(&self, now: Timestamp) -> RepairRequest {
        RepairRequest {
            owner:   self.owner.clone(),
            mailbox: self.mailbox.clone(),
            version: FAILED,
            opened:  now,
            error:   LastError::NotReported,
            alert:   AlertState::Open,
        }
    }

    /// The unit that starts after the last failure of the wake `version`.
    fn failure_unit(&self, version: u64) -> String {
        let settings = &self.scene.settings;
        let request = WakeRequest::new(&self.mailbox, version, delivery_tests::due(), settings);
        timer::failure_unit(&request.unwrap()).unwrap()
    }

    /// The name of the repair wake of the mailbox at `at`, which the service manager does not know.
    fn absent_repair_wake(&self, at: Timestamp) -> String {
        let unit = format!("{REPAIR_WAKE_PREFIX}{}-{}-{at}", self.owner, self.mailbox);
        for suffix in [TIMER_SUFFIX, SERVICE_SUFFIX] {
            fixture::forget_unit(self.machine.programs.path(), &format!("{unit}{suffix}"));
        }
        unit
    }

    /// The folder of the mailbox.
    pub(super) fn folder(&self) -> PathBuf { self.machine.fixture.root().join(MAILBOX) }

    /// Each file of the messages and of the claims with its content.
    fn mail_files(&self) -> [BTreeMap<OsString, Vec<u8>>; 2] {
        fixture::mail_folders(&self.folder()).map(|folder| {
            fs::read_dir(folder)
                .unwrap()
                .map(|file| {
                    let file = file.unwrap();
                    (file.file_name(), fs::read(file.path()).unwrap())
                })
                .collect()
        })
    }
}

fn id(name: &str) -> MailboxId { MailboxId::try_from(name).unwrap() }

/// Gives this machine the alias `name`. It also holds the timers.
pub(super) fn set_machine(settings: &mut Settings, name: &str) {
    let machines = &mut settings.machines;
    machines.this = Some(MachineName::try_from(name).unwrap());
    name.clone_into(&mut machines.timer);
}

/// The state root of the scenarios. It is not a mailbox, so its place is no problem for `restore`.
pub(super) fn state_root(machine: &Machine) -> PathBuf { machine.fixture.root().join(STATE_FOLDER) }

#[test]
fn a_failed_pass_changes_only_the_version_and_the_error_of_its_request() {
    let failed = Failed::new();
    let now = delivery_tests::arrival();
    failed.record_failure(FAILED, "first", now);
    let first = RepairRequest {
        error: LastError::Reported("first".to_owned()),
        alert: AlertState::None,
        ..failed.open_request(now)
    };
    assert_eq!(failed.request().as_ref(), Some(&first));

    failed.repair(FAILED, delivery_tests::due()).unwrap();
    // The limit is inside a character, so the text ends before it.
    let long = format!("a{}", "é".repeat(ERROR_TEXT_BYTES));
    failed.record_failure(WakeVersion::Unknown, &long, delivery_tests::after(1));
    let second = RepairRequest {
        version: WakeVersion::Unknown,
        error: LastError::Reported(long[..ERROR_TEXT_BYTES - 1].to_owned()),
        alert: AlertState::Open,
        ..first
    };
    assert_eq!(failed.request(), Some(second));
}

#[test]
fn a_request_behind_a_link_does_not_change() {
    let failed = Failed::new();
    let now = delivery_tests::arrival();
    failed.record_failure(FAILED, "first", now);
    let path = failed.request_path();
    let folder = path.parent().unwrap();
    let outside = failed.machine.fixture.root().join("outside");
    fs::rename(folder, &outside).unwrap();
    unix::fs::symlink(&outside, folder).unwrap();
    let before = failed.request();
    assert!(before.is_some());

    let file = failed.request_file();
    let budget = &mut tests::ample();
    for result in [
        file.record_failure(WakeVersion::Unknown, "second", now, budget),
        file.end(budget),
    ] {
        assert!(
            matches!(
                &result,
                Err(StateError::Durable(DurableError::NoFolder(link))) if link == folder
            ),
            "{result:?}"
        );
    }
    assert_eq!(failed.request(), before);
}

#[test]
fn a_repair_opens_one_request_and_arms_one_wake() {
    let failed = Failed::new();
    let Failed { machine, scene, .. } = &failed;
    // The refused claim has a retry before the end of the repair interval.
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    machine.pass(scene, &transport, delivery_tests::due());
    let used = pass_tests::stored_wake(scene).unwrap();
    let files = failed.mail_files();
    assert!(files.iter().all(|files| files.len() == 1), "{files:?}");

    let earlier_calls = machine.calls().len();
    let now = used.armed_for;
    let version = WakeVersion::Known(used.version);
    failed.repair(version, now).unwrap();
    let request = RepairRequest {
        version,
        ..failed.open_request(now)
    };
    assert_eq!(failed.request(), Some(request));
    let wake = pass_tests::stored_wake(scene).unwrap();
    assert_eq!(
        (wake.armed_for, wake.state),
        (
            now.plus(scene.settings.repair_interval),
            WakeState::Confirmed
        )
    );
    assert_eq!(failed.mail_files(), files);
    let calls = machine.calls().split_off(earlier_calls);
    assert_eq!(pass_tests::starts(&calls), 1, "{calls:?}");
    assert_eq!(calls.last(), Some(&pass_tests::stop_of(&used)));
}

#[test]
fn a_second_repair_keeps_the_request_and_the_wake() {
    for alert in [AlertState::Open, AlertState::Sent] {
        let failed = Failed::new();
        failed.repair(FAILED, delivery_tests::due()).unwrap();
        let request = RepairRequest {
            alert,
            ..failed.open_request(delivery_tests::due())
        };
        failed.store_request(&request);
        let wake = pass_tests::stored_wake(&failed.scene);

        failed.repair(FAILED, delivery_tests::after(1)).unwrap();
        assert_eq!(failed.request(), Some(request));
        assert_eq!(pass_tests::stored_wake(&failed.scene), wake);
        assert_eq!(pass_tests::starts(&failed.machine.calls()), 1);

        failed.end_request();
        assert_eq!(failed.request(), None);
    }
}

#[test]
fn a_repair_wake_arms_the_wake_of_a_mailbox_with_work() {
    let now = delivery_tests::due();
    let repair_again = |failed: &Failed| failed.repair(WakeVersion::Unknown, now).unwrap();
    // The store of the request failed. The second repair finds the wake of the first one.
    let failed = Failed::new();
    for _ in 0..2 {
        repair_again(&failed);
        assert!(pass_tests::stored_wake(&failed.scene).is_some());
        assert_eq!(pass_tests::starts(&failed.machine.calls()), 1);
        assert_eq!(failed.request(), None);
    }

    let failed = Failed::new();
    transfer_tests::list(&failed.scene);
    repair_again(&failed);
    let transport = ScriptedTransport::new();
    failed.machine.pass(&failed.scene, &transport, now);
    assert_eq!(transport.count(), 0);
    assert!(failed.scene.body_file(failed.message.id).exists());

    // The pause keeps the only message, so a pass has no work.
    let mut failed = Failed::new();
    failed.scene.recipient.hold = Hold::Paused;
    repair_again(&failed);
    assert_eq!(pass_tests::stored_wake(&failed.scene), None);
    assert_eq!(failed.machine.calls(), [""; 0]);
    assert_eq!(failed.request(), None);

    let failed = Failed::new();
    // A pass that no timer started leaves this request.
    failed.record_failure(WakeVersion::Unknown, "error", now);
    repair_again(&failed);
    assert_eq!(failed.request().unwrap().alert, AlertState::None);
    assert!(pass_tests::stored_wake(&failed.scene).is_some());

    let failed = Failed::new();
    fixture::write_programs(failed.machine.programs.path(), FAILS);
    failed.repair(FAILED, now).unwrap_err();
    assert_eq!(pass_tests::stored_wake(&failed.scene), None);
    fixture::write_programs(failed.machine.programs.path(), STARTS);
    repair_again(&failed);
    assert!(pass_tests::stored_wake(&failed.scene).is_some());
    assert_eq!(failed.request(), Some(failed.open_request(now)));
}

#[test]
fn a_request_with_no_usable_content_does_not_stop_the_wake() {
    let now = delivery_tests::due();
    let damage = |failed: &Failed| fs::write(failed.request_path(), "{}").unwrap();
    let hide = |failed: &Failed| fixture::make_unreadable(&failed.request_path());
    for spoil in [damage as fn(&Failed), hide] {
        let failed = Failed::new();
        failed.record_failure(FAILED, "error", now);
        spoil(&failed);
        let result = failed.repair(WakeVersion::Unknown, now);
        assert!(
            matches!(result, Err(RepairError::Request(StateError::Record(_)))),
            "{result:?}"
        );
        let wake = pass_tests::stored_wake(&failed.scene).unwrap();
        assert_eq!(wake.state, WakeState::Confirmed);
        assert_eq!(pass_tests::starts(&failed.machine.calls()), 1);
    }

    // The service manager knows that the last start of this pass failed.
    let failed = Failed::new();
    failed.record_failure(FAILED, "error", now);
    damage(&failed);
    failed.repair(FAILED, now).unwrap();
    assert_eq!(failed.request(), Some(failed.open_request(now)));
}

#[test]
fn a_wake_that_cannot_be_armed_gives_one_repair_wake() {
    // This time is on the grid of the repair interval, and it is in the future for the service
    // manager.
    let grid_time = fixture::time("2100-01-01T00:00:00Z");
    for owner in OWNERS {
        let failed = Failed::on_machine(owner);
        let Failed {
            machine,
            scene,
            mailbox,
            ..
        } = &failed;
        let interval = scene.settings.repair_interval;
        let now = grid_time.plus(interval / 2);
        let at = grid_time.plus(interval);
        let version = scene.schedule()["version"].as_u64().unwrap();
        let absent = failed.failure_unit(version + 1);
        fixture::forget_unit(machine.programs.path(), &absent);
        let unit = failed.absent_repair_wake(at);
        let result = failed.repair(FAILED, now);
        assert!(
            matches!(
                &result,
                Err(RepairError::Wake(MailboxError::Wake(TimerError::NoFailureAction(unit))))
                    if *unit == absent
            ),
            "{result:?}"
        );
        assert_eq!(pass_tests::stored_wake(scene), None);
        assert_eq!(failed.request(), Some(failed.open_request(now)));
        let calls = machine.calls();
        assert_eq!(pass_tests::starts(&calls), 1, "{calls:?}");
        let start = calls.last().unwrap();
        assert!(start.contains(&format!(" --unit={unit} ")), "{start}");
        let calendar = timer::calendar(at);
        assert!(
            start.contains(&format!(" --on-calendar={calendar} ")),
            "{start}"
        );
        let command = format!(" cargo-courier repair --owner {owner} --mailbox {mailbox}");
        assert!(start.ends_with(&command), "{start}");

        fixture::write_programs(machine.programs.path(), FAILS);
        let result = failed.repair(FAILED, now);
        assert!(
            matches!(result, Err(RepairError::NoRepairWake { .. })),
            "{result:?}"
        );
    }
}

#[test]
fn the_second_failed_check_opens_the_alert() {
    let failed = Failed::new();
    // The first time is on the grid of the repair interval.
    let first = delivery_tests::due();
    let interval = failed.scene.settings.repair_interval;
    let [second, third] = [1, 2].map(|count| first.plus(interval * count));
    let programs = failed.machine.programs.path();
    let units = [second, third].map(|at| failed.absent_repair_wake(at));
    failed.record_failure(WakeVersion::Unknown, "error", first);
    // Without a readable schedule, each check fails.
    fs::write(fixture::schedule_file(&failed.folder()), "{}").unwrap();
    let assert_state = |result: Result<(), RepairError>, alert: AlertState, units: &[String]| {
        assert!(matches!(result, Err(RepairError::Wake(_))), "{result:?}");
        assert_eq!(failed.request().unwrap().alert, alert);
        let mut calls = failed.machine.calls();
        calls.retain(|call| call.starts_with(SYSTEMD_RUN));
        assert_eq!(calls.len(), units.len(), "{calls:?}");
        for (call, unit) in calls.iter().zip(units) {
            assert!(call.contains(&format!(" --unit={unit} ")), "{call}");
        }
    };
    let result = failed.repair_after_pass(first);
    assert_state(result, AlertState::None, &units[..1]);

    // A second `wake` in the same interval fails while the timer waits.
    fixture::remember_unit(programs, &format!("{}{TIMER_SUFFIX}", units[0]));
    let result = failed.repair_after_pass(first.plus(interval / 3));
    assert_state(result, AlertState::None, &units[..1]);

    // Its service runs after its timer is gone.
    failed.absent_repair_wake(second);
    fixture::remember_unit(programs, &format!("{}{SERVICE_SUFFIX}", units[0]));
    let result = failed.repair_after_pass(first.plus(interval * 2 / 3));
    assert_state(result, AlertState::None, &units[..1]);
    // The clock of this service is a little early.
    let early = first.plus(interval.saturating_sub(CALENDAR_MARGIN / 2));
    let result = failed.repair(WakeVersion::Unknown, early);
    assert_state(result, AlertState::Open, &units);
}

#[test]
fn an_open_request_gives_one_alert() {
    for (error, cause) in [(None, "not reported"), (Some("the reason"), "the reason")] {
        let failed = Failed::new();
        let now = delivery_tests::due();
        if let Some(error) = error {
            failed.record_failure(FAILED, error, now);
        }
        // Nobody has the alert duty at first, so the alert waits for the next `repair`.
        failed.repair(FAILED, now).unwrap();
        assert_eq!(failed.request().unwrap().alert, AlertState::Open);
        for seconds in [1, 2] {
            failed.repair_with_owner(delivery_tests::after(seconds), &|| ());
            assert_eq!(failed.request().unwrap().alert, AlertState::Sent);
            assert_eq!(
                pass_tests::alerts(&failed.machine),
                [format!(
                    "The wake of mailbox {MAILBOX} failed 4 times. A repair request is open. Last \
                     error: {cause}."
                )]
            );
        }
    }
}

#[test]
fn each_repair_request_gives_one_alert_of_its_own() {
    let failed = Failed::new();
    let [first, second, third, fourth] = [0, 10, 20, 30].map(delivery_tests::after);
    let assert_state = |request: RepairRequest, alerts: usize| {
        assert_eq!(failed.request(), Some(request));
        assert_eq!(pass_tests::alerts(&failed.machine).len(), alerts);
    };
    let sent = |opened: Timestamp| RepairRequest {
        alert: AlertState::Sent,
        ..failed.open_request(opened)
    };
    failed.repair_with_owner(first, &|| ());
    assert_state(sent(first), 1);

    // The process stopped before it stored that the alert was sent.
    failed.store_request(&failed.open_request(first));
    failed.repair_with_owner(second, &|| ());
    assert_state(sent(first), 1);

    failed.end_request();
    failed.repair_with_owner(second, &|| ());
    assert_state(sent(second), 2);

    // A new request comes while the alert about the old one goes out.
    failed.end_request();
    failed.repair_with_owner(third, &|| {
        failed.end_request();
        failed.store_request(&failed.open_request(fourth));
    });
    assert_state(failed.open_request(fourth), 3);
    failed.repair_with_owner(fourth, &|| ());
    assert_state(sent(fourth), 4);
}

#[test]
fn a_mailbox_of_another_machine_keeps_its_request() {
    let failed = Failed {
        owner: MachineName::try_from(OTHER_MACHINE).unwrap(),
        ..Failed::new()
    };
    let now = delivery_tests::due();
    let result = failed.repair(FAILED, now);
    assert!(
        matches!(result, Err(RepairError::Timer(TimerError::RemoteNotBuilt))),
        "{result:?}"
    );
    assert_eq!(failed.request(), Some(failed.open_request(now)));
    assert_eq!(pass_tests::stored_wake(&failed.scene), None);
    assert_eq!(failed.machine.calls(), [""; 0]);
}

#[test]
fn a_mailbox_with_a_newer_index_gets_a_wake_whose_pass_repairs_it() {
    let failed = Failed::new();
    let Failed { machine, scene, .. } = &failed;
    let file = fixture::schedule_file(&failed.folder());
    let schedule = fs::read(&file).unwrap();
    let old_version = scene.schedule()["index_version"].clone();
    let later = scene.add_new("later", delivery_tests::arrival());
    // A writer that stops between its two files leaves the new index with the old schedule.
    fs::write(&file, schedule).unwrap();

    failed.repair(FAILED, delivery_tests::due()).unwrap();
    let wake = pass_tests::stored_wake(scene).unwrap();
    assert_eq!(scene.schedule()["index_version"], old_version);
    machine.pass(scene, &ScriptedTransport::new(), wake.armed_for);
    assert_ne!(scene.schedule()["index_version"], old_version);
    for message in [&failed.message, &later] {
        assert!(scene.body_file(message.id).exists());
    }
}
