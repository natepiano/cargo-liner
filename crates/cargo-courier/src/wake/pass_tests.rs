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
use super::constants::SYSTEMD_RUN;
use super::constants::TIMER_SUFFIX;
use super::constants::USER_MANAGER;
use super::notifier::Notifier;
use super::notifier::Receiver;
use super::pass::Pass;
use super::pass::PassError;
use super::pass::PassRoute;
use super::timer::ArmedWake;
use super::timer::TimerError;
use super::timer::Timers;
use super::timer::WakeState;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::tests;
use crate::config::Settings;
use crate::constants::STAFF_MAILBOX_PREFIX;
use crate::identity::Checksum;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::identity::StaffId;
use crate::mailbox::MailboxError;
use crate::mailbox::arming;
use crate::mailbox::delivery::Delivered;
use crate::mailbox::delivery::DeliveryError;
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
use crate::mailbox::delivery_tests::WRITTEN;
use crate::mailbox::delivery_tests::WriterState;
use crate::mailbox::fixture;
use crate::mailbox::fixture::FAILS;
use crate::mailbox::fixture::Fixture;
use crate::mailbox::fixture::FlushMode;
use crate::mailbox::fixture::MAILBOX;
use crate::mailbox::fixture::SECOND_MAILBOX;
use crate::mailbox::fixture::STARTS;
use crate::mailbox::schedule::DeliveryNoticeState;
use crate::mailbox::schedule::StoredSchedule;
use crate::message::BoundRecipient;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::ReplyAddress;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::routing::IndexBuild;
use crate::routing::MailService;
use crate::routing::RoutingError;
use crate::send::constants::DIRECT_FAILURES_FOLDER;
use crate::send::constants::MACHINE_FAILURES_FOLDER;
use crate::send::failure_alert::AlertTime;
use crate::send::failure_alert::ConditionChange;
use crate::send::failure_alert::FailureAlerts;
use crate::send::failure_alert::Listing;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::SessionRecords;
use crate::transport::SubmitResult;

/// The folders with the marks of the alerts about failed deliveries.
const MARK_FOLDERS: [&str; 2] = [DIRECT_FAILURES_FOLDER, MACHINE_FAILURES_FOLDER];
/// The staff member that gets the alerts.
const OWNER: &str = "s0a1b2c3d4e7";
/// A `systemd-run` of `waits_once` waits while this file is in its folder.
const HELD_FILE: &str = "held";
/// The next `systemd-run` of `waits_once` changes the name of this file to `HELD_FILE`.
const HOLD_FILE: &str = "hold";
/// Pays for the records of a small mailbox, but not for a delivery.
const FEW_BYTES: u64 = 65_536;

/// The state folder and the service manager of some mailboxes.
pub(crate) struct Machine {
    pub(crate) fixture:  Fixture,
    pub(crate) programs: TempDir,
    pub(super) timers:   Timers,
}

impl Machine {
    pub(crate) fn new() -> Self { Self::with_systemd_run(STARTS) }

    /// A machine whose `systemd-run` ends with the lines `end`.
    fn with_systemd_run(end: &str) -> Self {
        let (timers, programs) = fixture::scripted(end);
        Self {
            fixture: Fixture::new(),
            timers,
            programs,
        }
    }

    pub(super) fn mailbox(&self) -> Scene { Scene::open(self.fixture.root()) }

    fn second_mailbox(&self) -> Scene { Scene::open_mailbox(self.fixture.root(), SECOND_MAILBOX) }

    pub(crate) fn pass(&self, scene: &Scene, transport: &ScriptedTransport<'_>, now: Timestamp) {
        self.pass_on(scene, PassRoute::On(transport), now).unwrap();
    }

    pub(super) fn pass_on(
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
        let find_owner = |_: &Settings, _: &mut Budget| Ok(owner());
        // The senders of the scenarios are on another machine.
        let find_sender =
            |_: &ReplyAddress, _: &Settings, _: &mut Budget| Err(RoutingError::NoIndex);
        Pass {
            root: self.fixture.root(),
            mailbox: &scene.mailbox,
            route,
            find_route: &|family, _| Err(RouteError::Off(family)),
            read_recipient,
            find_owner: &find_owner,
            find_sender: &find_sender,
            failure_alerts: &self.failure_alerts(&scene.settings, now),
            slots: &scene.slots,
            timers: &self.timers,
            used_unit,
            settings: &scene.settings,
            now,
        }
        .run(&start)
    }

    /// The alerts about failed deliveries, with `owner` as the owner and with an empty staff
    /// record. The marks are in the folder of the mailboxes.
    pub(super) fn failure_alerts<'a>(
        &'a self,
        settings: &'a Settings,
        now: Timestamp,
    ) -> FailureAlerts<'a> {
        FailureAlerts {
            state_root: self.fixture.root().to_owned(),
            store: Box::new(move |text, budget| {
                let notifier = Notifier {
                    mailboxes: self.fixture.root(),
                    timers: &self.timers,
                    find_owner: &|_, _| Ok(owner()),
                    settings,
                    now,
                };
                notifier.alert_owner(MessageId::new(), text, budget)
            }),
            find_listing: Box::new(|_, _| Ok(Listing::Unlisted)),
            alert_time: AlertTime::Each,
            settings,
        }
    }

    pub(super) fn calls(&self) -> Vec<String> { fixture::calls(self.programs.path()) }
}

/// The agent that gets the alerts. Its mailbox is in the folder of the other mailboxes.
pub(super) fn owner() -> Receiver {
    let staff_id = StaffId::try_from(OWNER).unwrap();
    Receiver {
        address:      Address::Staff(staff_id.clone()),
        mail_service: MailService::Courier,
        bound:        BoundRecipient::Staff { staff_id },
        quiet:        QuietPeriod::None,
        hold:         Hold::Active,
    }
}

/// The number of marks in each folder of `MARK_FOLDERS`, which can be absent.
fn marks(machine: &Machine) -> [usize; 2] {
    MARK_FOLDERS
        .map(|folder| fs::read_dir(machine.fixture.root().join(folder)).map_or(0, Iterator::count))
}

/// The messages in the mailbox `name`, which can be absent.
pub(super) fn messages(machine: &Machine, name: &str) -> Vec<StoredMessage> {
    let [_, pending] = fixture::mail_folders(&machine.fixture.root().join(name));
    if !pending.exists() {
        return Vec::new();
    }
    fs::read_dir(pending)
        .unwrap()
        .map(|file| serde_json::from_slice(&fs::read(file.unwrap().path()).unwrap()).unwrap())
        .collect()
}

/// The text of each alert in the mailbox of the owner.
pub(crate) fn alerts(machine: &Machine) -> Vec<String> {
    messages(machine, &format!("{STAFF_MAILBOX_PREFIX}{OWNER}"))
        .into_iter()
        .map(|message| message.body)
        .collect()
}

pub(super) fn stored_wake(scene: &Scene) -> Option<ArmedWake> {
    serde_json::from_value(scene.schedule()["wake"].clone()).unwrap()
}

/// The time of the stored wake.
fn wake(scene: &Scene) -> Option<Timestamp> { stored_wake(scene).map(|wake| wake.armed_for) }

/// The time of the cleanup when the first receipt of `scene` is from `at`.
fn cleanup_after(scene: &Scene, at: Timestamp) -> Timestamp {
    at.plus(scene.settings.receipts.keep)
}

/// The call that stops the timer of `wake`.
pub(super) fn stop_of(wake: &ArmedWake) -> String {
    format!(
        "{SYSTEMCTL} {USER_MANAGER} {STOP_COMMAND} {}{TIMER_SUFFIX}",
        wake.unit
    )
}

/// The call that stops the timer of the stored wake.
fn stop_call(scene: &Scene) -> String { stop_of(&stored_wake(scene).unwrap()) }

/// The number of starts of a timer in `calls`.
pub(super) fn starts(calls: &[String]) -> usize {
    calls
        .iter()
        .filter(|call| call.starts_with(SYSTEMD_RUN))
        .count()
}

/// The lines of a `systemd-run` whose next start after `HOLD_FILE` waits and then ends with the
/// lines `end`. Each other start starts its timer.
fn waits_once(end: &str) -> String {
    format!(
        "folder=${{0%/*}}\n\
         if mv \"$folder/{HOLD_FILE}\" \"$folder/{HELD_FILE}\" 2>/dev/null; then\n\
         while [ -e \"$folder/{HELD_FILE}\" ]; do sleep 0.01; done\n{end}\nfi"
    )
}

/// Starts one more pass of the mailbox at `at`, and does `work` while the start of its timer
/// waits. The machine has a `systemd-run` of `waits_once`.
fn work_during_a_start(
    machine: &Machine,
    scene: &Scene,
    at: Timestamp,
    work: impl FnOnce(),
) -> Result<(), MailboxError> {
    let folder = machine.programs.path();
    let held = folder.join(HELD_FILE);
    fs::write(folder.join(HOLD_FILE), "").unwrap();
    thread::scope(|scope| {
        let writer = scope.spawn(|| wake_again(machine, scene, at));
        while !held.exists() {
            assert!(!writer.is_finished());
            thread::sleep(Duration::from_millis(1));
        }
        work();
        fs::remove_file(&held).unwrap();
        writer.join().unwrap()
    })
}

fn wake_again(machine: &Machine, scene: &Scene, at: Timestamp) -> Result<(), MailboxError> {
    arming::wake_again(
        &scene.mailbox,
        at,
        &machine.timers,
        &scene.settings,
        &mut tests::ample(),
    )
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
    // The next work is the cleanup of the first receipts.
    assert!(!scene.schedule()["deadlines"]["cleanup"].is_null());
    let cleanup = cleanup_after(&scene, delivery_tests::due());
    assert_eq!(wake(&scene), Some(cleanup));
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
    let cleanup = cleanup_after(&second, delivery_tests::due());
    assert_eq!((transport.count(), wake(&second)), (1, Some(cleanup)));
    machine.pass(&scene, &transport, prompt.plus(QUIET));
    let cleanup = cleanup_after(&scene, prompt.plus(QUIET));
    assert_eq!((transport.count(), wake(&scene)), (2, Some(cleanup)));
}

#[test]
fn a_missing_recipient_keeps_the_hold_until_the_quiet_period_is_known() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    let at = delivery_tests::arrival().plus(Duration::from_mins(12));
    scene
        .mailbox
        .hold_prompt(
            "01900000-0000-7000-8000-000000000001",
            "turn-1",
            at,
            &Checksum::of("Read the report."),
            &mut tests::ample(),
        )
        .unwrap();
    machine
        .pass_for(
            &scene,
            PassRoute::OfClaims,
            &|_, _| Ok(RecipientFacts::removed()),
            None,
            at,
        )
        .unwrap();
    let stored = scene.mailbox.stored_schedule(&mut tests::ample()).unwrap();
    let due = match stored {
        StoredSchedule::Present(schedule) => schedule.delivery_due(QUIET),
        StoredSchedule::Absent => None,
    };
    assert_eq!(due, Some(at.plus(QUIET)));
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
fn one_refusal_keeps_the_other_urgent_mail_a_retry_and_a_batch() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    for body in ["routine one", "routine two"] {
        scene.add_new(body, delivery_tests::arrival());
    }
    let first = delivery_tests::arrival().plus(QUIET.saturating_sub(Duration::from_secs(30)));
    scene.add_urgent("retry", first);
    machine.pass(&scene, &ScriptedTransport::with(&[REFUSED], &[]), first);
    for body in ["first", "second", "third"] {
        scene.add_urgent(body, delivery_tests::due());
    }
    let transport = ScriptedTransport::with(&[REFUSED, REFUSED, REFUSED], &[]);
    for (now, attempts) in [(delivery_tests::due(), 1), (delivery_tests::after(29), 0)] {
        // Each delivery reads the recipient before it checks the pause.
        let reads = Cell::new(0);
        let read = |build, _: &mut Budget| {
            if build == IndexBuild::Allowed {
                reads.set(reads.get() + 1);
            }
            Ok(scene.recipient.clone())
        };
        machine
            .pass_for(&scene, PassRoute::On(&transport), &read, None, now)
            .unwrap();
        // The pass also reads the recipient at its start and before it leaves the wake.
        assert_eq!(reads.get(), attempts + 2);
        assert_eq!((transport.count(), scene.unclaimed()), (1, 4));
        assert_eq!(wake(&scene), Some(delivery_tests::after(30)));
    }
    machine.pass(&scene, &transport, delivery_tests::after(30));
    let submitted = transport.submitted.lock().unwrap().clone();
    assert_eq!(submitted.len(), 2);
    assert!(submitted[1].text.contains("second"));
}

#[test]
fn one_bad_message_uses_four_attempts_and_releases_the_other_mail() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_urgent("bad message", delivery_tests::arrival());
    scene.add_urgent("good message", delivery_tests::arrival());
    scene.add_new("routine message", delivery_tests::arrival());
    let transport = ScriptedTransport::with(
        &[REFUSED, WRITTEN, REFUSED, REFUSED, REFUSED, WRITTEN],
        &[ReceiptCheck::Confirmed, ReceiptCheck::Confirmed],
    );
    for (seconds, calls) in [(0, 1), (30, 3), (90, 4), (210, 5), (239, 5), (240, 6)] {
        machine.pass(&scene, &transport, delivery_tests::after(seconds));
        assert_eq!(transport.count(), calls, "{seconds}");
    }
    assert_eq!(scene.unclaimed(), 0);
    let submitted = transport.submitted.lock().unwrap().clone();
    assert_eq!(
        submitted
            .iter()
            .filter(|one| one.text.contains("bad message"))
            .count(),
        4
    );
    assert!(submitted[1].text.contains("good message"));
    assert!(submitted[5].text.contains("routine message"));
}

#[test]
fn new_urgent_mail_waits_for_the_end_of_a_refusal_pause() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("routine", delivery_tests::arrival());
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    machine.pass(&scene, &transport, delivery_tests::due());
    let now = delivery_tests::after(1);
    let message = scene.add_urgent("urgent", now);
    let result = scene.send_urgent(&transport, &message, now);
    assert!(matches!(result, Delivered::Paused(at) if at == delivery_tests::after(30)));
    wake_again(&machine, &scene, now).unwrap();
    machine.pass(&scene, &transport, now);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
    assert_eq!(wake(&scene), Some(delivery_tests::after(30)));
}

#[test]
fn a_pause_during_a_pass_keeps_the_open_delay() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    scene.settings.slots.urgent = 2;
    scene.add_new("routine", delivery_tests::arrival());
    let missing = ScriptedTransport {
        proof: Proof::NotLive,
        ..ScriptedTransport::new()
    };
    machine.pass(&scene, &missing, delivery_tests::due());
    let now = delivery_tests::after(1);
    scene.add_urgent("first", now);
    let refuse = || {
        let message = scene.add_urgent("urgent", now);
        let other = ScriptedTransport::with(&[REFUSED], &[]);
        let result = scene.send_urgent(&other, &message, now);
        assert!(matches!(result, Delivered::Rejected(retry) if retry.pause_end().is_some()));
    };
    let transport = ScriptedTransport {
        on_write: &refuse,
        ..confirms(1)
    };
    machine.pass(&scene, &transport, now);
    assert_eq!(transport.count(), 1);
    assert_eq!(
        scene.schedule()["delay"]["since"],
        serde_json::json!(delivery_tests::due())
    );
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
    let cleanup = Some(cleanup_after(&scene, delivery_tests::after(30)));
    assert_eq!((transport.count(), wake(&scene)), (1, cleanup));

    scene.recipient.hold = Hold::Active;
    machine.pass(&scene, &transport, delivery_tests::after(60));
    assert_eq!((transport.count(), scene.unclaimed()), (2, 0));
    assert_eq!(wake(&scene), cleanup);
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
    let stored = Some(delivery_tests::after(30));
    assert_eq!((transport.count(), wake(&scene)), (1, stored));
    machine.pass(&scene, &transport, delivery_tests::after(30));
    let urgent = Some(delivery_tests::after(60));
    assert_eq!((transport.count(), wake(&scene)), (2, urgent));
    machine.pass(&scene, &transport, delivery_tests::after(60));
    let cleanup = Some(cleanup_after(&scene, delivery_tests::after(60)));
    assert_eq!((transport.count(), wake(&scene)), (3, cleanup));

    scene.recipient.hold = Hold::Active;
    machine.pass(&scene, &transport, delivery_tests::after(70));
    assert_eq!((transport.count(), wake(&scene)), (4, cleanup));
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

/// The step of an attempt that has too few bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shortage {
    Claim,
    /// The transport reads all bytes before its write.
    Write,
}

#[test]
fn work_whose_bytes_do_not_fit_waits_for_the_repair_interval() {
    for shortage in [Shortage::Claim, Shortage::Write] {
        // New mail, and then the retry of a claim.
        for refusals in 0..2 {
            let machine = Machine::new();
            let mut scene = machine.mailbox();
            scene.add_new("body", delivery_tests::arrival());
            let refuses = ScriptedTransport::with(&vec![REFUSED; refusals], &[]);
            let mut now = delivery_tests::due();
            for delay in scene.settings.delivery.retry_delays.iter().take(refusals) {
                machine.pass(&scene, &refuses, now);
                now = now.plus(*delay);
            }
            assert_eq!(refuses.count(), refusals);

            let read_bytes = scene.settings.delivery.read_bytes;
            if shortage == Shortage::Claim {
                scene.settings.delivery.read_bytes = FEW_BYTES;
            }
            let reads_all = ScriptedTransport {
                on_submit: &|budget: &mut Budget| budget.reads.debit(u64::MAX),
                ..ScriptedTransport::new()
            };
            machine.pass(&scene, &reads_all, now);
            assert_eq!(reads_all.count(), 0, "{shortage:?}");
            let next = now.plus(scene.settings.repair_interval);
            assert_eq!(wake(&scene), Some(next));

            scene.settings.delivery.read_bytes = read_bytes;
            let transport = ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Confirmed]);
            machine.pass(&scene, &transport, next);
            assert_eq!((transport.count(), scene.unclaimed()), (1, 0));
            assert_eq!(wake(&scene), Some(cleanup_after(&scene, next)));
        }
    }
}

#[test]
fn a_claim_that_waits_for_its_checks_does_not_hold_later_mail() {
    for priority in [Priority::Routine, Priority::Urgent] {
        let quiet = match priority {
            Priority::Routine => Duration::from_mins(1),
            Priority::Urgent => Duration::ZERO,
        };
        // The claim then waits for one of the last two checks.
        for checks_left in [2, 1] {
            let machine = Machine::new();
            let mut scene = machine.mailbox();
            scene.recipient.quiet = QuietPeriod::Minutes(1.0);
            let admit = |body: &str, at: Timestamp| {
                let mut message = fixture::message(body);
                message.priority = priority;
                scene.admit(&message, &machine.timers, at);
                message.id
            };
            let first = admit("first", delivery_tests::arrival());
            let submitted_at = delivery_tests::arrival().plus(quiet);
            let transport = ScriptedTransport::with(&[WRITTEN], &[]);
            let ages = &scene.settings.receipts.check_ages;
            let checks_done = ages.len() - checks_left;
            let mut now = submitted_at;
            for age in &ages[..checks_done] {
                now = submitted_at.plus(*age);
                machine.pass(&scene, &transport, now);
            }
            let next_check = submitted_at.plus(ages[checks_done]);
            assert_eq!(scene.next_checks(), [(vec![first], next_check)]);

            let arrival = now.plus(Duration::from_secs(10));
            let second = admit("second", arrival);
            let due = arrival.plus(quiet);
            assert_eq!(wake(&scene), Some(due));
            let transport = ScriptedTransport::with(&[WRITTEN], &[]);
            machine.pass(&scene, &transport, due);
            let submitted = transport.submitted.lock().unwrap().clone();
            assert_eq!(submitted.len(), 1, "{priority:?}");
            assert!(submitted[0].text.contains("second"));
            assert!(!submitted[0].text.contains("first"));
            let second_check = due.plus(ages[1]);
            assert_eq!(
                scene.next_checks(),
                [(vec![second], second_check), (vec![first], next_check)]
            );
            assert_eq!(wake(&scene), Some(second_check));

            machine.pass(&scene, &confirms(2), next_check);
            assert_eq!(scene.next_checks().first(), None);
            assert_eq!(scene.schedule()["counts"]["receipts"]["entries"], 2);
        }
    }
}

#[test]
fn a_confirmed_claim_that_did_not_end_has_a_pass_at_once() {
    // A notice that nothing proves the result of the claim can be there before the proof.
    let no_doubt: fn(&Scene) = |_| ();
    for add_doubt in [no_doubt, Scene::doubt_claim] {
        let machine = Machine::new();
        let mut scene = machine.mailbox();
        scene.settings.receipts.check_bytes = u64::MAX;
        scene.add_new("body", delivery_tests::arrival());
        let notices = usize::try_from(scene.settings.mailbox.routine.messages).unwrap();
        // The end of the claim reads the schedule, and the check leaves too few bytes for it.
        let grow_and_read = |_: &mut ProvenRoute, budget: &mut Budget| {
            add_doubt(&scene);
            scene.add_failed_notices(notices);
            budget.reads.debit(u64::MAX);
        };
        let transport = ScriptedTransport {
            on_check: &grow_and_read,
            ..ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Confirmed])
        };
        let due = delivery_tests::due();
        machine.pass(&scene, &transport, due);
        assert_eq!(scene.unclaimed(), 0);
        assert_eq!(scene.schedule()["counts"]["receipts"]["entries"], 0);
        assert_eq!(wake(&scene), Some(due));

        machine.pass(&scene, &transport, due);
        assert_eq!(transport.count(), 1);
        assert_eq!(scene.next_checks().first(), None);
        assert_eq!(scene.schedule()["counts"]["receipts"]["entries"], 1);
        assert_eq!(wake(&scene), Some(cleanup_after(&scene, due)));
    }
}

#[test]
fn a_pass_reads_more_claims_than_its_own_bytes_permit() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    let claims = 8;
    for number in 0..claims {
        scene.add_urgent(&number.to_string(), delivery_tests::due());
    }
    let transport = ScriptedTransport::with(&vec![WRITTEN; claims], &[]);
    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!(scene.next_checks().len(), claims);

    scene.settings.delivery.read_bytes = scene.pad_claims() - 1;
    let first_check = delivery_tests::due().plus(scene.settings.receipts.check_ages[1]);
    // No work is due, so this pass only reads the claims and leaves the wake.
    machine.pass(&scene, &transport, delivery_tests::after(1));
    assert_eq!(wake(&scene), Some(first_check));
    machine.pass(&scene, &confirms(claims), first_check);
    assert_eq!(scene.next_checks().first(), None);
    assert_eq!(scene.schedule()["counts"]["receipts"]["entries"], claims);
}

#[test]
fn one_refusal_at_the_limit_starts_one_timer_for_the_next_free_place() {
    let free = delivery_tests::after(3);
    for add in [Scene::add_new, Scene::add_urgent] {
        let machine = Machine::new();
        let scene = machine.mailbox();
        add(&scene, "body", delivery_tests::arrival());
        let transport =
            ScriptedTransport::with(&[SubmitResult::Later(free)], &[ReceiptCheck::Confirmed]);
        machine.pass(&scene, &transport, delivery_tests::due());
        assert_eq!((transport.count(), scene.unclaimed()), (0, 1));
        assert_eq!(wake(&scene), Some(free));
        assert_eq!(starts(&machine.calls()), 1);

        machine.pass(&scene, &transport, free);
        assert_eq!((transport.count(), scene.unclaimed()), (1, 0));
        assert_eq!(wake(&scene), Some(cleanup_after(&scene, free)));
    }
}

#[test]
fn a_retry_at_the_limit_wakes_at_the_next_free_place() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    let free = delivery_tests::after(33);
    let transport = ScriptedTransport::with(
        &[REFUSED, SubmitResult::Later(free)],
        &[ReceiptCheck::Confirmed],
    );
    machine.pass(&scene, &transport, delivery_tests::due());
    machine.pass(&scene, &transport, delivery_tests::after(30));
    assert_eq!((transport.count(), wake(&scene)), (1, Some(free)));
    machine.pass(&scene, &transport, free);
    let cleanup = cleanup_after(&scene, free);
    assert_eq!((transport.count(), wake(&scene)), (2, Some(cleanup)));
}

#[test]
fn a_refusal_at_the_limit_keeps_the_earlier_wake_of_a_claim() {
    let free = delivery_tests::after(600);
    // The routine mail has its first receipt check or its retry at the same time.
    let unwritten = SubmitResult::Rejected(RejectionReason::NothingWritten(String::new()));
    for first in [WRITTEN, unwritten] {
        let machine = Machine::new();
        let scene = machine.mailbox();
        scene.add_new("routine", delivery_tests::arrival());
        let proofs = Mutex::new(0);
        let transport = ScriptedTransport {
            on_prove: &|| *proofs.lock().unwrap() += 1,
            ..ScriptedTransport::with(&[first, SubmitResult::Later(free)], &[])
        };
        machine.pass(&scene, &transport, delivery_tests::due());
        scene.add_urgent("urgent", delivery_tests::after(1));
        machine.pass(&scene, &transport, delivery_tests::after(1));
        assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
        assert_eq!(wake(&scene), Some(delivery_tests::after(30)));
        assert_eq!(starts(&machine.calls()), 1);
        assert_eq!(*proofs.lock().unwrap(), 2);
        assert_eq!(*transport.submits.lock().unwrap(), []);
    }
}

#[test]
fn a_refusal_at_the_limit_keeps_the_earlier_wake_of_other_mail() {
    let arrival = delivery_tests::arrival();
    let free = delivery_tests::after(600);
    let add_routine: fn(&Scene) = |scene| {
        scene.add_new("routine", delivery_tests::arrival());
    };
    let reserve: fn(&Scene) =
        |scene| scene.reserve_urgent(WriterState::Running, delivery_tests::arrival());
    for (add_other, next) in [
        (add_routine, delivery_tests::due()),
        (reserve, arrival.plus(RESERVATION_WAIT)),
    ] {
        let machine = Machine::new();
        let scene = machine.mailbox();
        scene.add_urgent("urgent", arrival);
        add_other(&scene);
        let transport = ScriptedTransport::with(&[SubmitResult::Later(free)], &[]);
        machine.pass(&scene, &transport, arrival);
        assert_eq!(transport.count(), 0);
        assert_eq!(wake(&scene), Some(next));
        assert_eq!(starts(&machine.calls()), 1);
    }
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
        assert_eq!(starts(&machine.calls()), 1);
    };
    let transport = ScriptedTransport {
        on_write: &admit,
        ..confirms(1)
    };
    machine.pass(&scene, &transport, due);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
    assert_eq!(wake(&scene), Some(due));
    let calls = machine.calls();
    assert_eq!((starts(&calls), calls.len()), (2, 4), "{calls:?}");

    let transport = confirms(1);
    machine.pass(&scene, &transport, due);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 0));
    assert_eq!(wake(&scene), Some(cleanup_after(&scene, due)));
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
    let cleanup = Some(cleanup_after(&second, delivery_tests::after(10)));
    assert_eq!((transport.count(), wake(&second)), (1, cleanup));
    assert_eq!(wake(&scene), Some(delivery_tests::after(10)));
    machine.pass(&scene, &transport, delivery_tests::after(10));
    assert_eq!((transport.count(), wake(&scene)), (2, cleanup));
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
    // The wake of the first pass covers the cleanup, so it stays.
    let kept = delivery_tests::due().plus(scene.settings.repair_interval);
    assert_eq!((transport.count(), wake(&scene)), (1, Some(kept)));
    assert_eq!(wake(&second), Some(delivery_tests::after(10)));
    machine.pass(&scene, &transport, kept);
    let cleanup = cleanup_after(&scene, delivery_tests::after(10));
    assert_eq!(wake(&scene), Some(cleanup));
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
        Some(now.plus(scene.settings.receipts.check_ages[1]))
    );
    assert_eq!(machine.calls().last(), Some(&stop));
}

#[test]
fn a_used_wake_does_not_replace_the_wake_that_its_pass_kept() {
    let machine = Machine::with_systemd_run(&waits_once(STARTS));
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    let _slots = scene.take_slots();
    let transport = ScriptedTransport::new();
    machine.pass(&scene, &transport, delivery_tests::due());
    let replaced = stop_call(&scene);

    let earlier_calls = machine.calls().len();
    let now = delivery_tests::after(10);
    let mut of_pass = None;
    work_during_a_start(&machine, &scene, now, || {
        // The new timer fires before its writer confirms it. Its pass finds no slot.
        machine.pass(&scene, &transport, now);
        of_pass = stored_wake(&scene);
    })
    .unwrap();
    let stored = stored_wake(&scene).unwrap();
    assert_eq!(
        (stored.armed_for, stored.state),
        (
            now.plus(scene.settings.repair_interval),
            WakeState::Confirmed
        )
    );
    let stop = stop_of(&stored);
    assert_eq!(Some(stored), of_pass);
    // The writer and the pass started one timer each. The writer stopped the timer that it replaced
    // and its own.
    let calls = machine.calls().split_off(earlier_calls);
    assert_eq!((starts(&calls), calls.len()), (2, 6), "{calls:?}");
    assert!(calls.contains(&replaced), "{calls:?}");
    assert!(!calls.contains(&stop), "{calls:?}");
}

#[test]
fn a_wake_that_its_pass_used_covers_no_later_message() {
    let machine = Machine::with_systemd_run(&waits_once(STARTS));
    let scene = machine.mailbox();
    let due = delivery_tests::due();
    work_during_a_start(&machine, &scene, due, || {
        machine.pass(&scene, &ScriptedTransport::new(), due);
    })
    .unwrap();
    assert_eq!(wake(&scene), None);

    // The clock of the next writer shows a time before the used wake, and the message is due at the
    // time of that wake.
    scene.admit(
        &fixture::message("body"),
        &machine.timers,
        delivery_tests::arrival(),
    );
    assert_eq!(wake(&scene), Some(due));
    assert_eq!(starts(&machine.calls()), 2);
}

#[test]
fn a_start_that_fails_gives_the_replaced_wake_back() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    let now = delivery_tests::arrival();
    scene.add_new("body", now);
    machine.pass(&scene, &ScriptedTransport::new(), now);
    let stored = stored_wake(&scene);
    assert_eq!(wake(&scene), Some(delivery_tests::due()));

    fixture::write_programs(machine.programs.path(), FAILS);
    let result = wake_again(&machine, &scene, now);
    assert!(
        matches!(result, Err(MailboxError::Wake(TimerError::Refused { .. }))),
        "{result:?}"
    );
    assert_eq!(stored_wake(&scene), stored);
    let calls = machine.calls();
    assert!(!calls.contains(&stop_call(&scene)), "{calls:?}");
}

#[test]
fn a_message_during_a_start_that_fails_has_its_own_wake() {
    let machine = Machine::with_systemd_run(&waits_once(FAILS));
    let scene = machine.mailbox();
    let now = delivery_tests::arrival();
    scene.add_new("routine", now);
    machine.pass(&scene, &ScriptedTransport::new(), now);
    let mut urgent = fixture::message("urgent");
    urgent.priority = Priority::Urgent;

    let mut of_message = None;
    let result = work_during_a_start(&machine, &scene, now, || {
        // The wake in the schedule has the time of this message, but its timer does not run.
        assert_eq!(stored_wake(&scene).unwrap().state, WakeState::Starting);
        scene.admit(&urgent, &machine.timers, now);
        of_message = stored_wake(&scene);
    });
    assert!(
        matches!(result, Err(MailboxError::Wake(TimerError::Refused { .. }))),
        "{result:?}"
    );
    let stored = stored_wake(&scene).unwrap();
    assert_eq!(
        (stored.armed_for, stored.state),
        (now, WakeState::Confirmed)
    );
    let calls = machine.calls();
    assert!(!calls.contains(&stop_of(&stored)), "{calls:?}");
    assert_eq!(Some(stored), of_message);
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
    assert_eq!(machine.calls().len(), 2);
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
    assert_eq!(machine.calls().len(), 2);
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
    assert_eq!(machine.calls().len(), 2);

    pass(Some(&used.unit));
    let stored = stored_wake(&scene).unwrap();
    assert_eq!(stored.armed_for, used.armed_for);
    assert_ne!(stored.unit, used.unit);
    assert_eq!(machine.calls().len(), 4);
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
fn a_mailbox_that_another_pass_emptied_is_no_failure() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    machine.pass(&scene, &confirms(1), delivery_tests::due());
    let end = wake(&scene).unwrap();
    machine.pass_on(&scene, PassRoute::Off, end).unwrap();
    let schedule = fixture::schedule_file(&machine.fixture.root().join(MAILBOX));
    assert!(!schedule.exists());

    // This pass opened the mailbox before the cleanup emptied it.
    let calls = machine.calls();
    machine.pass_on(&scene, PassRoute::Off, end).unwrap();
    assert!(!schedule.exists());
    assert_eq!(machine.calls(), calls);
}

#[test]
fn a_file_that_an_empty_mailbox_cannot_remove_stops_no_pass() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    machine.pass(&scene, &confirms(1), delivery_tests::due());
    let end = wake(&scene).unwrap();
    let stop = stop_call(&scene);
    let mailbox = machine.fixture.root().join(MAILBOX);
    let receipts = mailbox.join("receipts");
    let result =
        fixture::with_fixed_names(&receipts, || machine.pass_on(&scene, PassRoute::Off, end));
    result.unwrap();
    // The removal continues after the error, so only the lock and the receipts folder stay.
    assert!(fixture::lock_file(&mailbox).exists());
    assert!(receipts.join("routine").exists());
    assert_eq!(fs::read_dir(&mailbox).unwrap().count(), 2);
    assert_eq!(machine.calls().last(), Some(&stop));
}

#[test]
fn a_cleanup_follows_the_delivery_and_continues_in_a_pass_at_once() {
    let machine = Machine::new();
    let mut scene = machine.mailbox();
    scene.settings.wake.cleanup_entries = 1;
    scene.add_new("first", delivery_tests::arrival());
    machine.pass(&scene, &confirms(1), delivery_tests::due());
    let end = cleanup_after(&scene, delivery_tests::due());
    let quiet_start =
        delivery_tests::due().plus(scene.settings.receipts.keep.saturating_sub(QUIET));
    scene.add_new("second", quiet_start);
    // The cleanup inspects the reservations before the receipts, one in each call.
    for _ in 0..2 {
        scene.reserve_urgent(WriterState::Running, quiet_start);
    }

    let assert_no_cleanup = || assert!(scene.schedule()["cleanup_position"].is_null());
    let transport = ScriptedTransport {
        on_write: &assert_no_cleanup,
        ..confirms(1)
    };
    machine.pass(&scene, &transport, end);
    assert_eq!((transport.count(), scene.unclaimed()), (1, 0));
    assert!(!scene.schedule()["cleanup_position"].is_null());
    assert_eq!(wake(&scene), Some(end));

    // The last calls inspect the second reservation and the page of each receipt.
    for _ in 0..4 {
        machine.pass(&scene, &transport, end);
    }
    assert_eq!(scene.schedule()["counts"]["receipts"]["entries"], 1);
    assert!(scene.schedule()["cleanup_position"].is_null());
    assert_eq!(wake(&scene), Some(end.plus(RESERVATION_WAIT)));
}

#[test]
fn large_session_records_give_one_alert_and_stop_no_delivery() {
    let machine = Machine::new();
    let mailboxes = [machine.mailbox(), machine.second_mailbox()];
    let records = |session_records| ScriptedTransport {
        session_records,
        ..confirms(1)
    };
    for scene in &mailboxes {
        scene.add_new("body", delivery_tests::arrival());
        let transport = records(SessionRecords::NearLimit {
            bytes: 8,
            limit: 10,
        });
        machine.pass(scene, &transport, delivery_tests::due());
        assert_eq!((transport.count(), scene.unclaimed()), (1, 0));
        let alerts = alerts(&machine);
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].contains(" have 8 bytes. "), "{alerts:?}");
        assert_eq!(marks(&machine), [0, 1]);
    }

    let [scene, _] = mailboxes;
    scene.add_new("body", delivery_tests::due());
    let later = delivery_tests::due().plus(QUIET);
    machine.pass(&scene, &records(SessionRecords::Small), later);
    assert_eq!((alerts(&machine).len(), marks(&machine)), (1, [0, 0]));
}

#[test]
fn a_stop_at_the_read_limit_gives_one_alert_until_the_delivery() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("body", delivery_tests::arrival());
    let stops = ScriptedTransport {
        proof: Proof::ReadLimit,
        ..ScriptedTransport::new()
    };
    let mut now = delivery_tests::due();
    for _ in 0..2 {
        machine.pass(&scene, &stops, now);
        assert_eq!((stops.count(), scene.unclaimed()), (0, 1));
        let alerts = alerts(&machine);
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        assert!(alerts[0].contains(MAILBOX.trim_start_matches(STAFF_MAILBOX_PREFIX)));
        assert_eq!(marks(&machine), [1, 0]);
        now = wake(&scene).unwrap();
    }
    machine.pass(&scene, &confirms(1), now);
    assert_eq!(scene.unclaimed(), 0);
    assert_eq!((alerts(&machine).len(), marks(&machine)), (1, [0, 0]));
}

#[test]
fn an_alert_about_the_owner_gives_no_second_one_when_its_own_delivery_fails() {
    let machine = Machine::new();
    let mailbox = format!("{STAFF_MAILBOX_PREFIX}{OWNER}");
    let owner = Scene::open_mailbox(machine.fixture.root(), &mailbox);
    owner.add_new("body", delivery_tests::arrival());
    let stops = ScriptedTransport {
        proof: Proof::ReadLimit,
        ..ScriptedTransport::new()
    };
    let mut now = delivery_tests::due();
    // From the second pass on, the mailbox has the message and the alert about its delivery.
    for _ in 0..3 {
        machine.pass(&owner, &stops, now);
        assert_eq!((stops.count(), owner.unclaimed()), (0, 2));
        assert_eq!(marks(&machine), [1, 0]);
        now = wake(&owner).unwrap();
    }

    // The conversation of the owner has its own mailbox and condition.
    let conversation = "session-00000000-0000-4000-8000-000000000007";
    let conversation = MailboxId::try_from(conversation).unwrap();
    let refused = Ok(Delivered::RouteRefused(RouteError::ReadLimit {
        allowance: 10,
        read:      9,
    }));
    machine
        .failure_alerts(&owner.settings, now)
        .after_delivery(ConditionChange::after_stored(&conversation, &refused))
        .unwrap();
    assert_eq!((owner.unclaimed(), marks(&machine)), (3, [2, 0]));
}

#[test]
fn an_alert_has_only_the_flushes_that_keep_it() {
    let machine = Machine::new();
    let settings = machine.mailbox().settings;
    let alerts = machine.failure_alerts(&settings, delivery_tests::arrival());
    // The first alert also creates the mailbox of the owner, with five parents of its folders and
    // the content and the name of two files.
    let creation = 5 + 2 * 2;
    // The content and the name of the schedule with the reservation, of the message, of the index
    // and of the last schedule.
    let store = 4 * 2;
    for (recipient, expected) in [(MAILBOX, creation + store), (SECOND_MAILBOX, store)] {
        let change = ConditionChange::Open {
            recipient: MailboxId::try_from(recipient).unwrap(),
            text:      "the reason".to_owned(),
        };
        let (stored, flushes) =
            fixture::with_flushes(FlushMode::Counted, || alerts.after_delivery(change));
        stored.unwrap();
        assert_eq!(flushes, expected, "{recipient}");
    }
    assert_eq!(marks(&machine), [2, 0]);
}

#[test]
fn a_cleanup_removes_the_mark_of_a_recipient_that_ended() {
    let machine = Machine::new();
    let (scene, second) = (machine.mailbox(), machine.second_mailbox());
    let stops = ScriptedTransport {
        proof: Proof::ReadLimit,
        ..ScriptedTransport::new()
    };
    second.add_new("body", delivery_tests::arrival());
    machine.pass(&second, &stops, delivery_tests::due());
    scene.add_new("body", delivery_tests::arrival());
    machine.pass(&scene, &confirms(1), delivery_tests::due());
    assert_eq!(marks(&machine), [1, 0]);

    let end = cleanup_after(&scene, delivery_tests::due());
    machine.pass(&scene, &ScriptedTransport::new(), end);
    assert_eq!(marks(&machine), [0, 0]);
}

#[test]
fn a_notice_alone_has_a_pass_that_sends_it() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.request_notice(delivery_tests::due());
    let transport = ScriptedTransport::new();
    machine.pass(&scene, &transport, delivery_tests::arrival());
    assert_eq!(wake(&scene), Some(delivery_tests::due()));
    assert_eq!(scene.schedule()["notices"][0]["state"], "open");

    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!(scene.schedule()["notices"][0]["state"], "sent");
    assert!(scene.schedule()["deadlines"]["notice"].is_null());
    assert_eq!(transport.count(), 0);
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
fn a_refusal_stops_other_mail_even_when_the_claim_cannot_be_read() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.add_new("routine", delivery_tests::arrival());
    scene.add_urgent("urgent", delivery_tests::arrival());
    let transport = ScriptedTransport {
        on_permission: &|| scene.make_claim_unreadable(),
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    let result = machine.pass_on(&scene, PassRoute::On(&transport), delivery_tests::due());
    assert!(
        matches!(
            result,
            Err(PassError::Delivery(DeliveryError::AfterRefusal(_)))
        ),
        "{result:?}"
    );
    assert_eq!((transport.count(), scene.unclaimed()), (1, 1));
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
            scene.assert_failed_alone(lost.id, delivery_tests::due(), &DeliveryNoticeState::Sent);
            assert_eq!(file.exists(), content.is_some());
            let cleanup = cleanup_after(&scene, delivery_tests::due());
            assert_eq!(wake(&scene), Some(cleanup));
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
    scene.assert_failed_alone(lost.id, delivery_tests::due(), &DeliveryNoticeState::Sent);
    let submitted = transport.submitted.lock().unwrap().clone();
    for (body, count) in [("early", 1), ("lost", 0), ("later", 1)] {
        let texts = submitted.iter().filter(|one| one.text.contains(body));
        assert_eq!(texts.count(), count, "{body}");
    }
    let cleanup = cleanup_after(&scene, delivery_tests::due());
    assert_eq!((scene.unclaimed(), wake(&scene)), (0, Some(cleanup)));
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
    let cleanup = cleanup_after(&scene, delivery_tests::due());
    assert_eq!(wake(&scene), Some(cleanup));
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
    scene.assert_failed_alone(
        lost.id,
        delivery_tests::after(30),
        &DeliveryNoticeState::Sent,
    );
    let submitted = transport.submitted.lock().unwrap().clone();
    assert_eq!(submitted.len(), 2);
    assert!(submitted[1].text.contains("early"));
    assert!(!submitted[1].text.contains("lost"));
    assert_eq!(scene.schedule()["counts"]["receipts"]["entries"], 2);
    let cleanup = cleanup_after(&scene, delivery_tests::after(30));
    assert_eq!((scene.unclaimed(), wake(&scene)), (0, Some(cleanup)));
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
    assert_eq!(wake(&scene), Some(cleanup_after(&scene, now)));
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
fn a_damaged_file_that_stays_needs_no_wake() {
    let machine = Machine::new();
    let scene = machine.mailbox();
    scene.reserve_urgent(WriterState::Stopped, delivery_tests::arrival());
    let id = serde_json::from_value(scene.schedule()["reservations"][0]["id"].clone()).unwrap();
    let published = scene.body_file(id);
    fs::write(&published, "{}").unwrap();
    // The file has no place in `damaged/`, because an item there has its name.
    let damaged = fixture::damaged_folder(&machine.fixture.root().join(MAILBOX));
    fs::create_dir(&damaged).unwrap();
    fs::write(damaged.join(published.file_name().unwrap()), "").unwrap();

    let transport = ScriptedTransport::new();
    machine.pass(&scene, &transport, delivery_tests::arrival());
    assert!(published.exists());
    assert_eq!(wake(&scene), None);
    let stored = scene.schedule();
    machine.pass(&scene, &transport, delivery_tests::due());
    assert_eq!(scene.schedule(), stored);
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
    // The next work is the cleanup at the end of the reservation.
    assert_eq!(wake(&scene), Some(delivery_tests::due()));
}
