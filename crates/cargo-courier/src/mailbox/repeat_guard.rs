use std::io;
use std::path::Path;

use SenderIdentity::Session;
use SenderIdentity::Staff;
use SenderIdentity::Unavailable;

use super::MailName;
use super::Mailbox;
use super::entries;
use super::files;
use crate::config::Settings;
use crate::constants::READ;
use crate::identity::Priority;
use crate::message::Sender;
use crate::message::SenderIdentity;
use crate::message::SenderKind;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome;

pub(super) enum RepeatDecision {
    Hold,
    Permit,
}

pub(super) struct RepeatGuard<'a> {
    message:   &'a StoredMessage,
    settings:  &'a Settings,
    start:     u64,
    end:       u64,
    remaining: u64,
}

impl<'a> RepeatGuard<'a> {
    pub(super) fn new(message: &'a StoredMessage, settings: &'a Settings) -> Self {
        let end = Timestamp::now().unix_millis();
        Self {
            message,
            settings,
            start: end.saturating_sub(settings.window_seconds.saturating_mul(1000)),
            end,
            remaining: settings.repeat_count - 1,
        }
    }

    fn candidate(&self, name: &MailName) -> bool {
        name.priority == Priority::Urgent && (self.start..=self.end).contains(&name.id.millis())
    }

    pub(super) fn count(&mut self, mailbox: &Mailbox, name: &MailName, path: &Path) {
        if self.remaining != 0
            && self.candidate(name)
            && let Ok(copy) = mailbox.load(name, path)
            && copy.body == self.message.body
            && same_sender(&copy.from, &self.message.from)
        {
            self.remaining -= 1;
        }
    }

    pub(super) fn holds(mut self, mailbox: &Mailbox) -> io::Result<RepeatDecision> {
        if self.remaining == 0 {
            return Ok(RepeatDecision::Hold);
        }
        let zone = &self.settings.zone;
        let dates = zone.date(self.start)..=zone.date(self.end);
        for entry in entries(&mailbox.root.join(READ))? {
            let entry = entry?;
            if let Some(date) = super::archive_date(&entry)
                && dates.contains(&date)
                && outcome::at("inspect", &entry.path(), entry.file_type())?.is_dir()
            {
                for item in files(&entry.path())? {
                    let (name, file) = item?;
                    if self.candidate(&name) && file.file_type().is_ok_and(|kind| kind.is_file()) {
                        self.count(mailbox, &name, &file.path());
                        if self.remaining == 0 {
                            return Ok(RepeatDecision::Hold);
                        }
                    }
                }
            }
        }
        Ok(RepeatDecision::Permit)
    }
}

fn same_sender(left: &Sender, right: &Sender) -> bool {
    match (left.kind(), right.kind()) {
        (SenderKind::Program(a), SenderKind::Program(b)) => return a == b,
        (SenderKind::Agent, SenderKind::Agent) => {},
        _ => return false,
    }
    match (&left.identity, &right.identity) {
        (Staff { staff_id: a, .. }, Staff { staff_id: b, .. }) => a == b,
        (Unavailable { .. }, _) | (_, Unavailable { .. }) => false,
        (
            Session { native_id: a } | Staff { native_id: a, .. },
            Session { native_id: b } | Staff { native_id: b, .. },
        ) => a == b,
    }
}
