mod body;
mod live;

use std::io;
use std::io::IsTerminal;
use std::io::Read;
use std::path::Path;

use crate::cli::arguments::DURING_PAUSE;
use crate::cli::arguments::Flag;
use crate::cli::arguments::HUMAN;
use crate::cli::arguments::KEY;
use crate::cli::arguments::PROGRAM_OPTION;
use crate::cli::arguments::REPEAT_MINUTES;
use crate::cli::arguments::ReadArguments;
use crate::cli::arguments::TEXT;
use crate::cli::arguments::TO;
use crate::cli::arguments::URGENT;
use crate::cli::output;
use crate::config;
use crate::config::SettingFault;
use crate::config::Settings;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::journal;
use crate::mailbox::ArchiveDates;
use crate::mailbox::Delivery;
use crate::mailbox::KeyWindow;
use crate::mailbox::MailText;
use crate::mailbox::Mailbox;
use crate::mailbox::StoreResult;
use crate::message;
use crate::message::MessageKey;
use crate::message::RecipientRole;
use crate::message::Sender;
use crate::message::SenderKind;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::notice;
use crate::outcome;
use crate::outcome::Outcome;
use crate::outcome::Problem;
use crate::routing::AmbiguousAgent;
use crate::routing::Caller;
use crate::routing::Pause;
use crate::routing::Staff;
use crate::routing::StaffRow;

pub(crate) enum RepeatPolicy {
    Standard,
    Keyed(MessageKey, KeyWindow),
}

impl RepeatPolicy {
    pub(crate) fn read(options: &ReadArguments, caller: &Caller) -> Result<Self, Problem> {
        let minutes = options.value(REPEAT_MINUTES)?;
        let Some(text) = options.value(KEY)? else {
            if minutes.is_some() {
                return Err(Problem::Refused(format!("{REPEAT_MINUTES} needs {KEY}")));
            }
            return Ok(Self::Standard);
        };
        if matches!(caller, Caller::Agent(_)) {
            return Err(Problem::Refused(format!("{KEY} needs {PROGRAM_OPTION}")));
        }
        let key = MessageKey::try_from(text.to_owned()).map_err(Problem::refuse)?;
        let window = match minutes {
            None => KeyWindow::All,
            Some(value) => {
                let delay = config::delay_ms(value)
                    .map_err(|error| Problem::Refused(format!("{REPEAT_MINUTES}: {error}")))?;
                KeyWindow::LastMillis(delay)
            },
        };
        Ok(Self::Keyed(key, window))
    }
}

pub(crate) fn agent(
    options: &ReadArguments,
    settings: &Settings,
    caller: &Caller,
    socket: &Path,
) -> Result<(Outcome, String), Problem> {
    let to = options.required(TO)?;
    let staff = Staff::load()?;
    let from = caller.sender(&staff, AmbiguousAgent::Refuse)?;
    let recipient = staff.recipient(to, settings, caller)?;
    let body = body::read(options.value(TEXT)?, settings.body_bytes)?;
    let priority = message::priority(options.flag(URGENT), &body, recipient.role());
    let draft = Draft {
        to,
        socket,
        body: MailText::Inline(body),
        priority,
        repeat: RepeatPolicy::Standard,
    };
    draft.deliver(&staff, recipient, settings, from, options)
}

enum DeliveryPriority {
    Usual(Priority),
    AfterPause,
    DuringPause,
}

struct Draft<'a> {
    to:       &'a str,
    socket:   &'a Path,
    body:     MailText,
    priority: Priority,
    repeat:   RepeatPolicy,
}

#[derive(Clone, Copy)]
pub(crate) enum ProgramInput<'a> {
    Argument(&'a str),
    Stdin,
}

impl<'a> ProgramInput<'a> {
    pub(crate) fn read(options: &'a ReadArguments) -> Result<Self, Problem> {
        Ok(options.value(TEXT)?.map_or(Self::Stdin, Self::Argument))
    }
}

pub(crate) fn program(
    options: &ReadArguments,
    caller: &Caller,
    repeat: RepeatPolicy,
    to: &str,
    input: ProgramInput<'_>,
    settings: Result<&Settings, &SettingFault>,
    socket: &Path,
) -> (Outcome, String) {
    let inline = settings.map_or(config::MAX_BODY_BYTES, |config| config.body_bytes);
    let upper = |priority| {
        settings
            .map_or(notice::LIMITS, |config| config.limits(priority))
            .bytes
            .max(inline)
    };
    let urgent = options.flag(URGENT);
    let priority_of = |bytes: &[u8], role| {
        let start = bytes.utf8_chunks().next().map_or("", |chunk| chunk.valid());
        message::priority(urgent, start, role)
    };
    let (bytes, input_result) = program_bytes(input, |prefix| {
        // A director can have more urgent prefixes. The recipient is still unknown.
        upper(priority_of(prefix, RecipientRole::Director))
            .max(upper(priority_of(prefix, RecipientRole::Other)))
    });
    let draft_for = |role| {
        let priority = priority_of(&bytes, role);
        let (body, valid) = program_text(bytes, input, input_result, inline, upper(priority));
        (
            Draft {
                to,
                socket,
                body,
                priority,
                repeat,
            },
            valid,
        )
    };
    let conversation = match caller {
        Caller::InvalidStarter(_, key) => {
            Err(Problem::Refused(format!("{key} has an invalid ID.")))
        },
        _ => Ok(()),
    };
    let staff = match Staff::load() {
        Ok(staff) => staff,
        Err(error) => {
            let problem = conversation
                .err()
                .unwrap_or_else(|| settings.err().map_or(error, Problem::from));
            let (draft, _) = draft_for(RecipientRole::Director);
            return draft.report(caller.unresolved_kind(), &problem);
        },
    };
    let recipient = staff.intended_recipient(to, caller);
    let (draft, valid) = draft_for(
        recipient
            .as_ref()
            .map_or(RecipientRole::Director, |row| row.role()),
    );
    let attempt = || {
        conversation?;
        let config = settings.map_err(Problem::from)?;
        let from = caller.sender(&staff, AmbiguousAgent::Refuse)?;
        let recipient = recipient?;
        staff.check_recipient(recipient, config)?;
        valid?;
        draft.deliver(&staff, recipient, config, from, options)
    };
    attempt().unwrap_or_else(|problem| {
        let reason = draft.failure_reason(&problem);
        let report = |sender| {
            journal::report(
                socket,
                sender,
                to,
                &problem,
                &format!("{reason}{}", draft.body.full()),
            )
        };
        let Ok(sender) = caller.sender(&staff, AmbiguousAgent::UseAddress) else {
            return report(caller.unresolved_kind());
        };
        notice::undelivered(
            &staff,
            settings,
            sender.clone().failure_notice(to),
            draft.priority,
            &reason,
            &draft.body,
            draft.repeat,
        )
        .map_or_else(
            |_| report(sender.kind()),
            |destination| problem.undelivered(format_args!("in {destination}")),
        )
    })
}

fn program_bytes(
    source: ProgramInput<'_>,
    limit_for: impl FnOnce(&[u8]) -> u64,
) -> (Vec<u8>, Result<(), Problem>) {
    let mut bytes = Vec::new();
    let read = || -> Result<(), Problem> {
        let input = io::stdin();
        match source {
            ProgramInput::Argument(text) => {
                bytes.extend_from_slice(text.as_bytes());
                body::check_argument(&input)?;
            },
            ProgramInput::Stdin => {
                if input.is_terminal() {
                    return Err(Problem::refuse("give the message on standard input"));
                }
                let mut stream = input.lock();
                stream
                    .by_ref()
                    .take(message::priority_prefix_bytes())
                    .read_to_end(&mut bytes)?;
                let limit = limit_for(&bytes);
                let remaining = limit.saturating_add(1).saturating_sub(bytes.len() as u64);
                stream.take(remaining).read_to_end(&mut bytes)?;
            },
        }
        Ok(())
    };
    let valid = read();
    (bytes, valid)
}

fn program_text(
    bytes: Vec<u8>,
    source: ProgramInput<'_>,
    mut valid: Result<(), Problem>,
    inline: u64,
    limit: u64,
) -> (MailText, Result<(), Problem>) {
    let size = bytes.len() as u64;
    if size > limit {
        let text = excerpt(&bytes, inline);
        let error = Problem::Refused(format!("the message has more than {limit} bytes"));
        return (MailText::Inline(text), valid.and(Err(error)));
    }
    let mut text = String::from_utf8(bytes).unwrap_or_else(|error| {
        if valid.is_ok() {
            valid = Err(Problem::refuse("the message is not UTF-8 text"));
        }
        String::from_utf8_lossy(error.as_bytes()).into_owned()
    });
    if valid.is_ok() {
        let blank = text.trim().is_empty();
        if size <= inline && (!blank || matches!(source, ProgramInput::Stdin)) {
            text.truncate(text.trim_end_matches(['\r', '\n']).len());
        }
        if blank {
            valid = Err(Problem::refuse("the message is empty"));
        }
    }
    let body = if size > inline {
        MailText::Separate(text)
    } else {
        MailText::Inline(text)
    };
    (body, valid)
}

fn excerpt(bytes: &[u8], limit: u64) -> String {
    let cap = usize::try_from(limit).unwrap_or(usize::MAX);
    let mut prefix = &bytes[..cap];
    if let Some(last) = prefix.utf8_chunks().last() {
        let tail = last.invalid();
        if str::from_utf8(tail).is_err_and(|error| error.error_len().is_none()) {
            prefix = &prefix[..cap - tail.len()];
        }
    }
    let prefix = String::from_utf8_lossy(prefix);
    format!("{prefix}\nThe notice contains only the first part of the text within {limit} bytes.")
}

impl Draft<'_> {
    fn failure_reason(&self, problem: &Problem) -> String {
        let line = outcome::one_line(&format!("Not delivered to {}: {problem}", self.to));
        format!("{line}\n\n")
    }

    fn report(&self, sender: SenderKind<'_>, problem: &Problem) -> (Outcome, String) {
        let text = format!("{}{}", self.failure_reason(problem), self.body.full());
        journal::report(self.socket, sender, self.to, problem, &text)
    }

    fn delivery_priority(&self, recipient: &StaffRow, during_pause: Flag) -> DeliveryPriority {
        if recipient.paused != Pause::Active || recipient.is_worker() {
            return DeliveryPriority::Usual(self.priority);
        }
        match during_pause {
            Flag::Present => DeliveryPriority::DuringPause,
            Flag::Absent => DeliveryPriority::AfterPause,
        }
    }

    fn deliver(
        &self,
        staff: &Staff,
        recipient: &StaffRow,
        settings: &Settings,
        from: Sender,
        options: &ReadArguments,
    ) -> Result<(Outcome, String), Problem> {
        let decision = self.delivery_priority(recipient, options.flag(DURING_PAUSE));
        let (priority, pause_suffix) = match decision {
            DeliveryPriority::Usual(priority) => (priority, ""),
            DeliveryPriority::AfterPause => (Priority::Routine, ", waits for the end of the pause"),
            DeliveryPriority::DuringPause => (Priority::Urgent, ""),
        };
        let delay = match priority {
            Priority::Routine if !recipient.is_worker() => recipient.delay_ms(settings),
            _ => 0,
        };
        let (key, delivery) = match &self.repeat {
            RepeatPolicy::Keyed(key, window) => (
                Some(key.clone()),
                Delivery::Keyed {
                    delay,
                    window: *window,
                    zone: ArchiveDates::Local(&settings.zone),
                },
            ),
            RepeatPolicy::Standard => {
                let permit_repeat = matches!(decision, DeliveryPriority::DuringPause)
                    || options.flag(HUMAN) == Flag::Present;
                let delivery = match priority {
                    Priority::Routine => Delivery::Routine(delay),
                    Priority::Urgent if permit_repeat => Delivery::Immediate,
                    Priority::Urgent => Delivery::Guarded(settings),
                };
                (None, delivery)
            },
        };
        let mut message = StoredMessage {
            id: MessageId::new(),
            from,
            to: self.to.to_owned(),
            recipient: recipient.id.clone(),
            sent_at: Timestamp::now(),
            priority,
            body: String::new(),
            key,
        };
        let mailbox = Mailbox::open(&recipient.id)?;
        match mailbox.store_text(
            &mut message,
            delivery,
            settings.limits(priority),
            &self.body,
        )? {
            StoreResult::Saved(due) => {
                if matches!(message.from.kind(), SenderKind::Program(_)) {
                    notice::clear_phone(staff, Ok(settings));
                }
                notice::clear_full(&mailbox, priority);
                let suffix = if recipient.is_worker() {
                    live::worker_suffix(&mailbox, staff, recipient, settings, &message)
                } else {
                    live::suffix(recipient, priority, due, settings.signal_seconds)
                };
                Ok((
                    Outcome::Saved,
                    format!(
                        "{} for {}, due {}{suffix}{pause_suffix}",
                        message.id,
                        recipient.name,
                        settings.zone.due(due)
                    ),
                ))
            },
            StoreResult::Held => Ok((Outcome::Held, outcome::held(&recipient.name, settings))),
            StoreResult::SameKey(id) => Ok((
                Outcome::SameKey,
                format!("{id} for {} has the same key", recipient.name),
            )),
            StoreResult::Full(limit) => {
                let detail = format!(
                    "the {priority} mailbox for {} ({}) is full ({limit})",
                    recipient.name, recipient.id
                );
                if matches!(message.from.kind(), SenderKind::Program(_))
                    && staff
                        .duty(&settings.duty)
                        .is_ok_and(|holder| holder.id == recipient.id)
                {
                    let problem = Problem::Refused(detail);
                    return Ok(self.report(message.from.kind(), &problem));
                }
                if message.from.kind() == SenderKind::Agent
                    && let Err(error) = notice::full(&mailbox, staff, settings, &message, &detail)
                {
                    output::error(outcome::one_line(&format!(
                        "cannot store the full mailbox notice: {error}"
                    )));
                }
                Err(Problem::Refused(detail))
            },
        }
    }
}
