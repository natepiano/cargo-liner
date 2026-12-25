//! Scenarios of one pass of a mailbox with a scripted transport.

use std::cell::Cell;
use std::fs;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use tempfile::TempDir;

use super::constants::RESERVATION_WAIT;
use super::constants::STOP_COMMAND;
use super::constants::SYSTEMCTL;
use super::constants::TIMER_SUFFIX;
use super::constants::USER_MANAGER;
use super::pass::Pass;
use super::pass::PassError;
use super::pass::PassRoute;
use super::timer::ArmedWake;
use super::timer::TimerError;
use super::timer::Timers;
use crate::budget::Budget;
use crate::budget::tests;
use crate::identity::Priority;
use crate::mailbox::MailboxError;
use crate::mailbox::arming;
use crate::mailbox::delivery::IndexBuild;
use crate::mailbox::delivery::ReadRecipient;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::delivery_tests;
use crate::mailbox::delivery_tests::BuildPlace;
use crate::mailbox::delivery_tests::IndexFit;
use crate::mailbox::delivery_tests::Proof;
use crate::mailbox::delivery_tests::QUIET;
use crate::mailbox::delivery_tests::REFUSED;
use crate::mailbox::delivery_tests::Scene;
use crate::mailbox::delivery_tests::ScriptedTransport;
use crate::mailbox::delivery_tests::StaffIndex;
use crate::mailbox::delivery_tests::WriterState;
use crate::mailbox::fixture;
use crate::mailbox::fixture::FAILS;
use crate::mailbox::fixture::Fixture;
use crate::mailbox::fixture::STARTS;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::routing::RoutingError;
use crate::transport::ReceiptCheck;

const SECOND_MAILBOX: &str = "staff-s0a1b2c3d4e6";
/// A `systemd-run` can wait while this file is in its folder.
const WAIT_FILE: &str = "wait";

/// The state folder and the service manager of some mailboxes.
struct Machine {
    fixture:  Fixture,
    programs: TempDir,
    timers:   Timers,
}

impl Machine {
    fn new() -> Self { Self::with_systemd_run(STARTS) }

    /// A machine whose `systemd-run` ends with the lines `end`.
    fn with_systemd_run(end: &str) -> Self {
        let (timers, programs) = fixture::scripted(end);
        Self {
            fixture: Fixture::new(),
            timers,
            programs,
        }
    }

    fn mailbox(&self) -> Scene { Scene::open(self.fixture.root()) }

    fn second_mailbox(&self) -> Scene { Scene::open_mailbox(self.fixture.root(), SECOND_MAILBOX) }

    fn pass(&self, scene: &Scene, transport: &ScriptedTransport<'_>, now: Timestamp) {
        self.pass_on(scene, PassRoute::On(transport), now).unwrap();
    }

    fn pass_on(
        &self,
        scene: &Scene,
        route: PassRoute<'_>,
        now: Timestamp,
    ) -> Result<(), PassError> {
        let read_recipient = |_: IndexBuild, _: &mut Budget| Ok(scene.recipient.clone());
        self.pass_for(scene, route, &read_recipient, None, now)
    }

    /// Runs a pass of the timer `used_unit` with a recipient that can change.
    fn pass_for(
        &self,
        scene: &Scene,
        route: PassRoute<'_>,
        read_recipient: &ReadRecipient<'_>,
        used_unit: Option<&str>,
        now: Timestamp,
    ) -> Result<(), PassError> {
        let start = read_recipient(IndexBuild::Allowed, &mut tests::ample())?;
        Pass {
            root: self.fixture.root(),
            mailbox: &scene.mailbox,
            route,
            read_recipient,
            slots: &scene.slots,
            timers: &self.timers,
            used_unit,
            settings: &scene.settings,
            now,
        }
        .run(&start)
    }

    fn calls(&self) -> Vec<String> { fixture::calls(self.programs.path()) }
}

fn stored_wake(scene: &Scene) -> Option<ArmedWake> {
    serde_json::from_value(scene.schedule()["wake"].clone()).unwrap()
}

/// The time of the stored wake.
fn wake(scene: &Scene) -> Option<Timestamp> { stored_wake(scene).map(|wake| wake.armed_for) }

/// The call that stops the timer of the stored wake.
fn stop_call(scene: &Scene) -> String {
    let unit = stored_wake(scene).unwrap().unit;
    format!("{SYSTEMCTL} {USER_MANAGER} {STOP_COMMAND} {unit}{TIMER_SUFFIX}")
}

fn confirms(checks: usize) -> ScriptedTransport<'static> {
    ScriptedTransport::with(&[], &vec![ReceiptCheck::Confirmed; checks])
}

#[test]
fn a_batch_has_a_limit_and_the_rest_waits_one_more_quiet_period() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    for number in 0..=scene.settings.batch.messages {
        scene.add_new(&number.to_string(), delivery_tests::arrival());
    }
    let transport = confirms(2);
    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
    assert_eq!(wake(&scene), Some(delivery_tests::due().plus(QUIET)));

    machine.pass(&scene, &transport, delivery_tests::due().plus(QUIET));
    assert_eq!((transport.count(), scene.unclaimed()), (2, 0));
    // The receipts have an end, but a pass does no cleanup.
    assert!(!scene.schedule()["deadlines"]["cleanup"].is_null());
    assert_eq!(wake(&scene), None);
}

#[test]
fn a_batch_has_a_limit_of_its_size() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    let body = "a".repeat(4 * 1_024);
    for _ in 0..8 {
        scene.add_new(&body, delivery_tests::arrival());
    }
    let transport = confirms(1);
    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
}

#[test]
fn mail_with_no_quiet_period_goes_alone_and_the_rest_at_once() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    scene.recipient.quiet = QuietPeriod::None;
    for body in ["first", "second"] {
        scene.add_new(body, delivery_tests::arrival());
    }
    let transport = confirms(1);
    machine.pass(&scene, &transport, delivery_tests::arrival());
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
    assert_eq!(wake(&scene), Some(delivery_tests::arrival()));
}

#[test]
fn a_prompt_moves_only_the_batch_of_its_mailbox() {
    let machine = Machine::new();
    let (scene, second) = (machine.mailbox(), machine.second_mailbox());
    scene.add_new("body", delivery_tests::arrival());
    second.add_new("body", delivery_tests::arrival());
    let prompt = delivery_tests::arrival().plus(Duration::from_mins(12));
    scene.record_prompt(prompt);

    let transport = confirms(2);
    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!(transport.count(), 0);
    assert_eq!(wake(&scene), Some(prompt.plus(QUIET)));
    machine.pass(&second, &transport, delivery_tests::due());
    assert_eq!((transport.count(), wake(&second)), (1, None));
    machine.pass(&scene, &transport, prompt.plus(QUIET));
    assert_eq!((transport.count(), wake(&scene)), (2, None));
}

#[test]
fn each_urgent_message_goes_alone_and_at_once() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("routine", delivery_tests::arrival());
    for body in ["first", "second"] {
        scene.add_urgent(body, delivery_tests::arrival());
    }
    let transport = confirms(2);
    machine.pass(&scene, &transport, delivery_tests::arrival());
    assert_eq!((transport.count(), scene.unclaimed()), (2, 1));
    assert_eq!(wake(&scene), Some(delivery_tests::due()));
}

#[test]
fn a_pause_keeps_routine_mail_and_starts_no_pass_for_it() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    scene.add_new("routine", delivery_tests::arrival());
    scene.add_urgent("urgent", delivery_tests::arrival());
    scene.recipient.hold = Hold::Paused;
    let transport = ScriptedTransport::with(
        &[],
        &[
            ReceiptCheck::NotFound,
            ReceiptCheck::Confirmed,
            ReceiptCheck::Confirmed,
        ],
    );
    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
    assert_eq!(wake(&scene), Some(delivery_tests::after(30)));
    machine.pass(&scene, &transport, delivery_tests::after(30));
    assert_eq!((transport.count(), wake(&scene)), (1, None));

    scene.recipient.hold = Hold::Active;
    machine.pass(&scene, &transport, delivery_tests::after(60));
    assert_eq!((transport.count(), scene.unclaimed()), (2, 0));
    assert_eq!(wake(&scene), None);
}

#[test]
fn a_paused_retry_hides_no_urgent_one_and_needs_no_wake() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    let transport = ScriptedTransport::with(
        &[REFUSED, REFUSED],
        &[ReceiptCheck::Confirmed, ReceiptCheck::Confirmed],
    );
    scene.add_new("routine", delivery_tests::arrival());
    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!(wake(&scene), Some(delivery_tests::after(30)));

    scene.recipient.hold = Hold::Paused;
    scene.add_urgent("urgent", delivery_tests::after(1));
    machine.pass(&scene, &transport, delivery_tests::after(1));
    // The wake of the paused retry is stored already, and it comes before the urgent retry.
    let stored = Some(delivery_tests::after(30));
    assert_eq!((transport.count(), wake(&scene)), (2, stored));
    machine.pass(&scene, &transport, delivery_tests::after(30));
    let urgent = Some(delivery_tests::after(31));
    assert_eq!((transport.count(), wake(&scene)), (2, urgent));
    machine.pass(&scene, &transport, delivery_tests::after(31));
    assert_eq!((transport.count(), wake(&scene)), (3, None));

    scene.recipient.hold = Hold::Active;
    machine.pass(&scene, &transport, delivery_tests::after(40));
    assert_eq!((transport.count(), wake(&scene)), (4, None));
}

#[test]
fn a_refused_retry_waits_for_the_repair_interval() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    machine.pass(&scene, &transport, delivery_tests::due());

    let refuses = ScriptedTransport {
        proof: Proof::Refused,
        ..ScriptedTransport::new()
    };
    let next = delivery_tests::after(30).plus(scene.settings.repair_interval);
    machine.pass(&scene, &refuses, delivery_tests::after(30));
    assert_eq!((refuses.count(), wake(&scene)), (0, Some(next)));
    let calls = machine.calls();
    machine.pass(&scene, &refuses, delivery_tests::after(31));
    assert_eq!(wake(&scene), Some(next));
    assert_eq!(machine.calls(), calls);
}

#[test]
fn an_early_pass_moves_nothing() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    let transport = ScriptedTransport::new();
    let early = delivery_tests::arrival().plus(QUIET.saturating_sub(Duration::from_secs(7)));
    machine.pass(&scene, &transport, early);
    assert_eq!(
        (transport.count(), wake(&scene)),
        (0, Some(delivery_tests::due()))
    );
}

#[test]
fn mail_that_comes_during_the_pass_of_its_wake_has_a_new_wake() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    let due = delivery_tests::due();
    let mut urgent = fixture::message("urgent");
    urgent.priority = Priority::Urgent;
    scene.admit(
        &fixture::message("routine"),
        &machine.timers,
        delivery_tests::arrival(),
    );
    assert_eq!(wake(&scene), Some(due));

    let admit = || {
        scene.admit(&urgent, &machine.timers, due);
        // The stored wake is the one that this pass uses, so the writer starts no timer.
        assert_eq!(machine.calls().len(), 1);
    };
    let transport = ScriptedTransport {
        on_write: &admit,
        ..confirms(1)
    };
    machine.pass(&scene, &transport, due);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
    assert_eq!(wake(&scene), Some(due));
    assert_eq!(machine.calls().len(), 2);

    let transport = confirms(1);
    machine.pass(&scene, &transport, due);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 0));
    assert_eq!(wake(&scene), None);
}

#[test]
fn a_free_slot_wakes_the_mailbox_that_waits() {
    let machine = Machine::new();
    let (scene, second) = (machine.mailbox(), machine.second_mailbox());
    scene.add_new("body", delivery_tests::arrival());
    second.add_new("body", delivery_tests::arrival());
    let slots = scene.take_slots();
    let transport = confirms(2);
    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!(transport.count(), 0);
    let next = delivery_tests::due().plus(scene.settings.repair_interval);
    assert_eq!(wake(&scene), Some(next));

    drop(slots);
    machine.pass(&second, &transport, delivery_tests::after(10));
    assert_eq!((transport.count(), wake(&second)), (1, None));
    assert_eq!(wake(&scene), Some(delivery_tests::after(10)));
    machine.pass(&scene, &transport, delivery_tests::after(10));
    assert_eq!((transport.count(), wake(&scene)), (2, None));
}

#[test]
fn a_mailbox_that_gets_a_slot_later_wakes_the_next_one() {
    let machine = Machine::new();
    let (scene, second) = (machine.mailbox(), machine.second_mailbox());
    let slots = scene.take_slots();
    let transport = confirms(2);
    for waiting in [&scene, &second] {
        waiting.add_new("body", delivery_tests::arrival());
        machine.pass(waiting, &transport, delivery_tests::due());
    }
    assert_eq!(transport.count(), 0);

    drop(slots);
    machine.pass(&scene, &transport, delivery_tests::after(10));
    assert_eq!((transport.count(), wake(&scene)), (1, None));
    assert_eq!(wake(&second), Some(delivery_tests::after(10)));
}

#[test]
fn a_pass_that_gets_no_slot_wakes_no_other_mailbox() {
    let machine = Machine::new();
    let (scene, second) = (machine.mailbox(), machine.second_mailbox());
    let _slots = scene.take_slots();
    let transport = ScriptedTransport::new();
    scene.add_new("body", delivery_tests::arrival());
    machine.pass(&scene, &transport, delivery_tests::due());
    let stored = stored_wake(&scene).unwrap();

    second.add_new("body", delivery_tests::arrival());
    machine.pass(&second, &transport, delivery_tests::after(10));
    assert_eq!(transport.count(), 0);
    assert_eq!(stored_wake(&scene), Some(stored));
}

#[test]
fn a_pass_that_fails_with_a_slot_wakes_the_next_mailbox() {
    let machine = Machine::new();
    let (scene, second) = (machine.mailbox(), machine.second_mailbox());
    scene.add_new("body", delivery_tests::arrival());
    let message = second.add_new("body", delivery_tests::arrival());
    let slots = scene.take_slots();
    let transport = ScriptedTransport::new();
    machine.pass(&scene, &transport, delivery_tests::due());

    drop(slots);
    fixture::make_unreadable(&second.body_file(message.id));
    let result = machine.pass_on(
        &second,
        PassRoute::On(&transport),
        delivery_tests::after(10),
    );
    assert!(matches!(result, Err(PassError::Delivery(_))), "{result:?}");
    assert_eq!(transport.count(), 0);
    assert_eq!(wake(&scene), Some(delivery_tests::after(10)));
}

#[test]
fn a_pass_stops_a_timer_that_has_no_use() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    let now = delivery_tests::arrival();
    let transport = ScriptedTransport::new();
    scene.add_new("routine", now);
    machine.pass(&scene, &transport, now);
    let stop = stop_call(&scene);
    scene.recipient.hold = Hold::Paused;
    machine.pass(&scene, &transport, now);
    assert_eq!(wake(&scene), None);
    assert_eq!(machine.calls().last(), Some(&stop));

    scene.recipient.hold = Hold::Active;
    machine.pass(&scene, &transport, now);
    let stop = stop_call(&scene);
    scene.add_urgent("urgent", now);
    machine.pass(&scene, &transport, now);
    // The next receipt check comes before the routine mail.
    assert_eq!(
        wake(&scene),
        Some(now.plus(scene.settings.receipts.check_offsets[1]))
    );
    assert_eq!(machine.calls().last(), Some(&stop));
}

#[test]
fn a_used_wake_does_not_replace_the_wake_that_its_pass_kept() {
    let waits = format!("while [ -e \"${{0%/*}}/{WAIT_FILE}\" ]; do sleep 0.01; done");
    let machine = Machine::with_systemd_run(&waits);
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    let _slots = scene.take_slots();
    let transport = ScriptedTransport::new();
    machine.pass(&scene, &transport, delivery_tests::due());
    let kept = stored_wake(&scene).unwrap();
    let stop = stop_call(&scene);

    let earlier_calls = machine.calls().len();
    let wait_file = machine.programs.path().join(WAIT_FILE);
    fs::write(&wait_file, "").unwrap();
    let now = delivery_tests::after(10);
    thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let budget = &mut tests::ample();
            arming::wake_again(
                &scene.mailbox,
                now,
                &machine.timers,
                &scene.settings,
                budget,
            )
        });
        while machine.calls().len() == earlier_calls {
            assert!(!writer.is_finished());
            thread::sleep(Duration::from_millis(1));
        }
        // The new timer fires before its writer stores it. Its pass finds no slot.
        machine.pass(&scene, &transport, now);
        fs::remove_file(&wait_file).unwrap();
        writer.join().unwrap().unwrap();
    });
    let stored = stored_wake(&scene).unwrap();
    assert_eq!((stored.armed_for, stored.unit), (kept.armed_for, kept.unit));
    // The writer started one timer and stopped the same one.
    let calls = machine.calls().split_off(earlier_calls);
    assert_eq!(calls.len(), 2);
    assert!(!calls.contains(&stop), "{calls:?}");
}

#[test]
fn a_resume_during_the_pass_keeps_its_wake() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    let now = delivery_tests::arrival();
    scene.add_new("routine", now);
    scene.add_urgent("urgent", now);
    let hold = Mutex::new(Hold::Paused);
    let read_recipient = |_: IndexBuild, _: &mut Budget| {
        Ok(RecipientFacts {
            hold: *hold.lock().unwrap(),
            ..scene.recipient.clone()
        })
    };
    let resume = || {
        *hold.lock().unwrap() = Hold::Active;
        machine.pass(&scene, &ScriptedTransport::new(), now);
    };
    let transport = ScriptedTransport {
        on_write: &resume,
        ..confirms(1)
    };
    machine
        .pass_for(
            &scene,
            PassRoute::On(&transport),
            &read_recipient,
            None,
            now,
        )
        .unwrap();
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
    // The pass of the resume also waited for the end of the submission.
    let next = now.plus(scene.settings.delivery.timeout);
    assert_eq!(wake(&scene), Some(next));
    assert_eq!(machine.calls().len(), 1);
}

#[test]
fn a_recipient_that_cannot_be_read_at_the_end_keeps_the_stored_wake() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    let now = delivery_tests::arrival();
    let transport = ScriptedTransport::new();
    scene.add_new("routine", now);
    machine.pass(&scene, &transport, now);
    let due = Some(delivery_tests::due());
    assert_eq!(wake(&scene), due);

    scene.recipient.hold = Hold::Paused;
    let reads = Cell::new(0);
    let read_recipient = |_: IndexBuild, budget: &mut Budget| {
        reads.set(reads.get() + 1);
        if reads.get() == 1 {
            Ok(scene.recipient.clone())
        } else {
            // This read uses all bytes of its budget.
            budget.reads.debit(u64::MAX);
            Err(RoutingError::NoIndex)
        }
    };
    let result = machine.pass_for(
        &scene,
        PassRoute::On(&transport),
        &read_recipient,
        None,
        now,
    );
    assert!(matches!(result, Err(PassError::Recipient(_))), "{result:?}");
    assert_eq!(wake(&scene), due);
    assert_eq!(machine.calls().len(), 1);
}

#[test]
fn a_stale_index_at_the_end_starts_no_build_under_the_lock() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    let now = delivery_tests::arrival();
    let transport = confirms(1);
    scene.add_new("routine", now);
    machine.pass(&scene, &transport, now);
    let due = Some(delivery_tests::due());
    assert_eq!(wake(&scene), due);

    scene.recipient.hold = Hold::Paused;
    let index = StaffIndex::new(&scene, IndexFit::AlwaysStale);
    let result = machine.pass_for(
        &scene,
        PassRoute::On(&transport),
        &|index_build, _| index.read(index_build),
        None,
        now,
    );
    // The start of the pass has one build, and the read before the lock has one.
    assert_eq!(index.take_builds(), [BuildPlace::Free; 2]);
    assert!(matches!(result, Err(PassError::Recipient(_))), "{result:?}");
    assert_eq!(wake(&scene), due);

    scene.add_urgent("urgent", now);
    machine.pass(&scene, &transport, now);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
}

#[test]
fn urgent_mail_goes_in_the_pass_after_a_stale_index() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    let now = delivery_tests::arrival();
    scene.add_urgent("urgent", now);
    let index = StaffIndex::new(&scene, IndexFit::Fits);
    let change = || index.change(IndexFit::Stale);
    let transport = ScriptedTransport {
        on_prove: &change,
        ..confirms(1)
    };
    let pass = |transport: &ScriptedTransport<'_>| {
        machine
            .pass_for(
                &scene,
                PassRoute::On(transport),
                &|index_build, _| index.read(index_build),
                None,
                now,
            )
            .unwrap();
    };
    pass(&transport);
    assert_eq!(index.take_builds(), [BuildPlace::Free]);
    assert_eq!((transport.count(), scene.unclaimed()), (0, 1));
    // The next pass comes at once, and not after the repair interval.
    assert_eq!(wake(&scene), Some(now));

    let transport = confirms(1);
    pass(&transport);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 0));
    assert_eq!(index.take_builds(), []);
}

#[test]
fn a_pass_before_the_time_of_its_timer_starts_a_new_one() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    let now = delivery_tests::arrival();
    let transport = ScriptedTransport::new();
    let read_recipient = |_: IndexBuild, _: &mut Budget| Ok(scene.recipient.clone());
    let pass = |used_unit: Option<&str>| {
        machine
            .pass_for(
                &scene,
                PassRoute::On(&transport),
                &read_recipient,
                used_unit,
                now,
            )
            .unwrap();
    };
    scene.add_new("body", now);
    pass(None);
    let used = stored_wake(&scene).unwrap();
    pass(Some("another"));
    assert_eq!(stored_wake(&scene).unwrap().unit, used.unit);
    assert_eq!(machine.calls().len(), 1);

    pass(Some(&used.unit));
    let stored = stored_wake(&scene).unwrap();
    assert_eq!(stored.armed_for, used.armed_for);
    assert_ne!(stored.unit, used.unit);
    assert_eq!(machine.calls().len(), 2);
}

#[test]
fn a_timer_that_does_not_start_is_a_failure_of_the_pass() {
    let machine = Machine::new();
    fixture::write_programs(machine.programs.path(), FAILS);
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    let transport = ScriptedTransport::new();
    let result = machine.pass_on(&scene, PassRoute::On(&transport), delivery_tests::arrival());
    assert!(
        matches!(
            result,
            Err(PassError::Mailbox(MailboxError::Wake(
                TimerError::Refused { .. }
            )))
        ),
        "{result:?}"
    );
    assert_eq!((scene.unclaimed(), wake(&scene)), (1, None));
}

#[test]
fn an_index_older_than_the_schedule_stops_the_pass() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    scene.make_index_older();
    let before = scene.schedule();
    let transport = ScriptedTransport::new();
    let result = machine.pass_on(&scene, PassRoute::On(&transport), delivery_tests::due());
    assert!(
        matches!(
            result,
            Err(PassError::Mailbox(MailboxError::Inconsistent { .. }))
        ),
        "{result:?}"
    );
    assert_eq!(scene.schedule(), before);
    assert_eq!(transport.count(), 0);
    assert_eq!(machine.calls(), [""; 0]);
}

#[test]
fn a_route_that_is_off_keeps_the_mail() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    machine
        .pass_on(&scene, PassRoute::Off, delivery_tests::due())
        .unwrap();
    assert_eq!(scene.unclaimed(), 1);
    let next = delivery_tests::due().plus(scene.settings.repair_interval);
    assert_eq!(wake(&scene), Some(next));
}

#[test]
fn a_notice_alone_starts_no_pass() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.request_notice(delivery_tests::arrival());
    machine.pass(&scene, &ScriptedTransport::new(), delivery_tests::due());
    assert_eq!(wake(&scene), None);
    assert_eq!(machine.calls(), [""; 0]);
}

#[test]
fn a_pass_with_no_processor_time_leaves_the_rest_for_a_pass_at_once() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    scene.settings.wake.cpu_time = Duration::ZERO;
    for body in ["first", "second"] {
        scene.add_urgent(body, delivery_tests::arrival());
    }
    let transport = confirms(2);
    machine.pass(&scene, &transport, delivery_tests::arrival());
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
    assert_eq!(wake(&scene), Some(delivery_tests::arrival()));
}

#[test]
fn a_pass_with_no_processor_time_and_no_progress_waits() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    scene.settings.wake.cpu_time = Duration::ZERO;
    scene.add_new("routine", delivery_tests::arrival());
    let urgent = scene.add_urgent("urgent", delivery_tests::arrival());
    fixture::make_unreadable(&scene.body_file(urgent.id));
    let transport = ScriptedTransport::new();
    let result = machine.pass_on(&scene, PassRoute::On(&transport), delivery_tests::due());
    assert!(matches!(result, Err(PassError::Delivery(_))), "{result:?}");
    assert_eq!(transport.count(), 0);
    let next = delivery_tests::due().plus(scene.settings.repair_interval);
    assert_eq!(wake(&scene), Some(next));
}

#[test]
fn a_failure_does_not_stop_the_other_work() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("routine", delivery_tests::arrival());
    let urgent = scene.add_urgent("urgent", delivery_tests::arrival());
    fixture::make_unreadable(&scene.body_file(urgent.id));
    let transport = confirms(1);
    let result = machine.pass_on(&scene, PassRoute::On(&transport), delivery_tests::due());
    assert!(matches!(result, Err(PassError::Delivery(_))), "{result:?}");
    assert_eq!(transport.count(), 1);
    let next = delivery_tests::due().plus(scene.settings.repair_interval);
    assert_eq!(wake(&scene), Some(next));
}

#[test]
fn a_message_that_is_lost_does_not_stop_later_mail() {
    for priority in [Priority::Routine, Priority::Urgent] {
        // The file of the first message is absent, and then it is damaged.
        for content in [None, Some("{}")] {
            let machine = Machine::new();
            let scene = machine.mailbox();
            let [lost, _] = ["lost", "later"].map(|body| match priority {
                Priority::Routine => scene.add_new(body, delivery_tests::arrival()),
                Priority::Urgent => scene.add_urgent(body, delivery_tests::arrival()),
            });
            let file = scene.body_file(lost.id);
            fs::remove_file(&file).unwrap();
            if let Some(content) = content {
                fs::write(&file, content).unwrap();
            }
            let transport = confirms(1);
            // The later message can wait for one more quiet period. The last pass has no work.
            for periods in 0..3 {
                let now = delivery_tests::due().plus(QUIET * periods);
                machine.pass(&scene, &transport, now);
            }
            let submitted = transport.submitted.lock().unwrap().clone();
            assert_eq!(submitted.len(), 1);
            assert!(submitted[0].text.contains("later"));
            assert!(!submitted[0].text.contains("lost"));
            scene.assert_failed_alone(lost.id);
            assert_eq!(file.exists(), content.is_some());
            assert_eq!(wake(&scene), None);
        }
    }
}

/// Adds three routine messages. The file of the second one is absent.
fn add_with_a_lost_one(scene: &Scene) -> StoredMessage {
    let [_, lost, _] =
        ["early", "lost", "later"].map(|body| scene.add_new(body, delivery_tests::arrival()));
    fs::remove_file(scene.body_file(lost.id)).unwrap();
    lost
}

#[test]
fn a_lost_message_leaves_its_batch() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    let lost = add_with_a_lost_one(&scene);
    let transport = confirms(2);
    for periods in 0..3 {
        let now = delivery_tests::due().plus(QUIET * periods);
        machine.pass(&scene, &transport, now);
    }
    scene.assert_failed_alone(lost.id);
    let submitted = transport.submitted.lock().unwrap().clone();
    for (body, count) in [("early", 1), ("lost", 0), ("later", 1)] {
        let texts = submitted.iter().filter(|one| one.text.contains(body));
        assert_eq!(texts.count(), count, "{body}");
    }
    assert_eq!((scene.unclaimed(), wake(&scene)), (0, None));
}

#[test]
fn a_lost_message_uses_no_attempt_of_its_batch() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    add_with_a_lost_one(&scene);
    let attempts = scene.settings.delivery.retry_delays.len() + 1;
    let transport = ScriptedTransport::with(&vec![REFUSED; attempts + 1], &[]);
    // One pass can go to the lost message, and the last pass has no work.
    for periods in 0..8 {
        let now = delivery_tests::due().plus(QUIET * periods);
        machine.pass(&scene, &transport, now);
    }
    assert_eq!(transport.count(), attempts);
    assert_eq!(wake(&scene), None);
}

#[test]
fn a_message_that_is_lost_before_a_retry_leaves_its_claim() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    let [_, lost] = ["early", "lost"].map(|body| scene.add_new(body, delivery_tests::arrival()));
    let transport = ScriptedTransport::with(&[REFUSED], &[ReceiptCheck::Confirmed]);
    machine.pass(&scene, &transport, delivery_tests::due());
    fs::remove_file(scene.body_file(lost.id)).unwrap();
    for periods in 0..3 {
        let now = delivery_tests::after(30).plus(QUIET * periods);
        machine.pass(&scene, &transport, now);
    }
    scene.assert_failed_alone(lost.id);
    let submitted = transport.submitted.lock().unwrap().clone();
    assert_eq!(submitted.len(), 2);
    assert!(submitted[1].text.contains("early"));
    assert!(!submitted[1].text.contains("lost"));
    assert_eq!(scene.schedule()["counts"]["receipts"]["entries"], 2);
    assert_eq!((scene.unclaimed(), wake(&scene)), (0, None));
}

#[test]
fn a_claim_that_another_process_completes_during_the_pass_is_no_failure() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("routine", delivery_tests::arrival());
    let first = ScriptedTransport::with(&[], &[ReceiptCheck::NotFound]);
    machine.pass(&scene, &first, delivery_tests::due());
    let delivery = scene.delivery();
    let now = delivery_tests::after(30);
    scene.add_urgent("urgent", now);

    let other = confirms(1);
    let complete = || {
        scene.check(&other, delivery, now).unwrap();
    };
    let transport = ScriptedTransport {
        on_write: &complete,
        ..confirms(1)
    };
    machine.pass(&scene, &transport, now);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 0));
    assert_eq!(wake(&scene), None);
}

#[test]
fn a_reservation_gives_its_writer_a_little_time() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.reserve_urgent(WriterState::Running, delivery_tests::arrival());
    machine.pass(&scene, &ScriptedTransport::new(), delivery_tests::arrival());
    assert_eq!(
        wake(&scene),
        Some(delivery_tests::arrival().plus(RESERVATION_WAIT))
    );
}

#[test]
fn a_repair_above_the_limit_continues_in_a_pass_at_once() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    let limit = scene.settings.wake.cleanup_entries;
    scene.settings.wake.cleanup_entries = 0;
    scene.reserve_urgent(WriterState::Stopped, delivery_tests::arrival());
    let transport = ScriptedTransport::new();
    machine.pass(&scene, &transport, delivery_tests::arrival());
    assert_eq!(wake(&scene), Some(delivery_tests::arrival()));

    scene.settings.wake.cleanup_entries = limit;
    machine.pass(&scene, &transport, delivery_tests::arrival());
    assert_eq!(wake(&scene), None);
}
