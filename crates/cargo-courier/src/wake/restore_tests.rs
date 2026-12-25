//! Scenarios of the restore of lost wakes.

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::constants::REPAIRS_FOLDER;
use super::constants::RESTORE_FILE;
use super::constants::SYSTEMD_RUN;
use super::constants::TIMER_SUFFIX;
use super::pass::PassRoute;
use super::pass_tests;
use super::pass_tests::Machine;
use super::repair_tests;
use super::repair_tests::Failed;
use super::restore::Checked;
use super::restore::Restore;
use super::restore::RestoreError;
use super::restore::WakeCheck;
use super::timer::ArmedWake;
use super::timer::WakeState;
use crate::budget::tests;
use crate::config::Settings;
use crate::mailbox::delivery_tests;
use crate::mailbox::delivery_tests::Scene;
use crate::mailbox::delivery_tests::ScriptedTransport;
use crate::mailbox::fixture;
use crate::transport::ReceiptCheck;

/// The number of mailboxes in one group of `restore`.
const GROUP: usize = 64;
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

impl Failed {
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

fn check<'a>(machine: &'a Machine, settings: &'a Settings) -> WakeCheck<'a> {
    WakeCheck {
        mailboxes: machine.fixture.root(),
        timers: &machine.timers,
        settings,
        now: delivery_tests::arrival(),
    }
}

/// Checks each mailbox of the machine.
fn restore(machine: &Machine, settings: &Settings) -> Result<(), RestoreError> {
    Restore {
        state_root: &repair_tests::state_root(machine),
        check:      check(machine, settings),
    }
    .run()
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
        fixture::forget_unit(
            machine.programs.path(),
            &format!("{}{TIMER_SUFFIX}", lost.unit),
        );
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
    let checked = failed.restore_during(|schedule| {
        schedule["deadlines"]["delivery"] = json!(earlier);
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
