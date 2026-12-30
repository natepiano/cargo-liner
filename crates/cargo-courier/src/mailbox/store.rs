use std::io;
use std::io::Error;

use super::ArchiveDates;
use super::KeyMark;
use super::KeyWindow;
use super::LockMode;
use super::MailName;
use super::Mailbox;
use super::durable;
use super::files;
use super::lock;
use super::repeat_guard::RepeatDecision;
use super::repeat_guard::RepeatGuard;
use super::repeat_key;
use super::repeat_key::KeyMatch;
use crate::config::Limits;
use crate::config::Settings;
use crate::constants::LOCK;
use crate::constants::NEW;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::StoredMessage;
use crate::outcome;
use crate::outcome::Problem;

#[derive(Clone, Copy)]
pub(crate) enum Delivery<'a> {
    Routine(u64),
    Guarded(&'a Settings),
    Immediate,
    Keyed {
        delay:  u64,
        window: KeyWindow,
        zone:   ArchiveDates<'a>,
    },
}

pub(crate) enum StoreResult {
    Saved(u64),
    Held,
    SameKey(MessageId),
    Full(String),
}

pub(super) enum MailError {
    System(Error),
    Damaged(String),
}

impl From<Error> for MailError {
    fn from(error: Error) -> Self { Self::System(error) }
}

enum RepeatCheck<'a> {
    Active(RepeatGuard<'a>),
    Bypassed,
}

impl Mailbox {
    pub(crate) fn store(
        &self,
        message: &StoredMessage,
        delivery: Delivery<'_>,
        limits: Limits,
    ) -> Result<StoreResult, Problem> {
        self.store_after(message, delivery, limits, || Ok(()))
    }

    pub(super) fn store_after(
        &self,
        message: &StoredMessage,
        delivery: Delivery<'_>,
        limits: Limits,
        publish_text: impl FnOnce() -> io::Result<()>,
    ) -> Result<StoreResult, Problem> {
        if self.owner != message.recipient {
            return Err(Problem::refuse("wrong mailbox"));
        }
        let mark = KeyMark::for_message(message).map_err(Problem::refuse)?;
        let bytes = serde_json::to_vec(message).map_err(Problem::refuse)?;
        let _guard = lock(&self.root.join(LOCK), LockMode::Create)?;
        let now = message.sent_at.unix_millis();
        let mut due = now;
        let mut repeat = match delivery {
            Delivery::Guarded(settings) => RepeatCheck::Active(RepeatGuard::new(message, settings)),
            Delivery::Routine(delay) => {
                due = now.saturating_add(delay);
                RepeatCheck::Bypassed
            },
            Delivery::Immediate => RepeatCheck::Bypassed,
            Delivery::Keyed {
                delay,
                window,
                zone,
            } => {
                if let KeyMatch::Found(name, _) =
                    repeat_key::first(self, message, mark, window, zone)?
                {
                    return Ok(StoreResult::SameKey(name.id));
                }
                due = now.saturating_add(delay);
                RepeatCheck::Bypassed
            },
        };
        let mut total = bytes.len() as u64;
        let mut count = 0u64;
        let mut earliest = None;
        for item in files(&self.root.join(NEW))? {
            let (name, entry) = item?;
            if name.priority != message.priority {
                continue;
            }
            let info = outcome::at("inspect", &entry.path(), entry.metadata())?;
            if info.is_file() {
                total = total.saturating_add(info.len());
                count += 1;
                if name.priority == Priority::Routine && name.due > now {
                    earliest = Some(earliest.map_or(name.due, |time: u64| time.min(name.due)));
                }
                if let RepeatCheck::Active(guard) = &mut repeat {
                    guard.count(self, &name, &entry.path());
                }
            }
        }
        if let RepeatCheck::Active(guard) = repeat
            && matches!(guard.holds(self)?, RepeatDecision::Hold)
        {
            return Ok(StoreResult::Held);
        }
        if count >= limits.messages {
            return Ok(StoreResult::Full(format!("{} messages", limits.messages)));
        }
        if total > limits.bytes {
            return Ok(StoreResult::Full(format!("{} bytes", limits.bytes)));
        }
        due = earliest.unwrap_or(due);
        let name = MailName {
            due,
            mark,
            id: message.id,
            priority: message.priority,
        };
        publish_text()?;
        durable::publish(
            &self.root,
            &self.root.join(NEW).join(name.to_string()),
            &bytes,
        )?;
        Ok(StoreResult::Saved(due))
    }
}
