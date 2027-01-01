//! Keep long program text beside its message.

use std::io;
use std::path;

use super::Delivery;
use super::Mailbox;
use super::StoreResult;
use super::durable;
use crate::config::Limits;
use crate::constants::LINE_BREAKS;
use crate::message::StoredMessage;
use crate::outcome::Problem;

const TEXT: &str = "text";
const FIRST_LINE_CHARS: usize = 200;

pub(crate) enum MailText {
    Inline(String),
    Separate(String),
}

impl MailText {
    pub(crate) const fn full(&self) -> &str {
        match self {
            Self::Inline(text) | Self::Separate(text) => text.as_str(),
        }
    }
}

impl Mailbox {
    // The message can already have the reason for a failed send.
    pub(crate) fn store_text(
        &self,
        message: &mut StoredMessage,
        delivery: Delivery<'_>,
        limits: Limits,
        text: &MailText,
    ) -> Result<StoreResult, Problem> {
        let MailText::Separate(full) = text else {
            message.body.push_str(text.full());
            return self.store(message, delivery, limits);
        };
        let folder = self.root.join(TEXT);
        let file = path::absolute(folder.join(format!("{}.txt", message.id)))?;
        let first: String = full
            .chars()
            .take(FIRST_LINE_CHARS)
            .take_while(|ch| !LINE_BREAKS.contains(ch))
            .collect();
        let name = file
            .to_str()
            .ok_or_else(|| io::Error::other("the text path is not UTF-8"))?;
        let size = full.len();
        message.body = format!(
            "{}{first}\n\nThe full text has {size} bytes: {name}",
            message.body
        );
        self.store_after(message, delivery, limits, || {
            durable::folder(&folder)?;
            durable::publish(&self.root, &file, full.as_bytes())
        })
    }
}
