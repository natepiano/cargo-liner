//! The one decision for one message, and the result that the caller reads.
//!
//! A result never says more than the program can prove. `FAILED` has the proof that nothing went to
//! the recipient. No text permits a second send after a possible write.

use std::fmt::Display;
use std::time::Duration;

use anyhow::Error;

use super::direct;
use super::options::Timeout;
use super::report;
use crate::address::Address;
use crate::budget::Budget;
use crate::budget::Deadline;
use crate::cli::recipient_options::RecipientOptions;
use crate::config::Settings;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox;
use crate::mailbox::AdmitRequest;
use crate::mailbox::delivery::Delivered;
use crate::mailbox::delivery::DeliveryError;
use crate::mailbox::delivery::RecipientFacts;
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
use crate::wake::slots::SlotError;
use crate::zone::Zone;

/// What the caller wants to send.
pub(super) struct Draft {
    pub(super) recipient:  RecipientOptions,
    pub(super) body:       String,
    pub(super) urgent:     UrgentFlag,
    pub(super) protection: Protection,
    pub(super) timeout:    Timeout,
}

/// Where a message goes.
enum MessageRoute {
    /// To the conversation of the recipient on this machine. No mailbox stores it.
    Direct,
    /// To the mailbox on this machine.
    MailboxHere,
    /// To the mailbox on the machine of the recipient.
    MailboxThere,
}

impl MessageRoute {
    fn new(message: &StoredMessage, recipient: &Recipient, settings: &Settings) -> Self {
        let is_here = settings.machines.this.as_ref() == Some(recipient.machine());
        let is_direct =
            message.priority == Priority::Urgent && message.sender_family == Some(recipient.family);
        match (is_here, is_direct) {
            (true, true) => Self::Direct,
            (true, false) => Self::MailboxHere,
            (false, _) => Self::MailboxThere,
        }
    }
}

/// Delivers or stores the message at the time `now`, one time at most.
pub(super) fn decide(draft: Draft, now: Timestamp, settings: &Settings) -> Report {
    let id = MessageId::new();
    let routine_time = match draft.timeout {
        Timeout::FromSettings => settings.delivery.timeout,
        Timeout::Given(time) => time,
    };
    let urgent_time = settings.delivery.urgent_total;
    // The role of the recipient decides the priority, so the lookup has the longer time. The time
    // of each priority starts here.
    let (routine_end, urgent_end) = (Deadline::after(routine_time), Deadline::after(urgent_time));
    let limits = settings.new_attempt(routine_time.max(urgent_time));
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
        Err(error) => return lookup_report(error, id),
    };
    let priority = message::priority(draft.urgent, &draft.body, recipient.role);
    let time_limit = match priority {
        Priority::Routine => {
            budget.deadline = routine_end;
            routine_time
        },
        Priority::Urgent => {
            budget.deadline = urgent_end;
            urgent_time
        },
    };
    let message = StoredMessage {
        id,
        sender_family: sender.sender.family(),
        from: sender.sender,
        to,
        address_type: AddressType::from(&address),
        recipient: recipient.bound.clone(),
        reply_route: sender.reply_route,
        sent_at: now,
        priority,
        body: draft.body,
    };

    let route = MessageRoute::new(&message, &recipient, settings);
    let request = AdmitRequest {
        message,
        quiet: recipient.quiet_period,
        hold: recipient.hold,
        protection: draft.protection,
    };
    let report = match route {
        MessageRoute::Direct => match transport::for_family(recipient.family, settings) {
            Ok(transport) => direct::direct(
                &request.message,
                &recipient,
                transport.as_ref(),
                budget,
                settings,
            ),
            Err(error) => Report::from(Answer::failed(error)),
        },
        MessageRoute::MailboxHere => {
            store_here(&request, recipient.family, now, settings, &mut budget)
        },
        MessageRoute::MailboxThere => store_there(
            request,
            recipient.machine(),
            time_limit,
            settings,
            &mut budget,
        ),
    };
    report.with_id(id)
}

/// Stores the message in a mailbox of this machine. Urgent mail then goes at once.
fn store_here(
    request: &AdmitRequest,
    family: Family,
    now: Timestamp,
    settings: &Settings,
    budget: &mut Budget,
) -> Report {
    let answer =
        mailbox::admit(request, now, settings, budget).map_or_else(Answer::from, Answer::from);
    let is_urgent = request.message.priority == Priority::Urgent;
    if !(is_urgent && matches!(answer, Answer::Kept { .. })) {
        return first_report(answer, &settings.zone);
    }
    // The typed address can be a name, and that name can have another owner now.
    let address = Address::from(&request.message.mailbox());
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
            delivered_report(delivered, &settings.zone)
        },
        Err(error) => tried_again(Error::from(error)),
    }
}

/// Asks the machine of the recipient to store the message. A lost reply permits one more request,
/// which cannot store a second copy.
fn store_there(
    request: AdmitRequest,
    machine: &MachineName,
    time_limit: Duration,
    settings: &Settings,
    budget: &mut Budget,
) -> Report {
    let ssh = Ssh::default();
    let first = Action::New(Box::new(Mail::from(request.clone())));
    match ssh.call(machine, first, budget, settings) {
        Ok(answer) => return first_report(answer, &settings.zone),
        Err(error @ SshError::NotSent(_)) => {
            let error = Error::from(error).context("nothing was sent and nothing is stored");
            return Report::from(Answer::failed(error));
        },
        Err(error @ SshError::ReplyLost(_)) => report::print_cause(Error::from(error)),
    }
    let retry = Action::Retry(Box::new(Mail::from(request)));
    match ssh.call(machine, retry, budget, settings) {
        Ok(answer) => {
            let first_request = time_limit.min(settings.delivery.remote_timeout);
            retry_report(answer, first_request, &settings.zone)
        },
        Err(error) => {
            report::print_cause(Error::from(error));
            ask_status("the other machine did not answer".to_owned())
        },
    }
}

/// The result of a message whose sender or recipient is not known. Nothing is written.
fn lookup_report(error: EndsError, id: MessageId) -> Report {
    match error.outcome() {
        Outcome::Failed => Report::from(Answer::failed(error)).with_id(id),
        outcome => Report::new(outcome, format!("{:#}", Error::from(error))),
    }
}

/// The result of the first request to store a message.
fn first_report(answer: Answer, zone: &Zone) -> Report {
    match answer {
        Answer::Held { detail } => Report::new(Outcome::Held, detail),
        Answer::Refused { detail } => Report::new(Outcome::Refused, detail),
        answer => known_report(answer, zone),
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
        Answer::Unknown { detail } | Answer::Held { detail } | Answer::Refused { detail } => {
            ask_status(detail)
        },
        answer @ (Answer::Saved
        | Answer::Claimed
        | Answer::Confirmed
        | Answer::Failed { .. }
        | Answer::NoRecord) => Report::from(answer),
    }
}

/// The result of the delivery of a stored message. Only `Delivered::Lost` is a failure. After each
/// other result, the recipient recorded the message or the mailbox keeps it.
fn delivered_report(result: Result<Delivered, DeliveryError>, zone: &Zone) -> Report {
    match result {
        Ok(Delivered::Confirmed) => Report::from(Answer::Confirmed),
        Ok(Delivered::Submitted) => kept(
            "saved and submitted; receipt checks continue".to_owned(),
            DeliveryState::Submitted,
        ),
        Ok(Delivered::Uncertain) => report::uncertain(
            DeliveryState::Uncertain,
            "do not send again; the mailbox keeps the message",
        ),
        Ok(Delivered::Postponed) => {
            tried_again("the recipient or the routing index changed before the delivery")
        },
        Ok(Delivered::Later(at)) => kept(
            format!(
                "saved; the limit of messages to the recipient is reached, and the mailbox tries \
                 again at {}",
                at.to_second(zone)
            ),
            DeliveryState::Saved,
        ),
        // The delivery printed the cause.
        Ok(Delivered::Rejected) => kept_for_retry(),
        Ok(Delivered::Lost) => Report::from(Answer::Failed {
            detail: "the file of the message was lost before the delivery".to_owned(),
        }),
        Ok(Delivered::RouteRefused(error)) => tried_again(Error::from(error)),
        Ok(Delivered::SlotBusy) => tried_again(SlotError::Busy),
        Err(error) if error.is_done_elsewhere() => kept(
            "saved; another task delivers the message".to_owned(),
            DeliveryState::Saved,
        ),
        Err(error) => {
            report::print_cause(Error::from(error));
            kept(
                "saved; the mailbox continues the delivery".to_owned(),
                DeliveryState::Saved,
            )
        },
    }
}

/// The result of a stored message that did not go because of `cause`.
fn tried_again(cause: impl Display) -> Report {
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

    use tempfile::TempDir;

    use super::Answer;
    use super::Delivered;
    use super::EndsError;
    use super::MessageId;
    use super::Timestamp;
    use crate::mailbox::MailboxError;
    use crate::mailbox::delivery_tests;
    use crate::outcome::HandoffWait;
    use crate::outcome::tests;
    use crate::routing::RoutingError;
    use crate::shared_fixture;
    use crate::transport::RouteError;

    const ASK: &str = "SEND_STATE: unknown\nSEND_ACTION: ask with status\n";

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
                Answer::Failed { detail: detail() },
                "FAILED: a reason\nSEND_STATE: failed\n".to_owned(),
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
            assert_eq!(
                tests::text(&super::first_report(answer.clone(), &zone)),
                expected
            );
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
            assert_eq!(
                tests::text(&super::first_report(answer.clone(), &zone)),
                first
            );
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
        for (result, expected) in [
            (
                Ok(Delivered::Confirmed),
                "SENT: the recipient recorded the message\nSEND_STATE: confirmed\n",
            ),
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
            (Ok(Delivered::Rejected), again),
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
    fn a_refused_address_has_no_id_and_a_failed_lookup_has_one() {
        let id = MessageId::new();
        let unknown = EndsError::from(RoutingError::Unknown("builder".to_owned()));
        assert_eq!(
            tests::text(&super::lookup_report(unknown, id)),
            "REFUSED: no staff member has the address `builder`\n"
        );
        let unreadable = RoutingError::Index(io::Error::other("no disk").into());
        assert_eq!(
            tests::text(&super::lookup_report(unreadable.into(), id)),
            format!("FAILED: the staff index: no disk\nSEND_ID: {id}\nSEND_STATE: failed\n")
        );
    }
}
