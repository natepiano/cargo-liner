//! Scenarios of the delivery of one claim with a scripted transport.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::mem;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde_json::Value;
use serde_json::json;

use super::Mailbox;
use super::MailboxError;
use super::admission;
use super::admission::AdmitRequest;
use super::admission::Admitted;
use super::capacity;
use super::capacity::Admission;
use super::claim;
use super::claim::Cause;
use super::claim::ClaimError;
use super::claim::EarlierAttempt;
use super::claim::NextAttempt;
use super::claim::PreparedClaim;
use super::claim::Sent;
use super::claim::StoredClaim;
use super::claim::SubmittingClaim;
use super::claim::UncertainClaim;
use super::cleanup_tests;
use super::constants::CLAIM_BASE_BYTES;
use super::constants::DELAY_NOTICE;
use super::constants::DELIVERY_FOLDER;
use super::constants::INDEX_FILE;
use super::constants::MAILBOX_MESSAGES;
use super::constants::PENDING_FOLDER;
use super::constants::SCHEDULE_FILE;
use super::constants::SCHEDULE_HEAD_BYTES;
use super::constants::WRITE_BYTES;
use super::delivery;
use super::delivery::Delivered;
use super::delivery::DeliveryContext;
use super::delivery::DeliveryError;
use super::delivery::Mail;
use super::delivery::RecipientFacts;
use super::delivery::Retry;
use super::delivery::Selection;
use super::fixture;
use super::fixture::Fixture;
use super::fixture::MAILBOX;
use super::index::EntryState;
use super::index::Index;
use super::index::IndexEntry;
use super::lock::LockError;
use super::lock::LockedFile;
use super::lock::MailboxLock;
use super::pending;
use super::receipts;
use super::receipts::ReceiptResult;
use super::recovery_tests;
use super::reserve;
use super::reserve::Reserve;
use super::reserve_tests;
use super::result;
use super::result::ResultQuery;
use super::result::StoredResult;
use super::schedule::DeliveryCondition;
use super::schedule::DeliveryNoticeState;
use super::schedule::MailboxCondition;
use super::schedule::Notice;
use super::schedule::PromptHold;
use super::schedule::Reservation;
use super::schedule::Schedule;
use super::settlement::Books;
use super::settlement::Terms;
use crate::bounded::file_tail;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::Family;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::Hold;
use crate::message::Protection;
use crate::message::QuietPeriod;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::process::ProcessIdentity;
use crate::process::ProcessStart;
use crate::routing::CurrentDestination;
use crate::routing::IndexBuild;
use crate::routing::RoutingError;
use crate::transport;
use crate::transport::Destination;
use crate::transport::ExpectedText;
use crate::transport::PreWrite;
use crate::transport::ProvenRoute;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::RouteState;
use crate::transport::SessionRecords;
use crate::transport::StopReason;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::transport::Transport;
use crate::transport::UncertainReason;
use crate::wake::slots::Slots;
use crate::wake::timer::Timers;

pub(crate) const QUIET: Duration = Duration::from_mins(15);
pub(crate) const REFUSED: SubmitResult = SubmitResult::Rejected(RejectionReason::Refused);
/// The result of a complete write, which proves no arrival.
pub(crate) const WRITTEN: SubmitResult = SubmitResult::Uncertain(UncertainReason::Unproven);

/// How a transport asks before it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asks {
    Never,
    Once,
    Twice,
}

/// What a scripted transport answers to the proof of the route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Proof {
    Given,
    Refused,
    /// The route does not find the conversation.
    NotLive,
    /// The files of the route are too large.
    ReadLimit,
    /// A file of the route cannot be read.
    Unreadable,
}

/// A transport that follows a script. With an empty script, the write of a submission is complete
/// and a check finds nothing.
pub(crate) struct ScriptedTransport<'a> {
    pub(crate) submits:         Mutex<VecDeque<SubmitResult>>,
    pub(crate) checks:          Mutex<VecDeque<ReceiptCheck>>,
    /// Each text that a recipient can have.
    pub(crate) submitted:       Mutex<Vec<Submission>>,
    /// What a check does to the route, and what it reads after its first byte.
    pub(crate) on_check:        &'a (dyn Fn(&mut ProvenRoute, &mut Budget) + Sync),
    /// What another program does after the proof of the route.
    pub(crate) on_prove:        &'a (dyn Fn() + Sync),
    /// What the submission reads, and what another program does, before the question to write.
    pub(crate) on_submit:       &'a (dyn Fn(&mut Budget) + Sync),
    /// What another program does between the permission to write and the answer.
    pub(crate) on_permission:   &'a (dyn Fn() + Sync),
    /// Runs when the text goes to the recipient.
    pub(crate) on_write:        &'a (dyn Fn() + Sync),
    pub(crate) asks:            Asks,
    pub(crate) proof:           Proof,
    /// The bytes that the proof of the route reads.
    pub(crate) proof_reads:     u64,
    /// The session records that each proof of the route finds.
    pub(crate) session_records: SessionRecords,
}

impl ScriptedTransport<'_> {
    pub(crate) fn new() -> Self {
        Self {
            submits:         Mutex::default(),
            checks:          Mutex::default(),
            submitted:       Mutex::default(),
            on_check:        &|_, _| (),
            on_prove:        &|| (),
            on_submit:       &|_| (),
            on_permission:   &|| (),
            on_write:        &|| (),
            asks:            Asks::Once,
            proof:           Proof::Given,
            proof_reads:     0,
            session_records: SessionRecords::NotSearched,
        }
    }

    pub(crate) fn with(submits: &[SubmitResult], checks: &[ReceiptCheck]) -> Self {
        Self {
            submits: Mutex::new(submits.iter().cloned().collect()),
            checks: Mutex::new(checks.iter().copied().collect()),
            ..Self::new()
        }
    }

    pub(crate) fn count(&self) -> usize { self.submitted.lock().unwrap().len() }

    /// The next answer, when it is `SubmitResult::Later`.
    fn take_later(&self) -> Option<SubmitResult> {
        self.submits
            .lock()
            .unwrap()
            .pop_front_if(|result| matches!(result, SubmitResult::Later(_)))
    }
}

impl Transport for ScriptedTransport<'_> {
    fn prove(&self, _: &Destination, budget: &mut Budget) -> Result<ProvenRoute, RouteError> {
        budget.reads.debit(self.proof_reads);
        (self.on_prove)();
        match self.proof {
            Proof::Given => Ok(route("codex:a")),
            Proof::Refused => Err(RouteError::NoServer),
            Proof::NotLive => Err(RouteError::NotLive),
            Proof::ReadLimit => Err(RouteError::ReadLimit {
                allowance: 10,
                read:      9,
            }),
            Proof::Unreadable => Err(RouteError::Read(io::Error::other("a cause"))),
        }
    }

    fn submit(
        &self,
        _: &ProvenRoute,
        submission: &Submission,
        before_write: &dyn Fn(&mut Budget) -> PreWrite,
        budget: &mut Budget,
    ) -> SubmitResult {
        // A route with no free place does not ask, and no text goes out.
        if let Some(later) = self.take_later() {
            return later;
        }
        (self.on_submit)(budget);
        if self.asks != Asks::Never && before_write(budget) == PreWrite::Stop {
            return SubmitResult::Rejected(RejectionReason::Stopped);
        }
        if self.asks == Asks::Twice {
            assert_eq!(before_write(budget), PreWrite::Stop);
        }
        (self.on_permission)();
        let result = self.submits.lock().unwrap().pop_front();
        let result = result.unwrap_or(WRITTEN);
        self.submitted.lock().unwrap().push(submission.clone());
        if !matches!(result, SubmitResult::Rejected(_)) {
            (self.on_write)();
        }
        result
    }

    fn check(
        &self,
        route: &mut ProvenRoute,
        expected: &ExpectedText,
        budget: &mut Budget,
    ) -> ReceiptCheck {
        let original = self.submitted.lock().unwrap().last().cloned();
        if let Some(original) = original {
            assert_eq!(route.expected_text(&original.text), *expected);
        }
        let reservation = budget.reads.reserve(1).unwrap();
        budget.reads.settle(reservation, 1);
        (self.on_check)(route, budget);
        let result = self.checks.lock().unwrap().pop_front();
        result.unwrap_or(ReceiptCheck::NotFound)
    }

    fn take_session_records(&self) -> SessionRecords { self.session_records }
}

/// A route to `thread`. The checks take a change of this ID for a new position.
pub(super) fn route(thread: &str) -> ProvenRoute {
    serde_json::from_value(json!({
        "kind": "codex",
        "thread": thread,
        "cursor": {
            "path": "/a/history.jsonl",
            "identity": { "device": 1, "inode": 2 },
            "position": "start_of_file",
        },
        "staff_id": "s0a1b2c3d4e5",
        "home": "/a",
        "server": { "pid": 7, "start": "a" },
        "owner": { "kind": "daemon" },
        "courier": {
            "staff_id": "s5e4d3c2b1a0",
            "session": "codex:z",
            "machine": "server",
            "generation": 1,
        },
    }))
    .unwrap()
}

/// Whether the process that wrote a record still runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WriterState {
    Running,
    Stopped,
}

/// A mailbox with its slots and its recipient.
pub(crate) struct Scene {
    pub(crate) settings:  Settings,
    pub(crate) mailbox:   Mailbox,
    pub(crate) slots:     Slots,
    pub(crate) recipient: RecipientFacts,
}

impl Scene {
    pub(crate) fn open(root: &Path) -> Self { Self::open_mailbox(root, MAILBOX) }

    pub(crate) fn open_mailbox(root: &Path, name: &str) -> Self {
        let settings = fixture::settings(root);
        let budget = &mut fixture::budget();
        Self {
            mailbox: fixture::open_mailbox(root, name, &settings, budget).unwrap(),
            slots: Slots::open_in(root).unwrap(),
            settings,
            recipient: active_recipient(),
        }
    }

    pub(super) fn state(&self) -> (Schedule, Index) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        Mailbox::read(&lock, budget).unwrap()
    }

    /// The writer generation of the stored schedule.
    pub(super) fn generation(&self) -> u64 { self.state().0.writer_generation }

    pub(super) fn change(&self, change: impl FnOnce(&mut Schedule)) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        let (mut schedule, _) = Mailbox::read(&lock, budget).unwrap();
        let version = schedule.version;
        change(&mut schedule);
        schedule.commit(&lock, version, budget).unwrap();
    }

    /// Stores a message in the two steps of an admission.
    pub(super) fn add(&self, message: &StoredMessage, now: Timestamp) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        let bytes = pending::to_bytes(message).unwrap().len() as u64;
        let (mut schedule, _) = Mailbox::read(&lock, budget).unwrap();
        let version = schedule.version;
        let reservation = Reservation {
            priority: message.priority,
            ..fixture::reservation(message.id, bytes, &self.settings)
        };
        schedule.reserve(reservation, QUIET, now);
        schedule.commit(&lock, version, budget).unwrap();

        let (mut schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
        let version = schedule.version;
        schedule.take_reservation(message.id).unwrap();
        let entry = fixture::publish(&lock, message, message.priority);
        index.entries.push(entry);
        schedule
            .commit_with_index(index, &lock, version, budget)
            .unwrap();
    }

    /// Stores a message as a command does.
    pub(crate) fn admit(&self, message: &StoredMessage, timers: &Timers, now: Timestamp) {
        let request = AdmitRequest {
            message:    message.clone(),
            quiet:      self.recipient.quiet,
            hold:       self.recipient.hold,
            protection: Protection::Normal,
        };
        let budget = &mut fixture::budget();
        let admitted =
            admission::admit(&self.mailbox, &request, now, timers, &self.settings, budget);
        assert!(
            matches!(admitted, Ok(Admitted::Stored { .. })),
            "{admitted:?}"
        );
    }

    pub(crate) fn add_new(&self, body: &str, now: Timestamp) -> StoredMessage {
        let message = fixture::message(body);
        self.add(&message, now);
        message
    }

    /// Adds three messages and sets the size of a group to the bytes of their files. The text of
    /// two messages is inside this size, and the text of three is not.
    pub(super) fn add_group_above_its_size(&mut self) -> [StoredMessage; 3] {
        // The text of a group indents each line, so short lines make it larger than the files.
        let body = "ab\n".repeat(400);
        let messages = [(); 3].map(|()| self.add_new(&body, arrival()));
        let (_, index) = self.state();
        self.settings.batch.bytes = index.entries.iter().map(|entry| entry.bytes).sum();
        messages
    }

    /// Stores a message and refuses its first attempt. It gives the claim and the transport.
    fn refuse_new(&self) -> (DeliveryId, ScriptedTransport<'static>) {
        let message = self.add_new("body", arrival());
        let transport = ScriptedTransport::with(&[REFUSED], &[]);
        self.deliver(&transport, &select(&[&message]), due())
            .unwrap();
        (self.delivery(), transport)
    }

    pub(crate) fn add_urgent(&self, body: &str, now: Timestamp) -> StoredMessage {
        let mut message = fixture::message(body);
        message.priority = Priority::Urgent;
        self.add(&message, now);
        message
    }

    /// Gives the message to a first attempt of this process, which submitted nothing.
    pub(super) fn claim(&self, message: &StoredMessage, now: Timestamp) -> PreparedClaim {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        let terms = Terms {
            settings: &self.settings,
            now,
            quiet: QUIET,
        };
        let mut books = Books::open(&self.mailbox, &lock, terms, budget).unwrap();
        let CurrentDestination::Known(destination) = self.recipient.destination.clone() else {
            panic!("the recipient has no conversation");
        };
        let mail = select(&[message]);
        let selection =
            Selection::of(mail, &books.index, self.recipient.quiet, &self.settings).unwrap();
        let claim = books.claim(&selection, destination, budget).unwrap();
        books.commit(budget).unwrap();
        claim
    }

    /// Leaves the message in an attempt of this process that did not submit it yet.
    pub(crate) fn prepare_claim(&self, message: &StoredMessage, now: Timestamp) {
        self.claim(message, now);
    }

    /// Holds the room of an urgent message that has no file yet.
    pub(crate) fn reserve_urgent(&self, writer: WriterState, now: Timestamp) {
        let mut reservation = Reservation {
            priority: Priority::Urgent,
            ..fixture::reservation(MessageId::new(), 1, &self.settings)
        };
        if writer == WriterState::Stopped {
            reservation.writer.start = other_start();
        }
        self.change(|schedule| {
            schedule.reserve(reservation, QUIET, now);
        });
    }

    pub(crate) fn record_prompt(&self, at: Timestamp) {
        self.change(|schedule| schedule.record_prompt(at));
    }

    pub(crate) fn request_notice(&self, at: Timestamp) {
        self.change(|schedule| {
            schedule.request_notice(MailboxCondition::Full, at);
        });
    }

    /// The file of a message that waits.
    pub(crate) fn body_file(&self, id: MessageId) -> PathBuf {
        pending::path(&self.mailbox.folder, id)
    }

    /// Gives the index the version of an older change than the schedule has.
    pub(crate) fn make_index_older(&self) {
        let mut index = fixture::stored(&self.mailbox.folder, INDEX_FILE);
        index["version"] = json!(1);
        fs::write(self.mailbox.folder.join(INDEX_FILE), index.to_string()).unwrap();
    }

    /// The stored schedule.
    pub(crate) fn schedule(&self) -> Value { fixture::stored(&self.mailbox.folder, SCHEDULE_FILE) }

    /// The number of messages that no delivery has.
    pub(crate) fn unclaimed(&self) -> usize {
        let (_, index) = self.state();
        [Priority::Routine, Priority::Urgent]
            .into_iter()
            .map(|priority| index.unclaimed(priority).count())
            .sum()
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
            read_recipient: &|_, _| Ok(self.recipient.clone()),
            slots: &self.slots,
            slot_use: &Cell::default(),
            settings: &self.settings,
            now,
        })
    }

    pub(crate) fn send_urgent(
        &self,
        transport: &ScriptedTransport<'_>,
        message: &StoredMessage,
        now: Timestamp,
    ) -> Delivered {
        self.deliver(transport, &select(&[message]), now)
            .unwrap_or_else(|error| panic!("urgent delivery of {} failed: {error}", message.id))
    }

    pub(super) fn deliver(
        &self,
        transport: &ScriptedTransport<'_>,
        mail: &Mail,
        now: Timestamp,
    ) -> Result<Delivered, DeliveryError> {
        self.with_context(transport, now, |context| {
            delivery::deliver(context, *mail, &mut fixture::budget())
        })
    }

    /// Adds `count` messages that failed. Each one has the longest form of its entry, and a notice.
    pub(super) fn add_failed(&self, count: usize) {
        let budget = &mut fixture::budget();
        let lock = self.mailbox.lock(budget).unwrap();
        let (mut schedule, mut index) = Mailbox::read(&lock, budget).unwrap();
        let version = schedule.version;
        for entry in fixture::index_entries(count) {
            let delivery = DeliveryId::new();
            schedule.counts.routine.add(entry.bytes);
            let condition = DeliveryCondition::Failed { delivery };
            schedule.notices.push(Notice::open(condition, arrival()));
            index.entries.push(IndexEntry {
                state: EntryState::Claimed(delivery),
                ..entry
            });
        }
        schedule
            .commit_with_index(index, &lock, version, budget)
            .unwrap();
    }

    /// The bytes that the settings give to one attempt.
    pub(super) fn attempt_budget(&self) -> Budget {
        let limits = self.settings.new_attempt(self.settings.delivery.timeout);
        Budget::for_attempt(&self.settings, limits)
    }

    /// Delivers with the bytes that the settings give to one attempt.
    pub(super) fn deliver_in_attempt(
        &self,
        transport: &ScriptedTransport<'_>,
        mail: &Mail,
        now: Timestamp,
    ) -> Result<Delivered, DeliveryError> {
        self.with_context(transport, now, |context| {
            delivery::deliver(context, *mail, &mut self.attempt_budget())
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

    pub(crate) fn check(
        &self,
        transport: &ScriptedTransport<'_>,
        delivery: DeliveryId,
        now: Timestamp,
    ) -> Result<Delivered, DeliveryError> {
        self.with_context(transport, now, |context| delivery::check(context, delivery))
    }

    /// The times of the checks after the first one, for a submission at `due`.
    pub(super) fn later_checks(&self) -> Vec<Timestamp> {
        let ages = self.settings.receipts.check_ages.iter().skip(1);
        ages.map(|age| due().plus(*age)).collect()
    }

    /// The time of the last check, for a submission at `due`.
    fn last_check(&self) -> Timestamp { self.later_checks().pop().unwrap() }

    pub(crate) fn make_claim_unreadable(&self) {
        fixture::make_unreadable(&recovery_tests::claim_file(self));
    }

    pub(super) fn claims(&self) -> Vec<StoredClaim> {
        claim::list(&self.mailbox.folder)
            .unwrap()
            .into_iter()
            .map(|id| StoredClaim::read(&self.mailbox, id, &mut fixture::budget()).unwrap())
            .collect()
    }

    /// The messages and the time of the next receipt check of each claim, in the order of the time.
    pub(crate) fn next_checks(&self) -> Vec<(Vec<MessageId>, Timestamp)> {
        let mut checks: Vec<_> = self
            .claims()
            .into_iter()
            .map(|claim| match claim {
                StoredClaim::Submitting(SubmittingClaim { facts, sent }) => {
                    (facts.messages, sent.next_check(&self.settings))
                },
                claim => panic!("{claim:?}"),
            })
            .collect();
        checks.sort_by_key(|(_, at)| *at);
        checks
    }

    /// Makes the file of each claim larger with spaces, and gives the bytes of all files.
    pub(crate) fn pad_claims(&self) -> u64 {
        let length = usize::try_from(CLAIM_BASE_BYTES).unwrap();
        fs::read_dir(self.mailbox.folder.join(DELIVERY_FOLDER))
            .unwrap()
            .map(|file| {
                let path = file.unwrap().path();
                let claim = fs::read_to_string(&path).unwrap();
                fs::write(&path, format!("{claim:<length$}")).unwrap();
                fs::metadata(&path).unwrap().len()
            })
            .sum()
    }

    /// Records a notice for each of `count` deliveries that failed.
    pub(crate) fn add_failed_notices(&self, count: usize) {
        self.change(|schedule| {
            schedule.notices.extend((0..count).map(|_| {
                let delivery = DeliveryId::new();
                Notice::open(DeliveryCondition::Failed { delivery }, arrival())
            }));
        });
    }

    /// Records a notice that nothing proves the result of the one claim.
    pub(crate) fn doubt_claim(&self) {
        let delivery = self.delivery();
        self.change(|schedule| {
            let condition = DeliveryCondition::Uncertain { delivery };
            schedule.notices.push(Notice::open(condition, arrival()));
        });
    }

    /// The ID of the one claim.
    pub(crate) fn delivery(&self) -> DeliveryId {
        let claims = self.claims();
        assert_eq!(claims.len(), 1);
        claims[0].facts().delivery
    }

    /// The submission of the one claim.
    pub(super) fn sent(&self) -> Sent {
        match self.claims().pop() {
            Some(
                StoredClaim::Submitting(SubmittingClaim { sent, .. })
                | StoredClaim::Uncertain(UncertainClaim { sent, .. }),
            ) => sent,
            claim => panic!("{claim:?}"),
        }
    }

    /// The route of the one claim, which has a submission.
    fn stored_route(&self) -> ProvenRoute { self.sent().route }

    /// The next attempt of the one claim, which is rejected.
    pub(super) fn next_attempt(&self) -> NextAttempt {
        let claims = self.claims();
        let [StoredClaim::Rejected(claim)] = &claims[..] else {
            panic!("{claims:?}");
        };
        claim.next_attempt
    }

    /// Checks that the one claim is a refused first attempt whose retry comes at `retry_at`.
    pub(super) fn assert_first_attempt(&self, retry_at: Timestamp) {
        self.assert_first_attempt_after(&RejectionReason::Refused, retry_at);
    }

    /// Checks that the one claim is a first attempt with the rejection `reason` whose retry comes
    /// at `retry_at`.
    pub(super) fn assert_first_attempt_after(&self, reason: &RejectionReason, retry_at: Timestamp) {
        let claims = self.claims();
        let [StoredClaim::Rejected(claim)] = &claims[..] else {
            panic!("{claims:?}");
        };
        assert_eq!(
            (claim.facts.attempt.get(), claim.next_attempt),
            (1, NextAttempt::At(retry_at))
        );
        assert_eq!(claim.cause, Cause::new(reason));
    }

    /// Takes each routine slot.
    pub(crate) fn take_slots(&self) -> Vec<LockedFile> {
        (0..self.settings.slots.routine)
            .map(|_| self.slots.take(Priority::Routine, &self.settings))
            .collect::<Result<_, _>>()
            .unwrap()
    }

    pub(super) fn receipt(&self, id: MessageId) -> Option<ReceiptResult> {
        receipts::find(
            &self.mailbox.folder,
            id,
            fixture::receipt_pages(&self.settings),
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

    /// Checks that a claim of its own ended the delivery of a message with no readable file. The
    /// loss was found at `since`, and the notice about it has the state `notice`.
    pub(crate) fn assert_failed_alone(
        &self,
        id: MessageId,
        since: Timestamp,
        notice: &DeliveryNoticeState,
    ) {
        let claims = self.claims();
        let claim = claims
            .iter()
            .find(|claim| claim.facts().messages.contains(&id));
        let Some(StoredClaim::Rejected(claim)) = claim else {
            panic!("{claims:?}");
        };
        assert_eq!(claim.facts.messages, [id]);
        assert_eq!(claim.next_attempt, NextAttempt::Never);
        let delivery = claim.facts.delivery;
        let (schedule, index) = self.state();
        assert_eq!(
            json!(schedule.notices),
            json!([{
                "condition": { "kind": "failed", "delivery": delivery },
                "since": since,
                "state": notice,
            }])
        );
        let entry = index.find(id).unwrap();
        assert_eq!(entry.state, EntryState::Claimed(delivery));
        assert_eq!(self.receipt(id), Some(ReceiptResult::Failed));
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

/// How the staff index fits the staff record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndexFit {
    Fits,
    Absent,
    Stale,
    /// The staff record changes again after each build.
    AlwaysStale,
}

/// Where a build of the staff index ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuildPlace {
    Free,
    /// Each admission to the mailbox waits for this build.
    UnderMailboxLock,
}

/// A staff index that names the recipient of `scene` and records its builds.
pub(crate) struct StaffIndex<'a> {
    scene:  &'a Scene,
    fit:    Mutex<IndexFit>,
    builds: Mutex<Vec<BuildPlace>>,
}

impl<'a> StaffIndex<'a> {
    pub(crate) fn new(scene: &'a Scene, fit: IndexFit) -> Self {
        Self {
            scene,
            fit: Mutex::new(fit),
            builds: Mutex::default(),
        }
    }

    /// Changes the staff record or its index.
    pub(crate) fn change(&self, fit: IndexFit) { *self.fit.lock().unwrap() = fit; }

    /// Reads the recipient. An index that does not fit is built first, or the read fails.
    pub(crate) fn read(&self, index_build: IndexBuild) -> Result<RecipientFacts, RoutingError> {
        let fit = *self.fit.lock().unwrap();
        if fit != IndexFit::Fits {
            if index_build == IndexBuild::Forbidden {
                return Err(match fit {
                    IndexFit::Absent => RoutingError::NoIndex,
                    _ => RoutingError::StaleIndex,
                });
            }
            let folder = &self.scene.mailbox.folder;
            let place = match MailboxLock::acquire(folder, Duration::ZERO) {
                Ok(_) => BuildPlace::Free,
                Err(LockError::Busy) => BuildPlace::UnderMailboxLock,
                Err(error) => panic!("{error}"),
            };
            self.builds.lock().unwrap().push(place);
        }
        if fit != IndexFit::AlwaysStale {
            self.change(IndexFit::Fits);
        }
        Ok(self.scene.recipient.clone())
    }

    /// The builds since the last call.
    pub(crate) fn take_builds(&self) -> Vec<BuildPlace> {
        mem::take(&mut *self.builds.lock().unwrap())
    }

    /// Does `work` with a recipient that comes from this index.
    fn with_context<T>(
        &self,
        transport: &ScriptedTransport<'_>,
        now: Timestamp,
        work: impl FnOnce(&DeliveryContext<'_>) -> T,
    ) -> T {
        let read_recipient = |index_build, _: &mut Budget| self.read(index_build);
        self.scene.with_context(transport, now, |context| {
            work(&DeliveryContext {
                read_recipient: &read_recipient,
                ..*context
            })
        })
    }
}

pub(super) fn destination(native_id: &str) -> Destination {
    serde_json::from_value(json!({ "native_id": native_id, "owner": { "kind": "unlisted" } }))
        .unwrap()
}

/// Another process with the ID of this one.
pub(super) fn other_start() -> ProcessStart {
    serde_json::from_value(json!("another start")).unwrap()
}

/// The error of a delivery whose claim another process has.
pub(crate) fn done_elsewhere() -> DeliveryError { ClaimError::NotReady(DeliveryId::new()).into() }

/// The mail of `messages`. More than one message must be the oldest group of the mailbox.
pub(super) fn select(messages: &[&StoredMessage]) -> Mail {
    let priority = messages[0].priority;
    match messages {
        [message] => Mail::Message {
            id: message.id,
            priority,
        },
        _ => Mail::Oldest(priority),
    }
}

/// Checks that a delivery found its message in a claim.
pub(super) fn assert_not_waiting(result: &Result<Delivered, DeliveryError>) {
    assert!(
        matches!(
            result,
            Err(DeliveryError::Mailbox(MailboxError::Claim(
                ClaimError::NotWaiting(_)
            )))
        ),
        "{result:?}"
    );
}

/// The recipient of most scenarios.
pub(crate) fn active_recipient() -> RecipientFacts {
    RecipientFacts {
        hold:        Hold::Active,
        quiet:       QuietPeriod::Minutes(15.0),
        destination: CurrentDestination::Known(destination("codex:a")),
    }
}

pub(crate) fn arrival() -> Timestamp { fixture::time("2026-02-28T10:00:00Z") }

/// The end of the quiet period of mail that came at `arrival`.
pub(crate) fn due() -> Timestamp { arrival().plus(QUIET) }

pub(crate) fn after(seconds: u64) -> Timestamp { due().plus(Duration::from_secs(seconds)) }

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
            // The submission starts one more quiet period.
            Ok(Delivered::SlotBusy | Delivered::Postponed)
            | Err(DeliveryError::Mailbox(MailboxError::Claim(ClaimError::NotWaiting(_)))) => {},
            result => panic!("{result:?}"),
        }
    }
    assert_eq!((submitted, transport.count()), (1, 1));
    assert_eq!(scenes[0].claims().len(), 1);

    // After this period, the claim still has the message.
    let again = scenes[0].deliver(&transport, &selection, due().plus(QUIET));
    assert_not_waiting(&again);
    assert_eq!(transport.count(), 1);
}

#[test]
fn a_pause_or_a_new_prompt_postpones_the_batch() {
    let prompt = due();
    let held = |scene: &Scene, expected: Timestamp, result: Result<Delivered, DeliveryError>| {
        assert!(matches!(result, Ok(Delivered::Postponed)), "{result:?}");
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
    let version = scene.state().0.version;
    // The transport does not run, and no claim is made.
    let transport = ScriptedTransport {
        on_prove: &|| panic!("the mail has a hold"),
        ..ScriptedTransport::new()
    };
    let early = scene.deliver(&transport, &selection, arrival());
    held(&scene, due(), early);
    scene.recipient.hold = Hold::Paused;
    let result = scene.deliver(&transport, &selection, due());
    held(&scene, due(), result);
    assert_eq!(scene.state().0.version, version);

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
fn a_refusal_after_the_route_proof_stops_the_write() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_urgent("urgent", due());
    let pause = || scene.change(|schedule| schedule.refused_until = Some(after(30)));
    let transport = ScriptedTransport {
        on_prove: &pause,
        ..ScriptedTransport::new()
    };
    let result = scene.send_urgent(&transport, &message, due());
    assert!(matches!(result, Delivered::Paused(at) if at == after(30)));
    assert_eq!((transport.count(), scene.unclaimed()), (0, 1));
    assert_eq!(scene.claims(), []);
}

#[test]
fn a_second_refusal_keeps_the_longer_pause() {
    for grow in [false, true] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let message = scene.add_urgent("urgent", due());
        let delays = &scene.settings.delivery.retry_delays;
        let longer = due().plus(delays[1]);
        let other_refusal = || {
            scene.change(|schedule| schedule.refused_until = Some(longer));
            if grow {
                reserve_tests::grow_index(&scene, MAILBOX_MESSAGES - 1);
            }
        };
        let transport = ScriptedTransport {
            on_permission: &other_refusal,
            on_submit: &|budget| reserve_tests::leave(budget, WRITE_BYTES + 32_768),
            ..ScriptedTransport::with(&[REFUSED], &[])
        };
        let result = scene.send_urgent(&transport, &message, due());
        assert!(matches!(result, Delivered::Rejected(Retry::AfterRefusal(at)) if at == longer));
        let schedule = scene.state().0;
        assert_eq!(schedule.refused_until, Some(longer));
        let retry = due().plus(delays[0]);
        assert_eq!(schedule.deadlines.retry, (!grow).then_some(retry));
        scene.assert_first_attempt(retry);
    }
}

#[test]
fn a_long_retry_delay_limits_only_the_pause() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    let delay = DELAY_NOTICE + Duration::from_mins(5);
    scene.settings.delivery.retry_delays = vec![delay];
    let message = scene.add_urgent("urgent", due());
    // A pause beyond the notice limit is invalid even when the retry delay is longer.
    scene.change(|schedule| schedule.refused_until = Some(due().plus(delay)));
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    let result = scene.send_urgent(&transport, &message, due());
    let until = due().plus(DELAY_NOTICE);
    assert!(matches!(result, Delivered::Rejected(Retry::AfterRefusal(at)) if at == until));
    assert_eq!(scene.state().0.refused_until, Some(until));
    scene.assert_first_attempt(due().plus(delay));
}

#[test]
fn a_pause_beyond_the_longest_retry_delay_keeps_no_mail() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_urgent("urgent", due());
    let longest = *scene.settings.delivery.retry_delays.iter().max().unwrap();
    scene.change(|schedule| schedule.refused_until = Some(after(1).plus(longest)));
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let result = scene.send_urgent(&transport, &message, due());
    assert!(matches!(result, Delivered::Confirmed));
    scene.assert_delivered(&[message.id]);
}

#[test]
fn a_new_conversation_of_the_recipient_stops_the_write() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::new();
    let calls = Cell::new(0);
    let read_recipient = |_: IndexBuild, _: &mut Budget| {
        calls.set(calls.get() + 1);
        let native_id = if calls.get() == 1 {
            "codex:a"
        } else {
            "codex:b"
        };
        Ok(RecipientFacts {
            destination: CurrentDestination::Known(destination(native_id)),
            ..scene.recipient.clone()
        })
    };
    let result = scene.with_context(&transport, due(), |context| {
        let context = DeliveryContext {
            read_recipient: &read_recipient,
            ..*context
        };
        delivery::deliver(&context, select(&[&message]), &mut fixture::budget())
    });
    assert!(matches!(result, Ok(Delivered::Postponed)), "{result:?}");
    assert_eq!(transport.count(), 0);
    let (schedule, index) = scene.state();
    assert_eq!(schedule.deadlines.delivery, Some(due()));
    assert_eq!(index.entries[0].state, EntryState::Pending);
}

/// Checks that an index with the new state `fit` before the write postpones the mail.
fn assert_postponed_after(fit: IndexFit) {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_urgent("body", arrival());
    let selection = select(&[&message]);
    let index = StaffIndex::new(&scene, IndexFit::Fits);
    let change = || index.change(fit);
    let transport = ScriptedTransport {
        on_prove: &change,
        ..ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed])
    };
    let result = index.with_context(&transport, arrival(), |context| {
        delivery::deliver(context, selection, &mut fixture::budget())
    });
    assert_eq!(index.take_builds(), []);
    assert!(matches!(result, Ok(Delivered::Postponed)), "{result:?}");
    assert_eq!(transport.count(), 0);
    assert_eq!(scene.claims(), []);
    assert_eq!(scene.unclaimed(), 1);

    // The next delivery builds the index before it takes the lock.
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let result = index.with_context(&transport, arrival(), |context| {
        delivery::deliver(context, selection, &mut fixture::budget())
    });
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
    assert_eq!(index.take_builds(), [BuildPlace::Free]);
    scene.assert_delivered(&[message.id]);
}

#[test]
fn a_stale_index_before_the_write_postpones_the_mail_and_starts_no_build() {
    assert_postponed_after(IndexFit::Stale);
}

#[test]
fn an_absent_index_before_the_write_postpones_the_mail_and_starts_no_build() {
    assert_postponed_after(IndexFit::Absent);
}

#[test]
fn a_stale_index_before_the_write_of_a_retry_uses_no_attempt() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (delivery, _) = scene.refuse_new();

    let index = StaffIndex::new(&scene, IndexFit::Fits);
    let change = || index.change(IndexFit::Stale);
    let transport = ScriptedTransport {
        on_prove: &change,
        ..ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed])
    };
    let result = index.with_context(&transport, after(30), |context| {
        delivery::retry(context, delivery, &mut fixture::budget())
    });
    assert_eq!(index.take_builds(), []);
    assert!(matches!(result, Ok(Delivered::Postponed)), "{result:?}");
    assert_eq!(transport.count(), 0);
    // The retry is due at once, and not after the repair interval.
    scene.assert_first_attempt(after(30));
}

/// Checks when a retry goes again after it finds under the lock the recipient of `change` and a
/// prompt at `prompt`. It used no attempt.
fn assert_goes_again(
    change: impl FnOnce(&mut RecipientFacts),
    prompt: Option<Timestamp>,
    expected: impl FnOnce(&Settings) -> Timestamp,
) {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (delivery, _) = scene.refuse_new();

    let mut changed = scene.recipient.clone();
    change(&mut changed);
    let read_recipient = |index_build, _: &mut Budget| {
        Ok(match index_build {
            IndexBuild::Allowed => scene.recipient.clone(),
            // Only the read under the lock permits no build.
            IndexBuild::Forbidden => changed.clone(),
        })
    };
    let on_prove = || {
        if let Some(prompt) = prompt {
            scene.record_prompt(prompt);
        }
    };
    let transport = ScriptedTransport {
        on_prove: &on_prove,
        ..ScriptedTransport::new()
    };
    let result = scene.with_context(&transport, after(30), |context| {
        let context = DeliveryContext {
            read_recipient: &read_recipient,
            ..*context
        };
        delivery::retry(&context, delivery, &mut fixture::budget())
    });
    assert!(matches!(result, Ok(Delivered::Postponed)), "{result:?}");
    assert_eq!(transport.count(), 0);
    scene.assert_first_attempt(expected(&scene.settings));
}

#[test]
fn a_retry_that_cannot_go_under_the_lock_does_not_wait_for_its_delay_again() {
    let now = after(30);
    assert_goes_again(
        |recipient| recipient.destination = CurrentDestination::Known(destination("codex:b")),
        None,
        |_| now,
    );
    assert_goes_again(|recipient| recipient.hold = Hold::Paused, None, |_| now);
    // The quiet period after this prompt ends before a second delay does.
    let prompt = arrival().plus(Duration::from_secs(40));
    assert_goes_again(|_| {}, Some(prompt), |_| after(40));
    assert_goes_again(
        |recipient| recipient.destination = CurrentDestination::None,
        None,
        |settings| now.plus(settings.repair_interval),
    );
}

/// Checks that the mailbox refused a writer that lost it to a transfer.
fn assert_superseded(result: &Result<Delivered, DeliveryError>) {
    assert!(
        matches!(
            result,
            Err(DeliveryError::Mailbox(MailboxError::Schedule(_)))
        ),
        "{result:?}"
    );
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
    assert_superseded(&scene.deliver(&transport, &select(&[&message]), due()));
    assert_eq!(transport.count(), 0);
    // The mailbox belongs to another writer, so the claim stays as it is.
    assert!(matches!(scene.claims()[..], [StoredClaim::Prepared(_)]));
}

#[test]
fn a_transfer_refuses_the_check_of_the_old_writer() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transfer = || scene.change(|schedule| schedule.writer_generation += 1);
    let transport = ScriptedTransport {
        on_write: &transfer,
        ..ScriptedTransport::new()
    };
    assert_superseded(&scene.deliver(&transport, &select(&[&message]), due()));
    let claims = scene.claims();
    let [StoredClaim::Submitting(claim)] = &claims[..] else {
        panic!("{claims:?}");
    };
    assert_eq!(claim.sent.checks_done, 0);
}

#[test]
fn a_transfer_after_the_read_of_a_claim_refuses_its_check() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::new();
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let (generation, before) = (scene.generation(), scene.claims());
    let old = before[0].clone();
    scene.change(|schedule| schedule.writer_generation += 1);
    let result = scene.with_context(&transport, after(30), |context| {
        context.check_claim(old, generation, &mut fixture::budget())
    });
    assert_superseded(&result);
    assert_eq!(scene.claims(), before);
}

#[test]
fn a_slow_check_keeps_the_later_checks_and_their_bytes() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::new();
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let (old, generation) = (scene.claims().remove(0), scene.generation());
    let last = scene.last_check();
    for now in [last, last.plus(Duration::from_secs(10))] {
        scene.check(&transport, scene.delivery(), now).unwrap();
    }
    let stored = || {
        let claims = scene.claims();
        let [StoredClaim::Uncertain(claim)] = &claims[..] else {
            panic!("{claims:?}");
        };
        (claim.sent.checks_done, claim.sent.read_bytes_left)
    };
    let (checks_done, bytes_left) = stored();
    let claim_bytes = reserve::length(&recovery_tests::claim_file(&scene)).unwrap();
    let state_bytes = SCHEDULE_HEAD_BYTES + claim_bytes;
    let StoredClaim::Submitting(submitting) = &old else {
        panic!("{old:?}");
    };
    let budget = &mut Budget {
        reads: ReadAllowance::new(submitting.sent.read_bytes_left),
        ..fixture::budget()
    };

    // This check read the claim before the two others and ends after them.
    let result = scene.with_context(&transport, after(30), |context| {
        context.check_claim(old, generation, budget)
    });
    assert!(matches!(result, Ok(Delivered::Uncertain)), "{result:?}");
    assert_eq!(stored(), (checks_done, bytes_left - state_bytes));
}

#[test]
fn each_check_starts_where_the_last_one_stopped() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let starts = Mutex::new(Vec::new());
    let next = Mutex::new(VecDeque::from(["codex:b", "codex:c", "codex:c", "codex:d"]));
    let move_route = |checked: &mut ProvenRoute, _: &mut Budget| {
        starts.lock().unwrap().push(checked.clone());
        *checked = route(next.lock().unwrap().pop_front().unwrap());
    };
    let transport = ScriptedTransport {
        on_check: &move_route,
        ..ScriptedTransport::new()
    };
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let delivery = scene.delivery();
    // The last check makes the delivery uncertain, and a later check can still come.
    let last = scene.last_check();
    for now in [
        scene.later_checks()[0],
        last,
        last.plus(Duration::from_secs(10)),
    ] {
        scene.check(&transport, delivery, now).unwrap();
    }
    assert_eq!(
        *starts.lock().unwrap(),
        ["codex:a", "codex:b", "codex:c", "codex:c"].map(route)
    );
    assert_eq!(scene.stored_route(), route("codex:d"));
}

#[test]
fn a_check_that_does_not_move_the_route_keeps_a_later_one() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    scene
        .deliver(&ScriptedTransport::new(), &select(&[&message]), due())
        .unwrap();
    let delivery = scene.delivery();
    let moving = ScriptedTransport {
        on_check: &|checked, _| *checked = route("codex:b"),
        ..ScriptedTransport::new()
    };
    // Another process completes its check during this one.
    let other_check = |_: &mut ProvenRoute, _: &mut Budget| {
        scene.check(&moving, delivery, after(30)).unwrap();
    };
    let transport = ScriptedTransport {
        on_check: &other_check,
        ..ScriptedTransport::new()
    };
    scene.check(&transport, delivery, after(30)).unwrap();
    assert_eq!(scene.stored_route(), route("codex:b"));
}

#[test]
fn a_check_that_loses_its_claim_stores_no_route() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    scene
        .deliver(&ScriptedTransport::new(), &select(&[&message]), due())
        .unwrap();
    // Another process submits the next attempt during the check.
    let lose_claim = |checked: &mut ProvenRoute, _: &mut Budget| {
        *checked = route("codex:b");
        let Some(StoredClaim::Submitting(mut claim)) = scene.claims().pop() else {
            panic!("the claim has another state");
        };
        claim.facts.attempt = claim.facts.attempt.saturating_add(1);
        let lock = scene.mailbox.lock(&fixture::budget()).unwrap();
        StoredClaim::from(claim).save(&lock).unwrap();
    };
    let transport = ScriptedTransport {
        on_check: &lose_claim,
        ..ScriptedTransport::new()
    };
    let result = scene.check(&transport, scene.delivery(), after(30));
    assert!(matches!(result, Ok(Delivered::Submitted)), "{result:?}");
    assert_eq!(scene.stored_route(), route("codex:a"));
}

#[test]
fn the_check_ages_add_checks_and_all_checks_share_the_bytes_of_the_attempt() {
    let fixture = Fixture::new();
    let defaults = fixture::settings(fixture.root());
    let mut ages = defaults.receipts.check_ages;
    ages.push(*ages.last().unwrap() + Duration::from_mins(1));
    // Full checks before the last check age need all bytes of the attempt.
    // The mailbox records and settings file use some bytes. The last of these checks gets the rest.
    let check_bytes = defaults.delivery.read_bytes / (ages.len() as u64 - 1);
    let seconds: Vec<_> = ages.iter().map(|age| age.as_secs().to_string()).collect();
    let file = format!(
        "courier.receipt.check_age_seconds={}\ncourier.receipt.check_bytes={check_bytes}\n",
        seconds.join(" ")
    );
    fs::write(fixture.root().join("send.conf"), &file).unwrap();
    let scene = Scene::open(fixture.root());
    let settings = &scene.settings;
    assert_eq!(settings.receipts.check_ages, ages);
    assert_eq!(settings.receipts.check_bytes, check_bytes);
    assert_eq!(settings.bytes_read, file.len() as u64);

    let message = scene.add_new("body", arrival());
    let reads = Mutex::new(Vec::new());
    // Each check uses all its bytes and moves its position.
    let read_all = |checked: &mut ProvenRoute, budget: &mut Budget| {
        budget.reads.debit(u64::MAX);
        let number = {
            let mut reads = reads.lock().unwrap();
            reads.push(budget.reads.used());
            reads.len()
        };
        *checked = route(&format!("codex:{number}"));
    };
    let transport = ScriptedTransport {
        on_check: &read_all,
        ..ScriptedTransport::new()
    };
    let delivered = scene.deliver_in_attempt(&transport, &select(&[&message]), due());
    assert!(
        matches!(delivered, Ok(Delivered::Submitted)),
        "{delivered:?}"
    );
    let delivery = scene.delivery();
    let bytes_left = || {
        let claims = scene.claims();
        let [StoredClaim::Submitting(claim)] = &claims[..] else {
            panic!("{claims:?}");
        };
        claim.sent.read_bytes_left
    };
    let body = fs::metadata(scene.body_file(message.id)).unwrap().len();
    let reserve = Reserve::of(&scene.mailbox.folder, 1, body, settings).unwrap();
    let checks = scene.later_checks();
    let (after_last, checks) = checks.split_last().unwrap();
    let (last, others) = checks.split_last().unwrap();
    for now in others {
        let before = bytes_left();
        let result = scene.check(&transport, delivery, *now);
        assert!(matches!(result, Ok(Delivered::Submitted)), "{result:?}");
        // The process of each check reads the settings file and the records of its claim again.
        let read = *reads.lock().unwrap().last().unwrap();
        let used = before - bytes_left();
        assert!(used > read + settings.bytes_read + body, "{used}");
        assert!(used <= read + reserve.start(), "{used}");
    }
    // This check uses the bytes up, so it is the last one, and the claim keeps its position.
    let result = scene.check(&transport, delivery, *last);
    assert!(matches!(result, Ok(Delivered::Uncertain)), "{result:?}");
    let before = reads.lock().unwrap().clone();
    assert_eq!(before.len(), ages.len() - 1);
    let (rest, full) = before.split_last().unwrap();
    assert!(full.iter().all(|read| *read == check_bytes), "{before:?}");
    assert!((1..check_bytes).contains(rest), "{before:?}");
    assert!(before.iter().sum::<u64>() <= settings.delivery.read_bytes);

    // One more check has no bytes. It reads nothing, and the claim stays with its position.
    let result = scene.check(&transport, delivery, *after_last);
    assert!(matches!(result, Ok(Delivered::Uncertain)), "{result:?}");
    assert_eq!(*reads.lock().unwrap(), before);
    assert_eq!(scene.delivery(), delivery);
    assert_eq!(
        scene.stored_route(),
        route(&format!("codex:{}", before.len()))
    );
}

#[test]
fn a_check_finds_an_input_behind_more_records_than_one_check_reads() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    scene.settings.routes.claude = RouteState::On;
    // The bytes end a check here, and not the time.
    scene.settings.receipts.check_timeout = fixture::WAIT;
    let message = scene.add_new("body", arrival());

    let transcript = fixture.root().join("transcript.jsonl");
    fs::write(&transcript, "").unwrap();
    let cursor = file_tail::cursor_at_end(&transcript, &mut fixture::budget()).unwrap();
    let start: ProvenRoute = serde_json::from_value(json!({
        "kind": "claude",
        "session": "session:a",
        "process": ProcessIdentity::current(&mut fixture::budget()).unwrap(),
        "courier": {
            "staff_id": "s00000000001",
            "session": "session:courier",
            "machine": "natedev",
            "generation": 1,
        },
        "cursor": cursor,
    }))
    .unwrap();
    // The first check gives the claim its place in the transcript.
    let start_in_transcript =
        |checked: &mut ProvenRoute, _: &mut Budget| checked.clone_from(&start);
    let scripted = ScriptedTransport {
        on_check: &start_in_transcript,
        ..ScriptedTransport::new()
    };
    let delivered = scene.deliver_in_attempt(&scripted, &select(&[&message]), due());
    assert!(
        matches!(delivered, Ok(Delivered::Submitted)),
        "{delivered:?}"
    );

    let text = scripted.submitted.lock().unwrap()[0].text.clone();
    let input = json!({
        "type": "user",
        "sessionId": "a",
        "isSidechain": false,
        "message": {
            "content": format!("<cross-session-message>\n{text}\n</cross-session-message>"),
        },
        "origin": { "kind": "peer" },
    });
    let record = format!("\"{}\"\n", "a".repeat(1_000));
    let check_bytes = usize::try_from(scene.settings.receipts.check_bytes).unwrap();
    let earlier = record.repeat(check_bytes / record.len() + 1);
    fs::write(&transcript, format!("{earlier}{input}\n")).unwrap();

    let claude = transport::for_family(Family::Claude, &scene.settings).unwrap();
    let delivery = scene.delivery();
    let checks = scene.later_checks();
    let check = |now: Timestamp| {
        scene.with_context(&scripted, now, |context| {
            let context = DeliveryContext {
                transport: claude.as_ref(),
                ..*context
            };
            delivery::check(&context, delivery)
        })
    };
    let first = check(checks[0]);
    assert!(matches!(first, Ok(Delivered::Submitted)), "{first:?}");
    assert_ne!(scene.stored_route(), start);
    let second = check(checks[1]);
    assert!(matches!(second, Ok(Delivered::Confirmed)), "{second:?}");
    scene.assert_delivered(&[message.id]);
}

#[test]
fn a_slot_that_becomes_free_before_the_waiting_entry_is_used() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let slots = scene.take_slots();
    // The first flush of the delivery belongs to its entry in the waiting list.
    fixture::at_next_flush(|| drop(slots));
    let transport = ScriptedTransport::new();
    let result = scene.deliver(&transport, &select(&[&message]), due());
    assert!(matches!(result, Ok(Delivered::Submitted)), "{result:?}");
    assert_eq!(transport.count(), 1);
    let waiting = scene
        .slots
        .oldest_waiting(Priority::Routine, &mut fixture::budget())
        .unwrap();
    assert_eq!(waiting, None);
}

#[test]
fn a_late_rejection_ends_the_doubt_about_its_attempt() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let finds_nothing = ScriptedTransport::new();
    let last_check = || {
        let checked = scene.check(&finds_nothing, scene.delivery(), scene.last_check());
        assert!(matches!(checked, Ok(Delivered::Uncertain)), "{checked:?}");
    };
    let transport = ScriptedTransport {
        on_permission: &last_check,
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    let result = scene.deliver(&transport, &select(&[&message]), due());
    assert!(
        matches!(result, Ok(Delivered::Rejected(Retry::AfterRefusal(until))) if until == after(30)),
        "{result:?}"
    );
    assert_eq!(scene.next_attempt(), NextAttempt::At(after(30)));
    let (schedule, _) = scene.state();
    assert_eq!(schedule.deadlines.retry, Some(after(30)));
    assert_eq!(schedule.notices.len(), 0);
    assert_eq!(schedule.deadlines.notice, None);
}

#[test]
fn a_rejection_of_an_older_attempt_changes_nothing() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let next_attempt = || {
        let Some(StoredClaim::Submitting(claim)) = scene.claims().pop() else {
            panic!("the claim has another state");
        };
        let mut facts = claim.facts;
        facts.attempt = facts.attempt.saturating_add(1);
        let lock = scene.mailbox.lock(&fixture::budget()).unwrap();
        StoredClaim::from(PreparedClaim {
            facts,
            earlier: EarlierAttempt::Failed(Cause::new(RejectionReason::Refused)),
        })
        .save(&lock)
        .unwrap();
    };
    let transport = ScriptedTransport {
        on_permission: &next_attempt,
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    let result = scene.deliver(&transport, &select(&[&message]), due());
    let claims = scene.claims();
    let [StoredClaim::Prepared(claim)] = &claims[..] else {
        panic!("{result:?}, {claims:?}");
    };
    assert_eq!(claim.facts.attempt.get(), 2);
}

#[test]
fn a_check_of_an_older_claim_changes_nothing() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let read = Mutex::new(Vec::new());
    let read_claims = || {
        let claims = scene.claims();
        *read.lock().unwrap() = claims;
    };
    let transport = ScriptedTransport {
        on_permission: &read_claims,
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    // This process read the claim before the rejection.
    let old = read.lock().unwrap().remove(0);
    let generation = scene.generation();
    let check_old = || {
        scene.with_context(&ScriptedTransport::new(), scene.last_check(), |context| {
            context.check_claim(old.clone(), generation, &mut fixture::budget())
        })
    };

    let rejected = scene.claims();
    let result = check_old();
    assert_eq!(scene.claims(), rejected, "{result:?}");
    assert!(matches!(result, Ok(Delivered::Rejected(_))), "{result:?}");
    assert_eq!(scene.next_attempt(), NextAttempt::At(after(30)));

    let during_retry = || {
        let prepared = scene.claims();
        let result = check_old();
        assert_eq!(scene.claims(), prepared, "{result:?}");
        assert!(
            matches!(&result, Err(error) if error.is_done_elsewhere()),
            "{result:?}"
        );
    };
    let transport = ScriptedTransport {
        on_prove: &during_retry,
        ..ScriptedTransport::new()
    };
    let retried = scene.retry(&transport, scene.delivery(), after(90));
    assert!(matches!(retried, Ok(Delivered::Submitted)), "{retried:?}");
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
        matches!(first, Delivered::Rejected(Retry::AfterRefusal(until)) if until == after(30)),
        "{first:?}"
    );
    assert_eq!(scene.next_attempt(), NextAttempt::At(after(30)));
    let delivery = scene.delivery();
    for (seconds, later) in [(30, 90), (90, 210)] {
        assert_eq!(scene.state().0.deadlines.retry, Some(after(seconds)));
        let early = scene
            .retry(&transport, delivery, after(seconds - 1))
            .unwrap();
        assert!(
            matches!(early, Delivered::Rejected(Retry::Automatic)),
            "{early:?}"
        );
        let again = scene.retry(&transport, delivery, after(seconds)).unwrap();
        assert!(
            matches!(again, Delivered::Rejected(Retry::AfterRefusal(until)) if until == after(later)),
            "{again:?}"
        );
        assert_eq!(scene.next_attempt(), NextAttempt::At(after(later)));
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
    let (delivery, transport) = scene.refuse_new();
    let assert_first_attempt = |scene: &Scene, retry_at: Timestamp| {
        scene.assert_first_attempt(retry_at);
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
    let repair_time = after(30).plus(scene.settings.repair_interval);
    assert_first_attempt(&scene, repair_time);

    let unused = ScriptedTransport {
        on_prove: &|| panic!("the retry has a hold"),
        ..ScriptedTransport::new()
    };
    scene.recipient.hold = Hold::Paused;
    let paused = scene.retry(&unused, delivery, repair_time).unwrap();
    assert!(matches!(paused, Delivered::Postponed), "{paused:?}");
    assert_first_attempt(&scene, repair_time);

    scene.recipient.hold = Hold::Active;
    scene.record_prompt(after(300));
    let prompt_end = after(300).plus(QUIET);
    let prompted = scene.retry(&unused, delivery, repair_time).unwrap();
    assert!(matches!(prompted, Delivered::Postponed), "{prompted:?}");
    assert_first_attempt(&scene, prompt_end);

    scene.recipient.destination = CurrentDestination::None;
    let absent = scene.retry(&transport, delivery, prompt_end).unwrap();
    assert!(
        matches!(absent, Delivered::RouteRefused(RouteError::NotLive)),
        "{absent:?}"
    );
    assert_first_attempt(&scene, prompt_end.plus(scene.settings.repair_interval));
    assert_eq!(transport.count(), 1);
}

#[test]
fn a_routine_retry_waits_for_an_unsettled_prompt() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let (delivery, transport) = scene.refuse_new();
    let at = after(20);
    scene.change(|schedule| {
        schedule.add_hold(PromptHold {
            thread: "01900000-0000-7000-8000-000000000001".to_owned(),
            turn: "turn-1".to_owned(),
            at,
            digest: Checksum::of("Read the report."),
        });
    });

    let result = scene.retry(&transport, delivery, after(30)).unwrap();
    assert!(matches!(result, Delivered::Postponed), "{result:?}");
    scene.assert_first_attempt(at.plus(QUIET));
    assert_eq!(scene.state().0.deadlines.retry, Some(at.plus(QUIET)));
    assert_eq!(transport.count(), 1);
}

#[test]
fn a_retry_that_loses_a_message_keeps_the_cause_of_its_first_attempt() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let [lost, kept] = ["lost", "kept"].map(|body| scene.add_new(body, arrival()));
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    scene
        .deliver(&transport, &select(&[&lost, &kept]), due())
        .unwrap();
    let delivery = scene.delivery();

    fs::remove_file(scene.body_file(lost.id)).unwrap();
    let refusing = ScriptedTransport {
        proof: Proof::Refused,
        ..ScriptedTransport::new()
    };
    let refused = scene.retry(&refusing, delivery, after(30)).unwrap();
    assert!(
        matches!(refused, Delivered::RouteRefused(RouteError::NoServer)),
        "{refused:?}"
    );
    let claim = StoredClaim::read(&scene.mailbox, delivery, &mut fixture::budget()).unwrap();
    let StoredClaim::Rejected(claim) = claim else {
        panic!("{claim:?}");
    };
    assert_eq!(claim.facts.messages, [kept.id]);
    assert_eq!(claim.facts.attempt.get(), 1);
    assert_eq!(claim.cause, Cause::new(RejectionReason::Refused));
}

#[test]
fn a_smaller_prepared_retry_has_the_cause_of_its_first_attempt_in_its_file() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let messages = ["first", "second"].map(|body| scene.add_new(body, arrival()));
    let transport = ScriptedTransport::with(&[REFUSED], &[]);
    scene
        .deliver(&transport, &select(&messages.each_ref()), due())
        .unwrap();
    let Some(StoredClaim::Rejected(rejected)) = scene.claims().pop() else {
        panic!("the first attempt was not refused");
    };

    let budget = &mut fixture::budget();
    let smaller = {
        let lock = scene.mailbox.lock(budget).unwrap();
        let terms = Terms {
            settings: &scene.settings,
            now:      after(30),
            quiet:    QUIET,
        };
        let mut books = Books::open(&scene.mailbox, &lock, terms, budget).unwrap();
        let retry = rejected.retry(
            destination("codex:a"),
            ProcessIdentity::current(budget).unwrap(),
        );
        books.save(retry.clone()).unwrap();
        let smaller = books.shrink(retry, 1, budget).unwrap();
        books.commit(budget).unwrap();
        smaller
    };
    assert_eq!(smaller.facts.messages, [messages[0].id]);
    let cause = Cause::new(RejectionReason::Refused);
    assert_eq!(smaller.earlier, EarlierAttempt::Failed(cause));
    let file = fs::read(recovery_tests::claim_file(&scene)).unwrap();
    let file: Value = serde_json::from_slice(&file).unwrap();
    assert_eq!(
        (&file["state"], &file["attempt"], &file["cause"]),
        (
            &json!("prepared"),
            &json!(2),
            &json!("the recipient refused the message")
        )
    );
    assert_eq!(scene.claims(), [StoredClaim::from(smaller)]);
}

#[test]
fn too_many_session_record_bytes_use_no_attempt_at_the_last_retry() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    // The first retry is the last attempt, so a normal rejection ends the delivery.
    scene.settings.delivery.retry_delays = vec![Duration::from_secs(30)];
    let (delivery, _) = scene.refuse_new();
    // The transport finds this before it asks for the permission to write.
    let transport = ScriptedTransport {
        asks: Asks::Never,
        ..ScriptedTransport::with(
            &[SubmitResult::Rejected(
                RejectionReason::SessionRecordsTooLarge(131_072),
            )],
            &[],
        )
    };

    let refused = scene.retry(&transport, delivery, after(30)).unwrap();
    assert!(
        matches!(
            refused,
            Delivered::RouteRefused(RouteError::SessionRecordsTooLarge(131_072))
        ),
        "{refused:?}"
    );
    let repair_time = after(30).plus(scene.settings.repair_interval);
    scene.assert_first_attempt(repair_time);
    let (schedule, _) = scene.state();
    assert_eq!(schedule.deadlines.retry, Some(repair_time));
    assert_eq!(schedule.notices.len(), 0);
    assert_eq!(scene.files(PENDING_FOLDER), 1);
}

#[test]
fn a_refusal_at_the_limit_uses_no_attempt_and_makes_no_notice() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let selection = select(&[&message]);
    let transport = ScriptedTransport::with(
        &[
            SubmitResult::Later(after(3)),
            REFUSED,
            SubmitResult::Later(after(40)),
        ],
        &[ReceiptCheck::Confirmed],
    );

    let first = scene.deliver(&transport, &selection, due()).unwrap();
    assert!(
        matches!(first, Delivered::Later(free) if free == after(3)),
        "{first:?}"
    );
    assert_eq!((transport.count(), scene.unclaimed()), (0, 1));
    assert_eq!(scene.claims(), []);
    assert_eq!(scene.files(PENDING_FOLDER), 1);
    assert_eq!(scene.state().0.notices.len(), 0);

    // The next attempt is the first one that counts.
    let refused = scene.deliver(&transport, &selection, after(3)).unwrap();
    assert!(
        matches!(refused, Delivered::Rejected(Retry::AfterRefusal(until)) if until == after(33)),
        "{refused:?}"
    );
    scene.assert_first_attempt(after(33));

    let delivery = scene.delivery();
    let retry = scene.retry(&transport, delivery, after(33)).unwrap();
    assert!(
        matches!(retry, Delivered::Later(free) if free == after(40)),
        "{retry:?}"
    );
    scene.assert_first_attempt(after(40));
    let (schedule, _) = scene.state();
    assert_eq!(schedule.deadlines.retry, Some(after(40)));
    assert_eq!(schedule.notices.len(), 0);
    assert_eq!(transport.count(), 1);

    let last = scene.retry(&transport, delivery, after(40)).unwrap();
    assert!(matches!(last, Delivered::Confirmed), "{last:?}");
    assert_eq!(transport.count(), 2);
    scene.assert_delivered(&[message.id]);
}

#[test]
fn a_message_that_the_queue_accepted_waits_for_its_proof() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("first", arrival());
    let transport = ScriptedTransport::with(
        &[SubmitResult::Submitted],
        &[ReceiptCheck::NotFound, ReceiptCheck::Confirmed],
    );
    let delivered = scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    assert!(matches!(delivered, Delivered::Submitted), "{delivered:?}");
    let delivery = scene.delivery();
    let first_check = scene.later_checks()[0];
    let checked = scene.check(&transport, delivery, first_check).unwrap();
    assert!(matches!(checked, Delivered::Confirmed), "{checked:?}");
    assert_eq!(transport.count(), 1);
    scene.assert_delivered(&[message.id]);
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
            // The input still waits, so this answer changes nothing.
            ReceiptCheck::Queued,
        ],
    );
    let delivered = scene
        .deliver(&transport, &select(&[&first]), due())
        .unwrap();
    assert!(matches!(delivered, Delivered::Submitted), "{delivered:?}");
    let delivery = scene.delivery();
    let checks = scene.later_checks();
    // A check with no proof stores only its claim, and the pass sets the deadline after it.
    let set_deadline = |now| {
        recovery_tests::recover(&scene, now, cleanup_tests::limit(&scene)).unwrap();
    };
    set_deadline(due());
    assert_eq!(scene.state().0.deadlines.receipt_check, Some(checks[0]));
    for (now, next) in checks.iter().zip(&checks[1..]) {
        let result = scene.check(&transport, delivery, *now).unwrap();
        assert!(matches!(result, Delivered::Submitted), "{result:?}");
        set_deadline(*now);
        let (schedule, _) = scene.state();
        assert_eq!(schedule.deadlines.receipt_check, Some(*next));
        assert_eq!(schedule.notices.len(), 0);
    }
    let last = scene.last_check();
    let ended = scene.check(&transport, delivery, last).unwrap();
    assert!(matches!(ended, Delivered::Uncertain), "{ended:?}");

    let (schedule, index) = scene.state();
    assert_eq!(schedule.deadlines.receipt_check, None);
    assert_eq!(
        json!(schedule.notices),
        json!([{
            "condition": { "kind": "uncertain", "delivery": delivery },
            "since": last,
            "state": "open",
        }])
    );
    assert_eq!(index.entries[0].state, EntryState::Claimed(delivery));
    assert_eq!(scene.files(PENDING_FOLDER), 1);

    // The pass that submits the mail ends with this step.
    scene.change(|schedule| schedule.restore_delivery(&index, QUIET));
    let after_last = |seconds| last.plus(Duration::from_secs(seconds));
    let later = scene.add_new("later", after_last(100));
    let later_due = Some(after_last(100).plus(QUIET));
    assert_eq!(scene.state().0.deadlines.delivery, later_due);
    let still = scene.check(&transport, delivery, after_last(200)).unwrap();
    assert!(matches!(still, Delivered::Uncertain), "{still:?}");
    assert_eq!(scene.state().0.notices.len(), 1);

    transport
        .checks
        .lock()
        .unwrap()
        .push_back(ReceiptCheck::Confirmed);
    let late = scene.check(&transport, delivery, after_last(600)).unwrap();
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
fn an_input_between_two_checks_is_confirmed_with_no_notice() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::new();
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let delivery = scene.delivery();
    let input = after(100);
    let checks = scene.later_checks();
    let (before, later) = checks.split_at(checks.partition_point(|check| *check < input));
    assert_eq!(later[0], after(300));
    for now in before {
        let result = scene.check(&transport, delivery, *now).unwrap();
        assert!(matches!(result, Delivered::Submitted), "{result:?}");
    }
    assert_eq!(scene.state().0.notices.len(), 0);

    transport
        .checks
        .lock()
        .unwrap()
        .push_back(ReceiptCheck::Confirmed);
    let result = scene.check(&transport, delivery, later[0]).unwrap();
    assert!(matches!(result, Delivered::Confirmed), "{result:?}");
    scene.assert_delivered(&[message.id]);
}

/// Changes the message file of a submission. Each check then counts and looks for nothing.
fn assert_ends_in_doubt(change: impl FnOnce(StoredMessage, &Path)) {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::NotFound]);
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let delivery = scene.delivery();
    let path = scene.body_file(message.id);
    change(message, &path);

    let confirms = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let checks = scene.later_checks();
    let (last, others) = checks.split_last().unwrap();
    for now in others {
        let result = scene.check(&confirms, delivery, *now).unwrap();
        assert!(matches!(result, Delivered::Submitted), "{result:?}");
    }
    let ended = scene.check(&confirms, delivery, *last).unwrap();
    assert!(matches!(ended, Delivered::Uncertain), "{ended:?}");
    assert_eq!(confirms.checks.lock().unwrap().len(), 1);
    let (schedule, _) = scene.state();
    assert_eq!(schedule.deadlines.receipt_check, None);
    assert_eq!(
        json!(schedule.notices),
        json!([{
            "condition": { "kind": "uncertain", "delivery": delivery },
            "since": last,
            "state": "open",
        }])
    );
}

#[test]
fn a_text_that_changed_is_never_looked_for() {
    assert_ends_in_doubt(|mut message, path| {
        "other".clone_into(&mut message.body);
        fs::write(path, pending::to_bytes(&message).unwrap()).unwrap();
    });
}

#[test]
fn a_submission_with_no_message_file_ends_in_doubt() {
    assert_ends_in_doubt(|_, path| fs::remove_file(path).unwrap());
}

#[test]
fn a_submission_with_a_damaged_message_file_ends_in_doubt() {
    assert_ends_in_doubt(|_, path| fs::write(path, "{").unwrap());
    assert_ends_in_doubt(|mut message, path| {
        message.id = MessageId::new();
        fs::write(path, pending::to_bytes(&message).unwrap()).unwrap();
    });
}

#[test]
fn a_check_that_the_system_stops_does_not_count() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport = ScriptedTransport::new();
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let stored = || {
        let claims = scene.claims();
        let [StoredClaim::Submitting(claim)] = &claims[..] else {
            panic!("{claims:?}");
        };
        (claim.sent.checks_done, claim.sent.read_bytes_left)
    };
    let (checks_done, bytes_left) = stored();
    fixture::make_unreadable(&scene.body_file(message.id));
    let result = scene.check(&transport, scene.delivery(), after(30));
    assert!(
        matches!(
            result,
            Err(DeliveryError::Mailbox(MailboxError::Pending(_)))
        ),
        "{result:?}"
    );
    // Its bytes count before it starts.
    let after = stored();
    assert_eq!(after.0, checks_done);
    assert!(after.1 < bytes_left, "{after:?}");
}

#[test]
fn a_check_of_a_claim_that_ended_elsewhere_is_done() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let transport =
        ScriptedTransport::with(&[], &[ReceiptCheck::NotFound, ReceiptCheck::Confirmed]);
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let (old, generation) = (scene.claims().remove(0), scene.generation());
    let delivery = scene.delivery();
    scene.check(&transport, delivery, after(30)).unwrap();
    scene.assert_delivered(&[message.id]);

    // This pass read the claim before the other one completed it.
    let result = scene.with_context(&transport, after(30), |context| {
        context.check_claim(old, generation, &mut fixture::budget())
    });
    assert!(
        matches!(&result, Err(error) if error.is_done_elsewhere()),
        "{result:?}"
    );
    let result = scene.check(&transport, delivery, after(30));
    assert!(
        matches!(&result, Err(error) if error.is_done_elsewhere()),
        "{result:?}"
    );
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
    let after_last = scene.last_check().plus(Duration::from_secs(10));
    let late = scene.check(&transport, delivery, after_last).unwrap();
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
    assert!(matches!(result, Delivered::Uncertain), "{result:?}");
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

    scene.recipient.destination = CurrentDestination::None;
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
        matches!(result, Delivered::Rejected(Retry::OwnerReview)),
        "{result:?}"
    );
    assert_eq!(scene.next_attempt(), NextAttempt::Never);
    let delivery = scene.delivery();
    let (schedule, index) = scene.state();
    assert_eq!(schedule.deadlines.retry, None);
    assert!(schedule.has_notice(DeliveryCondition::Failed { delivery }));
    assert_eq!(schedule.notices.len(), 1);
    assert_eq!(index.entries[0].state, EntryState::Claimed(delivery));
    assert_eq!(scene.files(PENDING_FOLDER), 1);
    let query = ResultQuery {
        id:        message.id,
        sender:    SenderKey::from(&message),
        recipient: scene.mailbox.id.clone(),
    };
    let known = result::lookup(&scene.mailbox, &query, &mut fixture::budget());
    assert_eq!(known.unwrap(), StoredResult::Failed { at: due() });

    let later = scene.add_new("later", after(1));
    let now = after(1).plus(QUIET);
    let result = scene.deliver(&transport, &select(&[&later]), now).unwrap();
    assert!(matches!(result, Delivered::Submitted), "{result:?}");
    assert_eq!(scene.claims().len(), 2);
}

#[test]
fn a_mailbox_at_its_fixed_limit_still_ends_each_delivery() {
    for (result, freed) in [(REFUSED, 0), (WRITTEN, 1)] {
        let fixture = Fixture::new();
        let mut scene = Scene::open(fixture.root());
        scene.settings.delivery.retry_delays = Vec::new();
        scene.settings.mailbox.routine.messages = u64::MAX;
        scene.settings.mailbox.routine.bytes = u64::MAX;
        // Routine mail can use each place below the fixed limit.
        scene.settings.mailbox.urgent.messages = 0;
        let mut counted = fixture::first_schedule();
        let full = (0..=MAILBOX_MESSAGES)
            .find(|count| {
                counted.counts.routine.messages = *count as u64;
                capacity::admission(&counted, Priority::Routine, 1, &scene.settings)
                    != Admission::Fits
            })
            .unwrap();

        let message = scene.add_new("body", arrival());
        scene.add_failed(full - 1);

        let transport = ScriptedTransport::with(&[result], &[ReceiptCheck::Confirmed]);
        scene
            .deliver_in_attempt(&transport, &select(&[&message]), due())
            .unwrap();
        let (schedule, index) = scene.state();
        assert_eq!(schedule.notices.len(), full - freed);
        assert_eq!(index.entries.len(), full - freed);
    }
}

#[test]
fn a_claim_that_gets_another_owner_after_the_proof_is_not_submitted() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let change_owner = |_: &mut Budget| {
        recovery_tests::change_file(&recovery_tests::claim_file(&scene), |claim| {
            claim["owner"]["start"] = json!(other_start());
        });
    };
    let transport = ScriptedTransport {
        on_submit: &change_owner,
        ..ScriptedTransport::with(&[WRITTEN], &[])
    };
    let delivered = scene.deliver(&transport, &select(&[&message]), due());
    assert!(
        matches!(
            delivered,
            Err(DeliveryError::Mailbox(MailboxError::Claim(
                ClaimError::NotOwner(_)
            )))
        ),
        "{delivered:?}"
    );
    assert_eq!(transport.count(), 0);
    // The claim of the other process stays as it is.
    let claims = scene.claims();
    let [StoredClaim::Prepared(claim)] = &claims[..] else {
        panic!("{claims:?}");
    };
    assert_eq!(claim.facts.owner.start, other_start());
}

#[test]
fn only_the_owner_of_a_claim_begins_its_submission() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_new("body", arrival());
    let mut claim = scene.claim(&message, due());
    let budget = &mut fixture::budget();
    let lock = scene.mailbox.lock(budget).unwrap();
    claim.facts.owner = ProcessIdentity {
        start: other_start(),
        ..claim.facts.owner
    };
    let refused = claim.require_owner(&scene.mailbox, budget);
    assert!(
        matches!(refused, Err(ClaimError::NotOwner(_))),
        "{refused:?}"
    );
    StoredClaim::from(claim.clone()).save(&lock).unwrap();
    let refused = claim.require_owner(&scene.mailbox, budget);
    assert!(
        matches!(refused, Err(ClaimError::NotOwner(_))),
        "{refused:?}"
    );
}

#[test]
fn a_batch_above_its_size_gives_back_its_newest_messages() {
    let fixture = Fixture::new();
    let mut scene = Scene::open(fixture.root());
    let messages = scene.add_group_above_its_size();
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let selection = select(&messages.each_ref());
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
        // The submission starts one more quiet period. After it, the claim refuses the message.
        let again = scene.deliver(&transport, &select(&[&message]), due());
        assert!(matches!(again, Ok(Delivered::Postponed)), "{again:?}");
        let again = scene.deliver(&transport, &select(&[&message]), due().plus(QUIET));
        assert_not_waiting(&again);
        let retried = scene.retry(&transport, scene.delivery(), after(30));
        assert!(retried.is_err(), "{retried:?}");
        assert_eq!(transport.count(), 1);
    }
}

#[test]
fn a_refusal_stores_the_pause_when_only_the_schedule_fits() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_urgent("urgent", due());
    let transport = ScriptedTransport {
        on_permission: &|| reserve_tests::grow_index(&scene, MAILBOX_MESSAGES - 1),
        on_submit: &|budget| reserve_tests::leave(budget, WRITE_BYTES + 32_768),
        ..ScriptedTransport::with(&[REFUSED], &[])
    };
    let result = scene.send_urgent(&transport, &message, due());
    assert!(
        matches!(result, Delivered::Rejected(Retry::AfterRefusal(_))),
        "{result:?}"
    );
    let schedule = scene.state().0;
    assert_eq!(schedule.deadlines.retry, None);
    assert_eq!(schedule.refused_until, Some(after(30)));
    scene.assert_first_attempt(after(30));
}

#[test]
fn a_transport_that_never_wrote_uses_one_attempt() {
    for reason in [
        RejectionReason::NoRequest(String::new()),
        RejectionReason::NothingWritten(String::new()),
    ] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let message = scene.add_new("body", arrival());
        let transport = ScriptedTransport {
            asks: Asks::Never,
            ..ScriptedTransport::with(&[SubmitResult::Rejected(reason)], &[])
        };
        let result = scene
            .deliver(&transport, &select(&[&message]), due())
            .unwrap();
        assert!(matches!(result, Delivered::Rejected(_)), "{result:?}");
        assert_eq!(scene.next_attempt(), NextAttempt::At(after(30)));
        let urgent = scene.add_urgent("urgent", due());
        let result = scene.send_urgent(&transport, &urgent, due());
        assert!(matches!(result, Delivered::Submitted));
        assert_eq!(transport.count(), 2);
    }
}

#[test]
fn a_message_whose_file_is_lost_fails_with_no_attempt() {
    // The file is absent, and then it is damaged.
    for content in [None, Some("{}")] {
        let fixture = Fixture::new();
        let scene = Scene::open(fixture.root());
        let message = scene.add_new("body", arrival());
        let file = scene.body_file(message.id);
        fs::remove_file(&file).unwrap();
        if let Some(content) = content {
            fs::write(&file, content).unwrap();
        }
        let transport = ScriptedTransport::new();
        let result = scene.deliver(&transport, &select(&[&message]), due());
        assert!(matches!(result, Ok(Delivered::Lost)), "{result:?}");
        assert_eq!(transport.count(), 0);
        scene.assert_failed_alone(message.id, due(), &DeliveryNoticeState::Open);
    }
}

#[test]
fn a_message_whose_file_cannot_be_read_now_is_not_lost() {
    let fixture = Fixture::new();
    let scene = Scene::open(fixture.root());
    let message = scene.add_urgent("body", arrival());
    let file = scene.body_file(message.id);
    let content = fs::read(&file).unwrap();
    fixture::make_unreadable(&file);
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    let result = scene.deliver(&transport, &select(&[&message]), arrival());
    assert!(
        matches!(
            result,
            Err(DeliveryError::Mailbox(MailboxError::Pending(_)))
        ),
        "{result:?}"
    );
    assert_eq!((transport.count(), scene.unclaimed()), (0, 1));
    assert_eq!(scene.receipt(message.id), None);

    // The next try finds the message again.
    fs::remove_file(&file).unwrap();
    fs::write(&file, content).unwrap();
    let result = scene.deliver(&transport, &select(&[&message]), arrival());
    assert!(matches!(result, Ok(Delivered::Confirmed)), "{result:?}");
    scene.assert_delivered(&[message.id]);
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
        schedule.request_notice(MailboxCondition::Full, arrival());
    });
    let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
    scene
        .deliver(&transport, &select(&[&message]), due())
        .unwrap();
    let (schedule, _) = scene.state();
    assert_eq!(schedule.notices.len(), 0);
    assert_eq!(schedule.deadlines.notice, None);
}
