//! The one decision for one message, and the result that the caller reads.
//!
//! A result never says more than the program can prove. `FAILED` has the proof that nothing went to
//! the recipient. No text permits a second send after a possible write.

use std::time::Duration;

use anyhow::Error;

use super::constants::ALERT_TIME;
use super::constants::DELIVERY_SETTLEMENT_TIME;
use super::constants::SEND_COMMAND;
use super::direct;
use super::direct::DirectError;
use super::failure_alert::AlertTime;
use super::failure_alert::ConditionChange;
use super::failure_alert::FailureAlerts;
use super::options::IdSource;
use super::options::Timeout;
use super::recipient_search;
use super::recipient_search::SearchDecision;
use super::report;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::cli::recipient_options::RecipientOptions;
use crate::config::Settings;
use crate::config::WaitFault;
use crate::constants::HomeError;
use crate::constants::MACHINE;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::AdmitRefusal;
use crate::mailbox::AdmitRequest;
use crate::mailbox::delivery::Delivered;
use crate::mailbox::delivery::DeliveryError;
use crate::mailbox::delivery::RecipientFacts;
use crate::mailbox::delivery::Retry;
use crate::mailbox::direct::DirectCount;
use crate::message;
use crate::message::AddressType;
use crate::message::Protection;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::message::UrgentFlag;
use crate::outcome::DeliveryState;
use crate::outcome::HandoffWait;
use crate::outcome::Outcome;
use crate::outcome::Report;
use crate::remote::Action;
use crate::remote::Answer;
use crate::remote::Mail;
use crate::remote::Ssh;
use crate::remote::SshError;
use crate::routing;
use crate::routing::EndsError;
use crate::routing::MessageEnds;
use crate::routing::Recipient;
use crate::transport;
use crate::transport::SessionRecords;
use crate::wake::slots::SlotError;
use crate::zone::Zone;

/// What the caller wants to send.
pub(super) struct Draft {
    pub(super) id_source:  IdSource,
    pub(super) recipient:  RecipientOptions,
    pub(super) body:       String,
    pub(super) urgent:     UrgentFlag,
    pub(super) protection: Protection,
    pub(super) timeout:    Timeout,
}

/// Where a message goes.
enum MessageRoute {
    /// To the conversation of the recipient on this machine. No mailbox stores its text.
    Direct(Duration),
    /// To the mailbox on this machine.
    MailboxHere,
    /// To the mailbox on the machine of the recipient.
    MailboxThere,
}

struct SendLimit {
    deadline: Deadline,
    duration: Duration,
}

impl SendLimit {
    fn new(duration: Duration) -> Self {
        Self {
            deadline: Deadline::after(duration).settled_within(DELIVERY_SETTLEMENT_TIME),
            duration,
        }
    }
}

/// The limits start before the lookup that determines the priority.
struct SendTimes {
    routine: SendLimit,
    urgent:  Result<SendLimit, WaitFault>,
}

impl SendTimes {
    fn new(routine: Duration, settings: &Settings) -> Self {
        Self {
            routine: SendLimit::new(routine),
            urgent:  settings.waits.short.clone().map(SendLimit::new),
        }
    }

    fn lookup(&self) -> Duration {
        let routine = self.routine.duration;
        self.urgent
            .as_ref()
            .map_or(routine, |limit| routine.max(limit.duration))
    }

    fn route(
        self,
        message: &StoredMessage,
        machine: &MachineName,
        family: Family,
        settings: &Settings,
    ) -> Result<(MessageRoute, SendLimit), WaitFault> {
        let local = settings.machines.this.as_ref() == Some(machine);
        Ok(match (local, message.priority) {
            (false, Priority::Routine) => (MessageRoute::MailboxThere, self.routine),
            (false, Priority::Urgent) => (MessageRoute::MailboxThere, self.urgent?),
            (true, Priority::Routine) => (MessageRoute::MailboxHere, self.routine),
            (true, Priority::Urgent) => {
                let limit = self.urgent?;
                let time = settings.waits.fast.clone()?;
                let route = if message.sender_family == Some(family) {
                    MessageRoute::Direct(time)
                } else {
                    MessageRoute::MailboxHere
                };
                (route, limit)
            },
        })
    }
}

/// The result of one message, and what its delivery means for the alerts to the owner.
pub(super) struct Decision {
    pub(super) report: Report,
    /// The end of the time limit of the message.
    deadline:          Deadline,
    alert_facts:       AlertFacts,
}

impl Decision {
    fn wait_fault(fault: WaitFault, source: IdSource, id: MessageId, deadline: Deadline) -> Self {
        Self {
            report: failed_report(fault.into(), source).with_id(id),
            deadline,
            alert_facts: AlertFacts {
                session_records:  SessionRecords::NotSearched,
                condition_change: ConditionChange::WaitTimes,
            },
        }
    }

    const fn without_delivery(report: Report, deadline: Deadline) -> Self {
        Self {
            report,
            deadline,
            alert_facts: AlertFacts::without_delivery(),
        }
    }

    /// Opens and ends the alerts to the owner. An error here changes no result, so only stderr has
    /// it.
    pub(super) fn tell_owner<'a>(
        self,
        make_alerts: impl FnOnce(AlertTime) -> Result<FailureAlerts<'a>, HomeError>,
    ) {
        let AlertFacts {
            session_records,
            condition_change,
        } = self.alert_facts;
        if session_records == SessionRecords::NotSearched
            && condition_change == ConditionChange::None
        {
            return;
        }
        let alert_time = if condition_change == ConditionChange::WaitTimes {
            AlertTime::Each
        } else {
            AlertTime::Until(alert_end(self.deadline))
        };
        match make_alerts(alert_time) {
            Ok(failure_alerts) => {
                failure_alerts.tell_owner(SEND_COMMAND, session_records, condition_change);
            },
            Err(error) => report::print_cause(error),
        }
    }
}

/// The end of all alerts of one `send`, for a message with the time limit `deadline`. Alerts after
/// a fast failure also get the time that its settlement did not use. The removal of an alert that
/// was not stored ends at the same time. A reservation that stays is no message, and the next pass
/// of the mailbox removes it.
fn alert_end(deadline: Deadline) -> Deadline {
    deadline.after_result(DELIVERY_SETTLEMENT_TIME + ALERT_TIME)
}

/// What a delivery shows about the conditions that the owner gets alerts for.
struct AlertFacts {
    session_records:  SessionRecords,
    condition_change: ConditionChange,
}

impl AlertFacts {
    /// The facts of a message that no route of this machine took.
    const fn without_delivery() -> Self {
        Self {
            session_records:  SessionRecords::NotSearched,
            condition_change: ConditionChange::None,
        }
    }
}

/// What one route did with the message. After an error, this command stored nothing and delivered
/// nothing.
struct Attempt {
    result:      Result<Report, Error>,
    alert_facts: AlertFacts,
}

impl From<Result<Report, Error>> for Attempt {
    fn from(result: Result<Report, Error>) -> Self {
        Self {
            result,
            alert_facts: AlertFacts::without_delivery(),
        }
    }
}

/// Delivers or stores the message at the time `now`, one time at most. The message has the time of
/// its ID, so a repeat with the same ID is the same message.
pub(super) fn decide(draft: Draft, now: Timestamp, settings: &Settings) -> Decision {
    let id_source = draft.id_source;
    let (id, now) = id_and_time(id_source, now);
    let routine_time = match draft.timeout {
        Timeout::FromSettings => settings.delivery.timeout,
        Timeout::Given(time) => time,
    };
    let times = SendTimes::new(routine_time, settings);
    let limits = settings.new_attempt(times.lookup());
    let mut budget = Budget::for_attempt(settings, limits);

    let RecipientOptions {
        to,
        address,
        from,
        scope,
    } = draft.recipient;
    let ends = routing::resolve_ends(&from, &address, &scope, settings, &mut budget);
    let MessageEnds { sender, recipient } = match ends {
        Ok(ends) => ends,
        Err(error) => {
            let report = lookup_report(error, id_source, id);
            return Decision::without_delivery(report, budget.deadline);
        },
    };
    let priority = message::priority(draft.urgent, &draft.body, recipient.role);
    let message = StoredMessage {
        id,
        sender_family: sender.sender.family(),
        from: sender.sender,
        to,
        address_type: AddressType::from(&address),
        recipient: recipient.bound.clone(),
        reply_route: sender.reply_route,
        sent_at: id.into(),
        priority,
        body: draft.body,
    };

    let routine_end = times.routine.deadline;
    let stopped = |fault| Decision::wait_fault(fault, id_source, id, routine_end);
    let (route, limit) =
        match times.route(&message, recipient.machine(), recipient.family, settings) {
            Ok(plan) => plan,
            Err(fault) => return stopped(fault),
        };
    let deadline = limit.deadline;
    budget.deadline = deadline;
    if !matches!(route, MessageRoute::MailboxThere) && recipient.has_assumed_machine() {
        match recipient_search::decide(&message, id_source, settings, &budget) {
            Err(fault) => return stopped(fault),
            Ok(SearchDecision::Proceed) => {},
            Ok(SearchDecision::Refuse) => {
                let detail = format!(
                    "no session record or transcript on this machine has {}. The message is not stored. \
                     Use {MACHINE} to name another machine.",
                    message.to
                );
                return Decision::without_delivery(Report::new(Outcome::Refused, detail), deadline);
            },
        }
    }
    let request = AdmitRequest {
        message,
        quiet: recipient.quiet_period,
        hold: recipient.hold,
        protection: draft.protection,
    };
    let Attempt {
        result,
        alert_facts,
    } = match route {
        MessageRoute::Direct(check_time) => checked_direct(
            &request, &recipient, id_source, now, budget, check_time, settings,
        ),
        MessageRoute::MailboxHere => {
            store_here(&request, recipient.family, now, settings, &mut budget)
        },
        MessageRoute::MailboxThere => store_there(
            request,
            recipient.machine(),
            limit.duration,
            settings,
            &mut budget,
        )
        .into(),
    };
    Decision {
        report: result
            .unwrap_or_else(|error| failed_report(error, id_source))
            .with_id(id),
        deadline,
        alert_facts,
    }
}

/// The ID of the message, and the time of the decision. A new ID can have a later time than `now`,
/// and its message is not from the future, so the time of the decision is then that of the ID.
fn id_and_time(id_source: IdSource, now: Timestamp) -> (MessageId, Timestamp) {
    match id_source {
        IdSource::New => {
            let id = MessageId::new();
            (id, now.max(id.into()))
        },
        IdSource::Given(id) => (id, now),
    }
}

fn checked_direct(
    request: &AdmitRequest,
    recipient: &Recipient,
    id_source: IdSource,
    now: Timestamp,
    mut budget: Budget,
    check_time: Duration,
    settings: &Settings,
) -> Attempt {
    let check = match id_source {
        IdSource::Given(id) => mailbox::check_direct_id(&recipient.mailbox, id, &mut budget),
        IdSource::New => Ok(()),
    };
    match check.and_then(|()| mailbox::check_time(request.message.sent_at, now, settings)) {
        Ok(()) => counted_delivery(request, recipient, now, budget, check_time, settings),
        Err(refusal) => first_report(Answer::from(refusal), &settings.zone).into(),
    }
}

fn counted_delivery(
    request: &AdmitRequest,
    recipient: &Recipient,
    now: Timestamp,
    budget: Budget,
    check_time: Duration,
    settings: &Settings,
) -> Attempt {
    let deadline = budget.deadline;
    let count = mailbox::direct::count(request, now, deadline, settings).unwrap_or_else(|error| {
        report::print_cause(error);
        DirectCount::Unchanged
    });
    if let DirectCount::Held { copy } = count {
        let refusal = AdmitRefusal::RepeatHeld { copy };
        return first_report(Answer::from(refusal), &settings.zone).into();
    }
    let attempt = send_direct(&request.message, recipient, budget, check_time, settings);
    if attempt.result.is_err()
        && let DirectCount::Added(mailbox) = count
        && let Err(error) =
            mailbox::direct::take_back(&mailbox, request.message.id, deadline, settings)
    {
        report::print_cause(error);
    }
    attempt
}

/// Delivers the message direct.
fn send_direct(
    message: &StoredMessage,
    recipient: &Recipient,
    budget: Budget,
    check_time: Duration,
    settings: &Settings,
) -> Attempt {
    let (result, session_records) = match transport::for_family(recipient.family, settings) {
        Ok(transport) => (
            direct::direct(
                message,
                recipient,
                transport.as_ref(),
                budget,
                check_time,
                settings,
            ),
            transport.take_session_records(),
        ),
        Err(error) => (Err(DirectError::from(error)), SessionRecords::NotSearched),
    };
    Attempt {
        alert_facts: AlertFacts {
            condition_change: ConditionChange::after_direct(message, &result),
            session_records,
        },
        result:      result.map_err(|error| direct::with_free_time(error, &settings.zone)),
    }
}

/// Stores the message in a mailbox of this machine. Urgent mail then goes at once. After an error,
/// this command stored nothing.
fn store_here(
    request: &AdmitRequest,
    family: Family,
    now: Timestamp,
    settings: &Settings,
    budget: &mut Budget,
) -> Attempt {
    let answer =
        mailbox::admit(request, now, settings, budget).map_or_else(Answer::from, Answer::from);
    let is_urgent = request.message.priority == Priority::Urgent;
    if !(is_urgent && matches!(answer, Answer::Kept { .. })) {
        return first_report(answer, &settings.zone).into();
    }
    // The typed address can be a name, and that name can have another owner now.
    let owner = request.message.mailbox();
    let address = Address::from(&owner);
    match transport::for_family(family, settings) {
        Ok(transport) => {
            let delivered = mailbox::deliver_now(
                &request.message,
                transport.as_ref(),
                &|index_build, budget| {
                    RecipientFacts::read(&address, index_build, settings, budget)
                },
                now,
                settings,
                budget,
            );
            Attempt {
                alert_facts: AlertFacts {
                    condition_change: ConditionChange::after_stored(&owner, &delivered),
                    session_records:  transport.take_session_records(),
                },
                result:      Ok(delivered_report(delivered, &settings.zone)),
            }
        },
        Err(error) => Attempt::from(Ok(tried_again(error))),
    }
}

/// Asks the machine of the recipient to store the message. A lost reply permits one more request,
/// which cannot store a second copy. After an error, this command stored nothing.
fn store_there(
    request: AdmitRequest,
    machine: &MachineName,
    time_limit: Duration,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Report, Error> {
    let ssh = Ssh::default();
    let first = Action::New(Box::new(Mail::from(request.clone())));
    match ssh.call(machine, first, budget, settings) {
        Ok(answer) => return first_report(answer, &settings.zone),
        Err(error @ SshError::NotSent(_)) => {
            return Err(Error::from(error).context("this command sent nothing and stored nothing"));
        },
        Err(error @ SshError::ReplyLost(_)) => report::print_cause(error),
    }
    let retry = Action::Retry(Box::new(Mail::from(request)));
    Ok(match ssh.call(machine, retry, budget, settings) {
        Ok(answer) => {
            let first_request = time_limit.min(settings.delivery.remote_timeout);
            retry_report(answer, first_request, &settings.zone)
        },
        Err(error) => {
            report::print_cause(error);
            ask_status("the other machine did not answer".to_owned())
        },
    })
}

/// The result of a command that stored nothing and delivered nothing because of `error`. With a
/// given ID, that says nothing about an earlier command, so the mailbox must give the result.
fn failed_report(error: Error, id_source: IdSource) -> Report {
    match id_source {
        IdSource::New => Report::from(Answer::failed(error)),
        IdSource::Given(_) => {
            let error = error
                .context("this command failed, and an earlier one can have stored the message");
            ask_status(format!("{error:#}"))
        },
    }
}

/// The result of a message whose sender or recipient is not known. Nothing is written.
fn lookup_report(error: EndsError, id_source: IdSource, id: MessageId) -> Report {
    match error.outcome() {
        Outcome::Failed => failed_report(error.into(), id_source).with_id(id),
        outcome => Report::new(outcome, format!("{:#}", Error::from(error))),
    }
}

/// The result of the first request to store a message. An error means that the request stored
/// nothing.
fn first_report(answer: Answer, zone: &Zone) -> Result<Report, Error> {
    match answer {
        Answer::Held { detail } => Ok(Report::new(Outcome::Held, detail)),
        Answer::Refused { detail } => Ok(Report::new(Outcome::Refused, detail)),
        Answer::Failed { detail } => Err(Error::msg(detail)),
        answer => Ok(known_report(answer, zone)),
    }
}

/// The result of the second request. The first request can still run for the time `first_request`,
/// so an absent record proves nothing before that.
fn retry_report(answer: Answer, first_request: Duration, zone: &Zone) -> Report {
    match answer {
        Answer::NoRecord => Report::from(Answer::Unknown {
            detail: "the mailbox did not take the message and has no record of it; it can be full"
                .to_owned(),
        })
        .with_action(format!(
            "ask with status after {} seconds; no record then means that the message is not stored",
            first_request.as_secs_f64()
        )),
        answer => known_report(answer, zone),
    }
}

/// The result that an answer proves, whichever request it is for.
fn known_report(answer: Answer, zone: &Zone) -> Report {
    match answer {
        Answer::Kept { due, wait } => {
            let detail = match wait {
                HandoffWait::Resume => "saved; the recipient is paused".to_owned(),
                HandoffWait::Batch | HandoffWait::Nothing => {
                    format!("saved; due {}", due.to_minute(zone))
                },
            };
            kept(detail, DeliveryState::Saved).with_handoff(wait)
        },
        Answer::InProgress => ask_status("another task stores this message now".to_owned()),
        Answer::Unknown { detail }
        | Answer::Held { detail }
        | Answer::Refused { detail }
        | Answer::Failed { detail } => ask_status(detail),
        answer @ (Answer::Saved
        | Answer::Claimed
        | Answer::Confirmed
        | Answer::DeliveryFailed { .. }
        | Answer::NoRecord) => Report::from(answer),
    }
}

/// The result of the delivery of a stored message. Only `Delivered::Lost` is a failure. After each
/// other result, the recipient recorded the message or the mailbox keeps it.
fn delivered_report(result: Result<Delivered, DeliveryError>, zone: &Zone) -> Report {
    match result {
        Ok(Delivered::Confirmed | Delivered::ConfirmedOpen) => Report::from(Answer::Confirmed),
        Ok(Delivered::Submitted) => kept(
            "saved and submitted; receipt checks continue".to_owned(),
            DeliveryState::Submitted,
        ),
        Ok(Delivered::Uncertain) => report::uncertain(
            DeliveryState::Uncertain,
            "do not send again; the mailbox keeps the message",
        ),
        Ok(Delivered::Postponed) => tried_again(Error::msg(
            "the recipient or the routing index changed before the delivery",
        )),
        Ok(Delivered::Later(at)) => kept(
            format!(
                "saved; the limit of messages to the recipient is reached, and the mailbox tries \
                 again at {}",
                at.to_second(zone)
            ),
            DeliveryState::Saved,
        ),
        // The delivery printed the cause.
        Ok(Delivered::Rejected(Retry::Automatic)) => kept_for_retry(),
        Ok(Delivered::Rejected(Retry::OwnerReview)) => kept(
            "saved; the mailbox will not try again. The owner decides with review".to_owned(),
            DeliveryState::Saved,
        ),
        Ok(Delivered::Lost) => Report::from(Answer::Failed {
            detail: "the file of the message was lost before the delivery".to_owned(),
        }),
        Ok(Delivered::RouteRefused(error)) => tried_again(error),
        Ok(Delivered::SlotBusy) => tried_again(SlotError::Busy),
        Err(error) if error.is_done_elsewhere() => kept(
            "saved; another task delivers the message".to_owned(),
            DeliveryState::Saved,
        ),
        Err(error) => {
            report::print_cause(error);
            kept(
                "saved; the mailbox continues the delivery".to_owned(),
                DeliveryState::Saved,
            )
        },
    }
}

/// The result of a stored message that did not go because of `cause`.
fn tried_again(cause: impl Into<Error>) -> Report {
    report::print_cause(cause);
    kept_for_retry()
}

fn kept_for_retry() -> Report {
    kept(
        "saved; the mailbox tries again".to_owned(),
        DeliveryState::Saved,
    )
}

fn kept(detail: String, state: DeliveryState) -> Report {
    Report::new(Outcome::Kept, detail).with_state(state)
}

/// The result of a message that only its mailbox knows.
fn ask_status(detail: String) -> Report {
    Report::from(Answer::Unknown { detail }).with_action("ask with status".to_owned())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::io;
    use std::time::Duration;
    use std::time::Instant;

    use tempfile::TempDir;

    use super::ALERT_TIME;
    use super::AlertFacts;
    use super::AlertTime;
    use super::Answer;
    use super::ConditionChange;
    use super::DELIVERY_SETTLEMENT_TIME;
    use super::Deadline;
    use super::Decision;
    use super::Delivered;
    use super::EndsError;
    use super::Family;
    use super::IdSource;
    use super::MessageId;
    use super::Outcome;
    use super::Priority;
    use super::Report;
    use super::Retry;
    use super::SendTimes;
    use super::SessionRecords;
    use super::Settings;
    use super::SlotError;
    use super::Timestamp;
    use crate::budget;
    use crate::mailbox::MailboxError;
    use crate::mailbox::delivery_tests;
    use crate::mailbox::fixture;
    use crate::outcome::HandoffWait;
    use crate::outcome::tests;
    use crate::routing::RoutingError;
    use crate::send::failure_alert_tests::Scene;
    use crate::shared_fixture;
    use crate::transport::RouteError;

    const ASK: &str = "SEND_STATE: unknown\nSEND_ACTION: ask with status\n";

    #[test]
    fn the_local_urgent_route_requires_both_wait_times() {
        let folder = TempDir::new().unwrap();
        let mut message = fixture::message("body");
        message.priority = Priority::Urgent;
        message.sender_family = Some(Family::Claude);
        let routine = Duration::from_secs(3);
        for missing_short in [true, false] {
            let mut settings = shared_fixture::settings(folder.path());
            let faults = Settings::load(TempDir::new().unwrap().path()).waits;
            let fault = if missing_short {
                settings.waits.short = faults.short;
                settings.waits.short.clone().unwrap_err()
            } else {
                settings.waits.fast = faults.fast;
                settings.waits.fast.clone().unwrap_err()
            };
            let times = SendTimes::new(routine, &settings);
            assert_eq!(
                times.lookup(),
                if missing_short {
                    routine
                } else {
                    Duration::from_secs(30)
                }
            );
            let machine = settings.machines.this.as_ref().unwrap();
            let plan = times.route(&message, machine, Family::Claude, &settings);
            assert_eq!(plan.err(), Some(fault));
        }
    }

    /// The number is larger than the sum, because the start and the end of the process take time
    /// too.
    #[test]
    fn the_readme_has_the_longest_times_after_the_limit_and_after_the_result() {
        let time = DELIVERY_SETTLEMENT_TIME + ALERT_TIME;
        assert!(time <= Duration::from_secs(5));
        for sentence in [
            format!("`send` ends at most {} seconds after ", time.as_secs() + 1),
            format!(
                "The alerts take at most {} seconds after the result line",
                time.as_secs_f64()
            ),
        ] {
            assert!(
                include_str!("../../README.md").contains(&sentence),
                "{sentence}"
            );
        }
    }

    #[test]
    fn the_alerts_of_a_fast_failure_get_the_unused_time_of_the_settlement() {
        let time = DELIVERY_SETTLEMENT_TIME + ALERT_TIME;
        let message_end = |limit| Deadline::after(limit).settled_within(DELIVERY_SETTLEMENT_TIME);

        // The message failed long before its time limit.
        let result = Instant::now();
        let fast = super::alert_end(message_end(Duration::from_secs(60)));
        assert!((result + time..=Instant::now() + time).contains(&budget::tests::end(fast)));

        // The time limit passed, so the settlement can have used all its time.
        let passed = message_end(Duration::ZERO);
        let late = super::alert_end(passed);
        assert_eq!(budget::tests::end(late), budget::tests::end(passed) + time);

        for end in [fast, late] {
            let removal = end.for_settlement(2 * time);
            assert_eq!(budget::tests::end(removal), budget::tests::end(end));
        }
    }

    #[test]
    fn send_gives_its_alerts_one_deadline_even_when_the_timer_stops() {
        let deadline =
            budget::tests::controlled(Duration::ZERO).settled_within(DELIVERY_SETTLEMENT_TIME);
        let time = DELIVERY_SETTLEMENT_TIME + ALERT_TIME;
        let expected = budget::tests::end(deadline) + time;
        let scene = Scene::new();
        let mut calls = 0;
        scene.with_stopped_timer(time, |message, mut alerts| {
            let failed = Err(SlotError::Busy.into());
            let decision = Decision {
                report: Report::new(Outcome::Failed, detail()),
                deadline,
                alert_facts: AlertFacts {
                    session_records:  SessionRecords::NotSearched,
                    condition_change: ConditionChange::after_direct(message, &failed),
                },
            };
            decision.tell_owner(|alert_time| {
                assert!(
                    matches!(
                        alert_time,
                        AlertTime::Until(end) if budget::tests::end(end) == expected
                    ),
                    "expected one deadline at {expected:?}, got {alert_time:?}"
                );
                calls += 1;
                alerts.alert_time = alert_time;
                Ok(alerts)
            });
        });
        assert_eq!(calls, 1);
        assert_eq!(deadline.clock.now(), expected);
    }

    fn detail() -> String { "a reason".to_owned() }

    /// Each answer that means the same for the first request and for the second one.
    fn known_answers(due: &str) -> Vec<(Answer, String)> {
        let time = Timestamp::try_from("2026-02-28T10:00:00Z").unwrap();
        let kept = |wait| Answer::Kept { due: time, wait };
        vec![
            (
                kept(HandoffWait::Batch),
                format!("KEPT: saved; due {due}\nSEND_HANDOFF: batch\nSEND_STATE: saved\n"),
            ),
            (
                kept(HandoffWait::Resume),
                "KEPT: saved; the recipient is paused\nSEND_HANDOFF: resume\nSEND_STATE: saved\n"
                    .to_owned(),
            ),
            (
                kept(HandoffWait::Nothing),
                format!("KEPT: saved; due {due}\nSEND_STATE: saved\n"),
            ),
            (
                Answer::InProgress,
                format!("PENDING: another task stores this message now\n{ASK}"),
            ),
            (
                Answer::Unknown { detail: detail() },
                format!("PENDING: a reason\n{ASK}"),
            ),
            (
                Answer::DeliveryFailed { at: time },
                format!("FAILED: the delivery failed at {time}\nSEND_STATE: failed\n"),
            ),
            (
                Answer::Confirmed,
                "SENT: the recipient recorded the message\nSEND_STATE: confirmed\n".to_owned(),
            ),
            (
                Answer::Saved,
                "KEPT: the mailbox has the message\nSEND_STATE: saved\n".to_owned(),
            ),
            (
                Answer::Claimed,
                "KEPT: a delivery has the message\nSEND_STATE: saved\n".to_owned(),
            ),
        ]
    }

    #[test]
    fn both_requests_give_the_result_that_the_answer_proves() {
        let folder = TempDir::new().unwrap();
        let zone = shared_fixture::settings(folder.path()).zone;
        let due = Timestamp::try_from("2026-02-28T10:00:00Z")
            .unwrap()
            .to_minute(&zone);
        for (answer, expected) in known_answers(&due) {
            let first = super::first_report(answer.clone(), &zone).unwrap();
            assert_eq!(tests::text(&first), expected);
            let retry = super::retry_report(answer, Duration::from_secs(30), &zone);
            assert_eq!(tests::text(&retry), expected);
        }
    }

    #[test]
    fn only_the_first_request_can_prove_a_refusal() {
        let folder = TempDir::new().unwrap();
        let zone = shared_fixture::settings(folder.path()).zone;
        for (answer, first) in [
            (Answer::Held { detail: detail() }, "HELD: a reason\n"),
            (Answer::Refused { detail: detail() }, "REFUSED: a reason\n"),
        ] {
            let report = super::first_report(answer.clone(), &zone).unwrap();
            assert_eq!(tests::text(&report), first);
            let retry = super::retry_report(answer, Duration::from_secs(30), &zone);
            assert_eq!(tests::text(&retry), format!("PENDING: a reason\n{ASK}"));
        }
        for (time, seconds) in [(30_000, "30"), (1_500, "1.5")] {
            let time = Duration::from_millis(time);
            let retry = super::retry_report(Answer::NoRecord, time, &zone);
            assert_eq!(
                tests::text(&retry),
                format!(
                    "PENDING: the mailbox did not take the message and has no record of it; it can \
                     be full\nSEND_STATE: unknown\nSEND_ACTION: ask with status after {seconds} \
                     seconds; no record then means that the message is not stored\n"
                )
            );
        }
    }

    #[test]
    fn a_failure_with_a_given_id_says_nothing_about_an_earlier_command() {
        let folder = TempDir::new().unwrap();
        let zone = shared_fixture::settings(folder.path()).zone;
        let given = IdSource::Given(MessageId::new());
        for (id_source, expected) in [
            (
                IdSource::New,
                "FAILED: a reason\nSEND_STATE: failed\n".to_owned(),
            ),
            (
                given,
                format!(
                    "PENDING: this command failed, and an earlier one can have stored the message: \
                     a reason\n{ASK}"
                ),
            ),
        ] {
            let answer = Answer::Failed { detail: detail() };
            let error = super::first_report(answer, &zone).unwrap_err();
            let report = super::failed_report(error, id_source);
            assert_eq!(tests::text(&report), expected);
        }
        // The first request can have stored the message, so the second one proves no failure.
        let answer = Answer::Failed { detail: detail() };
        let retry = super::retry_report(answer, Duration::from_secs(30), &zone);
        assert_eq!(tests::text(&retry), format!("PENDING: a reason\n{ASK}"));
    }

    #[test]
    fn a_stored_urgent_message_fails_only_when_its_file_is_lost() {
        let folder = TempDir::new().unwrap();
        let zone = shared_fixture::settings(folder.path()).zone;
        let free = Timestamp::try_from("2026-02-28T10:00:03Z").unwrap();
        let later = format!(
            "KEPT: saved; the limit of messages to the recipient is reached, and the mailbox tries \
             again at {}\nSEND_STATE: saved\n",
            free.to_second(&zone)
        );
        let again = "KEPT: saved; the mailbox tries again\nSEND_STATE: saved\n";
        let recorded = "SENT: the recipient recorded the message\nSEND_STATE: confirmed\n";
        for (result, expected) in [
            (Ok(Delivered::Confirmed), recorded),
            (Ok(Delivered::ConfirmedOpen), recorded),
            (
                Ok(Delivered::Submitted),
                "KEPT: saved and submitted; receipt checks continue\nSEND_STATE: submitted\n",
            ),
            (
                Ok(Delivered::Uncertain),
                "PENDING: the delivery is uncertain\nSEND_STATE: uncertain\nSEND_ACTION: do not \
                 send again; the mailbox keeps the message\n",
            ),
            (Ok(Delivered::Postponed), again),
            (Ok(Delivered::Later(free)), later.as_str()),
            (Ok(Delivered::Rejected(Retry::Automatic)), again),
            (
                Ok(Delivered::Rejected(Retry::OwnerReview)),
                "KEPT: saved; the mailbox will not try again. The owner decides with \
                 review\nSEND_STATE: saved\n",
            ),
            (
                Ok(Delivered::Lost),
                "FAILED: the file of the message was lost before the delivery\nSEND_STATE: \
                 failed\n",
            ),
            (Ok(Delivered::RouteRefused(RouteError::NotLive)), again),
            (Ok(Delivered::SlotBusy), again),
            (
                Err(delivery_tests::done_elsewhere()),
                "KEPT: saved; another task delivers the message\nSEND_STATE: saved\n",
            ),
            (
                Err(MailboxError::NewerLayout(9).into()),
                "KEPT: saved; the mailbox continues the delivery\nSEND_STATE: saved\n",
            ),
        ] {
            assert_eq!(
                tests::text(&super::delivered_report(result, &zone)),
                expected
            );
        }
    }

    #[test]
    fn a_new_id_is_never_later_than_its_decision() {
        let early = Timestamp::try_from("2026-02-28T10:00:00Z").unwrap();
        let (id, now) = super::id_and_time(IdSource::New, early);
        assert_eq!(now, Timestamp::from(id));
        // The caller chose the time of a given ID, so this ID can be from the future.
        assert_eq!(super::id_and_time(IdSource::Given(id), early), (id, early));
    }

    #[test]
    fn a_refused_address_has_no_id_and_a_failed_lookup_has_one() {
        let id = MessageId::new();
        let unknown = EndsError::from(RoutingError::Unknown("builder".to_owned()));
        assert_eq!(
            tests::text(&super::lookup_report(unknown, IdSource::New, id)),
            "REFUSED: no staff member has the address `builder`\n"
        );
        let unreadable = RoutingError::Index(io::Error::other("no disk").into());
        assert_eq!(
            tests::text(&super::lookup_report(unreadable.into(), IdSource::New, id)),
            format!("FAILED: the staff index: no disk\nSEND_ID: {id}\nSEND_STATE: failed\n")
        );
    }
}
