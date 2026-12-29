//! The `wake` command, which does the due work of one mailbox and leaves its next wake.

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use rustix::time;
use rustix::time::ClockId;
use serde::Deserialize;
use serde::Serialize;

use super::agenda;
use super::agenda::Agenda;
use super::agenda::Undone;
use super::agenda::Wait;
use super::agenda::Work;
use super::constants::MAILBOX_OPTION;
use super::constants::SCHEDULE_VERSION_OPTION;
use super::constants::WAKE_COMMAND;
use super::constants::WAKE_OPTIONS;
use super::notices;
use super::notices::DelayNotices;
use super::notices::FindSender;
use super::notices::MailboxNotices;
use super::notices::NoticeProgress;
use super::notifier;
use super::notifier::FindOwner;
use super::notifier::Notifier;
use super::repair;
use super::slots::SlotError;
use super::slots::Slots;
use super::state_file::StateError;
use super::timer;
use super::timer::ArmedWake;
use super::timer::TimerError;
use super::timer::Timers;
use super::timer::WakeState;
use crate::address::Address;
use crate::budget::Budget;
use crate::cli;
use crate::cli::arguments::ArgumentError;
use crate::cli::arguments::Arguments;
use crate::cli::arguments::ReadArguments;
use crate::config::Settings;
use crate::constants::HomeError;
use crate::identity::DeliveryId;
use crate::identity::IdentityError;
use crate::identity::MailboxId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::arming;
use crate::mailbox::arming::PreparedWake;
use crate::mailbox::cleanup;
use crate::mailbox::cleanup::CleanupError;
use crate::mailbox::cleanup::CleanupStep;
use crate::mailbox::delay::DeliveryEvidence;
use crate::mailbox::delay::PassMail;
use crate::mailbox::delay::SeenRecipient;
use crate::mailbox::delivery;
use crate::mailbox::delivery::Delivered;
use crate::mailbox::delivery::DeliveryContext;
use crate::mailbox::delivery::DeliveryError;
use crate::mailbox::delivery::Mail;
use crate::mailbox::delivery::ReadRecipient;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::delivery::SlotUse;
#[cfg(test)]
use crate::mailbox::delivery_tests::Scene;
use crate::mailbox::direct::DirectCheck;
use crate::mailbox::direct::DirectContext;
use crate::mailbox::recovery;
use crate::mailbox::recovery::RecoveryStep;
use crate::mailbox::schedule::StoredSchedule;
use crate::mailbox::schedule::WriterState;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::ClaimTime;
use crate::mailbox::settlement::Terms;
use crate::message::Hold;
use crate::message::Timestamp;
use crate::prompt;
use crate::routing;
use crate::routing::CurrentDestination;
use crate::routing::IndexBuild;
use crate::routing::RoutingError;
use crate::send::failure_alert::AlertTime;
use crate::send::failure_alert::ConditionChange;
use crate::send::failure_alert::FailureAlerts;
use crate::transport;
use crate::transport::FindRoute;
use crate::transport::RouteError;
use crate::transport::Transport;

/// Why the options of `wake`, `repair` or `restore` are not usable.
#[derive(Debug, thiserror::Error)]
pub(super) enum OptionError {
    #[error(transparent)]
    Argument(#[from] ArgumentError),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("`{0}` is not a version of a schedule")]
    Version(String),
    #[error("`{0}` is not `<owner>:<mailbox>:<version>`")]
    Instance(String),
}

/// The version of the schedule that names the timer of a pass. The file form is a number or `null`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum WakeVersion {
    Known(u64),
    /// A person or a repair wake started the command.
    Unknown,
}

impl WakeVersion {
    /// Reads the option `--version`, which can be absent.
    pub(super) fn from_option(read: &ReadArguments) -> Result<Self, OptionError> {
        read.filled(SCHEDULE_VERSION_OPTION)?
            .map_or(Ok(Self::Unknown), Self::try_from)
    }

    /// The timer of `mailbox` of this machine that this version names. A machine with no alias
    /// has no timer.
    pub(super) fn unit(self, mailbox: &MailboxId, settings: &Settings) -> Option<String> {
        match (self, &settings.machines.this) {
            (Self::Known(version), Some(owner)) => Some(timer::unit_name(owner, mailbox, version)),
            (Self::Unknown, _) | (_, None) => None,
        }
    }
}

impl TryFrom<&str> for WakeVersion {
    type Error = OptionError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        text.parse()
            .map(Self::Known)
            .map_err(|_| OptionError::Version(text.to_owned()))
    }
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
    #[error(transparent)]
    Cleanup(#[from] CleanupError),
    #[error("the repair request cannot be removed")]
    Request(#[from] StateError),
}

/// The route of a pass.
#[derive(Clone, Copy)]
pub(super) enum PassRoute<'a> {
    /// The settings keep the route off.
    Off,
    On(&'a dyn Transport),
    /// The staff record does not have the recipient, so its family is not known. Only a claim names
    /// a route, which looks for the proof of its submission. All other mail waits.
    OfClaims,
}

/// What a part of the pass did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Progress {
    /// The server refused a delivery. Only checks, cleanup and notices can continue.
    Refused,
    /// The claim or the mail has a new state.
    Moved,
    /// The work has a new time, or another process has it.
    Waits,
    /// The route takes the work from this time.
    WaitsUntil(Timestamp),
    /// No route or no slot takes the work now, or a notice about direct mail had an error.
    Blocked,
    /// The mailbox has no files and no work.
    Emptied,
}

/// Whether a pass gave any work a new state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassAdvance {
    Stuck,
    Moved,
}

/// How the work of a pass ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassEnd {
    /// The pass came to the end of its due work.
    Complete,
    /// The processor time ended after some work moved. The next pass continues at once.
    Stopped,
    /// The processor time ended and no work moved.
    Stalled,
}

/// One pass of a mailbox at one time.
pub(super) struct Pass<'a> {
    /// The folder of the mailboxes.
    pub(super) root:           &'a Path,
    pub(super) mailbox:        &'a Mailbox,
    pub(super) route:          PassRoute<'a>,
    /// Finds the route that a claim names.
    pub(super) find_route:     &'a FindRoute<'a>,
    pub(super) read_recipient: &'a ReadRecipient<'a>,
    pub(super) find_owner:     &'a FindOwner<'a>,
    pub(super) find_sender:    &'a FindSender<'a>,
    /// The alerts about deliveries that stop before their write.
    pub(super) failure_alerts: &'a FailureAlerts<'a>,
    pub(super) slots:          &'a Slots,
    pub(super) timers:         &'a Timers,
    /// The timer that started this pass.
    pub(super) used_unit:      Option<&'a str>,
    pub(super) settings:       &'a Settings,
    pub(super) now:            Timestamp,
}

impl Pass<'_> {
    /// Does the due work for a recipient that had the facts `recipient` at the start. A mailbox
    /// that another pass emptied during this one has no work, so the errors from that are no
    /// failure.
    pub(super) fn run(&self, recipient: &RecipientFacts) -> Result<(), PassError> {
        self.do_due_work(recipient).or_else(|error| {
            if matches!(error, PassError::Delivery(DeliveryError::AfterRefusal(_))) {
                return Err(error);
            }
            match self
                .mailbox
                .stored_schedule(&mut attempt_budget(self.settings))
            {
                Ok(StoredSchedule::Absent) => Ok(()),
                _ => Err(error),
            }
        })
    }

    /// After an error the other work continues, and the first error is the result.
    fn do_due_work(&self, recipient: &RecipientFacts) -> Result<(), PassError> {
        let budget = &mut attempt_budget(self.settings);
        let limit = self.entry_limit();
        let step = recovery::recover(self.mailbox, self.terms(recipient), limit, budget)?;
        if step == RecoveryStep::More {
            // The repair can use its budget up, and the wake is necessary after it.
            let budget = &mut attempt_budget(self.settings);
            arming::wake_again(self.mailbox, self.now, self.timers, self.settings, budget)?;
            return Ok(());
        }
        if !matches!(self.route, PassRoute::OfClaims)
            && let Err(error) = prompt::settle_pass(self.mailbox, self.terms(recipient))
        {
            cli::print_command_error(WAKE_COMMAND, error);
        }
        let (mut due, claims_before) =
            self.due_work(recipient, &mut attempt_budget(self.settings))?;
        let after_repair_interval = |work| Undone {
            work,
            wait: Wait::RepairInterval,
        };
        let mut undone = Vec::new();
        let mut evidence = DeliveryEvidence::default();
        let mut untried_priorities = Vec::new();
        let mut advance = PassAdvance::Stuck;
        let mut end = PassEnd::Complete;
        let mut result = Ok(());
        while let Some(work) = due.pop_front() {
            let step = self.perform(work, recipient, &mut evidence);
            if matches!(
                &step,
                Ok(Progress::Refused) | Err(PassError::Delivery(DeliveryError::AfterRefusal(_)))
            ) {
                advance = PassAdvance::Moved;
                stop_deliveries(work, &mut due, &mut untried_priorities);
            }
            match step {
                Ok(Progress::Moved) => {
                    advance = PassAdvance::Moved;
                    if work == Work::Deliver(Priority::Urgent) {
                        due.push_front(work);
                    }
                },
                Ok(Progress::Refused | Progress::Waits) => {},
                Ok(Progress::WaitsUntil(free)) => undone.push(Undone {
                    work,
                    wait: Wait::Until(free),
                }),
                Ok(Progress::Blocked) => undone.push(after_repair_interval(work)),
                Ok(Progress::Emptied) => {
                    return match result {
                        Err(PassError::Delivery(DeliveryError::AfterRefusal(_))) => result,
                        _ => Ok(()),
                    };
                },
                Err(error) => {
                    undone.push(after_repair_interval(work));
                    result = result.and(Err(error));
                },
            }
            // The notices have a time limit of their own, so they do not wait.
            if processor_time() > self.settings.wake.cpu_time
                && due.iter().any(|work| *work != Work::Notify)
            {
                end = match advance {
                    PassAdvance::Moved => PassEnd::Stopped,
                    PassAdvance::Stuck => PassEnd::Stalled,
                };
                break;
            }
        }
        untried_priorities.extend(due.iter().filter_map(|work| match work {
            Work::Deliver(priority) => Some(*priority),
            _ => None,
        }));
        if end == PassEnd::Stalled {
            // A pass at once would stop at the same work. When this work never moves and always
            // uses the whole time, the work after it never runs. This is the condition
            // `MailboxCondition::Stalled`, and its notice tells the owner.
            if due
                .iter()
                .any(|work| matches!(work, Work::Deliver(_) | Work::Retry { .. }))
            {
                evidence.add_untried();
            }
            let delayed = due.into_iter().filter(|work| *work != Work::Notify);
            undone.extend(delayed.map(after_repair_interval));
            if let Err(error) = self.report_stall(recipient, &evidence) {
                undone.push(after_repair_interval(Work::Notify));
                result = result.and_then(|()| Err(error.into()));
            }
        }
        // The wake is necessary also after an error.
        let mail = PassMail {
            evidence:           &evidence,
            claims_before:      &claims_before,
            untried_priorities: &untried_priorities,
        };
        let wake_left = self.leave_wake(recipient, &undone, mail, end);
        result.and(wake_left)
    }

    /// Asks for the notice about a stall and sends each due notice one time.
    fn report_stall(
        &self,
        recipient: &RecipientFacts,
        evidence: &DeliveryEvidence,
    ) -> Result<(), MailboxError> {
        let notices = self.notices(recipient, evidence);
        notices.request_stall_notice()?;
        notices.send()?;
        Ok(())
    }

    /// The entries that one repair or one cleanup can inspect.
    fn entry_limit(&self) -> usize {
        usize::try_from(self.settings.wake.cleanup_entries).unwrap_or(usize::MAX)
    }

    fn terms(&self, recipient: &RecipientFacts) -> Terms<'_> {
        Terms {
            settings: self.settings,
            now:      self.now,
            quiet:    recipient.quiet.into(),
        }
    }

    /// The due work, and the times of the claims before it.
    fn due_work(
        &self,
        recipient: &RecipientFacts,
        budget: &mut Budget,
    ) -> Result<(VecDeque<Work>, Vec<ClaimTime>), MailboxError> {
        let lock = self.mailbox.lock(budget)?;
        let terms = self.terms(recipient);
        agenda::read(
            self.mailbox,
            &lock,
            terms,
            recipient.hold,
            budget,
            |agenda| (agenda.due().into(), agenda.claim_times.to_vec()),
        )
    }

    /// Does one part of the work with its own budget. A delivery adds its result to `evidence`.
    fn perform(
        &self,
        work: Work,
        recipient: &RecipientFacts,
        evidence: &mut DeliveryEvidence,
    ) -> Result<Progress, PassError> {
        match work {
            Work::Deliver(priority) => self.deliver(priority, evidence, |context, budget| {
                delivery::deliver(context, Mail::Oldest(priority), budget)
            }),
            Work::Check(delivery) => self.check(delivery),
            Work::Direct(delivery) => self.check_direct(delivery, recipient, evidence),
            Work::Retry { delivery, priority } => {
                self.deliver(priority, evidence, |context, budget| {
                    delivery::retry(context, delivery, budget)
                })
            },
            Work::Clean => self.clean(recipient),
            Work::Notify => Ok(match self.notices(recipient, evidence).send()? {
                NoticeProgress::Sent => Progress::Moved,
                NoticeProgress::Nothing => Progress::Waits,
            }),
        }
    }

    /// Makes one `attempt` with the route of the recipient, and gives its slot to a waiting
    /// mailbox.
    fn deliver(
        &self,
        priority: Priority,
        evidence: &mut DeliveryEvidence,
        attempt: impl FnOnce(&DeliveryContext<'_>, &mut Budget) -> Result<Delivered, DeliveryError>,
    ) -> Result<Progress, PassError> {
        let PassRoute::On(transport) = self.route else {
            return Ok(Progress::Blocked);
        };
        let slot_use = Cell::default();
        let delivered = attempt(
            &self.context(transport, &slot_use),
            &mut attempt_budget(self.settings),
        );
        if slot_use.get() == SlotUse::Held {
            wake_waiting(
                self.root,
                self.slots,
                priority,
                self.now,
                self.timers,
                self.settings,
                &mut attempt_budget(self.settings),
            );
        }
        evidence.add(&delivered);
        self.tell_owner(transport, &delivered);
        progress(delivered)
    }

    /// Looks for the proof of a submission. With no known recipient, the claim names the route.
    fn check(&self, delivery: DeliveryId) -> Result<Progress, PassError> {
        let claim_route;
        let transport = match self.route {
            PassRoute::Off => return Ok(Progress::Blocked),
            PassRoute::On(transport) => transport,
            PassRoute::OfClaims => {
                let budget = &mut attempt_budget(self.settings);
                let family = match delivery::submitted_family(self.mailbox, delivery, budget) {
                    Err(error) if error.is_done_elsewhere() => return Ok(Progress::Waits),
                    family => family?,
                };
                claim_route = match (self.find_route)(family, self.settings) {
                    Err(RouteError::Off(_)) => return Ok(Progress::Blocked),
                    route => route?,
                };
                claim_route.as_ref()
            },
        };
        let slot_use = Cell::default();
        let checked = delivery::check(&self.context(transport, &slot_use), delivery);
        self.tell_owner(transport, &checked);
        progress(checked)
    }

    /// Does the due check of a direct message. After the last one, it sends the notice and ends the
    /// record. The claim names the route. A notice with an error is no failure of the pass, because
    /// the record stays for the next try.
    fn check_direct(
        &self,
        delivery: DeliveryId,
        recipient: &RecipientFacts,
        evidence: &DeliveryEvidence,
    ) -> Result<Progress, PassError> {
        let context = DirectContext {
            mailbox:    self.mailbox,
            find_route: self.find_route,
            terms:      self.terms(recipient),
        };
        let notice = match context.check(delivery)? {
            DirectCheck::Waits => return Ok(Progress::Waits),
            DirectCheck::Moved => return Ok(Progress::Moved),
            DirectCheck::Ended(notice) => notice,
        };
        if let Err(error) = self.notices(recipient, evidence).send_direct(&notice) {
            cli::print_command_error(WAKE_COMMAND, error);
            return Ok(Progress::Blocked);
        }
        context.end(&notice)?;
        Ok(Progress::Moved)
    }

    /// Opens and ends the alerts to the owner after a delivery or its check. An error here is no
    /// failure of the pass, and the next delivery tries again.
    fn tell_owner(&self, transport: &dyn Transport, delivered: &Result<Delivered, DeliveryError>) {
        self.failure_alerts.tell_owner(
            WAKE_COMMAND,
            transport.take_session_records(),
            ConditionChange::after_stored(self.mailbox.id(), delivered),
        );
    }

    fn context<'c>(
        &'c self,
        transport: &'c dyn Transport,
        slot_use: &'c Cell<SlotUse>,
    ) -> DeliveryContext<'c> {
        DeliveryContext {
            mailbox: self.mailbox,
            transport,
            read_recipient: self.read_recipient,
            slots: self.slots,
            slot_use,
            settings: self.settings,
            now: self.now,
        }
    }

    /// The notices of the mailbox after deliveries that gave `evidence`. With the route off, no
    /// sender expects a delivery.
    fn notices(
        &self,
        recipient: &RecipientFacts,
        evidence: &DeliveryEvidence,
    ) -> MailboxNotices<'_> {
        MailboxNotices {
            mailbox:       self.mailbox,
            terms:         self.terms(recipient),
            delay_notices: match (self.seen(recipient), evidence) {
                (SeenRecipient::Excused, _) | (_, DeliveryEvidence::Reached) => {
                    DelayNotices::Withheld
                },
                (SeenRecipient::Listed | SeenRecipient::Missing, _) => DelayNotices::Sent,
            },
            notifier:      Notifier {
                mailboxes:  self.root,
                timers:     self.timers,
                find_owner: self.find_owner,
                settings:   self.settings,
                now:        self.now,
            },
            find_sender:   self.find_sender,
        }
    }

    /// What `recipient` and the route say about the delivery of its mail.
    fn seen(&self, recipient: &RecipientFacts) -> SeenRecipient {
        if matches!(self.route, PassRoute::Off) || recipient.hold != Hold::Active {
            return SeenRecipient::Excused;
        }
        match recipient.destination {
            CurrentDestination::Known(_) => SeenRecipient::Listed,
            CurrentDestination::None => SeenRecipient::Missing,
        }
    }

    /// Removes what expired. A mailbox that is empty after this has no use for its wake.
    fn clean(&self, recipient: &RecipientFacts) -> Result<Progress, PassError> {
        let budget = &mut attempt_budget(self.settings);
        let limit = self.entry_limit();
        let wake = arming::stored_wake(self.mailbox, budget)?;
        let step = cleanup::clean(self.mailbox, self.terms(recipient), limit, budget)?;
        // The marks of the failure alerts are not of this mailbox, so an error stops no pass.
        let budget = &mut attempt_budget(self.settings);
        if let Err(error) = self.failure_alerts.expire_marks(limit, budget) {
            cli::print_command_error(WAKE_COMMAND, error);
        }
        match step {
            CleanupStep::Done | CleanupStep::More => Ok(Progress::Moved),
            CleanupStep::Emptied => {
                let unused = wake.filter(|wake| self.used_unit != Some(wake.unit.as_str()));
                arming::retire(unused, self.timers, &attempt_budget(self.settings));
                Ok(Progress::Emptied)
            },
        }
    }

    /// Leaves one wake for the first work that remains, also for work that came during the pass.
    /// The hold can change during the pass, so the facts about the recipient are read again under
    /// the lock. After an error there, the facts `start` remain and the stored wake stays. Each
    /// read of the recipient has its own budget, so it leaves the time and the bytes for the wake.
    /// The same change stores what the pass learned about a delay from `mail`, and the end of a
    /// stall.
    fn leave_wake(
        &self,
        start: &RecipientFacts,
        undone: &[Undone],
        mail: PassMail<'_>,
        end: PassEnd,
    ) -> Result<(), PassError> {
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
        let claim_times = books.set_claim_deadlines(budget.deadline)?;
        if books.schedule.writer_state() == WriterState::Taking
            && let Ok(recipient) = &present
        {
            books.record_delay(self.seen(recipient), mail, &claim_times);
        }
        if end == PassEnd::Complete {
            books.end_stall();
        }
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
        // The timer of a wake that is not confirmed can fail to start, so it covers no work.
        let covers = |stored: &ArmedWake, at: Timestamp| {
            stored.state == WakeState::Confirmed && stored.armed_for <= at
        };
        let uncovered = next.filter(|at| wake.as_ref().is_none_or(|stored| !covers(stored, *at)));
        let unused = if next.is_none() && present.is_ok() {
            wake.take()
        } else {
            None
        };
        let prepared = uncovered
            .map(|at| PreparedWake::store_in(&mut books.schedule, self.mailbox, at, self.settings))
            .transpose()?;
        if prepared.is_none() {
            books.keep_wake()?;
        }
        if books.schedule != before {
            books.commit_schedule(budget)?;
        }
        drop(lock);
        if let Some(prepared) = prepared {
            prepared.start(self.mailbox, self.timers, self.settings, budget)?;
        }
        arming::retire(unused, self.timers, budget);
        present?;
        Ok(())
    }
}

/// Runs the retry from the agenda that the pass read before the move.
#[cfg(test)]
pub(crate) fn retry_across_move(
    scene: &Scene,
    transport: &dyn Transport,
    now: Timestamp,
    change: impl FnOnce(),
) {
    let office = super::notices_tests::Office::new();
    let result = office.with_pass(scene, now, |pass| {
        let pass = Pass {
            route: PassRoute::On(transport),
            ..pass
        };
        let (work, _) = pass.due_work(&scene.recipient, &mut attempt_budget(&scene.settings))?;
        change();
        let mut retries = 0;
        for item in work {
            if matches!(item, Work::Retry { .. }) {
                let progress =
                    pass.perform(item, &scene.recipient, &mut DeliveryEvidence::default())?;
                assert_eq!(progress, Progress::Waits);
                retries += 1;
            }
        }
        Ok::<_, PassError>(retries)
    });
    assert!(matches!(result, Ok(1)), "{result:?}");
}

pub(crate) fn run(arguments: Arguments, settings: &Settings) -> ExitCode {
    let (mailbox, version) = match read_options(&arguments) {
        Ok(options) => options,
        Err(error) => return arguments.usage_error(error),
    };
    let now = Timestamp::now();
    let result = wake(&mailbox, version, now, settings)
        .and_then(|()| Ok(repair::end_request(&mailbox, settings)?));
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    let text = format!("{:#}", anyhow::Error::from(error));
    if let Err(error) = repair::record_failure(&mailbox, version, &text, now, settings) {
        cli::print_command_error(WAKE_COMMAND, error);
    }
    // The service manager starts a wake with a version again.
    if version == WakeVersion::Unknown
        && let Err(error) = repair::repair_after_pass(&mailbox, now, settings)
    {
        cli::print_command_error(WAKE_COMMAND, error);
    }
    arguments.failure(text)
}

/// Reads the mailbox and the version. The version only names the timer that started the pass, and a
/// person can start a pass with no version. The due work comes from the stored state.
fn read_options(arguments: &Arguments) -> Result<(MailboxId, WakeVersion), OptionError> {
    let read = arguments.read(&WAKE_OPTIONS)?;
    read.no_words()?;
    let version = WakeVersion::from_option(&read)?;
    let mailbox = MailboxId::try_from(read.required(MAILBOX_OPTION)?)?;
    Ok((mailbox, version))
}

/// Does one pass of the mailbox `id` of this machine. The timer of `version` started it.
fn wake(
    id: &MailboxId,
    version: WakeVersion,
    now: Timestamp,
    settings: &Settings,
) -> Result<(), PassError> {
    let budget = &mut attempt_budget(settings);
    let root = mailbox::root()?;
    let Some(mailbox) = Mailbox::existing(&root, id, budget)? else {
        return Ok(());
    };
    let timers = Timers::from_path(settings.machines.timer_place())?;
    let address = Address::from(id);
    let transport;
    let (route, recipient) = match routing::resolve_here(&address, settings, budget) {
        Err(RoutingError::Unknown(_)) => (PassRoute::OfClaims, RecipientFacts::removed()),
        recipient => {
            let recipient = recipient?;
            let route = match transport::for_family(recipient.family, settings) {
                Ok(enabled) => {
                    transport = enabled;
                    PassRoute::On(transport.as_ref())
                },
                Err(RouteError::Off(_)) => PassRoute::Off,
                Err(error) => return Err(error.into()),
            };
            (route, recipient.into())
        },
    };
    Pass {
        root: &root,
        mailbox: &mailbox,
        route,
        find_route: &transport::for_family,
        read_recipient: &|index_build, budget| {
            listed_or_removed(RecipientFacts::read(
                &address,
                index_build,
                settings,
                budget,
            ))
        },
        find_owner: &notifier::alert_holder,
        find_sender: &notices::original_sender,
        failure_alerts: &FailureAlerts::of_this_machine(settings, now, AlertTime::Each)?,
        slots: &Slots::open()?,
        timers: &timers,
        used_unit: version.unit(id, settings).as_deref(),
        settings,
        now,
    }
    .run(&recipient)
}

/// Gives the facts about a removed member for a recipient that is not in the staff record. Its mail
/// stays, so this is no error of the pass.
pub(super) fn listed_or_removed(
    recipient: Result<RecipientFacts, RoutingError>,
) -> Result<RecipientFacts, RoutingError> {
    match recipient {
        Err(RoutingError::Unknown(_)) => Ok(RecipientFacts::removed()),
        recipient => recipient,
    }
}

/// Gives the slot of a delivery that ended to the mailbox that waits longest. That mailbox also has
/// its own next wake, so an error here stops nothing.
pub(crate) fn wake_waiting(
    root: &Path,
    slots: &Slots,
    priority: Priority,
    now: Timestamp,
    timers: &Timers,
    settings: &Settings,
    budget: &mut Budget,
) {
    let Ok(Some(id)) = slots.oldest_waiting(priority, budget) else {
        return;
    };
    if let Ok(Some(mailbox)) = Mailbox::existing(root, &id, budget) {
        let _ = arming::wake_again(&mailbox, now, timers, settings, budget);
    }
}

/// The limits of one delivery. The records of a pass have the same limits.
pub(super) fn attempt_budget(settings: &Settings) -> Budget {
    Budget::for_attempt(settings, settings.new_attempt(settings.delivery.timeout))
}

/// Keep checks, cleanup and notices. Remember the priorities of mail that still waits.
fn stop_deliveries(work: Work, due: &mut VecDeque<Work>, untried_priorities: &mut Vec<Priority>) {
    if work == Work::Deliver(Priority::Urgent) {
        untried_priorities.push(Priority::Urgent);
    }
    due.retain(|work| match work {
        Work::Deliver(priority) => {
            untried_priorities.push(*priority);
            false
        },
        Work::Retry { .. } => false,
        _ => true,
    });
}

/// What the result of a delivery means for the pass. A refused route is no failure of the pass, so
/// only stderr has its cause.
fn progress(delivered: Result<Delivered, DeliveryError>) -> Result<Progress, PassError> {
    match delivered {
        Ok(Delivered::Rejected(retry)) if retry.pause_end().is_some() => Ok(Progress::Refused),
        Ok(
            Delivered::Confirmed
            | Delivered::ConfirmedOpen
            | Delivered::Submitted
            | Delivered::Rejected(_)
            | Delivered::Lost
            | Delivered::Uncertain,
        ) => Ok(Progress::Moved),
        Ok(Delivered::Postponed) => Ok(Progress::Waits),
        Ok(Delivered::Paused(at) | Delivered::Later(at)) => Ok(Progress::WaitsUntil(at)),
        Ok(Delivered::RouteRefused(error)) => {
            cli::print_command_error(WAKE_COMMAND, error);
            Ok(Progress::Blocked)
        },
        Ok(Delivered::SlotBusy) => Ok(Progress::Blocked),
        Err(DeliveryError::AfterRefusal(error)) if error.is_done_elsewhere() => {
            Ok(Progress::Refused)
        },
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
