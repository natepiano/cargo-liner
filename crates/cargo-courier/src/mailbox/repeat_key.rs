//! Find the first delivery of a program key under the mailbox lock.

use std::io;
use std::path::Path;

use jiff::civil::Date;

use super::KeyMark;
use super::Mailbox;
use super::listing;
use crate::constants::NEW;
use crate::constants::READ;
use crate::identity::MessageId;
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

pub(super) enum KeyMatch {
    NoMatch,
    First(MessageId),
}

fn same_program_key(message: &StoredMessage, copy: &StoredMessage) -> bool {
    let SenderKind::Program(program) = message.from.kind() else {
        return false;
    };
    message.key.is_some()
        && message.key == copy.key
        && copy.from.kind() == SenderKind::Program(program)
}

pub(super) fn find(
    mailbox: &Mailbox,
    message: &StoredMessage,
    mark: KeyMark,
    window: KeyWindow,
    zone: &Zone,
) -> Result<KeyMatch, Problem> {
    let now = Timestamp::now().unix_millis();
    let oldest = match window {
        KeyWindow::All => Date::MIN,
        KeyWindow::LastMillis(delay) => zone
            .date(now.saturating_sub(delay))
            .yesterday()
            .map_err(Problem::refuse)?,
    };
    let mut found = KeyMatch::NoMatch;
    let mut scan = |folder: &Path| -> io::Result<()> {
        for item in listing::files(folder)? {
            let (name, entry) = item?;
            if name.mark != mark || matches!(found, KeyMatch::First(id) if id <= name.id) {
                continue;
            }
            if let KeyWindow::LastMillis(delay) = window
                && now.abs_diff(name.id.millis()) >= delay
            {
                continue;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_file())
                && let Ok(copy) = mailbox.load(&name, &entry.path())
                && same_program_key(message, &copy)
            {
                found = KeyMatch::First(name.id);
            }
        }
        Ok(())
    };
    scan(&mailbox.root.join(NEW))?;
    for folder in listing::archives(&mailbox.root.join(READ), |date| date >= oldest)? {
        scan(&folder?.path())?;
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
        let message = StoredMessage {
            id:        MessageId::new(),
            from:      Sender::program("check".to_owned()),
            to:        "reader".to_owned(),
            recipient: StaffId::try_from("s00000000002").map_err(|_| "invalid recipient")?,
            sent_at:   Timestamp::now(),
            priority:  Priority::Routine,
            body:      "report".to_owned(),
            key:       Some(MessageKey::try_from("batch".to_owned())?),
        };
        let mut copy = message.clone();
        assert!(same_program_key(&message, &copy));
        copy.from = Sender::program("other".to_owned());
        assert!(!same_program_key(&message, &copy));
        copy.from.clone_from(&message.from);
        copy.key = Some(MessageKey::try_from("another".to_owned())?);
        assert!(!same_program_key(&message, &copy));
        copy.key = None;
        assert!(!same_program_key(&message, &copy));
        assert!(!same_program_key(&copy, &copy));
        Ok(())
    }
}
