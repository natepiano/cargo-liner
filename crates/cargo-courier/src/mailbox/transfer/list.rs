//! The JSON lines of a stopped mailbox.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Error;

use super::transition;
use super::transition::ClaimState;
use crate::bounded::ReadError;
use crate::budget::Budget;
use crate::identity::DeliveryId;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::Priority;
use crate::mailbox::MailboxError;
use crate::mailbox::constants::MOVE_LIST_FORM;
use crate::mailbox::pending;
use crate::mailbox::pending::PendingError;
use crate::mailbox::record::RecordError;
use crate::mailbox::settlement::Books;
use crate::message::Sender;
use crate::message::SenderKey;
use crate::message::StoredMessage;
use crate::message::Timestamp;

/// The mail of a stopped mailbox.
#[derive(Debug)]
pub(in crate::mailbox) struct MailList {
    pub(super) mailbox:    MailboxId,
    pub(super) generation: u64,
    pub(super) mail:       Mail,
}

/// The messages of a mailbox by what another sender can do with them, each group in the order of
/// its times.
#[derive(Debug, Default)]
pub(super) struct Mail {
    /// No attempt can have reached the recipient, and the text is there.
    waiting:   Vec<StoredMessage>,
    /// The recipient can have the message.
    uncertain: Vec<Unresolved>,
    /// No attempt remains, or the text is lost.
    failed:    Vec<Unresolved>,
}

/// A message that only a person can settle.
#[derive(Debug, Serialize)]
struct Unresolved {
    id:         MessageId,
    from:       SenderRecord,
    sender_key: SenderKey,
    priority:   Priority,
    sent_at:    Timestamp,
}

/// Only the body file has the full sender. An unreadable file gives JSON null.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum SenderRecord {
    Known(Sender),
    Unreadable,
}

/// The first line of the list. Its counts show a list that was cut.
#[derive(Serialize)]
struct ListHead<'a> {
    form:       u64,
    mailbox:    &'a MailboxId,
    generation: u64,
    waiting:    usize,
    uncertain:  usize,
    failed:     usize,
}

/// One later line of the list.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ListLine<'a> {
    Waiting { message: &'a StoredMessage },
    Uncertain(&'a Unresolved),
    Failed(&'a Unresolved),
}

impl MailList {
    /// The lines of the list. The first one has the counts.
    pub(in crate::mailbox) fn to_text(&self) -> Result<String, Error> {
        let Mail {
            waiting,
            uncertain,
            failed,
        } = &self.mail;
        let head = serde_json::to_string(&ListHead {
            form:       MOVE_LIST_FORM,
            mailbox:    &self.mailbox,
            generation: self.generation,
            waiting:    waiting.len(),
            uncertain:  uncertain.len(),
            failed:     failed.len(),
        })?;
        let lines = waiting
            .iter()
            .map(|message| ListLine::Waiting { message })
            .chain(uncertain.iter().map(ListLine::Uncertain))
            .chain(failed.iter().map(ListLine::Failed));
        let mut text = vec![head];
        for line in lines {
            text.push(serde_json::to_string(&line)?);
        }
        Ok(text.join("\n"))
    }
}

/// Sorts the messages of the index into the groups of the list.
pub(super) fn list_mail(
    books: &Books<'_>,
    claims: &BTreeMap<DeliveryId, ClaimState>,
    budget: &mut Budget,
) -> Result<Mail, MailboxError> {
    let mut entries: Vec<_> = books.index.entries.iter().collect();
    entries.sort_by_key(|entry| (entry.sent_at, entry.id));
    let mut mail = Mail::default();
    for entry in entries {
        let state = transition::state_of(entry.state, claims);
        let from = match pending::read(&books.mailbox.folder, entry.id, budget) {
            Err(
                error @ PendingError::Record(
                    _,
                    RecordError::Read(ReadError::Allowance(_) | ReadError::Deadline(_)),
                ),
            ) => return Err(error.into()),
            Err(_) => SenderRecord::Unreadable,
            Ok(message) if pending::checksum(&message) != entry.checksum => {
                SenderRecord::Unreadable
            },
            Ok(message) if matches!(state, ClaimState::Waiting) => {
                mail.waiting.push(message);
                continue;
            },
            Ok(message) => SenderRecord::Known(message.from),
        };
        let unresolved = Unresolved {
            id: entry.id,
            from,
            sender_key: entry.sender.clone(),
            priority: entry.priority,
            sent_at: entry.sent_at,
        };
        match state {
            ClaimState::Received => {},
            ClaimState::Uncertain => mail.uncertain.push(unresolved),
            ClaimState::Waiting | ClaimState::Failed => mail.failed.push(unresolved),
        }
    }
    Ok(mail)
}
