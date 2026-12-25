//! The `wake` command, which does the due work of one mailbox and leaves its next wake.

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use rustix::time;
use rustix::time::ClockId;

use super::agenda::Agenda;
use super::agenda::Work;
use super::batch;
use super::constants::MAILBOX_OPTION;
use super::constants::SCHEDULE_VERSION_OPTION;
use super::constants::WAKE_COMMAND;
use super::constants::WAKE_OPTIONS;
use super::slots::SlotError;
use super::slots::Slots;
use super::timer;
use super::timer::TimerError;
use super::timer::Timers;
use crate::address::Address;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::config::Settings;
use crate::constants::HomeError;
use crate::constants::PROGRAM;
use crate::identity::IdentityError;
use crate::identity::MailboxId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::arming;
use crate::mailbox::delivery;
use crate::mailbox::delivery::Delivered;
use crate::mailbox::delivery::DeliveryContext;
use crate::mailbox::delivery::DeliveryError;
use crate::mailbox::delivery::IndexBuild;
use crate::mailbox::delivery::ReadRecipient;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::delivery::Selection;
use crate::mailbox::delivery::SlotUse;
use crate::mailbox::recovery;
use crate::mailbox::recovery::RecoveryStep;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::Terms;
use crate::message::Timestamp;
use crate::routing;
use crate::routing::RoutingError;
use crate::routing::Scope;
use crate::transport;
use crate::transport::RouteError;
use crate::transport::Transport;

#[derive(Debug, thiserror::Error)]
enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error(transparent)]
    Mailbox(#[from] IdentityError),
    #[error("`{0}` is not a version of a schedule")]
    Version(String),
}

/// Why a pass did not do all of its work.
#[derive(Debug, thiserror::Error)]
pub(super) enum PassError {
    #[error(transparent)]
    Home(#[from] HomeError),
    #[error(transparent)]
    Mailbox(#[from] MailboxError),
    #[error(transparent)]
    Timer(#[from] TimerError),
    #[error("the recipient cannot be read")]
    Recipient(#[from] RoutingError),
    #[error("the route cannot be used")]
    Route(#[from] RouteError),
    #[error(transparent)]
    Slot(#[from] SlotError),
    #[error(transparent)]
    Delivery(#[from] DeliveryError),
}

/// The route of a pass.
#[derive(Clone, Copy)]
pub(super) enum PassRoute<'a> {
    /// The settings keep the route off.
    Off,
    On(&'a dyn Transport),
}

/// What a part of the pass did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    /// The claim or the mail has a new state.
    Moved,
    /// The work has a new time, or another process has it.
    Waits,
    /// No route or no slot takes the work now.
    Blocked,
}

/// Whether a pass gave any work a new state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassAdvance {
    Stuck,
    Moved,
}

/// One pass of a mailbox at one time.
pub(super) struct Pass<'a> {
    /// The folder of the mailboxes.
    pub(super) root:           &'a Path,
    pub(super) mailbox:        &'a Mailbox,
    pub(super) route:          PassRoute<'a>,
    pub(super) read_recipient: &'a ReadRecipient<'a>,
    pub(super) slots:          &'a Slots,
    pub(super) timers:         &'a Timers,
    /// The timer that started this pass.
    pub(super) used_unit:      Option<&'a str>,
    pub(super) settings:       &'a Settings,
    pub(super) now:            Timestamp,
}

impl Pass<'_> {
    /// Does the due work for a recipient that had the facts `recipient` at the start. After an
    /// error the other work continues, and the first error is the result.
    pub(super) fn run(&self, recipient: &RecipientFacts) -> Result<(), PassError> {
        let budget = &mut attempt_budget(self.settings);
        let limit = usize::try_from(self.settings.wake.cleanup_entries).unwrap_or(usize::MAX);
        let step = recovery::recover(self.mailbox, self.terms(recipient), limit, budget)?;
        if step == RecoveryStep::More {
            arming::wake_again(self.mailbox, self.now, self.timers, self.settings, budget)?;
            return Ok(());
        }
        let mut due = self.due_work(recipient, &mut attempt_budget(self.settings))?;
        let mut undone = Vec::new();
        let mut advance = PassAdvance::Stuck;
        let mut result = Ok(());
        while let Some(work) = due.pop_front() {
            match self.perform(work, recipient) {
                Ok(Progress::Moved) => {
                    advance = PassAdvance::Moved;
                    if work == Work::Deliver(Priority::Urgent) {
                        due.push_front(work);
                    }
                },
                Ok(Progress::Waits) => {},
                Ok(Progress::Blocked) => undone.push(work),
                Err(error) => {
                    undone.push(work);
                    result = result.and(Err(error));
                },
            }
            if processor_time() > self.settings.wake.cpu_time {
                if advance == PassAdvance::Stuck {
                    // A pass at once would stop at the same work. Limit: when this work never moves
                    // and always uses the whole time, the work after it never runs.
                    undone.extend(due);
                }
                break;
            }
        }
        // The wake is necessary also after an error.
        let wake_left = self.leave_wake(recipient, &undone);
        result.and(wake_left)
    }

    fn terms(&self, recipient: &RecipientFacts) -> Terms<'_> {
        Terms {
            settings: self.settings,
            now:      self.now,
            quiet:    recipient.quiet.into(),
        }
    }

    fn due_work(
        &self,
        recipient: &RecipientFacts,
        budget: &mut Budget,
    ) -> Result<VecDeque<Work>, MailboxError> {
        let lock = self.mailbox.lock(budget)?;
        let books = Books::open(self.mailbox, &lock, self.terms(recipient), budget)?;
        let claim_times = books.claim_times(budget)?;
        let agenda = Agenda {
            books:       &books,
            claim_times: &claim_times,
            hold:        recipient.hold,
        };
        Ok(agenda.due().into())
    }

    /// Does one part of the work with its own budget.
    fn perform(&self, work: Work, recipient: &RecipientFacts) -> Result<Progress, PassError> {
        let PassRoute::On(transport) = self.route else {
            return Ok(Progress::Blocked);
        };
        let slot_use = Cell::default();
        let context = DeliveryContext {
            mailbox: self.mailbox,
            transport,
            read_recipient: self.read_recipient,
            slots: self.slots,
            slot_use: &slot_use,
            settings: self.settings,
            now: self.now,
        };
        let budget = &mut attempt_budget(self.settings);
        let (delivered, priority) = match work {
            Work::Check(delivery) => return progress(delivery::check(&context, delivery)),
            Work::Retry { delivery, priority } => {
                (delivery::retry(&context, delivery, budget), priority)
            },
            Work::Deliver(priority) => {
                // The delivery reads the records again under its own lock, so this read is not a
                // part of its budget.
                let selected =
                    self.select(priority, recipient, &mut attempt_budget(self.settings))?;
                let Some(selection) = selected else {
                    return Ok(Progress::Waits);
                };
                (delivery::deliver(&context, &selection, budget), priority)
            },
        };
        if slot_use.get() == SlotUse::Held {
            self.wake_waiting(priority);
        }
        progress(delivered)
    }

    fn select(
        &self,
        priority: Priority,
        recipient: &RecipientFacts,
        budget: &mut Budget,
    ) -> Result<Option<Selection>, MailboxError> {
        let lock = self.mailbox.lock(budget)?;
        let books = Books::open(self.mailbox, &lock, self.terms(recipient), budget)?;
        Ok(batch::select(
            &books.index,
            priority,
            recipient.quiet,
            self.settings,
        ))
    }

    /// Gives the slot of a delivery that ended to the mailbox that waits longest. That mailbox also
    /// has its own next wake, so an error here stops nothing.
    fn wake_waiting(&self, priority: Priority) {
        let budget = &mut attempt_budget(self.settings);
        let Ok(Some(id)) = self.slots.oldest_waiting(priority, budget) else {
            return;
        };
        if let Ok(Some(mailbox)) = Mailbox::existing(self.root, &id, self.settings, budget) {
            let _ = arming::wake_again(&mailbox, self.now, self.timers, self.settings, budget);
        }
    }

    /// Leaves one wake for the first work that remains, also for work that came during the pass.
    /// The hold can change during the pass, so the facts about the recipient are read again under
    /// the lock. After an error there, the facts `start` remain and the stored wake stays. Each
    /// read of the recipient has its own budget, so it leaves the time and the bytes for the wake.
    fn leave_wake(&self, start: &RecipientFacts, undone: &[Work]) -> Result<(), PassError> {
        // This read can build the staff index, so it is before the lock. The facts can change until
        // the lock, so only the second read decides.
        let _ = (self.read_recipient)(IndexBuild::Allowed, &mut attempt_budget(self.settings));
        let lock = self.mailbox.lock(&attempt_budget(self.settings))?;
        let present =
            (self.read_recipient)(IndexBuild::Forbidden, &mut attempt_budget(self.settings));
        let budget = &mut attempt_budget(self.settings);
        let recipient = present.as_ref().unwrap_or(start);
        let mut books = Books::open(self.mailbox, &lock, self.terms(recipient), budget)?;
        let before = books.schedule.clone();
        books
            .schedule
            .restore_delivery(&books.index, books.terms.quiet);
        let claim_times = books.set_claim_deadlines(budget)?;
        // This pass used the wake. The clock can show a time before the time of its timer.
        books.schedule.wake.take_if(|wake| {
            wake.armed_for <= self.now || self.used_unit == Some(wake.unit.as_str())
        });
        let next = Agenda {
            books:       &books,
            claim_times: &claim_times,
            hold:        recipient.hold,
        }
        .next_wake(undone);

        let wake = &mut books.schedule.wake;
        let uncovered = next.filter(|at| wake.as_ref().is_none_or(|stored| stored.armed_for > *at));
        let unused = if next.is_none() && present.is_ok() {
            wake.take()
        } else {
            None
        };
        if uncovered.is_none() {
            books.keep_wake()?;
        }
        let version = if uncovered.is_some() || books.schedule != before {
            books.commit_schedule(budget)?.version
        } else {
            books.schedule.version
        };
        drop(lock);
        if let Some(at) = uncovered {
            arming::start_wake(
                self.mailbox,
                version,
                at,
                self.timers,
                self.settings,
                budget,
            )?;
        }
        arming::retire(unused, self.timers, budget);
        present?;
        Ok(())
    }
}

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let (mailbox, version) = match read_options(&arguments) {
        Ok(options) => options,
        Err(error) => return arguments.usage_error(error),
    };
    match wake(&mailbox, version, settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => arguments.failure(format!("{:#}", anyhow::Error::from(error))),
    }
}

/// Reads the mailbox and the version. The version only names the timer that started the pass, and a
/// person can start a pass with no version. The due work comes from the stored state.
fn read_options(arguments: &Arguments) -> Result<(MailboxId, Option<u64>), OptionError> {
    let read = arguments.read(&WAKE_OPTIONS)?;
    read.no_words()?;
    let version = read
        .filled(SCHEDULE_VERSION_OPTION)?
        .map(|version| {
            version
                .parse()
                .map_err(|_| OptionError::Version(version.to_owned()))
        })
        .transpose()?;
    let mailbox = MailboxId::try_from(read.required(MAILBOX_OPTION)?)?;
    Ok((mailbox, version))
}

/// Does one pass of the mailbox `id` of this machine. The timer of `version` started it.
fn wake(id: &MailboxId, version: Option<u64>, settings: &Settings) -> Result<(), PassError> {
    let now = Timestamp::now();
    let budget = &mut attempt_budget(settings);
    let root = mailbox::root()?;
    let Some(mailbox) = Mailbox::existing(&root, id, settings, budget)? else {
        return Ok(());
    };
    let timers = Timers::from_path(settings.machines.timer_place())?;
    let address = match id {
        MailboxId::Staff(id) => Address::Staff(id.clone()),
        MailboxId::Conversation(native_id) => Address::Conversation(native_id.clone()),
    };
    let recipient = routing::resolve_here(&address, settings, budget)?;
    let transport;
    let route = match transport::for_family(recipient.family, settings) {
        Ok(enabled) => {
            transport = enabled;
            PassRoute::On(transport.as_ref())
        },
        Err(RouteError::Off(_)) => PassRoute::Off,
        Err(error) => return Err(error.into()),
    };
    let read_recipient = |index_build, budget: &mut Budget| {
        let recipient = match index_build {
            IndexBuild::Allowed => routing::resolve_here(&address, settings, budget),
            IndexBuild::Forbidden => {
                routing::resolve_recipient(&address, &Scope::Here, settings, budget)
            },
        };
        recipient.map(RecipientFacts::from)
    };
    Pass {
        root: &root,
        mailbox: &mailbox,
        route,
        read_recipient: &read_recipient,
        slots: &Slots::open()?,
        timers: &timers,
        used_unit: version
            .map(|version| timer::unit_name(id, version))
            .as_deref(),
        settings,
        now,
    }
    .run(&recipient.into())
}

/// The limits of one delivery. The records of a pass have the same limits.
fn attempt_budget(settings: &Settings) -> Budget {
    Budget::for_attempt(settings, settings.new_attempt(settings.delivery.timeout))
}

/// What the result of a delivery means for the pass. A refused route is no failure of the pass, so
/// only stderr has its cause.
fn progress(delivered: Result<Delivered, DeliveryError>) -> Result<Progress, PassError> {
    match delivered {
        Ok(
            Delivered::Confirmed
            | Delivered::Submitted
            | Delivered::Rejected
            | Delivered::Uncertain,
        ) => Ok(Progress::Moved),
        Ok(Delivered::Postponed) => Ok(Progress::Waits),
        Ok(Delivered::RouteRefused(error)) => {
            cli::print_error(format_args!(
                "{PROGRAM} {WAKE_COMMAND}: {:#}",
                anyhow::Error::from(error)
            ));
            Ok(Progress::Blocked)
        },
        Ok(Delivered::SlotBusy) => Ok(Progress::Blocked),
        Err(error) if error.is_done_elsewhere() => Ok(Progress::Waits),
        Err(error) => Err(error.into()),
    }
}

/// The processor time that this process used.
fn processor_time() -> Duration {
    time::clock_gettime(ClockId::ProcessCPUTime)
        .try_into()
        .unwrap_or(Duration::MAX)
}
