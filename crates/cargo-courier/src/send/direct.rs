//! The delivery of urgent mail between two conversations of one agent family on this machine.
//!
//! No mailbox has the message, so only the conversation of the recipient can prove it. The text
//! goes out one time at most, and each later step only looks for the proof. Without a proof, the
//! mailbox of the recipient keeps a record with no text, and its passes do the later checks.

use std::cell::OnceCell;
use std::thread;
use std::thread::Builder;
use std::time::Duration;

use anyhow::Error;
use anyhow::anyhow;

use super::constants::DIRECT_INTERVAL;
use super::report;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::Family;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::delivery;
use crate::mailbox::direct;
use crate::mailbox::direct::KeepError;
use crate::mailbox::direct::QueueRow;
use crate::mailbox::direct::UnprovenMail;
use crate::mailbox::lock::LockedFile;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::message::notice;
use crate::outcome::DeliveryState;
use crate::outcome::Outcome;
use crate::outcome::Report;
use crate::remote::Answer;
use crate::routing;
use crate::routing::CurrentDestination;
use crate::routing::Recipient;
use crate::routing::RoutingError;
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
use crate::wake::slots::SlotError;
use crate::wake::slots::Slots;
use crate::wake::timer::Timers;
use crate::zone::Zone;

/// The proof that nothing went to the recipient.
#[derive(Debug, thiserror::Error)]
pub(super) enum DirectError {
    #[error(transparent)]
    Slot(#[from] SlotError),
    #[error(transparent)]
    Route(#[from] RouteError),
    #[error(transparent)]
    Recipient(#[from] RoutingError),
    #[error("the recipient has another conversation now")]
    Moved,
    #[error(transparent)]
    Rejected(#[from] RejectionReason),
    /// The next place is free at this time. `with_free_time` shows it in the zone of the settings.
    #[error("nothing was sent, because the limit of messages to the recipient is reached")]
    Later(Timestamp),
}

/// Reads the present conversation of the recipient again at each call.
type ReadDestination<'a> = dyn Fn(&mut Budget) -> Result<CurrentDestination, RoutingError> + 'a;

/// What is known about a text that went out, before a receipt check finds its arrival.
enum Progress {
    /// The session of the recipient has the text.
    Submitted,
    Uncertain(UncertainReason),
}

/// A text that can be at the recipient, before a receipt check finds it.
struct UnprovenDelivery {
    /// The route has the position where the next receipt check starts.
    route:        ProvenRoute,
    progress:     Progress,
    submitted_at: Timestamp,
}

/// What the checks of the command found.
enum Proof {
    Confirmed,
    Missing(Box<UnprovenDelivery>),
}

/// Whether a check follows after the end of the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LaterChecks {
    Follow,
    /// The record stays, and its wake did not start.
    Possible,
    /// The mailbox has no record.
    Absent,
}

/// Stores the record that the later checks use.
type KeepRecord<'a> = dyn Fn(&UnprovenMail<'_>) -> Result<(), KeepError> + 'a;

/// What each step of a direct delivery uses.
struct DirectDelivery<'a> {
    transport:        &'a dyn Transport,
    slots:            &'a Slots,
    /// Wakes the mailbox that waits longest for the slot of this delivery.
    wake_next:        &'a (dyn Fn() + Sync),
    read_destination: &'a ReadDestination<'a>,
    keep_record:      &'a KeepRecord<'a>,
    settings:         &'a Settings,
    /// The time between two tries to take a slot, and between two receipt checks.
    interval:         Duration,
}

impl DirectDelivery<'_> {
    /// Submits the message one time and looks for its proof until `budget` ends. Without a proof,
    /// it keeps the record for the later checks. The next mailbox wakes during the checks. After a
    /// failed submission there are no checks, and the next mailbox also wakes. Without a
    /// conversation or a slot there is no submission and no wake. An error is the proof that
    /// nothing went to the recipient.
    fn run(
        &self,
        message: &StoredMessage,
        destination: CurrentDestination,
        mut budget: Budget,
    ) -> Result<Report, DirectError> {
        let CurrentDestination::Known(destination) = destination else {
            return Err(RouteError::NotLive.into());
        };
        let delivery = DeliveryId::new();
        let text = notice::single(message, delivery, &self.settings.zone);
        let submission = Submission {
            delivery,
            checksum: Checksum::of(&text),
            text,
        };
        let slot = self.take_slot(&budget)?;
        let submitted = self.submit(slot, &destination, &submission, &mut budget);
        // The end of the scope waits for the wake, so the wake is complete before the result.
        thread::scope(|scope| {
            let wake = Builder::new().spawn_scoped(scope, self.wake_next);
            if wake.is_err() {
                // The system gave no thread, so the checks start after the wake.
                (self.wake_next)();
            }
            let unproven_delivery = match self.look_for_proof(submitted?, &submission, &mut budget)
            {
                Proof::Confirmed => return Ok(Report::from(Answer::Confirmed)),
                Proof::Missing(unproven_delivery) => unproven_delivery,
            };
            let UnprovenDelivery {
                route,
                progress,
                submitted_at,
            } = *unproven_delivery;
            let kept = (self.keep_record)(&UnprovenMail {
                message,
                destination: &destination,
                submission: &submission,
                route,
                queue_row: match progress {
                    Progress::Submitted => QueueRow::Seen,
                    Progress::Uncertain(_) => QueueRow::NotSeen,
                },
                submitted_at,
                read_bytes_left: budget.reads.remaining(),
            });
            let later_checks = match kept {
                Ok(()) => LaterChecks::Follow,
                // The message went out, so this error changes no result.
                Err(error) => {
                    let later_checks = match error {
                        KeepError::NoRecord(_) => LaterChecks::Absent,
                        KeepError::RecordStays(_) => LaterChecks::Possible,
                    };
                    report::print_cause(error);
                    later_checks
                },
            };
            Ok(unproven_report(
                destination.family(),
                &progress,
                later_checks,
            ))
        })
    }

    /// Proves the route and submits the text one time. The slot is free when this ends, also after
    /// an error.
    fn submit(
        &self,
        slot: LockedFile,
        destination: &Destination,
        submission: &Submission,
        budget: &mut Budget,
    ) -> Result<UnprovenDelivery, DirectError> {
        let route = self
            .transport
            .prove(destination, budget)
            .map_err(|error| delivery::proof_refusal(error, budget))?;

        let stop = OnceCell::new();
        let before_write = |budget: &mut Budget| match self.compare(destination, budget) {
            Ok(()) => PreWrite::Proceed,
            Err(error) => {
                let _ = stop.set(error);
                PreWrite::Stop
            },
        };
        let result = self
            .transport
            .submit(&route, submission, &before_write, budget);
        let submitted_at = Timestamp::now();
        drop(slot);
        let progress = match result {
            SubmitResult::Rejected(reason) => {
                return Err(stop.into_inner().unwrap_or_else(|| {
                    delivery::read_limit_of_submission(reason, budget)
                        .map_or_else(DirectError::from, DirectError::from)
                }));
            },
            SubmitResult::Later(at) => return Err(DirectError::Later(at)),
            SubmitResult::Submitted => Progress::Submitted,
            SubmitResult::Uncertain(reason) => Progress::Uncertain(reason),
        };
        Ok(UnprovenDelivery {
            route,
            progress,
            submitted_at,
        })
    }

    /// Checks for the receipt of `submission` until its arrival is proved or `budget` ends. A
    /// record of the input queue proves only the submission, so the checks continue after it.
    fn look_for_proof(
        &self,
        unproven_delivery: UnprovenDelivery,
        submission: &Submission,
        budget: &mut Budget,
    ) -> Proof {
        let UnprovenDelivery {
            mut route,
            mut progress,
            submitted_at,
        } = unproven_delivery;
        let expected = route.expected_text(&submission.text);
        let stop = loop {
            match delivery::check_receipt(
                self.transport,
                &mut route,
                &expected,
                self.settings,
                budget,
            ) {
                ReceiptCheck::Confirmed => return Proof::Confirmed,
                ReceiptCheck::Queued
                | ReceiptCheck::QueuedThenStopped(StopReason::Allowance | StopReason::Deadline) => {
                    progress = Progress::Submitted;
                },
                ReceiptCheck::QueuedThenStopped(reason) => {
                    progress = Progress::Submitted;
                    break Some(reason);
                },
                ReceiptCheck::NotFound
                | ReceiptCheck::Stopped(StopReason::Allowance | StopReason::Deadline) => {},
                ReceiptCheck::Stopped(reason) => break Some(reason),
            }
            if budget.reads.remaining() == 0 {
                break None;
            }
            let Ok(remaining) = budget.deadline.remaining() else {
                break None;
            };
            thread::sleep(self.interval.min(remaining));
        };
        if let Progress::Uncertain(reason) = &progress {
            report::print_cause(*reason);
            if let Some(reason) = stop {
                report::print_cause(reason);
            }
        }
        Proof::Missing(Box::new(UnprovenDelivery {
            route,
            progress,
            submitted_at,
        }))
    }

    /// Tries to take an urgent slot until the deadline. A direct message has no mailbox, so it
    /// cannot wait in the list of the slots.
    fn take_slot(&self, budget: &Budget) -> Result<LockedFile, SlotError> {
        loop {
            let taken = self.slots.take(Priority::Urgent, self.settings);
            if !matches!(taken, Err(SlotError::Busy)) {
                return taken;
            }
            let Ok(remaining) = budget.deadline.remaining() else {
                return taken;
            };
            thread::sleep(self.interval.min(remaining));
        }
    }

    /// Requires that the recipient still has the conversation `destination`.
    fn compare(&self, destination: &Destination, budget: &mut Budget) -> Result<(), DirectError> {
        match (self.read_destination)(budget)? {
            CurrentDestination::Known(present) if present == *destination => Ok(()),
            CurrentDestination::Known(_) | CurrentDestination::None => Err(DirectError::Moved),
        }
    }
}

/// The result of a message whose arrival has no proof at the end of the command.
fn unproven_report(family: Family, progress: &Progress, later_checks: LaterChecks) -> Report {
    let later = match later_checks {
        LaterChecks::Follow => "a later check sends a notice if it finds no proof",
        LaterChecks::Possible => "a later check can send a notice if it finds no proof",
        LaterChecks::Absent => "no later check follows",
    };
    match progress {
        Progress::Submitted => Report::new(
            Outcome::Sent,
            match family {
                Family::Claude => {
                    "the input queue of the session has the message; the session can \
                                   end before it reads it"
                },
                Family::Codex => "the Codex queue of the conversation has the message and keeps it",
            }
            .to_owned(),
        )
        .with_state(DeliveryState::Submitted)
        .with_action(format!(
            "do not send again; {later}. status has no record of direct mail"
        )),
        Progress::Uncertain(_) => report::uncertain(
            DeliveryState::Unknown,
            &format!(
                "do not send again; {later}. ask the recipient. status has no record of direct mail"
            ),
        ),
    }
}

/// Delivers the message to the conversation of `recipient` and stores no text. After the
/// submission, the mailbox that waits longest for an urgent slot can use the slot of this delivery.
/// An error is the proof that nothing went to the recipient.
pub(super) fn direct(
    message: &StoredMessage,
    recipient: &Recipient,
    transport: &dyn Transport,
    budget: Budget,
    settings: &Settings,
) -> Result<Report, DirectError> {
    let slots = Slots::open()?;
    let deadline = budget.deadline;
    // The typed address can be a name, and that name can have another owner now.
    let address = Address::from(&recipient.mailbox);
    DirectDelivery {
        transport,
        slots: &slots,
        wake_next: &|| mailbox::wake_next(&slots, Priority::Urgent, deadline, settings),
        read_destination: &|budget| {
            Ok(routing::resolve_here(&address, settings, budget)?.destination())
        },
        keep_record: &|mail| keep_record(mail, deadline, settings),
        settings,
        interval: DIRECT_INTERVAL,
    }
    .run(message, recipient.destination(), budget)
}

/// Stores the record of `mail` in the mailbox of its recipient on this machine.
fn keep_record(
    mail: &UnprovenMail<'_>,
    deadline: Deadline,
    settings: &Settings,
) -> Result<(), KeepError> {
    // The timers come first, so a machine without them gets no mailbox.
    let timers = Timers::from_path(settings.machines.timer_place()).map_err(MailboxError::from)?;
    direct::keep(
        &mailbox::root().map_err(MailboxError::from)?,
        mail,
        Timestamp::now(),
        &timers,
        deadline,
        settings,
    )
}

/// The error with the time from which the next message can go, when the limit stopped this one.
pub(super) fn with_free_time(error: DirectError, zone: &Zone) -> Error {
    match error {
        DirectError::Later(at) => anyhow!(
            "{error}; the next message can go from {}",
            at.to_second(zone)
        ),
        error => error.into(),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::ffi::OsString;
    use std::fs;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::Budget;
    use super::CurrentDestination;
    use super::Deadline;
    use super::Destination;
    use super::DirectDelivery;
    use super::DirectError;
    use super::KeepError;
    use super::MailboxError;
    use super::QueueRow;
    use super::ReceiptCheck;
    use super::RejectionReason;
    use super::RoutingError;
    use super::Slots;
    use super::StopReason;
    use super::SubmitResult;
    use super::Timestamp;
    use crate::budget::ReadAllowance;
    use crate::config::Settings;
    use crate::constants::SHUTDOWN_HEADROOM;
    use crate::identity::NativeId;
    use crate::identity::Priority;
    use crate::mailbox::delivery_tests::Proof;
    use crate::mailbox::delivery_tests::REFUSED;
    use crate::mailbox::delivery_tests::ScriptedTransport;
    use crate::mailbox::delivery_tests::WRITTEN;
    use crate::mailbox::fixture;
    use crate::message::BoundRecipient;
    use crate::message::StoredMessage;
    use crate::outcome::tests;
    use crate::shared_fixture;
    use crate::transport::UncertainReason;

    const RECORDED: &str = "SENT: the recipient recorded the message\nSEND_STATE: confirmed\n";
    /// Only a defect makes a test wait this long for a signal.
    const SIGNAL_LIMIT: Duration = Duration::from_secs(30);
    const SUBMITTED: &str = "SENT: the input queue of the session has the message; the session can \
                             end before it reads it\nSEND_STATE: submitted\n\
                             SEND_ACTION: do not send again; a later check sends a notice if it \
                             finds no proof. status has no record of direct mail\n";
    const UNKNOWN: &str = "PENDING: the delivery is uncertain\nSEND_STATE: unknown\n\
                           SEND_ACTION: do not send again; a later check sends a notice if it \
                           finds no proof. ask the recipient. status has no record of direct \
                           mail\n";

    type StoreRecord = fn() -> Result<(), KeepError>;

    /// An urgent message, its settings and its slots in a folder of its own.
    struct Scene {
        settings:    Settings,
        slots:       Slots,
        message:     StoredMessage,
        /// The conversation of the recipient at the start of the delivery.
        destination: CurrentDestination,
        root:        TempDir,
        /// The number of wakes of `deliver`.
        wakes:       AtomicUsize,
        /// The queue row and the bytes left of each record.
        kept:        Mutex<Vec<(QueueRow, u64)>>,
        /// The answer to the store of a record.
        store:       StoreRecord,
    }

    impl Scene {
        fn new() -> Self {
            let root = fixture::folder();
            let mut message = fixture::message("stop");
            message.priority = Priority::Urgent;
            Self {
                settings: shared_fixture::settings(root.path()),
                slots: Slots::open_in(root.path()).unwrap(),
                message,
                destination: conversation("a"),
                root,
                wakes: AtomicUsize::new(0),
                kept: Mutex::new(Vec::new()),
                store: || Ok(()),
            }
        }

        /// The result of a delivery with a wake that is only counted. Before the write, the
        /// recipient has the conversation `present`.
        fn deliver(
            &self,
            transport: &ScriptedTransport<'_>,
            present: impl Fn() -> Result<CurrentDestination, RoutingError>,
            budget: Budget,
        ) -> Result<String, DirectError> {
            self.deliver_with_wake(transport, present, budget, &|| {
                self.wakes.fetch_add(1, Ordering::Relaxed);
            })
        }

        fn deliver_with_wake(
            &self,
            transport: &ScriptedTransport<'_>,
            present: impl Fn() -> Result<CurrentDestination, RoutingError>,
            budget: Budget,
            wake_next: &(dyn Fn() + Sync),
        ) -> Result<String, DirectError> {
            let delivery = DirectDelivery {
                transport,
                slots: &self.slots,
                wake_next,
                read_destination: &|budget| {
                    let reservation = budget.reads.reserve(1).unwrap();
                    budget.reads.settle(reservation, 1);
                    present()
                },
                settings: &self.settings,
                keep_record: &|mail| {
                    let record = (mail.queue_row, mail.read_bytes_left);
                    self.kept.lock().unwrap().push(record);
                    (self.store)()
                },
                interval: Duration::ZERO,
            };
            let report = delivery.run(&self.message, self.destination.clone(), budget)?;
            Ok(tests::text(&report))
        }

        /// The name of each file and folder of the scene.
        fn files(&self) -> BTreeSet<OsString> {
            fs::read_dir(self.root.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect()
        }
    }

    fn conversation(id: &str) -> CurrentDestination {
        let native_id = NativeId::Claude(id.to_owned());
        let bound = BoundRecipient::Conversation {
            native_id: native_id.clone(),
        };
        CurrentDestination::Known(Destination::new(native_id, &bound))
    }

    fn budget(bytes: u64) -> Budget {
        Budget {
            reads:    ReadAllowance::new(bytes),
            deadline: Deadline::after(Duration::from_secs(10)),
        }
    }

    /// A budget with bytes and with no time.
    fn passed() -> Budget {
        Budget {
            deadline: Deadline::after(Duration::ZERO),
            ..budget(100)
        }
    }

    #[test]
    fn the_checks_continue_until_the_first_match() {
        let scene = Scene::new();
        let transport = ScriptedTransport::with(
            &[SubmitResult::Uncertain(UncertainReason::Disconnected)],
            &[
                ReceiptCheck::NotFound,
                ReceiptCheck::Stopped(StopReason::Allowance),
                ReceiptCheck::Stopped(StopReason::Deadline),
                ReceiptCheck::Queued,
                ReceiptCheck::NotFound,
                ReceiptCheck::Confirmed,
            ],
        );
        let files = scene.files();
        let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
        assert_eq!(result.unwrap(), RECORDED);
        assert_eq!(transport.count(), 1);
        assert_eq!(scene.files(), files);
    }

    #[test]
    fn the_checks_end_when_no_byte_or_no_time_is_left() {
        let scene = Scene::new();
        let checks = AtomicUsize::new(0);
        let transport = ScriptedTransport {
            on_check: &|_, _| {
                checks.fetch_add(1, Ordering::Relaxed);
            },
            ..ScriptedTransport::with(&[], &[ReceiptCheck::Queued; 4])
        };
        // The lookup before the write uses one byte, and each check uses one byte. A message that
        // went out has one check also after the deadline. With no check, nothing proves that the
        // input queue has the message.
        for (limits, expected_checks, expected) in [
            (budget(4), 3, SUBMITTED),
            (budget(1), 0, UNKNOWN),
            (passed(), 1, SUBMITTED),
        ] {
            checks.store(0, Ordering::Relaxed);
            let result = scene.deliver(&transport, || Ok(conversation("a")), limits);
            assert_eq!(result.unwrap(), expected);
            assert_eq!(checks.load(Ordering::Relaxed), expected_checks);
        }
        assert_eq!(transport.count(), 3);
    }

    #[test]
    fn a_deadline_that_passes_during_a_check_ends_the_checks() {
        let scene = Scene::new();
        let checks = AtomicUsize::new(0);
        let transport = ScriptedTransport {
            // The loop reads the deadline again at each turn, so the deadline must pass after the
            // start of the loop. The wait makes it pass during the first check. A deadline that
            // passes sooner gives the same result.
            on_check: &|_, limits| {
                checks.fetch_add(1, Ordering::Relaxed);
                if let Ok(remaining) = limits.deadline.remaining() {
                    thread::sleep(remaining);
                }
            },
            ..ScriptedTransport::with(&[], &[ReceiptCheck::Queued])
        };
        let limits = Budget {
            deadline: Deadline::after(SHUTDOWN_HEADROOM + Duration::from_millis(5)),
            ..budget(100)
        };
        let result = scene.deliver(&transport, || Ok(conversation("a")), limits);
        assert_eq!(result.unwrap(), SUBMITTED);
        assert_eq!(checks.load(Ordering::Relaxed), 1);
        assert_eq!(transport.count(), 1);
    }

    #[test]
    fn a_check_that_cannot_give_an_answer_is_the_last_one() {
        let scene = Scene::new();
        for reason in [
            StopReason::Replaced,
            StopReason::Truncated,
            StopReason::PositionLost,
            StopReason::Compressed,
            StopReason::OversizedRecord,
            StopReason::Unreadable,
        ] {
            let transport = ScriptedTransport::with(
                &[SubmitResult::Uncertain(UncertainReason::Deadline)],
                &[ReceiptCheck::Stopped(reason), ReceiptCheck::Confirmed],
            );
            let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
            assert_eq!(result.unwrap(), UNKNOWN, "{reason:?}");
            assert_eq!(transport.count(), 1, "{reason:?}");
        }
    }

    #[test]
    fn a_submission_that_the_queue_accepted_needs_no_check_for_its_result() {
        let scene = Scene::new();
        let transport = ScriptedTransport::with(
            &[SubmitResult::Submitted],
            &[ReceiptCheck::Stopped(StopReason::Unreadable)],
        );
        let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
        assert_eq!(result.unwrap(), SUBMITTED);
        assert_eq!(transport.count(), 1);
    }

    #[test]
    fn a_queue_row_proves_the_submission_and_the_checks_continue() {
        let scene = Scene::new();
        let queued = ReceiptCheck::Queued;
        let unreadable = ReceiptCheck::Stopped(StopReason::Unreadable);
        // The lookup before the write uses one byte, and each check uses one byte.
        for (script, expected) in [
            ([queued; 3], 3),
            ([queued, ReceiptCheck::NotFound, ReceiptCheck::NotFound], 3),
            ([queued, unreadable, ReceiptCheck::Confirmed], 2),
        ] {
            let checks = AtomicUsize::new(0);
            let transport = ScriptedTransport {
                on_check: &|_, _| {
                    checks.fetch_add(1, Ordering::Relaxed);
                },
                ..ScriptedTransport::with(&[WRITTEN], &script)
            };
            let result = scene.deliver(&transport, || Ok(conversation("a")), budget(4));
            assert_eq!(result.unwrap(), SUBMITTED);
            assert_eq!(checks.load(Ordering::Relaxed), expected);
            assert_eq!(transport.count(), 1);
        }
    }

    #[test]
    fn a_stop_after_a_queue_row_keeps_the_proof_of_the_submission() {
        let scene = Scene::new();
        let limits = [StopReason::Allowance, StopReason::Deadline];
        for (reason, expected_checks, expected) in [
            (StopReason::Unreadable, 1, SUBMITTED),
            (StopReason::OversizedRecord, 1, SUBMITTED),
        ]
        .into_iter()
        .chain(limits.map(|reason| (reason, 2, RECORDED)))
        {
            let checks = AtomicUsize::new(0);
            let transport = ScriptedTransport {
                on_check: &|_, _| {
                    checks.fetch_add(1, Ordering::Relaxed);
                },
                ..ScriptedTransport::with(
                    &[WRITTEN],
                    &[
                        ReceiptCheck::QueuedThenStopped(reason),
                        ReceiptCheck::Confirmed,
                    ],
                )
            };
            let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
            assert_eq!(result.unwrap(), expected, "{reason:?}");
            assert_eq!(
                checks.load(Ordering::Relaxed),
                expected_checks,
                "{reason:?}"
            );
        }
        // The proof stays also when no later check finds a record.
        let transport = ScriptedTransport::with(
            &[WRITTEN],
            &[ReceiptCheck::QueuedThenStopped(StopReason::Allowance)],
        );
        let result = scene.deliver(&transport, || Ok(conversation("a")), budget(3));
        assert_eq!(result.unwrap(), SUBMITTED);
    }

    #[test]
    fn only_a_message_with_no_proof_keeps_a_record() {
        let queued = ScriptedTransport::with(&[], &[ReceiptCheck::Queued; 3]);
        // The lookup before the write uses one byte, and each check uses one byte.
        for (transport, limits, expected, kept) in [
            (
                ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]),
                budget(100),
                Some(RECORDED),
                None,
            ),
            (
                queued,
                budget(4),
                Some(SUBMITTED),
                Some((QueueRow::Seen, 0)),
            ),
            (
                ScriptedTransport::new(),
                passed(),
                Some(UNKNOWN),
                Some((QueueRow::NotSeen, 98)),
            ),
            (
                ScriptedTransport::with(&[REFUSED], &[]),
                budget(100),
                None,
                None,
            ),
        ] {
            let scene = Scene::new();
            let result = scene.deliver(&transport, || Ok(conversation("a")), limits);
            assert_eq!(result.ok().as_deref(), expected);
            assert_eq!(*scene.kept.lock().unwrap(), Vec::from_iter(kept));
        }
    }

    #[test]
    fn a_record_that_cannot_be_kept_changes_only_the_action() {
        let mut scene = Scene::new();
        let no_record: StoreRecord = || Err(MailboxError::DirectClaimsFull.into());
        let record_stays: StoreRecord =
            || Err(KeepError::RecordStays(MailboxError::DirectClaimsFull));
        for (store, later_check) in [
            (no_record, "no later check follows"),
            (
                record_stays,
                "a later check can send a notice if it finds no proof",
            ),
        ] {
            scene.store = store;
            for (check, expected) in [
                (ReceiptCheck::Queued, SUBMITTED),
                (ReceiptCheck::NotFound, UNKNOWN),
            ] {
                let transport = ScriptedTransport::with(&[], &[check]);
                let result = scene.deliver(&transport, || Ok(conversation("a")), budget(2));
                let expected = expected.replace(
                    "a later check sends a notice if it finds no proof",
                    later_check,
                );
                assert_eq!(result.unwrap(), expected);
                assert_eq!(transport.count(), 1);
            }
        }
    }

    #[test]
    fn a_recipient_at_its_limit_gets_nothing() {
        let scene = Scene::new();
        let free = Timestamp::try_from("2026-02-28T10:00:03Z").unwrap();
        let transport =
            ScriptedTransport::with(&[SubmitResult::Later(free)], &[ReceiptCheck::Confirmed]);
        let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
        let zone = &scene.settings.zone;
        let expected = format!(
            "nothing was sent, because the limit of messages to the recipient is reached; the next \
             message can go from {}",
            free.to_second(zone)
        );
        let error = super::with_free_time(result.unwrap_err(), zone);
        assert_eq!(error.to_string(), expected);
        assert_eq!(transport.count(), 0);
        assert_eq!(scene.wakes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_delivery_that_ends_at_the_read_limit_gives_its_numbers() {
        let scene = Scene::new();
        let unreadable = || ScriptedTransport {
            proof: Proof::Unreadable,
            proof_reads: 60,
            ..ScriptedTransport::new()
        };
        let nothing_written = || {
            let reason = RejectionReason::NothingWritten("a cause".to_owned());
            ScriptedTransport::with(&[SubmitResult::Rejected(reason)], &[])
        };
        // With many bytes left, the read limit is not the cause. The lookup before the write uses
        // one byte.
        let ample = 1_000_000;
        let at_limit = |read| {
            format!("the attempt read {read} of the 100 bytes that it permits before the write")
        };
        for (transport, limit, expected) in [
            (unreadable(), 100, at_limit(60)),
            (
                unreadable(),
                ample,
                "read the facts of the route".to_owned(),
            ),
            (nothing_written(), 100, at_limit(1)),
            (nothing_written(), ample, "a cause".to_owned()),
        ] {
            let result = scene.deliver(&transport, || Ok(conversation("a")), budget(limit));
            assert_eq!(result.unwrap_err().to_string(), expected);
        }
    }

    #[test]
    fn a_recipient_with_no_conversation_gets_nothing() {
        let mut scene = Scene::new();
        scene.destination = CurrentDestination::None;
        let transport = ScriptedTransport::new();
        let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
        assert_eq!(result.unwrap_err().to_string(), "the recipient is not live");
        assert_eq!(transport.count(), 0);
        assert_eq!(scene.wakes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_recipient_that_changed_before_the_write_gets_nothing() {
        let scene = Scene::new();
        for (present, cause) in [
            (
                Ok(conversation("b")),
                "the recipient has another conversation now",
            ),
            (
                Ok(CurrentDestination::None),
                "the recipient has another conversation now",
            ),
            (
                Err(RoutingError::Unknown("builder".to_owned())),
                "no staff member has the address `builder`",
            ),
        ] {
            let present = Cell::new(Some(present));
            let transport = ScriptedTransport::new();
            let result = scene.deliver(&transport, || present.take().unwrap(), budget(100));
            assert_eq!(result.unwrap_err().to_string(), cause);
            assert_eq!(transport.count(), 0);
        }
    }

    #[test]
    fn each_result_without_a_proof_frees_the_slot_before_one_wake() {
        let mut scene = Scene::new();
        scene.settings.slots.urgent = 1;
        let refused_route = ScriptedTransport {
            proof: Proof::Refused,
            ..ScriptedTransport::new()
        };
        let rejected = ScriptedTransport::with(&[REFUSED], &[ReceiptCheck::Confirmed]);
        let submitted = ScriptedTransport::with(&[WRITTEN], &[ReceiptCheck::Queued]);
        let uncertain = ScriptedTransport::with(
            &[SubmitResult::Uncertain(UncertainReason::Disconnected)],
            &[],
        );
        for (transport, expected) in [
            (
                refused_route,
                Err("no server is proved to own the conversation".to_owned()),
            ),
            (
                rejected,
                Err("the recipient refused the message".to_owned()),
            ),
            (submitted, Ok(SUBMITTED.to_owned())),
            (uncertain, Ok(UNKNOWN.to_owned())),
        ] {
            let wakes = AtomicUsize::new(0);
            let wake = || {
                let slot = scene.slots.take(Priority::Urgent, &scene.settings);
                slot.map(drop).unwrap();
                wakes.fetch_add(1, Ordering::Relaxed);
            };
            let result =
                scene.deliver_with_wake(&transport, || Ok(conversation("a")), budget(4), &wake);
            assert_eq!(result.map_err(|error| error.to_string()), expected);
            assert_eq!(wakes.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn a_second_delivery_uses_the_only_slot_during_the_checks_of_the_first() {
        let mut scene = Scene::new();
        scene.settings.slots.urgent = 1;
        let second = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
        let first = ScriptedTransport {
            // With no time left, the second delivery tries one time to take the slot.
            on_check: &|_, _| {
                let result = scene.deliver(&second, || Ok(conversation("a")), passed());
                assert_eq!(result.unwrap(), RECORDED);
            },
            ..ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed])
        };
        let result = scene.deliver(&first, || Ok(conversation("a")), budget(100));
        assert_eq!(result.unwrap(), RECORDED);
        assert_eq!((first.count(), second.count()), (1, 1));
    }

    #[test]
    fn the_wake_runs_and_ends_during_the_first_check() {
        let scene = Scene::new();
        let (check_starts, check_started) = mpsc::channel();
        let (wake_ends, wake_ended) = mpsc::channel();
        let (check_started, wake_ended) = (Mutex::new(check_started), Mutex::new(wake_ended));
        let transport = ScriptedTransport {
            on_check: &|_, _| {
                check_starts.send(()).unwrap();
                wake_ended
                    .lock()
                    .unwrap()
                    .recv_timeout(SIGNAL_LIMIT)
                    .unwrap();
            },
            ..ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed])
        };
        let wake = || {
            check_started
                .lock()
                .unwrap()
                .recv_timeout(SIGNAL_LIMIT)
                .unwrap();
            wake_ends.send(()).unwrap();
        };
        let result =
            scene.deliver_with_wake(&transport, || Ok(conversation("a")), budget(100), &wake);
        assert_eq!(result.unwrap(), RECORDED);
    }

    #[test]
    fn a_busy_slot_is_a_failure_at_the_deadline() {
        let mut scene = Scene::new();
        scene.settings.slots.urgent = 1;
        let slot = scene.slots.take(Priority::Urgent, &scene.settings).unwrap();
        let transport = ScriptedTransport::with(&[], &[ReceiptCheck::Confirmed]);
        let result = scene.deliver(&transport, || Ok(conversation("a")), passed());
        assert_eq!(result.unwrap_err().to_string(), "each slot is in use");
        assert_eq!(transport.count(), 0);
        assert_eq!(scene.wakes.load(Ordering::Relaxed), 0);

        // The end of a delivery gives its slot back.
        drop(slot);
        let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
        assert_eq!(result.unwrap(), RECORDED);
        assert!(scene.slots.take(Priority::Urgent, &scene.settings).is_ok());
    }
}
