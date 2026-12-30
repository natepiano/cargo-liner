mod body;
mod live;

use std::io;
use std::io::IsTerminal;
use std::io::Read;
use std::path::Path;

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
        body,
        priority,
        repeat: RepeatPolicy::Standard,
        socket,
    };
    draft.deliver(&staff, recipient, settings, from, options.flag(HUMAN))
}

struct Draft<'a> {
    to:       &'a str,
    socket:   &'a Path,
    body:     String,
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
) -> Result<(Outcome, String), Problem> {
    let limit = settings.map_or(config::MAX_BODY_BYTES, |config| config.body_bytes);
    let (bytes, valid) = program_text(input, limit);
    let draft_for = |role| {
        let start = bytes.utf8_chunks().next().map_or("", |chunk| chunk.valid());
        let priority = message::priority(options.flag(URGENT), start, role);
        let body = if bytes.len() as u64 > limit {
            excerpt(&bytes, limit)
        } else {
            String::from_utf8(bytes)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
        };
        Draft {
            to,
            socket,
            body,
            priority,
            repeat,
        }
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
                .unwrap_or_else(|| settings.err().map_or(error, Problem::refuse));
            let text = draft_for(RecipientRole::Director).failure_text(&problem);
            return Ok(journal::report(socket, &problem, &text));
        },
    };
    let recipient = staff.intended_recipient(to, caller);
    let draft = draft_for(
        recipient
            .as_ref()
            .map_or(RecipientRole::Director, |row| row.role()),
    );
    let attempt = || {
        conversation?;
        let config = settings.map_err(Problem::refuse)?;
        let from = caller.sender(&staff, AmbiguousAgent::Refuse)?;
        let recipient = recipient?;
        staff.check_recipient(recipient, config)?;
        valid?;
        draft.deliver(&staff, recipient, config, from, options.flag(HUMAN))
    };
    match attempt() {
        Ok(result) => Ok(result),
        Err(problem) => {
            let Ok(sender) = caller.sender(&staff, AmbiguousAgent::UseAddress) else {
                return Err(problem);
            };
            let text = draft.failure_text(&problem);
            Ok(notice::undelivered(
                &staff,
                settings,
                sender,
                draft.priority,
                &text,
                draft.repeat,
            )
            .map_or_else(
                |_| journal::report(socket, &problem, &text),
                |destination| problem.undelivered(format_args!("in {destination}")),
            ))
        },
    }
}

fn program_text(source: ProgramInput<'_>, limit: u64) -> (Vec<u8>, Result<(), Problem>) {
    if let ProgramInput::Argument(text) = source {
        return match body::read(Some(text), limit) {
            Ok(body) => (body.into_bytes(), Ok(())),
            Err(error) => (text.as_bytes().to_vec(), Err(error)),
        };
    }
    let input = io::stdin();
    let mut bytes = Vec::new();
    let mut read = || -> Result<(), Problem> {
        if input.is_terminal() {
            return Err(Problem::refuse("give the message on standard input"));
        }
        let length = (limit + 1).max(message::priority_prefix_bytes());
        input.lock().take(length).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(Problem::Refused(format!(
                "the message has more than {limit} bytes"
            )));
        }
        let text =
            str::from_utf8(&bytes).map_err(|_| Problem::refuse("the message is not UTF-8 text"))?;
        let body = text.trim_end_matches(['\r', '\n']);
        let empty = body.trim().is_empty();
        bytes.truncate(body.len());
        if empty {
            return Err(Problem::refuse("the message is empty"));
        }
        Ok(())
    };
    let valid = read();
    (bytes, valid)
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
    fn failure_text(&self, problem: &Problem) -> String {
        let line = outcome::one_line(&format!("Not delivered to {}: {problem}", self.to));
        format!("{line}\n\n{}", self.body)
    }

    fn deliver(
        &self,
        staff: &Staff,
        recipient: &StaffRow,
        settings: &Settings,
        from: Sender,
        human: Flag,
    ) -> Result<(Outcome, String), Problem> {
        let priority = self.priority;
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
                let delivery = match priority {
                    Priority::Routine => Delivery::Routine(delay),
                    Priority::Urgent if human == Flag::Present => Delivery::Immediate,
                    Priority::Urgent => Delivery::Guarded(settings),
                };
                (None, delivery)
            },
        };
        let message = StoredMessage {
            id: MessageId::new(),
            from,
            to: self.to.to_owned(),
            recipient: recipient.id.clone(),
            sent_at: Timestamp::now(),
            priority,
            body: self.body.clone(),
            key,
        };
        let mailbox = Mailbox::open(&recipient.id)?;
        match mailbox.store(&message, delivery, settings.limits(priority))? {
            StoreResult::Saved(due) => {
                notice::clear_full(&mailbox, priority);
                let suffix = if recipient.is_worker() {
                    live::worker_suffix(&mailbox, staff, recipient, settings, &message)
                } else {
                    live::suffix(recipient, priority, due, settings.signal_seconds)
                };
                Ok((
                    Outcome::Saved,
                    format!(
                        "{} for {}, due {}{suffix}",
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
                    return Ok(journal::report(
                        self.socket,
                        &problem,
                        &self.failure_text(&problem),
                    ));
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
