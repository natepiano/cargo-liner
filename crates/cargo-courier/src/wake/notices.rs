//! The notices to the senders of mail and the alerts to the owner.
//!
//! A notice names messages and never quotes their bodies.

use std::slice;
use std::time::Duration;

use super::constants::NOTICE_SECONDS_LIMIT;
use super::constants::WAKE_COMMAND;
use super::notifier::NoticeError;
use super::notifier::Notifier;
use super::notifier::Receiver;
use super::pass;
use crate::address::Address;
use crate::budget::Budget;
use crate::cli;
use crate::config::Settings;
use crate::identity::DeliveryId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox::DELAY_MINUTES;
use crate::mailbox::Mailbox;
use crate::mailbox::MailboxError;
use crate::mailbox::NOTICE_MESSAGES;
use crate::mailbox::delay::DelayedMail;
use crate::mailbox::direct::DirectNotice;
use crate::mailbox::direct::DirectResult;
use crate::mailbox::notices::DamagedItem;
use crate::mailbox::notices::DeliveryEnd;
use crate::mailbox::notices::DeliveryFacts;
use crate::mailbox::notices::MailOrigin;
use crate::mailbox::notices::NoticeFacts;
use crate::mailbox::notices::NoticedMail;
use crate::mailbox::notices::OpenNotice;
use crate::mailbox::schedule::DeliveryNoticeState;
use crate::mailbox::schedule::WriterState;
use crate::mailbox::settlement::Books;
use crate::mailbox::settlement::Terms;
use crate::message::ReplyAddress;
use crate::message::ReplyRoute;
use crate::message::Sender;
use crate::message::SenderKey;
use crate::message::Timestamp;
use crate::outcome;
use crate::outcome::Outcome;
use crate::routing;
use crate::routing::RoutingError;

/// Finds the original sender of a message.
pub(super) type FindSender<'a> =
    dyn Fn(&ReplyAddress, &Settings, &mut Budget) -> Result<Receiver, RoutingError> + 'a;

/// Whether the senders learn that their mail waits for a long time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DelayNotices {
    Sent,
    /// A hold or the settings keep the mail, so nobody expects its delivery. Or an attempt of
    /// the same pass had the proof of its route and nothing kept the mail that this pass tried.
    Withheld,
}

/// What the notices of a pass did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeProgress {
    /// At least one notice was sent.
    Sent,
    Nothing,
}

/// Whether the sender of a message got its notice.
enum Told {
    Yes,
    /// No notice can reach the sender, for this reason.
    No(MissedReason),
}

#[derive(Debug, thiserror::Error)]
enum MissedReason {
    #[error("the sender uses the old mailbox")]
    OldMailbox,
    #[error("{0}")]
    Unreachable(String),
}

/// What one due notice did.
enum NoticeEnd<'a> {
    Done,
    /// The notice about a delay cannot reach its sender, so the owner must learn it.
    Missed(MissedSender<'a>),
}

/// A sender that no notice about the delay of its mail can reach.
struct MissedSender<'a> {
    delayed_mail: &'a DelayedMail,
    /// The first message of the sender that waits.
    message:      MessageId,
    /// The line with the reason.
    line:         String,
}

/// One due notice of a mailbox.
enum DueNotice {
    Condition(OpenNotice),
    Delay(DelayedMail),
}

/// The due notices of one mailbox at one time.
pub(super) struct MailboxNotices<'a> {
    pub(super) mailbox:       &'a Mailbox,
    pub(super) terms:         Terms<'a>,
    pub(super) delay_notices: DelayNotices,
    pub(super) notifier:      Notifier<'a>,
    pub(super) find_sender:   &'a FindSender<'a>,
}

impl MailboxNotices<'_> {
    /// Sends the due notices. Each step has its own budget, and no notice starts after the time of
    /// one budget. A notice with an error stays open and stops no other notice, and only stderr has
    /// the error. The open notices wait for the repair interval, but a next pass continues at once
    /// when the time was too short for all of them. It tries the notices with an error last.
    pub(super) fn send(&self) -> Result<NoticeProgress, MailboxError> {
        let deadline = pass::attempt_budget(self.terms.settings).deadline;
        let notices = self.due()?;
        let mut sent = 0;
        let mut errors = 0;
        let mut failed = Vec::new();
        let mut missed = Vec::new();
        for notice in &notices {
            if deadline.remaining().is_err() {
                break;
            }
            let result = match notice {
                DueNotice::Condition(notice) => self.send_about(*notice).map(|()| NoticeEnd::Done),
                DueNotice::Delay(mail) => self.send_delay(mail),
            };
            match result {
                Ok(NoticeEnd::Done) => sent += 1,
                Ok(NoticeEnd::Missed(sender)) => missed.push(sender),
                Err(error) => {
                    errors += 1;
                    // The notice about a delay has no request, so it has no stored place.
                    if let DueNotice::Condition(notice) = notice {
                        failed.push(*notice);
                    }
                    cli::print_command_error(WAKE_COMMAND, error);
                },
            }
        }
        if let Some(first) = missed.first()
            && deadline.remaining().is_ok()
        {
            match self.send_delay_alert(first.delayed_mail, &missed) {
                Ok(()) => sent += missed.len(),
                Err(error) => {
                    errors += missed.len();
                    cli::print_command_error(WAKE_COMMAND, error);
                },
            }
        }
        let is_complete = sent + errors == notices.len();
        let must_wait = (is_complete && errors > 0) || (sent == 0 && !notices.is_empty());
        if must_wait || !failed.is_empty() {
            self.change(|books| {
                books.move_last(&failed);
                if must_wait {
                    books.postpone_notices();
                }
            })?;
        }
        Ok(if sent > 0 {
            NoticeProgress::Sent
        } else {
            NoticeProgress::Nothing
        })
    }

    /// Asks for the notice that the work of the mailbox does not move.
    pub(super) fn request_stall_notice(&self) -> Result<(), MailboxError> {
        self.change(|books| {
            books.request_stall_notice();
        })
    }

    /// The due notices, first the ones with a request.
    fn due(&self) -> Result<Vec<DueNotice>, MailboxError> {
        self.read(|books, budget| {
            let mut due: Vec<_> = books
                .due_notices()
                .into_iter()
                .map(DueNotice::Condition)
                .collect();
            if books.schedule.writer_state() == WriterState::Taking
                && self.delay_notices == DelayNotices::Sent
            {
                let delayed_mail = books.delayed_mail(&books.claim_times(budget.deadline)?);
                due.extend(delayed_mail.into_iter().map(DueNotice::Delay));
            }
            Ok(due)
        })
    }

    /// Reads the records of the mailbox under its lock.
    fn read<T>(
        &self,
        answer: impl FnOnce(&Books<'_>, &mut Budget) -> Result<T, MailboxError>,
    ) -> Result<T, MailboxError> {
        let budget = &mut pass::attempt_budget(self.terms.settings);
        let lock = self.mailbox.lock(budget)?;
        let books = Books::open(self.mailbox, &lock, self.terms, budget)?;
        answer(&books, budget)
    }

    /// Changes the schedule of the mailbox under its lock.
    fn change(&self, change: impl FnOnce(&mut Books<'_>)) -> Result<(), MailboxError> {
        let budget = &mut pass::attempt_budget(self.terms.settings);
        let lock = self.mailbox.lock(budget)?;
        let mut books = Books::open(self.mailbox, &lock, self.terms, budget)?;
        change(&mut books);
        books.commit_schedule(budget)?;
        Ok(())
    }

    /// Sends the notice about one condition and marks it as sent. A condition that ended needs no
    /// notice. The ID comes from the start of the condition, so a second try stores no second copy.
    fn send_about(&self, notice: OpenNotice) -> Result<(), NoticeError> {
        let Some(facts) = self.read(|books, budget| books.notice_facts(notice, budget))? else {
            return Ok(());
        };
        let recipient = self.recipient();
        let mailbox = self.mailbox.id();
        let (name, text) = match facts {
            NoticeFacts::Delivery(facts) => return self.send_delivery(notice, &facts),
            NoticeFacts::DamagedClaim { delivery, path } => {
                let text = format!(
                    "The delivery record {} is damaged or absent. No message of mailbox {mailbox} \
                     belongs to it, so it can be the record of a direct message. The result of \
                     that message is not known.",
                    path.display()
                );
                let id = self.notice_id(notice.since, &format!("damaged claim {delivery}"));
                self.alert(id, text)?;
                return Ok(self.end_damaged_claim(notice, delivery)?);
            },
            NoticeFacts::Damaged { message, item } => {
                let place = match item {
                    DamagedItem::Kept(path) => format!("The file is kept at {}", path.display()),
                    DamagedItem::Absent => "The file is absent".to_owned(),
                };
                (
                    format!("damaged {message}"),
                    format!(
                        "The stored file of message {message} to {recipient} is damaged and was \
                         not delivered. {place}."
                    ),
                )
            },
            NoticeFacts::Full(usage) => (
                "full".to_owned(),
                format!(
                    "The routine mailbox of {recipient} is full ({} messages, {} bytes).",
                    usage.messages, usage.bytes
                ),
            ),
            NoticeFacts::Stalled => (
                "stalled".to_owned(),
                format!(
                    "A pass of mailbox {mailbox} used its processor time of {} seconds and no work \
                     moved. The work after it waits. See cargo-courier review --mailbox {mailbox}.",
                    self.terms.settings.wake.cpu_time.as_secs()
                ),
            ),
            NoticeFacts::DamagedReceiptPage(path) => (
                format!("receipt page {}", path.display()),
                format!(
                    "The receipt page {} of mailbox {mailbox} is damaged. The cleanup does not \
                     change it.",
                    path.display()
                ),
            ),
        };
        self.alert(self.notice_id(notice.since, &name), text)?;
        Ok(self.change(|books| books.mark_notice_sent(notice))?)
    }

    /// The ID of the notice `name` about a condition of this mailbox that started at `since`.
    fn notice_id(&self, since: Timestamp, name: &str) -> MessageId {
        MessageId::of_notice(since, &format!("{} {name}", self.mailbox.id()))
    }

    fn alert(&self, id: MessageId, text: String) -> Result<(), NoticeError> {
        let budget = &mut pass::attempt_budget(self.terms.settings);
        self.notifier.alert_owner(id, text, budget)
    }

    fn end_damaged_claim(
        &self,
        notice: OpenNotice,
        delivery: DeliveryId,
    ) -> Result<(), MailboxError> {
        let budget = &mut pass::attempt_budget(self.terms.settings);
        let lock = self.mailbox.lock(budget)?;
        let mut books = Books::open(self.mailbox, &lock, self.terms, budget)?;
        books.end_damaged_claim(notice, delivery)?;
        books.commit_schedule(budget)?;
        Ok(())
    }

    /// Tells the sender of a direct message what its last check found. When no notice can reach the
    /// sender, the owner gets one alert. The ID comes from the submission, so a second try stores
    /// no second copy.
    pub(super) fn send_direct(&self, notice: &DirectNotice) -> Result<(), NoticeError> {
        let mail = &notice.mail;
        let mut text = self.direct_text(notice);
        let name = format!("direct {}", mail.id);
        let mut missed = Vec::new();
        for (route, _) in senders(slice::from_ref(mail), &mut missed) {
            let id = self.notice_id(notice.submitted_at, &name);
            if let Told::No(reason) = self.tell(route, (id, Priority::Urgent), text.clone())? {
                missed.push(missed_line(mail, &reason.to_string()));
            }
        }
        let Some(line) = missed.first() else {
            return Ok(());
        };
        append_line(&mut text, line);
        self.alert(
            self.notice_id(notice.submitted_at, &format!("{name} alert")),
            text,
        )
    }

    /// Sends one notice to each sender of the mail, and one alert, but no part that was sent
    /// before. After an error the others continue, and the first error is the result. The sent
    /// parts are stored, so they are not sent again after their receipts are gone.
    fn send_delivery(&self, notice: OpenNotice, facts: &DeliveryFacts) -> Result<(), NoticeError> {
        let name = |part: &str| format!("{} {} {part}", facts.delivery, facts.end.word());
        let (mut told, alert_is_open) = match &facts.state {
            DeliveryNoticeState::Open => (Vec::new(), true),
            DeliveryNoticeState::SendersTold(told) => (told.clone(), true),
            DeliveryNoticeState::AlertSent(told) => (told.clone(), false),
            DeliveryNoticeState::Sent => return Ok(()),
        };
        let mut result = Ok(());
        let mut missed = Vec::new();
        let mut not_reached = Vec::new();
        for (route, mail) in senders(&facts.mail, &mut missed) {
            if mail.iter().any(|mail| told.contains(&mail.id)) {
                continue;
            }
            let ids = mail.iter().map(|mail| mail.id);
            let id = self.notice_id(notice.since, &name(&format!("notice {}", route.address)));
            let text = self.delivery_text(facts, &mail);
            match self.tell(route, (id, Priority::Routine), text) {
                Ok(Told::Yes) => told.extend(ids),
                Ok(Told::No(reason)) => {
                    not_reached.extend(ids);
                    let line = mail
                        .first()
                        .map(|mail| missed_line(mail, &reason.to_string()));
                    if alert_is_open {
                        missed.extend(line);
                    } else if let Some(line) = line {
                        // The alert was sent before, so only stderr can name this sender.
                        cli::print_error(line);
                    }
                },
                Err(error) => result = result.and(Err(error)),
            }
        }
        let alerted = if alert_is_open {
            let mut text = self.delivery_text(facts, &facts.mail.iter().collect::<Vec<_>>());
            missed.dedup();
            append_lines(&mut text, &missed, "senders got no notice");
            self.alert(self.notice_id(notice.since, &name("alert")), text)
        } else {
            Ok(())
        };
        if alerted.is_ok() {
            told.extend(not_reached);
        }
        let state = match (&result, &alerted) {
            (Ok(()), Ok(())) => DeliveryNoticeState::Sent,
            (Err(_), Ok(())) => DeliveryNoticeState::AlertSent(told),
            (_, Err(_)) if told.is_empty() => DeliveryNoticeState::Open,
            (_, Err(_)) => DeliveryNoticeState::SendersTold(told),
        };
        if state != facts.state {
            self.change(|books| books.set_delivery_notice_state(notice, state))?;
        }
        result.and(alerted)
    }

    /// Tells one sender that its due mail waits, and notes that the sender knows it. A sender that
    /// no notice can reach is not told until the owner has the alert.
    fn send_delay<'a>(&self, delayed_mail: &'a DelayedMail) -> Result<NoticeEnd<'a>, NoticeError> {
        let DelayedMail {
            since,
            cause,
            messages,
        } = delayed_mail;
        let mail = self.read(|books, budget| books.first_mail(messages, budget))?;
        let Some(first) = mail.first() else {
            return Ok(NoticeEnd::Done);
        };
        let lines: Vec<_> = mail
            .iter()
            .map(|mail| self.delay_line(cause, mail))
            .collect();
        let mut text = lines.join("\n");
        append_count(&mut text, messages.len() - mail.len(), "messages wait");
        // One route that reaches the sender is sufficient for all of its messages.
        let mut missed = Vec::new();
        for (route, _) in senders(&mail, &mut missed) {
            let id = self.notice_id(*since, &format!("delayed {}", route.address));
            if !self.delay_is_due(delayed_mail)? {
                return Ok(NoticeEnd::Done);
            }
            match self.tell(route, (id, Priority::Routine), text.clone())? {
                Told::Yes => {
                    missed.clear();
                    break;
                },
                Told::No(reason @ MissedReason::OldMailbox) => {
                    cli::print_error(missed_line(first, &reason.to_string()));
                    missed.clear();
                    break;
                },
                Told::No(reason) => missed.push(missed_line(first, &reason.to_string())),
            }
        }
        if let Some(line) = missed.into_iter().next() {
            // The alert of an earlier pass does not have this line, and no second alert follows
            // while the owner has its receipt.
            cli::print_error(&line);
            return Ok(NoticeEnd::Missed(MissedSender {
                delayed_mail,
                message: first.id,
                line,
            }));
        }
        self.change(|books| books.mark_sender_told(first.id, *since))?;
        Ok(NoticeEnd::Done)
    }

    /// Tells the owner which senders do not know that their due mail waits, and notes these senders
    /// as told. The ID comes from the start of the delay, so one delay stores one alert while the
    /// owner has its receipt.
    fn send_delay_alert(
        &self,
        delayed_mail: &DelayedMail,
        missed: &[MissedSender<'_>],
    ) -> Result<(), NoticeError> {
        let DelayedMail { since, cause, .. } = delayed_mail;
        let mut text = format!(
            "Mail to {} waits for {DELAY_MINUTES} minutes or more. Cause: {cause}. The mailbox \
             keeps the mail and tries again.",
            self.recipient()
        );
        let lines: Vec<_> = missed.iter().map(|sender| sender.line.clone()).collect();
        append_lines(&mut text, &lines, "senders got no notice");
        append_line(
            &mut text,
            &format!("See cargo-courier review --mailbox {}.", self.mailbox.id()),
        );
        if !self.delay_is_due(delayed_mail)? {
            return Ok(());
        }
        self.alert(self.notice_id(*since, "delayed alert"), text)?;
        Ok(self.change(|books| {
            for sender in missed {
                books.mark_sender_told(sender.message, *since);
            }
        })?)
    }

    /// A stop ends the delay even if the mailbox takes mail again before the notice.
    fn delay_is_due(&self, selected: &DelayedMail) -> Result<bool, MailboxError> {
        Ok(self.due()?.iter().any(|notice| {
            matches!(notice, DueNotice::Delay(mail)
                if mail.since == selected.since && mail.messages == selected.messages)
        }))
    }

    /// Stores the notice `text` for the sender that `route` names. A sender on another machine gets
    /// no notice.
    fn tell(
        &self,
        route: &ReplyRoute,
        notice: (MessageId, Priority),
        text: String,
    ) -> Result<Told, NoticeError> {
        let settings = self.terms.settings;
        if settings.machines.this.as_ref() != Some(&route.machine) {
            let reason = format!("the sender is on the machine `{}`", route.machine);
            return Ok(Told::No(MissedReason::Unreachable(reason)));
        }
        let budget = &mut pass::attempt_budget(settings);
        let receiver = match (self.find_sender)(&route.address, settings, budget) {
            Err(error) if error.outcome() == Outcome::Refused => {
                return Ok(Told::No(MissedReason::Unreachable(error.to_string())));
            },
            receiver => receiver.map_err(NoticeError::Sender)?,
        };
        match self.notifier.store(receiver, notice, text, budget) {
            Err(NoticeError::OldMailbox) => Ok(Told::No(MissedReason::OldMailbox)),
            result => result.map(|()| Told::Yes),
        }
    }

    /// The address that names the owner of the mailbox.
    fn recipient(&self) -> Address { Address::from(self.mailbox.id()) }

    /// The names of the sender and of the recipient of `mail`.
    fn names(&self, mail: &NoticedMail) -> (String, String) {
        let to = match &mail.origin {
            MailOrigin::Known { to, .. } => outcome::one_line(to),
            MailOrigin::Unread(_) => self.recipient().to_string(),
        };
        (sender_name(&mail.origin), to)
    }

    /// The text about the messages `mail` of a delivery.
    fn delivery_text(&self, facts: &DeliveryFacts, mail: &[&NoticedMail]) -> String {
        let lines: Vec<_> = mail
            .iter()
            .map(|mail| self.delivery_line(&facts.end, mail))
            .collect();
        let mut text = String::new();
        append_lines(&mut text, &lines, "messages have the same state");
        append_line(
            &mut text,
            &format!(
                "The delivery ID is {}. See cargo-courier review --mailbox {}.",
                facts.delivery,
                self.mailbox.id()
            ),
        );
        text
    }

    fn delivery_line(&self, end: &DeliveryEnd, mail: &NoticedMail) -> String {
        let (sender, to) = self.names(mail);
        let delivery = format!("Delivery of message {} from {sender} to {to}", mail.id);
        let doubt = format!(
            "{delivery} is uncertain. Do not send it again. The mailbox keeps the message."
        );
        match end {
            DeliveryEnd::Failed { tries, cause } => format!(
                "{delivery} failed after {tries} tries: {cause}. The mailbox keeps the message."
            ),
            DeliveryEnd::FailedUnread => format!(
                "{delivery} failed. The file with the cause cannot be read. The mailbox keeps the \
                 message."
            ),
            DeliveryEnd::Uncertain => doubt,
            DeliveryEnd::Stopped(cause) => format!("{doubt} Last check: {cause}."),
        }
    }

    /// The text about a direct message. It gives only the facts of the route, queue and receipt.
    fn direct_text(&self, notice: &DirectNotice) -> String {
        let (sender, to) = self.names(&notice.mail);
        let head = format!(
            "Direct message {} from {sender} to {to} has no proof of a read {} after its \
             submission.",
            notice.mail.id,
            elapsed_text(notice.checked_at.since(notice.submitted_at))
        );
        match &notice.result {
            DirectResult::ProcessEnded => format!(
                "{head} The process that had the conversation at the submission ended, and no \
                 record in the transcript of that conversation shows that it read the message. If \
                 you send it again, a second copy is possible."
            ),
            DirectResult::Queued => format!(
                "{head} The process that had the conversation at the submission still runs, and \
                 the message was in its input queue. It can read the message later. Do not send \
                 it again."
            ),
            DirectResult::NoRecord => format!(
                "{head} The process that had the conversation at the submission still runs, and \
                 the transcript of that conversation has no record of the message. Ask the \
                 recipient before you send it again."
            ),
            DirectResult::KeptInCodexQueue => format!(
                "{head} The Codex queue of that conversation accepted the message and keeps it, \
                 also when the process ends. It can still arrive. Do not send it again."
            ),
            DirectResult::CodexQueueUnknown => format!(
                "{head} Nothing shows that the Codex queue of that conversation has the message. \
                 It can still arrive. Ask the recipient before you send it again."
            ),
            DirectResult::CheckStopped(cause) => format!(
                "{head} The last check did not end: {cause}. The result is not known. Ask the \
                 recipient before you send it again."
            ),
        }
    }

    fn delay_line(&self, cause: &str, mail: &NoticedMail) -> String {
        let (sender, to) = self.names(mail);
        format!(
            "Message {} from {sender} to {to} waits for {DELAY_MINUTES} minutes or more. Cause: \
             {cause}. The mailbox keeps the message and tries again. Do not send it again.",
            mail.id
        )
    }
}

/// The `FindSender` of the commands.
pub(super) fn original_sender(
    address: &ReplyAddress,
    settings: &Settings,
    budget: &mut Budget,
) -> Result<Receiver, RoutingError> {
    let address = match address {
        ReplyAddress::Staff(staff_id) => Address::Staff(staff_id.clone()),
        ReplyAddress::Conversation(native_id) => Address::Conversation(native_id.clone()),
    };
    routing::resolve_here(&address, settings, budget).map(Receiver::from)
}

/// The mail of each sender with a reply route. A line for each other sender goes to `missed`. The
/// notices of the delivery service itself get no notice and no line.
fn senders<'a>(
    mail: &'a [NoticedMail],
    missed: &mut Vec<String>,
) -> Vec<(&'a ReplyRoute, Vec<&'a NoticedMail>)> {
    let service = SenderKey::from(&Sender::delivery_service());
    let mut senders: Vec<(&ReplyRoute, Vec<&NoticedMail>)> = Vec::new();
    for mail in mail {
        match &mail.origin {
            MailOrigin::Known { sender, .. } if SenderKey::from(sender) == service => {},
            MailOrigin::Unread(key) if *key == service => {},
            MailOrigin::Known {
                reply_route: Some(route),
                ..
            } => match senders.iter_mut().find(|(known, _)| *known == route) {
                Some((_, messages)) => messages.push(mail),
                None => senders.push((route, vec![mail])),
            },
            MailOrigin::Known {
                reply_route: None, ..
            } => missed.push(missed_line(mail, "the message has no reply route")),
            MailOrigin::Unread(_) => {
                missed.push(missed_line(mail, "the file of the message cannot be read"));
            },
        }
    }
    senders
}

fn sender_name(origin: &MailOrigin) -> String {
    match origin {
        MailOrigin::Known { sender, .. } => outcome::one_line(&sender.name),
        MailOrigin::Unread(SenderKey::Name(_)) => "a sender that is not known".to_owned(),
        MailOrigin::Unread(key @ (SenderKey::Staff(_) | SenderKey::Conversation(_))) => {
            key.to_string()
        },
    }
}

/// The line about a sender that no notice can reach.
fn missed_line(mail: &NoticedMail, reason: &str) -> String {
    format!(
        "The sender {} did not get a notice: {}.",
        sender_name(&mail.origin),
        outcome::one_line(reason)
    )
}

/// The time `elapsed` in seconds, or in full minutes when it is long.
fn elapsed_text(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < NOTICE_SECONDS_LIMIT {
        format!("{seconds} seconds")
    } else {
        format!("{} minutes", seconds / 60)
    }
}

fn append_line(text: &mut String, line: &str) {
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(line);
}

/// Appends the first `NOTICE_MESSAGES` of `lines`, and then the number of the others with `rest`.
fn append_lines(text: &mut String, lines: &[String], rest: &str) {
    for line in lines.iter().take(NOTICE_MESSAGES) {
        append_line(text, line);
    }
    append_count(text, lines.len().saturating_sub(NOTICE_MESSAGES), rest);
}

/// Appends a line for `count` more messages or senders. For none it appends nothing.
fn append_count(text: &mut String, count: usize, rest: &str) {
    if count > 0 {
        append_line(text, &format!("{count} more {rest}."));
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::slice;
    use std::time::Duration;

    use serde_json::json;

    use super::DelayNotices;
    use super::DueNotice;
    use super::MailboxNotices;
    use super::NoticeEnd;
    use super::NoticeError;
    use super::Notifier;
    use super::Told;
    use crate::identity::MessageId;
    use crate::identity::Priority;
    use crate::mailbox::DELAY_MINUTES;
    use crate::mailbox::delivery_tests;
    use crate::mailbox::delivery_tests::due;
    use crate::mailbox::settlement::Terms;
    use crate::mailbox::transfer_tests;
    use crate::message::Timestamp;
    use crate::routing::MailService;
    use crate::wake::notices_tests;
    use crate::wake::notices_tests::OWNER;
    use crate::wake::notices_tests::Office;
    use crate::wake::notices_tests::SESSION;
    use crate::wake::notices_tests::UNLISTED;
    use crate::wake::pass_tests;

    fn notices(office: &Office, now: Timestamp) -> MailboxNotices<'_> {
        let settings = &office.scene.settings;
        MailboxNotices {
            mailbox:       &office.scene.mailbox,
            terms:         Terms {
                settings,
                now,
                quiet: Duration::ZERO,
            },
            delay_notices: DelayNotices::Sent,
            notifier:      Notifier {
                mailboxes: office.machine.fixture.root(),
                timers: &office.machine.timers,
                find_owner: &|_, _| Ok(pass_tests::owner()),
                settings,
                now,
            },
            find_sender:   &|address, _, _| notices_tests::find_sender(address),
        }
    }

    fn delayed<'a>(office: &'a Office, sender: &str) -> MailboxNotices<'a> {
        let message = office.message(sender, "text", delivery_tests::arrival());
        office
            .scene
            .admit(&message, &office.machine.timers, delivery_tests::arrival());
        office.change_schedule(|schedule| {
            schedule["delay"] = json!({ "kind": "delayed", "since": due(), "cause": "busy" });
        });
        notices(office, due().plus(Duration::from_mins(DELAY_MINUTES)))
    }

    #[test]
    fn an_old_mailbox_ends_the_delay_notice_without_an_owner_alert() {
        let office = Office::new();
        let mut notices = delayed(&office, SESSION);
        notices.find_sender = &|address, _, _| {
            let mut sender = notices_tests::find_sender(address)?;
            sender.mail_service = MailService::Old;
            Ok(sender)
        };
        assert!(matches!(
            notices.due().unwrap().as_slice(),
            [DueNotice::Delay(_)]
        ));
        notices.send().unwrap();
        assert_eq!(office.counts(), [0, 0, 0]);
        assert!(notices.due().unwrap().is_empty());
    }

    #[test]
    fn a_stop_after_selection_prevents_the_delay_notice_and_the_owner_alert() {
        for sender in [SESSION, UNLISTED] {
            let office = Office::new();
            let notices = delayed(&office, sender);
            let due = notices.due().unwrap();
            assert!(matches!(due.as_slice(), [DueNotice::Delay(_)]));
            let DueNotice::Delay(mail) = &due[0] else {
                return;
            };
            if sender == SESSION {
                transfer_tests::list(&office.scene);
                assert!(matches!(notices.send_delay(mail).unwrap(), NoticeEnd::Done));
            } else {
                let end = notices.send_delay(mail).unwrap();
                assert!(matches!(end, NoticeEnd::Missed(_)));
                if let NoticeEnd::Missed(missed) = end {
                    transfer_tests::list(&office.scene);
                    notices
                        .send_delay_alert(mail, slice::from_ref(&missed))
                        .unwrap();
                    assert_eq!(office.counts(), [0, 0, 0]);
                    // Restore the writer state that start sets after the stop.
                    office.change_schedule(|schedule| {
                        let generation = schedule["writer_generation"].as_u64().unwrap();
                        schedule["writer_generation"] = json!(generation + 1);
                    });
                    notices.send_delay_alert(mail, &[missed]).unwrap();
                }
            }
            assert_eq!(office.counts(), [0, 0, 0]);
        }
    }

    #[test]
    fn notices_make_no_mailbox_for_a_sender_or_owner_with_the_old_service() {
        let office = Office::new();
        let now = due();
        let mut notices = notices(&office, now);
        notices.notifier.find_owner = &|_, _| {
            let mut owner = pass_tests::owner();
            owner.mail_service = MailService::Old;
            Ok(owner)
        };
        notices.find_sender = &|address, _, _| {
            let mut sender = notices_tests::find_sender(address)?;
            sender.mail_service = MailService::Old;
            Ok(sender)
        };
        let route = office.message(SESSION, "text", now).reply_route.unwrap();
        let told = notices
            .tell(
                &route,
                (MessageId::new(), Priority::Routine),
                "notice".to_owned(),
            )
            .unwrap();
        assert!(
            matches!(told, Told::No(reason) if reason.to_string() == "the sender uses the old mailbox")
        );
        let alert = notices.alert(MessageId::new(), "alert".to_owned());
        assert!(matches!(alert, Err(NoticeError::OldMailbox)));
        for address in [SESSION, OWNER] {
            assert!(!office.folder_of(address).exists());
        }
    }
}
