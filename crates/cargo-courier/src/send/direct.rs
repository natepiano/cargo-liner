//! The delivery of urgent mail between two conversations of one agent family on this machine.
//!
//! No mailbox has the message, so only the conversation of the recipient can prove it. The text
//! goes out one time at most, and each later step only looks for the proof.

use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::thread;
use std::time::Duration;

use super::constants::DIRECT_INTERVAL;
use super::report;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::ReadAllowance;
use crate::config::Settings;
use crate::identity::Checksum;
use crate::identity::DeliveryId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::delivery;
use crate::mailbox::delivery::SlotUse;
use crate::mailbox::lock::LockedFile;
use crate::message::StoredMessage;
use crate::message::notice;
use crate::outcome::DeliveryState;
use crate::outcome::Report;
use crate::remote::Answer;
use crate::routing;
use crate::routing::CurrentDestination;
use crate::routing::Recipient;
use crate::routing::RoutingError;
use crate::transport::Destination;
use crate::transport::PreWrite;
use crate::transport::ReceiptCheck;
use crate::transport::RejectionReason;
use crate::transport::RouteError;
use crate::transport::StopReason;
use crate::transport::Submission;
use crate::transport::SubmitResult;
use crate::transport::Transport;
use crate::wake::slots::SlotError;
use crate::wake::slots::Slots;

/// The proof that nothing went to the recipient.
#[derive(Debug, thiserror::Error)]
enum DirectError {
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
}

/// Reads the present conversation of the recipient again at each call.
type ReadDestination<'a> = dyn Fn(&mut Budget) -> Result<CurrentDestination, RoutingError> + 'a;

/// What each step of a direct delivery uses.
struct DirectDelivery<'a> {
    transport:        &'a dyn Transport,
    slots:            &'a Slots,
    /// The delivery sets it when it takes a slot, also when it then ends with an error.
    slot_use:         &'a Cell<SlotUse>,
    read_destination: &'a ReadDestination<'a>,
    settings:         &'a Settings,
    /// The time between two tries to take a slot, and between two receipt checks.
    interval:         Duration,
}

impl DirectDelivery<'_> {
    /// Submits the message one time and looks for its proof until `budget` ends. An error is the
    /// proof that nothing went to the recipient.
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
        // The receipt checks are a part of the delivery, so the slot stays in use until the end.
        let _slot = self.take_slot(&budget)?;
        self.slot_use.set(SlotUse::Held);
        let mut route = self.transport.prove(&destination, &mut budget)?;

        // The transport holds the budget during the submission.
        let lookup = RefCell::new(Budget {
            reads:    ReadAllowance::new(budget.reads.remaining()),
            deadline: budget.deadline,
        });
        let stop = OnceCell::new();
        let before_write = || match self.compare(&destination, &mut lookup.borrow_mut()) {
            Ok(()) => PreWrite::Proceed,
            Err(error) => {
                let _ = stop.set(error);
                PreWrite::Stop
            },
        };
        let result = self
            .transport
            .submit(&route, &submission, &before_write, &mut budget);
        budget.reads.debit(lookup.into_inner().reads.used());
        match result {
            SubmitResult::Rejected(reason) => {
                return Err(stop.into_inner().unwrap_or_else(|| reason.into()));
            },
            SubmitResult::Submitted => {},
            SubmitResult::Uncertain(reason) => report::print_cause(reason),
        }

        loop {
            match delivery::check_receipt(
                self.transport,
                &mut route,
                &submission,
                self.settings,
                &mut budget,
            ) {
                ReceiptCheck::Confirmed => return Ok(Report::from(Answer::Confirmed)),
                ReceiptCheck::NotFound
                | ReceiptCheck::Stopped(StopReason::Allowance | StopReason::Deadline) => {},
                ReceiptCheck::Stopped(reason) => {
                    report::print_cause(reason);
                    break;
                },
            }
            if budget.reads.remaining() == 0 {
                break;
            }
            let Ok(remaining) = budget.deadline.remaining() else {
                break;
            };
            thread::sleep(self.interval.min(remaining));
        }
        // No record keeps the state of direct mail, so nothing later can settle it.
        Ok(report::uncertain(
            DeliveryState::Unknown,
            "do not send again; ask the recipient. status has no record of direct mail",
        ))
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

/// Delivers the message to the conversation of `recipient` and stores nothing. After that, the
/// mailbox that waits longest for an urgent slot can use the slot of this delivery.
pub(super) fn direct(
    message: &StoredMessage,
    recipient: &Recipient,
    transport: &dyn Transport,
    budget: Budget,
    settings: &Settings,
) -> Report {
    let deliver = || -> Result<Report, DirectError> {
        let slots = Slots::open()?;
        let slot_use = Cell::default();
        // The typed address can be a name, and that name can have another owner now.
        let address = Address::from(&recipient.mailbox);
        let report = DirectDelivery {
            transport,
            slots: &slots,
            slot_use: &slot_use,
            read_destination: &|budget| {
                Ok(routing::resolve_here(&address, settings, budget)?.destination())
            },
            settings,
            interval: DIRECT_INTERVAL,
        }
        .run(message, recipient.destination(), budget);
        if slot_use.get() == SlotUse::Held {
            mailbox::wake_next(&slots, Priority::Urgent, settings);
        }
        report
    };
    deliver().unwrap_or_else(|error| Report::from(Answer::failed(error)))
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
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::Budget;
    use super::CurrentDestination;
    use super::Destination;
    use super::DirectDelivery;
    use super::DirectError;
    use super::ReadAllowance;
    use super::ReceiptCheck;
    use super::RoutingError;
    use super::Slots;
    use super::StopReason;
    use super::SubmitResult;
    use crate::budget::Deadline;
    use crate::config::Settings;
    use crate::constants::SHUTDOWN_HEADROOM;
    use crate::identity::NativeId;
    use crate::identity::Priority;
    use crate::mailbox::delivery_tests::Proof;
    use crate::mailbox::delivery_tests::REFUSED;
    use crate::mailbox::delivery_tests::ScriptedTransport;
    use crate::mailbox::fixture;
    use crate::message::BoundRecipient;
    use crate::message::StoredMessage;
    use crate::outcome::tests;
    use crate::shared_fixture;
    use crate::transport::UncertainReason;

    const SENT: &str = "SENT: the recipient recorded the message\nSEND_STATE: confirmed\n";
    const UNPROVEN: &str = "PENDING: the delivery is uncertain\nSEND_STATE: unknown\n\
                            SEND_ACTION: do not send again; ask the recipient. status has no \
                            record of direct mail\n";

    /// An urgent message, its settings and its slots in a folder of its own.
    struct Scene {
        settings:    Settings,
        slots:       Slots,
        message:     StoredMessage,
        /// The conversation of the recipient at the start of the delivery.
        destination: CurrentDestination,
        root:        TempDir,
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
            }
        }

        /// The result of a delivery. Before the write, the recipient has the conversation
        /// `present`.
        fn deliver(
            &self,
            transport: &ScriptedTransport<'_>,
            present: impl Fn() -> Result<CurrentDestination, RoutingError>,
            budget: Budget,
        ) -> Result<String, DirectError> {
            let delivery = DirectDelivery {
                transport,
                slots: &self.slots,
                slot_use: &Cell::default(),
                read_destination: &|budget| {
                    let reservation = budget.reads.reserve(1).unwrap();
                    budget.reads.settle(reservation, 1);
                    present()
                },
                settings: &self.settings,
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
                ReceiptCheck::Confirmed,
            ],
        );
        let files = scene.files();
        let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
        assert_eq!(result.unwrap(), SENT);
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
            ..ScriptedTransport::new()
        };
        // The lookup before the write uses one byte, and each check uses one byte. A message that
        // went out has one check also after the deadline.
        for (limits, expected) in [(budget(4), 3), (budget(1), 0), (passed(), 1)] {
            checks.store(0, Ordering::Relaxed);
            let result = scene.deliver(&transport, || Ok(conversation("a")), limits);
            assert_eq!(result.unwrap(), UNPROVEN);
            assert_eq!(checks.load(Ordering::Relaxed), expected);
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
            ..ScriptedTransport::new()
        };
        let limits = Budget {
            deadline: Deadline::after(SHUTDOWN_HEADROOM + Duration::from_millis(5)),
            ..budget(100)
        };
        let result = scene.deliver(&transport, || Ok(conversation("a")), limits);
        assert_eq!(result.unwrap(), UNPROVEN);
        assert_eq!(checks.load(Ordering::Relaxed), 1);
        assert_eq!(transport.count(), 1);
    }

    #[test]
    fn a_check_that_cannot_give_an_answer_is_the_last_one() {
        let scene = Scene::new();
        for reason in [
            StopReason::NotBuilt,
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
            assert_eq!(result.unwrap(), UNPROVEN, "{reason:?}");
            assert_eq!(transport.count(), 1, "{reason:?}");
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
    fn a_refused_route_and_a_rejected_message_are_failures() {
        let scene = Scene::new();
        let refused_route = ScriptedTransport {
            proof: Proof::Refused,
            ..ScriptedTransport::new()
        };
        let rejected = ScriptedTransport::with(&[REFUSED], &[ReceiptCheck::Confirmed]);
        for (transport, cause) in [
            (refused_route, "no server is proved to own the conversation"),
            (rejected, "the recipient refused the message"),
        ] {
            let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
            assert_eq!(result.unwrap_err().to_string(), cause);
        }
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

        // The end of a delivery gives its slot back.
        drop(slot);
        let result = scene.deliver(&transport, || Ok(conversation("a")), budget(100));
        assert_eq!(result.unwrap(), SENT);
        assert!(scene.slots.take(Priority::Urgent, &scene.settings).is_ok());
    }
}
