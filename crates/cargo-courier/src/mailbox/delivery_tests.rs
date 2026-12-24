//! Scenarios of the delivery of one claim with a scripted transport.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde_json::json;

use super::Mailbox;
use super::MailboxError;
use super::claim;
use super::claim::ClaimError;
use super::claim::StoredClaim;
use super::constants::DELIVERY_FOLDER;
use super::constants::PENDING_FOLDER;
use super::delivery;
use super::delivery::Delivered;
use super::delivery::DeliveryContext;
use super::delivery::DeliveryError;
use super::delivery::RecipientFacts;
use super::delivery::Selection;
use super::fixture;
use super::fixture::Fixture;
use super::index::EntryState;
use super::index::Index;
use super::pending;
use super::receipts;
use super::receipts::ReceiptResult;
use super::result;
use super::result::ResultQuery;
use super::result::StoredResult;
use super::schedule::NoticeCondition;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::schedule::Writer;
use super::settlement::Books;
use super::settlement::Terms;
use crate::budget::Budget;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::process::ProcessStart;
use crate::transport::Destination;
use crate::transport::PreWrite;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::StopReason;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::transport::Transport;
use crate::transport::UncertainReason;
use crate::wake::slots::Slots;

pub(super) const QUIET: Duration = Duration::from_mins(15);

/// How a transport asks before it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asks {
    Never,
    Once,
    Twice,
}

/// What a scripted transport answers to the proof of the route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Proof {
    Given,
    Refused,
}

/// A transport that follows a script. With an empty script, a submission is accepted and a check
/// finds nothing.
pub(super) struct ScriptedTransport<'a> {
    pub(super) submits:   Mutex<VecDeque<SubmitResult>>,
    pub(super) checks:    Mutex<VecDeque<ReceiptCheck>>,
    /// Each text that a recipient can have.
    pub(super) submitted: Mutex<Vec<Submission>>,
    /// What another program does after the proof of the route.
    pub(super) on_prove:  &'a (dyn Fn() + Sync),
    /// Runs when the text goes to the recipient.
    pub(super) on_write:  &'a (dyn Fn() + Sync),
    pub(super) asks:      Asks,
    pub(super) proof:     Proof,
}

impl ScriptedTransport<'_> {
    pub(super) fn new() -> Self {
        Self {
            submits:   Mutex::default(),
            checks:    Mutex::default(),
            submitted: Mutex::default(),
            on_prove:  &|| (),
            on_write:  &|| (),
            asks:      Asks::Once,
            proof:     Proof::Given,
        }
    }

    pub(super) fn with(submits: &[SubmitResult], checks: &[ReceiptCheck]) -> Self {
        Self {
            submits: Mutex::new(submits.iter().cloned().collect()),
            checks: Mutex::new(checks.iter().copied().collect()),
            ..Self::new()
        }
    }

    pub(super) fn count(&self) -> usize { self.submitted.lock().unwrap().len() }
}

impl Transport for ScriptedTransport<'_> {
    fn prove(&self, _: &Destination, _: &mut Budget) -> Result<ProvenRoute, RouteError> {
        (self.on_prove)();
        if self.proof == Proof::Refused {
            return Err(RouteError::NoServer);
        }
        Ok(serde_json::from_value(json!({ "kind": "codex", "native_id": "codex:a" })).unwrap())
    }

    fn submit(
        &self,
        _: &ProvenRoute,
        submission: &Submission,
        before_write: &dyn Fn() -> PreWrite,
        _: &mut Budget,
    ) -> SubmitResult {
        if self.asks != Asks::Never && before_write() == PreWrite::Stop {
            return SubmitResult::Rejected(RejectionReason::Stopped);
        }
        if self.asks == Asks::Twice {
            assert_eq!(before_write(), PreWrite::Stop);
        }
        let result = self.submits.lock().unwrap().pop_front();
        let result = result.unwrap_or(SubmitResult::Submitted);
        self.submitted.lock().unwrap().push(submission.clone());
        if !matches!(result, SubmitResult::Rejected(_)) {
            (self.on_write)();
        }
        result
    }

    fn check(&self, _: &ProvenRoute, submission: &Submission, budget: &mut Budget) -> ReceiptCheck {
        let original = self.submitted.lock().unwrap().last().cloned();
        if let Some(original) = original {
            assert_eq!(original, *submission);
        }
        let reservation = budget.reads.reserve(1).unwrap();
        budget.reads.settle(reservation, 1);
        let result = self.checks.lock().unwrap().pop_front();
        result.unwrap_or(ReceiptCheck::NotFound)
    }
}

/// A mailbox with its slots and its recipient.
pub(super) struct Scene {
    pub(super) settings:  Settings,
    pub(super) mailbox:   Mailbox,
    pub(super) slots:     Slots,
    pub(super) recipient: RecipientFacts,
}

impl Scene {
    pub(super) fn open(root: &Path) -> Self {
        let settings = fixture::settings(root);
        Self {
            mailbox: fixture::open_at(root, &settings, &mut fixture::budget()).unwrap(),
            slots: Slots::open_in(root).unwrap(),
            settings,
            recipient: RecipientFacts {
                hold:        Hold::Active,
                quiet:       QuietPeriod::Minutes(15.0),
                destination: Some(destination("codex:a")),
            },
        }
    }

    pub(super) fn state(&self) -> (Schedule, Index) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        self.mailbox.read(&lock, budget).unwrap()
    }

    fn change(&self, change: impl FnOnce(&mut Schedule)) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        let (mut schedule, _) = self.mailbox.read(&lock, budget).unwrap();
        let version = schedule.version;
        change(&mut schedule);
        schedule.commit(&lock, version, budget).unwrap();
    }

    /// Stores a message in the two steps of an admission.
    pub(super) fn add(&self, message: &StoredMessage, now: Timestamp) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        let bytes = pending::to_bytes(message).unwrap().len() as u64;
        let (mut schedule, _) = self.mailbox.read(&lock, budget).unwrap();
        let version = schedule.version;
        let reservation = Reservation {
            priority: message.priority,
            ..fixture::reservation(message.id, bytes, &self.settings)
        };
        schedule.reserve(reservation, QUIET, now);
        schedule.commit(&lock, version, budget).unwrap();

        let (mut schedule, mut index) = self.mailbox.read(&lock, budget).unwrap();
        let version = schedule.version;
        schedule.take_reservation(message.id).unwrap();
        let entry = fixture::publish(&lock, message, message.priority);
        index.entries.push(entry);
        schedule
            .commit_with_index(index, &lock, version, budget)
            .unwrap();
    }

    fn add_new(&self, body: &str, now: Timestamp) -> StoredMessage {
        let message = fixture::message(body);
        self.add(&message, now);
        message
    }

    pub(super) fn with_context<T>(
        &self,
        transport: &ScriptedTransport<'_>,
        now: Timestamp,
        work: impl FnOnce(&DeliveryContext<'_>) -> T,
    ) -> T {
        work(&DeliveryContext {
            mailbox: &self.mailbox,
            transport,
            recipient: &|_| Ok(self.recipient.clone()),
            slots: &self.slots,
            settings: &self.settings,
            now,
        })
    }

    pub(super) fn deliver(
        &self,
        transport: &ScriptedTransport<'_>,
        selection: &Selection,
        now: Timestamp,
    ) -> Result<Delivered, DeliveryError> {
        self.with_context(transport, now, |context| {
            delivery::deliver(context, selection, &mut fixture::budget())
        })
    }

    pub(super) fn retry(
        &self,
        transport: &ScriptedTransport<'_>,
        delivery: DeliveryId,
        now: Timestamp,
    ) -> Result<Delivered, DeliveryError> {
        self.with_context(transport, now, |context| {
            delivery::retry(context, delivery, &mut fixture::budget())
        })
    }

    pub(super) fn check(
        &self,
        transport: &ScriptedTransport<'_>,
        delivery: DeliveryId,
        now: Timestamp,
    ) -> Result<Delivered, DeliveryError> {
        self.with_context(transport, now, |context| delivery::check(context, delivery))
    }

    pub(super) fn claims(&self) -> Vec<StoredClaim> {
        claim::list(&self.mailbox.folder)
            .unwrap()
            .into_iter()
            .map(|id| StoredClaim::read(&self.mailbox, id, &mut fixture::budget()).unwrap())
            .collect()
    }

    /// The ID of the one claim.
    pub(super) fn delivery(&self) -> DeliveryId {
        let claims = self.claims();
        assert_eq!(claims.len(), 1);
        claims[0].facts().delivery
    }

    pub(super) fn receipt(&self, id: MessageId) -> Option<ReceiptResult> {
        receipts::find(
            &self.mailbox.folder,
            id,
            &self.settings,
            &mut fixture::budget(),
        )
        .unwrap()
        .map(|entry| entry.result)
    }

    pub(super) fn files(&self, folder: &str) -> usize {
        fs::read_dir(self.mailbox.folder.join(folder))
            .unwrap()
            .count()
    }

    /// Checks that no mail and no claim remains.
    pub(super) fn assert_delivered(&self, messages: &[MessageId]) {
        for id in messages {
            assert_eq!(self.receipt(*id), Some(ReceiptResult::Confirmed));
        }
        let (schedule, index) = self.state();
        assert_eq!(index.entries, []);
        assert_eq!(self.files(PENDING_FOLDER), 0);
        assert_eq!(self.files(DELIVERY_FOLDER), 0);
        let counts = &schedule.counts;
        assert_eq!((counts.routine.messages, counts.routine.bytes), (0, 0));
        assert_eq!(counts.receipts.entries, messages.len() as u64);
        assert_eq!(schedule.deadlines.receipt_check, None);
        assert_eq!(schedule.deadlines.retry, None);
        assert_eq!(schedule.notices.len(), 0);
    }
}

fn destination(native_id: &str) -> Destination {
    serde_json::from_value(json!({ "native_id": native_id, "owner": { "kind": "unlisted" } }))
        .unwrap()
}

/// Another process with the ID of this one.
pub(super) fn other_start() -> ProcessStart {
    serde_json::from_value(json!("another start")).unwrap()
}

pub(super) fn select(messages: &[&StoredMessage]) -> Selection {
    Selection {
        oldest:   messages[0].id,
        later:    messages[1..].iter().map(|message| message.id).collect(),
        priority: messages[0].priority,
    }
}

pub(super) fn arrival() -> Timestamp { fixture::time("2026-02-28T10:00:00Z") }

/// The end of the quiet period of mail that came at `arrival`.
pub(super) fn due() -> Timestamp { arrival().plus(QUIET) }

fn after(seconds: u64) -> Timestamp { due().plus(Duration::from_secs(seconds)) }

const REFUSED: SubmitResult = SubmitResult::Rejected(RejectionReason::Refused);

#[test]
fn a_full_batch_ends_with_a_receipt_for_each_message() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let messages: Vec<_> = (0..32)
        .map(|number| scene.add_new(&format!("body {number}"), arrival()))
        .collect();
    let ids: Vec<_> = messages.iter().map(|message| message.id).collect();
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let selection = select(&messages.iter().collect::<Vec<_>>());
    let delivered = scene.deliver(&transport, &selection, due()).unwrap();
    assert!(matches!(delivered, Delivered::Confirmed), "{delivered:?}");
    assert_eq!(transport.count(), 1);
    scene.assert_delivered(&ids);
    let (schedule, _) = scene.state();
    assert_eq!(schedule.batch_start, None);
    assert_eq!(schedule.deadlines.delivery, None);
    let keep = scene.settings.receipts.keep;
    assert_eq!(schedule.deadlines.cleanup, Some(due().plus(keep)));
}

#[test]
fn four_groups_of_twelve_threads_submit_one_time() {
    let fixture = Fixture::new();
    let scenes: Vec<_> = (0..4).map(|_| Scene::open(fixture.root())).collect();
    let message = scenes[0].add_new("body", arrival());
    let selection = select(&[&message]);
    let transport = ScriptedTransport::new();
    let results: Vec<_> = thread::scope(|scope| {
        let threads: Vec<_> = scenes
            .iter()
            .flat_map(|scene| [scene; 12])
            .map(|scene| scope.spawn(|| scene.deliver(&transport, &selection, due())))
            .collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect()
    });
    let mut submitted = 0;
    for result in results {
        match result {
            Ok(Delivered::Submitted) => submitted += 1,
            Ok(Delivered::SlotBusy)
            | Err(DeliveryError::Mailbox(MailboxError::Claim(ClaimError::NotWaiting(_)))) => {},
            result => panic!("{result:?}"),
        }
    }
    assert_eq!((submitted, transport.count()), (1, 1));
    assert_eq!(scenes[0].claims().len(), 1);
}

#[test]
fn a_pause_or_a_new_prompt_postpones_the_batch() {
    let prompt = due();
    let held = |scene: &Scene, expected: Timestamp, result: Result<Delivered, DeliveryError>| {
        assert!(
            matches!(result, Ok(Delivered::Postponed { due }) if due == expected),
            "{result:?}"
        );
        let (schedule, index) = scene.state();
        assert_eq!(index.entries[0].state, EntryState::Pending);
        assert_eq!(schedule.deadlines.delivery, Some(expected));
        assert_eq!(schedule.deadlines.retry, None);
        assert_eq!(scene.claims(), []);
    };

    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let selection = select(&[&message]);
    let transport = ScriptedTransport::new();
    scene.recipient.hold = Hold::Paused;
    let result = scene.deliver(&transport, &selection, due());
    held(&scene, due(), result);

    scene.recipient.hold = Hold::Active;
    let new_prompt = || scene.change(|schedule| schedule.record_prompt(prompt));
    let transport = ScriptedTransport {
        on_prove: &new_prompt,
        ..ScriptedTransport::new()
    };
    let result = scene.deliver(&transport, &selection, due());
    held(&scene, prompt.plus(QUIET), result);
    assert_eq!(transport.count(), 0);
}

#[test]
fn urgent_mail_does_not_wait_for_a_pause_or_a_prompt() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.recipient.hold = Hold::Paused;
    let mut message = fixture::message("body");
    message.priority = Priority::Urgent;
    scene.add(&message, arrival());
    scene.change(|schedule| schedule.record_prompt(arrival()));
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let result = scene.deliver(&transport, &select(&[&message]), arrival());
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
    scene.assert_delivered(&[message.id]);
}

#[test]
fn a_new_conversation_of_the_recipient_stops_the_write() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::new();
    let calls = Cell::new(0);
    let recipient = |_: &mut Budget| {
        calls.set(calls.get() + 1);
        let native_id = if calls.get() == 1 {
            "codex:a"
        } else {
            "codex:b"
        };
        Ok(RecipientFacts {
            destination: Some(destination(native_id)),
            ..scene.recipient.clone()
        })
    };
    let result = scene.with_context(&transport, due(), |context| {
        let context = DeliveryContext {
            recipient: &recipient,
            ..*context
        };
        delivery::deliver(&context, &select(&[&message]), &mut fixture::budget())
    });
    assert!(
        matches!(result, Ok(Delivered::Postponed { due: at }) if at == due()),
        "{result:?}"
    );
    assert_eq!(transport.count(), 0);
    assert_eq!(scene.state().1.entries[0].state, EntryState::Pending);
}

#[test]
fn a_transfer_during_the_attempt_stops_the_write() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transfer = || scene.change(|schedule| schedule.writer_generation += 1);
    let transport = ScriptedTransport {
        on_prove: &transfer,
        ..ScriptedTransport::new()
    };
    let result = scene.deliver(&transport, &select(&[&message]), due());
    assert!(
        matches!(
            result,
            Err(DeliveryError::Mailbox(MailboxError::Schedule(_)))
        ),
        "{result:?}"
    );
    assert_eq!(transport.count(), 0);
    // The mailbox belongs to another writer, so the claim stays as it is.
    assert!(matches!(scene.claims()[..], [StoredClaim::Prepared(_)]));
}

#[test]
fn a_rejected_message_goes_again_after_each_delay() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport =
        ScriptedTransport::with(&[REFUSED, REFUSED, REFUSED], &[ReceiptCheck::Confirmed]);
    let first = scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    assert!(
        matches!(first, Delivered::Rejected { retry_at } if retry_at == Some(after(30))),
        "{first:?}"
    );
    let delivery = scene.delivery();
    for (seconds, next) in [(30, 90), (90, 210)] {
        assert_eq!(scene.state().0.deadlines.retry, Some(after(seconds)));
        let early = scene
            .retry(&transport, delivery, after(seconds - 1))
            .unwrap();
        assert!(matches!(early, Delivered::Rejected { .. }), "{early:?}");
        let again = scene.retry(&transport, delivery, after(seconds)).unwrap();
        assert!(
            matches!(again, Delivered::Rejected { retry_at } if retry_at == Some(after(next))),
            "{again:?}"
        );
    }
    assert_eq!(transport.count(), 3);
    let last = scene.retry(&transport, delivery, after(210)).unwrap();
    assert!(matches!(last, Delivered::Confirmed), "{last:?}");
    let submitted = transport.submitted.lock().unwrap().clone();
    assert_eq!(submitted.len(), 4);
    assert!(submitted.iter().all(|one| *one == submitted[0]));
    scene.assert_delivered(&[message.id]);
}

#[test]
fn a_retry_that_does_not_submit_keeps_its_attempt() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let delivery = scene.delivery();
    let assert_first_attempt = |scene: &Scene, retry_at: Timestamp| {
        let claims = scene.claims();
        let [StoredClaim::Rejected(claim)] = &claims[..] else {
            panic!("{claims:?}");
        };
        assert_eq!(
            (claim.facts.attempt.get(), claim.retry_at),
            (1, Some(retry_at))
        );
        assert_eq!(scene.state().0.deadlines.retry, Some(retry_at));
    };

    let refusing = ScriptedTransport {
        proof: Proof::Refused,
        ..ScriptedTransport::new()
    };
    let refused = scene.retry(&refusing, delivery, after(30)).unwrap();
    assert!(
        matches!(refused, Delivered::RouteRefused(RouteError::NoServer)),
        "{refused:?}"
    );
    assert_first_attempt(&scene, after(60));

    scene.recipient.hold = Hold::Paused;
    let paused = scene.retry(&transport, delivery, after(60)).unwrap();
    assert!(
        matches!(paused, Delivered::Postponed { due } if due == after(90)),
        "{paused:?}"
    );
    assert_first_attempt(&scene, after(90));

    scene.recipient.destination = None;
    let absent = scene.retry(&transport, delivery, after(90)).unwrap();
    assert!(
        matches!(absent, Delivered::RouteRefused(RouteError::NotLive)),
        "{absent:?}"
    );
    assert_first_attempt(&scene, after(120));
    assert_eq!(transport.count(), 1);
}

#[test]
fn a_late_proof_completes_an_uncertain_delivery() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let first = scene.add_new("first", arrival());
    let transport = ScriptedTransport::with(
        &[SubmitResult::Uncertain(UncertainReason::Deadline)],
        &[
            ReceiptCheck::NotFound,
            ReceiptCheck::Stopped(StopReason::Unreadable),
        ],
    );
    let delivered = scene
        .deliver(&transport, &select(&[&first]), due())
        .unwrap();
    assert!(matches!(delivered, Delivered::Submitted), "{delivered:?}");
    let delivery = scene.delivery();
    assert_eq!(scene.state().0.deadlines.receipt_check, Some(after(30)));
    let second = scene.check(&transport, delivery, after(30)).unwrap();
    assert!(matches!(second, Delivered::Submitted), "{second:?}");
    assert_eq!(scene.state().0.deadlines.receipt_check, Some(after(90)));
    let third = scene.check(&transport, delivery, after(90)).unwrap();
    assert!(matches!(third, Delivered::Uncertain), "{third:?}");

    let (schedule, index) = scene.state();
    assert_eq!(schedule.deadlines.receipt_check, None);
    assert_eq!(
        json!(schedule.notices),
        json!([{ "condition": { "kind": "uncertain", "delivery": delivery }, "state": "open" }])
    );
    assert_eq!(index.entries[0].state, EntryState::Claimed(delivery));
    assert_eq!(scene.files(PENDING_FOLDER), 1);

    let later = scene.add_new("later", after(500));
    let later_due = Some(after(500).plus(QUIET));
    assert_eq!(scene.state().0.deadlines.delivery, later_due);
    let still = scene.check(&transport, delivery, after(600)).unwrap();
    assert!(matches!(still, Delivered::Uncertain), "{still:?}");
    assert_eq!(scene.state().0.notices.len(), 1);

    transport
        .checks
        .lock()
        .unwrap()
        .push_back(ReceiptCheck::Confirmed);
    let late = scene.check(&transport, delivery, after(1_010)).unwrap();
    assert!(matches!(late, Delivered::Confirmed), "{late:?}");
    assert_eq!(transport.count(), 1);
    assert_eq!(scene.receipt(first.id), Some(ReceiptResult::Confirmed));
    let (schedule, index) = scene.state();
    assert_eq!(schedule.deadlines.delivery, later_due);
    assert_eq!(schedule.notices.len(), 0);
    assert_eq!(schedule.deadlines.notice, None);
    let waiting: Vec<_> = index.entries.iter().map(|entry| entry.id).collect();
    assert_eq!(waiting, [later.id]);
}

#[test]
fn one_late_check_covers_the_checks_before_it() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::new();
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let delivery = scene.delivery();
    let early = scene.check(&transport, delivery, after(29)).unwrap();
    assert!(matches!(early, Delivered::Submitted), "{early:?}");
    let late = scene.check(&transport, delivery, after(100)).unwrap();
    assert!(matches!(late, Delivered::Uncertain), "{late:?}");
}

#[test]
fn a_claim_with_no_bytes_left_reads_nothing() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    // One check of the script reads one byte.
    scene.settings.receipts.check_bytes = 1;
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::new();
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let delivery = scene.delivery();
    // The settings files are larger than what is left.
    scene.settings.bytes_read = u64::MAX;
    transport
        .checks
        .lock()
        .unwrap()
        .push_back(ReceiptCheck::Confirmed);
    let result = scene.check(&transport, delivery, after(30)).unwrap();
    assert!(matches!(result, Delivered::Submitted), "{result:?}");
    assert_eq!(transport.checks.lock().unwrap().len(), 1);
}

#[test]
fn the_rest_of_a_batch_waits_one_more_quiet_period() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let first = scene.add_new("first", arrival());
    let second = scene.add_new("second", arrival());
    let transport = ScriptedTransport::new();
    let result = scene
        .deliver(&transport, &select(&[&first]), due())
        .unwrap();
    assert!(matches!(result, Delivered::Submitted), "{result:?}");
    let (schedule, index) = scene.state();
    assert_eq!(schedule.batch_start, Some(due()));
    assert_eq!(schedule.deadlines.delivery, Some(due().plus(QUIET)));
    let waiting = index.oldest_unclaimed(Priority::Routine).unwrap();
    assert_eq!(waiting.id, second.id);
}

#[test]
fn a_refused_route_keeps_the_mail_and_its_due_time() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let (before, _) = scene.state();
    let transport = ScriptedTransport {
        proof: Proof::Refused,
        ..ScriptedTransport::new()
    };
    let result = scene
        .deliver(&transport, &select(&[&message]), after(5))
        .unwrap();
    assert!(
        matches!(result, Delivered::RouteRefused(RouteError::NoServer)),
        "{result:?}"
    );
    let assert_unchanged = |scene: &Scene| {
        let (schedule, index) = scene.state();
        assert_eq!(schedule.batch_start, before.batch_start);
        assert_eq!(schedule.deadlines, before.deadlines);
        assert_eq!(index.entries[0].state, EntryState::Pending);
        assert_eq!(scene.claims(), []);
    };
    assert_unchanged(&scene);

    scene.recipient.destination = None;
    let result = scene
        .deliver(&transport, &select(&[&message]), after(5))
        .unwrap();
    assert!(
        matches!(result, Delivered::RouteRefused(RouteError::NotLive)),
        "{result:?}"
    );
    assert_unchanged(&scene);
}

#[test]
fn a_failed_message_stays_and_later_mail_goes() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings.delivery.retry_delays = Vec::new();
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    let result = scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    assert!(
        matches!(result, Delivered::Rejected { retry_at: None }),
        "{result:?}"
    );
    let delivery = scene.delivery();
    let (schedule, index) = scene.state();
    assert_eq!(schedule.deadlines.retry, None);
    assert!(schedule.has_notice(NoticeCondition::Failed { delivery }));
    assert_eq!(schedule.notices.len(), 1);
    assert_eq!(index.entries[0].state, EntryState::Claimed(delivery));
    assert_eq!(scene.files(PENDING_FOLDER), 1);
    let query = ResultQuery {
        id:        message.id,
        sender:    SenderKey::from(&message),
        recipient: scene.mailbox.id.clone(),
    };
    let known = result::lookup(
        &scene.mailbox,
        &query,
        &scene.settings,
        &mut fixture::budget(),
    );
    assert_eq!(known.unwrap(), StoredResult::Failed { at: due() });

    let later = scene.add_new("later", after(1));
    let now = after(1).plus(QUIET);
    let result = scene.deliver(&transport, &select(&[&later]), now).unwrap();
    assert!(matches!(result, Delivered::Submitted), "{result:?}");
    assert_eq!(scene.claims().len(), 2);
}

#[test]
fn only_the_owner_of_a_claim_begins_its_submission() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let budget = &mut fixture::budget();
    let lock = scene.mailbox.lock(budget).unwrap();
    let terms = Terms {
        settings: &scene.settings,
        now:      due(),
        quiet:    QUIET,
    };
    let mut books = Books::open(&scene.mailbox, &lock, terms, budget).unwrap();
    let mut claim = books
        .claim(&select(&[&message]), destination("codex:a"), budget)
        .unwrap();
    books.commit(budget).unwrap();
    let mut sent = serde_json::to_value(StoredClaim::from(claim.clone())).unwrap();
    sent["state"] = json!("submitting");
    sent["text_checksum"] = json!(format!("sha256:{}", "0".repeat(64)));
    sent["route"] = json!({ "kind": "codex", "native_id": "codex:a" });
    sent["submitted_at"] = json!(due());
    sent["remaining"] = json!({ "read_bytes": 1, "milliseconds": 1 });
    let StoredClaim::Submitting(submitting) = serde_json::from_value(sent).unwrap() else {
        panic!("the record has another state");
    };

    claim.facts.owner = Writer {
        start: other_start(),
        ..claim.facts.owner
    };
    let refused =
        claim
            .clone()
            .begin_submission(&scene.mailbox, &lock, submitting.sent.clone(), budget);
    assert!(
        matches!(refused, Err(ClaimError::NotOwner(_))),
        "{refused:?}"
    );
    StoredClaim::from(claim.clone()).save(&lock).unwrap();
    let refused = claim.begin_submission(&scene.mailbox, &lock, submitting.sent, budget);
    assert!(
        matches!(refused, Err(ClaimError::NotOwner(_))),
        "{refused:?}"
    );
}

#[test]
fn a_batch_above_its_size_gives_back_its_newest_messages() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings.batch.bytes = 2_600;
    let messages: Vec<_> = (0..3)
        .map(|_| scene.add_new(&"a".repeat(1_000), arrival()))
        .collect();
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let selection = select(&messages.iter().collect::<Vec<_>>());
    let result = scene.deliver(&transport, &selection, due()).unwrap();
    assert!(matches!(result, Delivered::Confirmed), "{result:?}");
    let (schedule, index) = scene.state();
    let waiting: Vec<_> = index.entries.iter().map(|entry| entry.id).collect();
    assert_eq!(waiting, [messages[2].id]);
    assert_eq!(index.entries[0].state, EntryState::Pending);
    assert_eq!(schedule.deadlines.delivery, Some(due().plus(QUIET)));

    // One message always goes, whatever its size is.
    scene.settings.batch.bytes = 1;
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let result = scene.deliver(&transport, &select(&[&messages[2]]), due().plus(QUIET));
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
}

#[test]
fn a_transport_gets_one_permission_and_never_a_second_submission() {
    for asks in [Asks::Never, Asks::Twice] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let message = scene.add_new("body", arrival());
        let transport = ScriptedTransport {
            asks,
            ..ScriptedTransport::new()
        };
        let result = scene
            .deliver(&transport, &select(&[&message]), due())
            .unwrap();
        assert!(matches!(result, Delivered::Submitted), "{result:?}");
        assert!(matches!(scene.claims()[..], [StoredClaim::Submitting(_)]));
        let again = scene.deliver(&transport, &select(&[&message]), due());
        assert!(again.is_err(), "{again:?}");
        let retried = scene.retry(&transport, scene.delivery(), after(30));
        assert!(retried.is_err(), "{retried:?}");
        assert_eq!(transport.count(), 1);
    }
}

#[test]
fn a_transport_that_never_wrote_uses_one_attempt() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport {
        asks: Asks::Never,
        ..ScriptedTransport::with(
            &[SubmitResult::Rejected(RejectionReason::NoRequest(
                String::new(),
            ))],
            &[],
        )
    };
    let result = scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    assert!(
        matches!(result, Delivered::Rejected { retry_at } if retry_at == Some(after(30))),
        "{result:?}"
    );
}

#[test]
fn a_mailbox_with_no_slot_waits_in_the_list() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings.slots.routine = 1;
    let message = scene.add_new("body", arrival());
    let slot = scene
        .slots
        .take(Priority::Routine, &scene.settings)
        .unwrap();
    let transport = ScriptedTransport::new();
    let selection = select(&[&message]);
    let result = scene.deliver(&transport, &selection, due()).unwrap();
    assert!(matches!(result, Delivered::SlotBusy), "{result:?}");
    assert_eq!(scene.claims(), []);
    let waiting = scene
        .slots
        .oldest_waiting(Priority::Routine, &mut fixture::budget())
        .unwrap();
    assert_eq!(waiting.as_ref(), Some(&scene.mailbox.id));

    drop(slot);
    let result = scene.deliver(&transport, &selection, due()).unwrap();
    assert!(matches!(result, Delivered::Submitted), "{result:?}");
}

#[test]
fn a_delivery_that_gives_room_back_ends_the_full_notice() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    scene.change(|schedule| {
        schedule.request_notice(NoticeCondition::Full, arrival());
    });
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let (schedule, _) = scene.state();
    assert_eq!(schedule.notices.len(), 0);
    assert_eq!(schedule.deadlines.notice, None);
}
