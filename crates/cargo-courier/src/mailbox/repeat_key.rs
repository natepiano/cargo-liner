//! Find the first or newest delivery of a program key.

use std::io;
use std::path::Path;

use jiff::civil::Date;

use super::KeyMark;
use super::MailName;
use super::Mailbox;
use super::listing;
use crate::constants::NEW;
use crate::constants::READ;
use crate::message::MessageKey;
use crate::message::SenderKind;
use crate::message::StoredMessage;
use crate::message::Timestamp;
use crate::outcome::Problem;
use crate::zone::Zone;

#[derive(Clone, Copy)]
pub(crate) enum KeyWindow {
    All,
    LastMillis(u64),
}

#[derive(Clone, Copy)]
pub(crate) enum MailFolder {
    New,
    Read(Date),
}

pub(crate) enum KeyMatch {
    NoMatch,
    Found(MailName, MailFolder),
}

#[derive(Clone, Copy)]
pub(crate) enum ArchiveDates<'a> {
    Local(&'a Zone),
    All,
}

#[derive(Clone, Copy)]
enum Selection<'a> {
    First(KeyWindow, ArchiveDates<'a>),
    Newest,
}

fn same_program_key(program: &str, key: &MessageKey, copy: &StoredMessage) -> bool {
    copy.key.as_ref() == Some(key) && copy.from.key_owner() == SenderKind::Program(program)
}

pub(super) fn first(
    mailbox: &Mailbox,
    message: &StoredMessage,
    mark: KeyMark,
    window: KeyWindow,
    zone: ArchiveDates<'_>,
) -> Result<KeyMatch, Problem> {
    let (SenderKind::Program(program), Some(key)) = (message.from.key_owner(), &message.key) else {
        return Err(Problem::refuse("expected a program and key"));
    };
    find(mailbox, program, key, mark, Selection::First(window, zone))
}

impl Mailbox {
    pub(crate) fn newest(&self, program: &str, key: &MessageKey) -> Result<KeyMatch, Problem> {
        let mark = KeyMark::Hash(key.mark(program));
        find(self, program, key, mark, Selection::Newest)
    }
}

fn find(
    mailbox: &Mailbox,
    program: &str,
    key: &MessageKey,
    mark: KeyMark,
    selection: Selection<'_>,
) -> Result<KeyMatch, Problem> {
    let now = Timestamp::now().unix_millis();
    let oldest = match selection {
        Selection::First(KeyWindow::LastMillis(delay), ArchiveDates::Local(zone)) => zone
            .date(now.saturating_sub(delay))
            .yesterday()
            .map_err(Problem::refuse)?,
        _ => Date::MIN,
    };
    let mut found = KeyMatch::NoMatch;
    let mut scan = |folder: &Path, location: MailFolder| -> io::Result<()> {
        for item in listing::files(folder)? {
            let (name, entry) = item?;
            if name.mark != mark {
                continue;
            }
            // A reader can move a file after the first scan. Prefer the archive for equal IDs.
            if let KeyMatch::Found(best, _) = &found
                && match selection {
                    Selection::First(..) => best.id <= name.id,
                    Selection::Newest => best.id > name.id,
                }
            {
                continue;
            }
            if let Selection::First(KeyWindow::LastMillis(delay), _) = selection
                && now.abs_diff(name.id.millis()) >= delay
            {
                continue;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_file())
                && let Ok(copy) = mailbox.load(&name, &entry.path())
                && same_program_key(program, key, &copy)
            {
                found = KeyMatch::Found(name, location);
            }
        }
        Ok(())
    };
    scan(&mailbox.root.join(NEW), MailFolder::New)?;
    for folder in listing::archives(&mailbox.root.join(READ), |date| date >= oldest)? {
        let (date, folder) = folder?;
        scan(&folder.path(), MailFolder::Read(date))?;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::same_program_key;
    use crate::identity::MessageId;
    use crate::identity::Priority;
    use crate::identity::StaffId;
    use crate::message::MessageKey;
    use crate::message::Sender;
    use crate::message::StoredMessage;
    use crate::message::Timestamp;

    #[test]
    fn a_matching_mark_still_requires_the_same_program_and_key() -> Result<(), &'static str> {
        let key = MessageKey::try_from("batch".to_owned())?;
        let mut copy = StoredMessage {
            id:        MessageId::new(),
            from:      Sender::program("check".to_owned()),
            to:        "reader".to_owned(),
            recipient: StaffId::try_from("s00000000002").map_err(|_| "invalid recipient")?,
            sent_at:   Timestamp::now(),
            priority:  Priority::Routine,
            body:      "report".to_owned(),
            key:       Some(key.clone()),
        };
        assert!(same_program_key("check", &key, &copy));
        copy.from = Sender::program("other".to_owned());
        assert!(!same_program_key("check", &key, &copy));
        copy.from = Sender::program("check".to_owned());
        copy.key = Some(MessageKey::try_from("another".to_owned())?);
        assert!(!same_program_key("check", &key, &copy));
        copy.key = None;
        assert!(!same_program_key("check", &key, &copy));
        Ok(())
    }
}
