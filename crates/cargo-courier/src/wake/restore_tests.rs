//! Scenarios of the restore of lost wakes.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;
use std::time::SystemTime;

use serde_json::Value;
use serde_json::json;

use super::constants::NO_START_LIMIT;
use super::constants::REPAIRS_FOLDER;
use super::constants::RESTART;
use super::constants::RESTART_FIRST;
use super::constants::RESTORE_AGAIN_PREFIX;
use super::constants::RESTORE_FAILURE_FILE;
use super::constants::RESTORE_FILE;
use super::constants::SERVICE_SUFFIX;
use super::constants::SHOW_COMMAND;
use super::constants::SYSTEMCTL;
use super::constants::SYSTEMD_RUN;
use super::constants::TIMER_SUFFIX;
use super::constants::USER_MANAGER;
use super::notifier::Notifier;
use super::pass::PassRoute;
use super::pass_tests;
use super::pass_tests::Machine;
use super::repair_tests;
use super::repair_tests::Failed;
use super::repair_tests::OTHER_MACHINE;
use super::restore;
use super::restore::Restore;
use super::restore::RestoreError;
use super::restore::Scope;
use super::restore_failure;
use super::timer;
use super::timer::ArmedWake;
use super::timer::WakeState;
use super::wake_check::Checked;
use super::wake_check::WakeCheck;
use crate::budget::Deadline;
use crate::budget::tests;
use crate::config::Settings;
use crate::identity::MailboxId;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::delivery_tests;
use crate::mailbox::delivery_tests::Scene;
use crate::mailbox::delivery_tests::ScriptedTransport;
use crate::mailbox::delivery_tests::WRITTEN;
use crate::mailbox::fixture;
use crate::message::Hold;
use crate::message::Timestamp;
use crate::routing::RoutingError;
use crate::transport::ReceiptCheck;

/// The number of mailboxes in one group of `restore`.
const GROUP: usize = 64;
/// The number of mailboxes whose timers cover their work.
const COVERED_MAILBOXES: usize = 200;
/// Seconds after the end of the quiet period. The repair interval is over, and the cleanup comes
/// later.
const LATE: u64 = 3_600;
/// The whole time of each budget while a mailbox has a held lock. The later times are for a machine
/// that starts no timer in the first one.
const LOCK_TIMEOUTS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(8),
];
const MAILBOXES: usize = 130;
/// The file with the position of `restore` at each start of a timer.
const POSITIONS_FILE: &str = "positions";

/// The change time and the content of each item in a folder. A folder has no content.
type Snapshot = BTreeMap<PathBuf, (SystemTime, Vec<u8>)>;

impl Failed {
    /// The mailbox after a pass at the end of the quiet period, with a recipient that has `hold`.
    /// The pass delivered an urgent message, so its wake is at the time of the cleanup. A pause
    /// keeps the routine message.
    fn with_cleanup_timer(hold: Hold) -> Self {
        let mut failed = Self::new();
        let Self { machine, scene, .. } = &mut failed;
        scene.recipient.hold = hold;
        scene.add_urgent("urgent", delivery_tests::arrival());
        let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed; 2]);
        machine.pass(scene, &transport, delivery_tests::due());
        assert_eq!(failed.armed_for(), Some(failed.cleanup_time()));
        failed
    }

    /// The time of the cleanup after `with_cleanup_timer`.
    fn cleanup_time(&self) -> Timestamp {
        delivery_tests::due().plus(self.scene.settings.receipts.keep)
    }

    /// The time of the stored wake.
    fn armed_for(&self) -> Option<Timestamp> {
        pass_tests::stored_wake(&self.scene).map(|wake| wake.armed_for)
    }

    /// Checks the mailbox at `now` as `restore` does, with the recipient that `facts` gives. The
    /// second value is the number of reads of the recipient.
    fn restore_with(
        &self,
        now: Timestamp,
        facts: impl Fn() -> Result<RecipientFacts, RoutingError>,
    ) -> (Checked, usize) {
        let reads = Cell::new(0);
        let checked = WakeCheck {
            now,
            read_facts: &|_, _, _| {
                reads.set(reads.get() + 1);
                facts()
            },
            ..check(&self.machine, &self.scene.settings)
        }
        .restore(&self.mailbox, &mut tests::ample())
        .unwrap();
        (checked, reads.get())
    }

    /// Checks the mailbox at `now` with the recipient of its scene.
    fn restore_at(&self, now: Timestamp) -> (Checked, usize) {
        self.restore_with(now, || Ok(self.scene.recipient.clone()))
    }

    /// Checks one mailbox as `restore` does.
    fn restore(&self) -> Checked {
        check(&self.machine, &self.scene.settings)
            .restore(&self.mailbox, &mut tests::ample())
            .unwrap()
    }

    /// Checks the mailbox as `restore` does, while another writer makes `change` after the first
    /// read of the schedule.
    fn restore_during(&self, change: impl FnOnce(&mut Value)) -> Checked {
        let file = fixture::schedule_file(&self.folder());
        let mut schedule = self.scene.schedule();
        change(&mut schedule);
        let changed = schedule.to_string();
        fixture::at_read_of(file.clone(), move || {
            fixture::at_read_of(file.clone(), move || fs::write(file, changed).unwrap());
        });
        self.restore()
    }
}

/// The name of a mailbox. The names have the order of the numbers.
fn name(number: usize) -> String { format!("staff-s{number:011}") }

/// The text of the position after the mailbox `number`.
fn position(number: usize) -> String { json!({ "after": name(number) }).to_string() }

fn position_file(machine: &Machine) -> PathBuf {
    repair_tests::state_root(machine).join(RESTORE_FILE)
}

/// A mailbox that has mail and no wake.
fn add_without_wake(machine: &Machine, number: usize) -> Scene {
    let scene = Scene::open_mailbox(machine.fixture.root(), &name(number));
    scene.add_new("body", delivery_tests::arrival());
    scene
}

pub(super) fn check<'a>(machine: &'a Machine, settings: &'a Settings) -> WakeCheck<'a> {
    WakeCheck {
        mailboxes: machine.fixture.root(),
        timers: &machine.timers,
        read_facts: &|_, _, _| Ok(delivery_tests::active_recipient()),
        settings,
        now: delivery_tests::arrival(),
        deadline: tests::ample().deadline,
    }
}

/// Checks each mailbox of the machine.
fn restore(machine: &Machine, settings: &Settings) -> Result<(), RestoreError> {
    restore_until(machine, settings, tests::ample().deadline)
}

/// Checks the mailboxes of the machine, but begins no check after `deadline`.
fn restore_until(
    machine: &Machine,
    settings: &Settings,
    deadline: Deadline,
) -> Result<(), RestoreError> {
    Restore {
        state_root: &repair_tests::state_root(machine),
        check:      WakeCheck {
            deadline,
            ..check(machine, settings)
        },
    }
    .run()
}

fn snapshot(folder: &Path) -> Snapshot {
    let mut items = Snapshot::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let content = if metadata.is_dir() {
            items.extend(snapshot(&path));
            Vec::new()
        } else {
            fs::read(&path).unwrap()
        };
        items.insert(path, (metadata.modified().unwrap(), content));
    }
    items
}

/// The calls of the service manager after a `restore` of `scope` that failed at `now`. The service
/// manager does not know the units with the name `unit` and a suffix of `absent`. The second value
/// is the repair interval.
fn calls_after_failure(
    scope: &Scope,
    now: Timestamp,
    unit: &str,
    absent: &[&str],
) -> (Vec<String>, Duration) {
    let machine = Machine::new();
    let mut settings = machine.mailbox().settings;
    repair_tests::set_machine(&mut settings, OTHER_MACHINE);
    let owner = settings.machines.this.clone().unwrap();
    for suffix in absent {
        fixture::forget_unit(machine.programs.path(), &format!("{unit}{suffix}"));
    }
    restore::restore_again(scope, &owner, &machine.timers, now, &settings).unwrap();
    (machine.calls(), settings.repair_interval)
}

/// Each form of a call of `restore`, with the name of its timer and its options.
fn scopes() -> [(Scope, String, String); 2] {
    let mailbox = name(1);
    let unit = format!("{RESTORE_AGAIN_PREFIX}{OTHER_MACHINE}");
    let one = Scope::One(MailboxId::try_from(mailbox.as_str()).unwrap());
    [
        (Scope::Each, unit.clone(), String::new()),
        (
            one,
            format!("{unit}-{mailbox}"),
            format!(" --mailbox {mailbox}"),
        ),
    ]
}

fn is_armed(scene: &Scene) -> bool {
    pass_tests::stored_wake(scene).is_some_and(|wake| {
        (wake.armed_for, wake.state) == (delivery_tests::due(), WakeState::Confirmed)
    })
}

#[test]
fn a_restore_arms_only_a_missing_wake() {
    let failed = Failed::new();
    let Failed { machine, scene, .. } = &failed;
    // The mailbox has mail and no wake at first.
    assert_eq!(failed.restore(), Checked::Armed);
    assert!(is_armed(scene));
    assert_eq!(failed.restore(), Checked::Verified);
    assert_eq!(pass_tests::starts(&machine.calls()), 1);

    // A process that stops before the start of its timer leaves the second state.
    for state in [WakeState::Confirmed, WakeState::Starting] {
        let lost = pass_tests::stored_wake(scene).unwrap();
        let mut schedule = scene.schedule();
        schedule["wake"]["state"] = json!(state);
        let file = fixture::schedule_file(&failed.folder());
        fs::write(file, schedule.to_string()).unwrap();
        fixture::forget_unit(machine.programs.path(), &lost.timer().unwrap());
        assert_eq!(failed.restore(), Checked::Armed, "{state:?}");
        assert!(is_armed(scene), "{state:?}");
        assert_ne!(pass_tests::stored_wake(scene).unwrap().unit, lost.unit);
    }
    assert_eq!(pass_tests::starts(&machine.calls()), 3);
}

#[test]
fn a_restore_uses_the_schedule_that_it_reads_under_the_lock() {
    let failed = Failed::new();
    let earlier = delivery_tests::arrival().plus(Duration::from_secs(1));
    // The quiet period of this mail ends at `earlier`.
    let start = Timestamp::try_from("2026-02-28T09:45:01Z").unwrap();
    let checked = failed.restore_during(|schedule| {
        schedule["batch_start"] = json!(start);
    });
    assert_eq!(checked, Checked::Armed);
    let wake = pass_tests::stored_wake(&failed.scene).unwrap();
    assert_eq!(
        (wake.armed_for, wake.state),
        (earlier, WakeState::Confirmed)
    );

    let other = ArmedWake {
        armed_for: earlier,
        unit:      "other".to_owned(),
        version:   7,
        state:     WakeState::Starting,
    };
    for (field, value, wake) in [
        ("wake", json!(other), Some(other)),
        ("deadlines", json!({}), None),
    ] {
        let failed = Failed::new();
        let checked = failed.restore_during(|schedule| {
            schedule[field] = value;
        });
        assert_eq!(checked, Checked::Verified, "{field}");
        assert_eq!(pass_tests::stored_wake(&failed.scene), wake, "{field}");
        assert_eq!(failed.machine.calls(), [""; 0], "{field}");
    }
}

#[test]
fn a_restore_of_130_mailboxes_has_three_groups_in_one_process() {
    let machine = Machine::new();
    // The first and the last mailbox of each group have no wake. The others have no schedule.
    let missing = [0, GROUP - 1, GROUP, 2 * GROUP - 1, 2 * GROUP, MAILBOXES - 1];
    let mut scenes = missing.map(|number| add_without_wake(&machine, number));
    let [first, ..] = &mut scenes;
    first.settings.wake.cleanup_entries = GROUP as u64;
    let root = machine.fixture.root();
    for number in 0..MAILBOXES {
        fs::create_dir_all(root.join(name(number))).unwrap();
    }
    let programs = machine.programs.path();
    let positions = programs.join(POSITIONS_FILE);
    fixture::write_programs(
        programs,
        &format!(
            "cat '{}' >> '{positions}' 2>/dev/null\necho >> '{positions}'",
            position_file(&machine).display(),
            positions = positions.display()
        ),
    );

    let settings = &scenes[0].settings;
    restore(&machine, settings).unwrap();
    for (scene, number) in scenes.iter().zip(missing) {
        assert!(is_armed(scene), "{number}");
    }
    let positions = fs::read_to_string(positions).unwrap();
    let (none, one, two) = (String::new(), position(GROUP - 1), position(2 * GROUP - 1));
    assert_eq!(
        positions.lines().collect::<Vec<_>>(),
        [&none, &none, &one, &one, &two, &two]
    );
    assert!(!position_file(&machine).exists());
    let without_schedule = fs::read_dir(root.join(name(1))).unwrap();
    assert_eq!(without_schedule.count(), 0);

    restore(&machine, settings).unwrap();
    assert_eq!(pass_tests::starts(&machine.calls()), missing.len());
}

#[test]
fn a_restore_continues_after_the_last_complete_group() {
    let machine = Machine::new();
    let mut scenes = [1, 2, 3].map(|number| add_without_wake(&machine, number));
    let [first, ..] = &mut scenes;
    first.settings.wake.cleanup_entries = 1;
    let [first, second, third] = &scenes;
    // The call before this one stopped after its first group.
    fs::create_dir(repair_tests::state_root(&machine)).unwrap();
    fs::write(position_file(&machine), position(1)).unwrap();
    restore(&machine, &first.settings).unwrap();
    assert_eq!([first, second, third].map(is_armed), [true; 3]);
    assert!(!position_file(&machine).exists());
    let mut calls = machine.calls();
    calls.retain(|call| call.starts_with(SYSTEMD_RUN));
    // The mailbox at the position is the last one.
    let order = [2, 3, 1].map(name);
    assert_eq!(calls.len(), order.len());
    for (call, name) in calls.iter().zip(order) {
        assert!(call.contains(&name), "{calls:?}");
    }
    restore(&machine, &first.settings).unwrap();
    assert_eq!(pass_tests::starts(&machine.calls()), scenes.len());
}

/// Leaves a position that the system does not read.
fn hide_position(state_root: &Path) {
    fs::create_dir(state_root).unwrap();
    let file = state_root.join(RESTORE_FILE);
    fs::write(&file, position(1)).unwrap();
    fixture::make_unreadable(&file);
}

/// Leaves no place for the position.
fn block_state_root(state_root: &Path) { fs::write(state_root, "").unwrap(); }

/// Restores two mailboxes in two groups after `spoil`, and requires `errors` of the position file.
fn restore_with_spoiled_position(spoil: fn(&Path), errors: usize) {
    let machine = Machine::new();
    let mut scenes = [1, 2].map(|number| add_without_wake(&machine, number));
    scenes[0].settings.wake.cleanup_entries = 1;
    spoil(&repair_tests::state_root(&machine));
    let result = restore(&machine, &scenes[0].settings);
    assert!(
        matches!(result, Err(RestoreError::Position(count)) if count == errors),
        "{result:?}"
    );
    assert_eq!(scenes.each_ref().map(is_armed), [true; 2]);
}

#[test]
fn a_restore_with_no_usable_position_checks_each_mailbox() {
    restore_with_spoiled_position(hide_position, 1);
    // One error at the read, and one at the store after the first group.
    restore_with_spoiled_position(block_state_root, 2);
}

#[test]
fn a_restore_with_an_absent_or_damaged_position_begins_at_the_first_mailbox() {
    for content in [None, Some("{"), Some(r#"{"after":"no mailbox"}"#)] {
        let machine = Machine::new();
        let mut scenes = [1, 2].map(|number| add_without_wake(&machine, number));
        scenes[0].settings.wake.cleanup_entries = 1;
        if let Some(content) = content {
            fs::create_dir(repair_tests::state_root(&machine)).unwrap();
            fs::write(position_file(&machine), content).unwrap();
        }
        restore(&machine, &scenes[0].settings).unwrap();
        assert_eq!(scenes.each_ref().map(is_armed), [true; 2], "{content:?}");
        assert!(!position_file(&machine).exists(), "{content:?}");
        let mut calls = machine.calls();
        calls.retain(|call| call.starts_with(SYSTEMD_RUN));
        assert!(calls[0].contains(&name(1)), "{content:?}: {calls:?}");
    }
}

#[test]
fn a_restore_continues_after_a_mailbox_that_cannot_be_read() {
    let machine = Machine::new();
    let scenes = [1, 2].map(|number| add_without_wake(&machine, number));
    let damaged = fixture::schedule_file(&machine.fixture.root().join(name(1)));
    fs::write(&damaged, "{}").unwrap();
    let result = restore(&machine, &scenes[0].settings);
    assert!(
        matches!(result, Err(RestoreError::Unverified(1))),
        "{result:?}"
    );
    assert!(is_armed(&scenes[1]));
    assert_eq!(fs::read_to_string(damaged).unwrap(), "{}");
}

#[test]
fn a_restore_continues_after_a_mailbox_with_a_held_lock() {
    let machine = Machine::new();
    let [mut first, second] = [1, 2].map(|number| add_without_wake(&machine, number));
    // The first start of a new script can be slow, so it is not in the short time.
    machine
        .timers
        .retire(&name(0), &tests::ample().deadline)
        .unwrap();
    let held = first.mailbox.lock(&tests::ample()).unwrap();
    // The first mailbox uses the whole time of its budget. With no budget of its own, the second
    // one gets no wake at any of the times.
    let result = LOCK_TIMEOUTS
        .into_iter()
        .map(|timeout| {
            first.settings.delivery.timeout = timeout;
            restore(&machine, &first.settings)
        })
        .find(|_| is_armed(&second));
    drop(held);
    assert!(
        matches!(result, Some(Err(RestoreError::Unverified(1)))),
        "{result:?}"
    );
    assert_eq!([&first, &second].map(is_armed), [false, true]);
}

/// Ends the time for the checks in the first of four mailboxes, with `group` mailboxes in a group.
fn restore_after_stop(group: u64) {
    let machine = Machine::new();
    let mut scenes = [1, 2, 3, 4].map(|number| add_without_wake(&machine, number));
    scenes[0].settings.wake.cleanup_entries = group;
    let [first, ..] = &scenes;
    let held = first.mailbox.lock(&tests::ample()).unwrap();
    // The time of one mailbox is longer than the time for all checks.
    let [time, ..] = LOCK_TIMEOUTS;
    assert!(first.settings.delivery.timeout > time);
    let result = restore_until(&machine, &first.settings, Deadline::after(time));
    drop(held);
    assert!(
        matches!(
            result,
            Err(RestoreError::Stopped {
                unchecked:  3,
                unverified: 1,
            })
        ),
        "{result:?}"
    );
    let stored = fs::read_to_string(position_file(&machine)).unwrap();
    assert_eq!(stored.trim_end(), position(1));

    restore(&machine, &first.settings).unwrap();
    assert_eq!(scenes.each_ref().map(is_armed), [true; 4]);
    assert!(!position_file(&machine).exists());
    let mut calls = machine.calls();
    calls.retain(|call| call.starts_with(SYSTEMD_RUN));
    assert!(calls[0].contains(&name(2)), "{calls:?}");
}

#[test]
fn a_restore_with_no_time_left_continues_there_at_its_next_call() {
    // The time ends at the end of a group, and inside a group.
    restore_after_stop(1);
    restore_after_stop(3);
}

#[test]
fn a_question_with_too_little_time_is_no_check() {
    let machine = Machine::new();
    let mut scenes = [1, 2].map(|number| add_without_wake(&machine, number));
    restore(&machine, &scenes[0].settings).unwrap();
    let script = "#!/bin/sh\nexec sleep 60\n";
    fs::write(machine.programs.path().join(SYSTEMCTL), script).unwrap();
    let [time, ..] = LOCK_TIMEOUTS;
    let settings = &mut scenes[0].settings;
    assert!(settings.delivery.timeout > time);
    let result = restore_until(&machine, settings, Deadline::after(time));
    assert!(
        matches!(
            result,
            Err(RestoreError::Stopped {
                unchecked:  2,
                unverified: 0,
            })
        ),
        "{result:?}"
    );
    assert!(!position_file(&machine).exists());

    // With the whole time of an attempt, the same question is an error of each mailbox.
    settings.delivery.timeout = time;
    let result = restore(&machine, settings);
    assert!(
        matches!(result, Err(RestoreError::Unverified(2))),
        "{result:?}"
    );
}

#[test]
fn a_restore_finds_no_work_in_a_mailbox_that_a_pass_emptied() {
    let failed = Failed::new();
    let Failed { machine, scene, .. } = &failed;
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    machine.pass(scene, &transport, delivery_tests::due());
    let wake = pass_tests::stored_wake(scene).unwrap();
    assert_eq!(
        wake.armed_for,
        delivery_tests::due().plus(scene.settings.receipts.keep)
    );
    // The cleanup needs no route.
    machine
        .pass_on(scene, PassRoute::Off, wake.armed_for)
        .unwrap();
    let calls = machine.calls();
    restore(machine, &scene.settings).unwrap();
    assert_eq!(machine.calls(), calls);
    let left: Vec<_> = fs::read_dir(failed.folder())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(left, [fixture::lock_file(&failed.folder())]);
    assert!(
        !repair_tests::state_root(machine)
            .join(REPAIRS_FOLDER)
            .exists()
    );
}

#[test]
fn a_restore_leaves_the_mail_of_a_pause_until_the_pause_ends() {
    let mut failed = Failed::with_cleanup_timer(Hold::Paused);
    let now = delivery_tests::after(LATE);
    let files = snapshot(failed.machine.fixture.root());
    let starts = pass_tests::starts(&failed.machine.calls());
    assert_eq!(failed.restore_at(now), (Checked::Verified, 1));
    assert_eq!(snapshot(failed.machine.fixture.root()), files);
    assert_eq!(pass_tests::starts(&failed.machine.calls()), starts);

    // No pass ran after the end of the pause.
    failed.scene.recipient.hold = Hold::Active;
    assert_eq!(failed.restore_at(now), (Checked::Armed, 1));
    assert_eq!(failed.armed_for(), Some(now));
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    failed.machine.pass(&failed.scene, &transport, now);
    assert_eq!((transport.count(), failed.scene.unclaimed()), (1, 0));
}

#[test]
fn a_restore_gives_urgent_mail_behind_a_late_timer_a_wake() {
    for hold in [Hold::Active, Hold::Paused] {
        let failed = Failed::with_cleanup_timer(hold);
        let now = delivery_tests::after(LATE);
        failed.scene.add_urgent("later", now);
        assert_eq!(failed.restore_at(now), (Checked::Armed, 1), "{hold:?}");
        assert_eq!(failed.armed_for(), Some(now), "{hold:?}");
    }
}

#[test]
fn a_restore_keeps_a_timer_inside_the_repair_interval() {
    // The interval begins at the time of the work, or now when that time is over.
    for (now, start) in [
        (delivery_tests::arrival(), delivery_tests::due()),
        (delivery_tests::after(LATE), delivery_tests::after(LATE)),
    ] {
        let failed = Failed::new();
        let latest = start.plus(failed.scene.settings.repair_interval);
        let store = |armed_for: Timestamp| {
            let mut schedule = failed.scene.schedule();
            schedule["wake"] = json!(ArmedWake {
                armed_for,
                unit: "late".to_owned(),
                version: 7,
                state: WakeState::Confirmed,
            });
            let file = fixture::schedule_file(&failed.folder());
            fs::write(file, schedule.to_string()).unwrap();
        };
        store(latest);
        assert_eq!(failed.restore_at(now), (Checked::Verified, 0), "{now}");
        assert_eq!(failed.armed_for(), Some(latest));
        store(latest.plus(Duration::from_secs(1)));
        assert_eq!(failed.restore_at(now), (Checked::Armed, 1), "{now}");
        assert_eq!(failed.armed_for(), Some(start));
    }
}

#[test]
fn a_restore_with_no_usable_facts_or_index_arms_a_wake_at_once() {
    // The pause keeps the mail, but the check cannot prove it.
    let now = delivery_tests::after(LATE);
    let failed = Failed::with_cleanup_timer(Hold::Paused);
    let checked = failed.restore_with(now, || Err(RoutingError::NoIndex));
    assert_eq!(checked, (Checked::Armed, 1));
    assert_eq!(failed.armed_for(), Some(now));

    let failed = Failed::with_cleanup_timer(Hold::Paused);
    failed.scene.make_index_older();
    assert_eq!(failed.restore_at(now), (Checked::Armed, 1));
    assert_eq!(failed.armed_for(), Some(now));
}

#[test]
fn a_restore_during_a_pause_arms_only_the_cleanup() {
    let failed = Failed::with_cleanup_timer(Hold::Paused);
    let now = delivery_tests::after(LATE);
    let lost = pass_tests::stored_wake(&failed.scene).unwrap();
    fixture::forget_unit(failed.machine.programs.path(), &lost.timer().unwrap());
    assert_eq!(failed.restore_at(now), (Checked::Armed, 1));
    assert_eq!(failed.armed_for(), Some(failed.cleanup_time()));
    let next = pass_tests::stored_wake(&failed.scene).unwrap();
    assert_ne!(next.unit, lost.unit);
    assert_eq!(failed.restore_at(now), (Checked::Verified, 1));

    // With no cleanup, a pass has no work.
    let mut failed = Failed::new();
    failed.scene.recipient.hold = Hold::Paused;
    assert_eq!(failed.restore_at(now), (Checked::Verified, 1));
    assert_eq!(failed.armed_for(), None);
    assert_eq!(failed.machine.calls(), [""; 0]);
}

#[test]
fn a_restore_gives_a_damaged_claim_a_pass_that_sends_its_notice() {
    let failed = Failed::new();
    let Failed { machine, scene, .. } = &failed;
    let transport = ScriptedTransport::with(&[WRITTEN], &[]);
    machine.pass(scene, &transport, delivery_tests::due());
    let delivery = scene.delivery();
    let lost = pass_tests::stored_wake(scene).unwrap();
    // The next check of the claim comes later than this.
    let now = delivery_tests::after(1);
    assert!(lost.armed_for > now);
    let [claims, _] = fixture::mail_folders(&failed.folder());
    let claim = fs::read_dir(claims).unwrap().next().unwrap().unwrap();
    fs::write(claim.path(), "{").unwrap();
    fixture::forget_unit(machine.programs.path(), &lost.timer().unwrap());

    let (checked, _) = failed.restore_at(now);
    assert_eq!(checked, Checked::Armed);
    assert_eq!(failed.armed_for(), Some(now));
    let transport = ScriptedTransport::new();
    machine.pass(scene, &transport, now);
    assert_eq!(transport.count(), 0);
    assert_eq!(
        scene.schedule()["notices"],
        json!([{
            "condition": { "kind": "uncertain", "delivery": delivery },
            "since": now,
            "state": "sent",
        }])
    );
    // The claim has no more work.
    let (checked, _) = failed.restore_at(now);
    assert_eq!(checked, Checked::Verified);
    assert_ne!(failed.armed_for(), Some(now));
}

#[test]
fn a_restore_covers_an_open_notice_beside_the_timer_of_the_cleanup() {
    // No hold keeps a notice back.
    for hold in [Hold::Active, Hold::Paused] {
        let failed = Failed::with_cleanup_timer(hold);
        let Failed { machine, scene, .. } = &failed;
        let now = delivery_tests::after(LATE);
        assert!(failed.cleanup_time() > now);
        scene.request_notice(now);
        let (checked, _) = failed.restore_at(now);
        assert_eq!((checked, failed.armed_for()), (Checked::Armed, Some(now)));

        machine.pass(scene, &ScriptedTransport::new(), now);
        assert_eq!(scene.schedule()["notices"][0]["state"], "sent");
        assert_eq!(pass_tests::alerts(machine).len(), 1);
    }
}

#[test]
fn an_open_alert_about_failed_restores_goes_one_time() {
    let machine = Machine::new();
    let settings = machine.mailbox().settings;
    let state_root = repair_tests::state_root(&machine);
    let notifier = Notifier {
        mailboxes:  machine.fixture.root(),
        timers:     &machine.timers,
        find_owner: &|_, _| Ok(pass_tests::owner()),
        settings:   &settings,
        now:        delivery_tests::arrival(),
    };
    // The second failure in sequence opens the alert.
    for alerts in [0, 1, 1] {
        restore_failure::record_failure(&state_root, "the reason", notifier.now, &settings)
            .unwrap();
        restore_failure::send_failure_alert(&state_root, &notifier).unwrap();
        let text = "The restore of the wakes failed again. Last error: the reason.";
        assert_eq!(pass_tests::alerts(&machine), vec![text; alerts]);
    }
}

#[test]
fn each_sequence_of_failed_restores_gives_one_alert_of_its_own() {
    let machine = Machine::new();
    let settings = machine.mailbox().settings;
    let state_root = repair_tests::state_root(&machine);
    let file = state_root.join(RESTORE_FAILURE_FILE);
    // A `restore` with no error ends the old sequence. The second failure opens the alert.
    let begin = |now: Timestamp| {
        restore_failure::end_failure(&state_root, &settings).unwrap();
        for _ in 0..2 {
            restore_failure::record_failure(&state_root, "the reason", now, &settings).unwrap();
        }
    };
    let send = |now: Timestamp, on_search: &dyn Fn()| {
        let notifier = Notifier {
            mailboxes: machine.fixture.root(),
            timers: &machine.timers,
            find_owner: &|_, _| {
                on_search();
                Ok(pass_tests::owner())
            },
            settings: &settings,
            now,
        };
        restore_failure::send_failure_alert(&state_root, &notifier).unwrap();
    };
    let failure = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
    let assert_state = |opened: Timestamp, alert: &str, alerts: usize| {
        let failure = failure();
        assert_eq!(
            (&failure["opened"], &failure["alert"]),
            (&json!(opened), &json!(alert))
        );
        assert_eq!(pass_tests::alerts(&machine).len(), alerts);
    };
    let [first, second, third] = [0, 10, 20].map(delivery_tests::after);
    begin(first);
    send(first, &|| ());
    assert_state(first, "sent", 1);

    // The process stopped before it stored that the alert was sent.
    let mut open = failure();
    open["alert"] = json!("open");
    fs::write(&file, open.to_string()).unwrap();
    send(second, &|| ());
    assert_state(first, "sent", 1);

    // A new sequence comes while the alert about the old one goes out.
    begin(second);
    send(second, &|| begin(third));
    assert_state(third, "open", 2);
    send(third, &|| ());
    assert_state(third, "sent", 3);
}

#[test]
fn a_restore_with_nothing_to_do_asks_one_time_for_each_group() {
    let machine = Machine::new();
    let mut scene = add_without_wake(&machine, 0);
    scene.settings.wake.cleanup_entries = GROUP as u64;
    restore(&machine, &scene.settings).unwrap();
    let root = machine.fixture.root();
    let mut schedule = scene.schedule();
    for number in 1..COVERED_MAILBOXES {
        schedule["wake"]["unit"] = json!(name(number));
        let folder = root.join(name(number));
        fs::create_dir(&folder).unwrap();
        fs::write(fixture::schedule_file(&folder), schedule.to_string()).unwrap();
    }

    let files = snapshot(root);
    let earlier_calls = machine.calls().len();
    restore(&machine, &scene.settings).unwrap();
    let calls = machine.calls().split_off(earlier_calls);
    assert_eq!(calls.len(), COVERED_MAILBOXES.div_ceil(GROUP), "{calls:?}");
    let question = format!("{SYSTEMCTL} {USER_MANAGER} {SHOW_COMMAND} ");
    assert!(
        calls.iter().all(|call| call.starts_with(&question)),
        "{calls:?}"
    );
    assert_eq!(snapshot(root), files);

    // A question with no answer proves nothing about its group.
    let program = machine.programs.path().join(SYSTEMCTL);
    fs::write(program, "#!/bin/sh\nexit 1\n").unwrap();
    let result = restore(&machine, &scene.settings);
    assert!(
        matches!(result, Err(RestoreError::Unverified(COVERED_MAILBOXES))),
        "{result:?}"
    );
}

#[test]
fn a_failed_restore_starts_one_timer_for_the_same_command() {
    let now = Timestamp::now();
    for (scope, unit, options) in scopes() {
        let (calls, repair_interval) =
            calls_after_failure(&scope, now, &unit, &[TIMER_SUFFIX, SERVICE_SUFFIX]);
        assert_eq!(pass_tests::starts(&calls), 1, "{calls:?}");
        let start = calls.last().unwrap();
        let calendar = timer::calendar(now.plus(repair_interval));
        for words in [
            format!(" --unit={unit} "),
            format!(" --on-calendar={calendar} "),
            format!(" {RESTART} "),
            format!(" {NO_START_LIMIT} "),
            format!(" {RESTART_FIRST}{} ", repair_interval.as_secs()),
        ] {
            assert!(start.contains(&words), "{words}: {start}");
        }
        let command = format!(" cargo-courier restore{options}");
        assert!(start.ends_with(&command), "{start}");
    }
}

#[test]
fn a_failed_restore_with_a_loaded_unit_starts_no_second_timer() {
    let now = Timestamp::now();
    for (scope, unit, _) in scopes() {
        // The timer waits, or the service runs this command after its timer is gone.
        for absent in [SERVICE_SUFFIX, TIMER_SUFFIX] {
            let (calls, _) = calls_after_failure(&scope, now, &unit, &[absent]);
            assert_eq!(pass_tests::starts(&calls), 0, "{absent}: {calls:?}");
        }
    }
}
