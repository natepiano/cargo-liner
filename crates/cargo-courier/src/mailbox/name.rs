use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use crate::identity::MessageId;
use crate::identity::Priority;
use crate::message::SenderKind;
use crate::message::StoredMessage;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum KeyMark {
    Unkeyed,
    Hash(u64),
}

impl KeyMark {
    pub(super) fn for_message(message: &StoredMessage) -> Result<Self, &'static str> {
        let Some(key) = &message.key else {
            return Ok(Self::Unkeyed);
        };
        let SenderKind::Program(program) = message.from.key_owner() else {
            return Err("only program mail can have a key");
        };
        Ok(Self::Hash(key.mark(program)))
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MailName {
    pub(crate) due:      u64,
    pub(crate) id:       MessageId,
    pub(crate) priority: Priority,
    pub(super) mark:     KeyMark,
}

impl TryFrom<&str> for MailName {
    type Error = ();

    fn try_from(name: &str) -> Result<Self, Self::Error> {
        let (due, rest) = name.split_once('-').ok_or(())?;
        let (priority, id) = rest.split_once('-').ok_or(())?;
        if due.starts_with('+') || (due.len() > 1 && due.starts_with('0')) {
            return Err(());
        }
        let (id, mark) = match id.split_at_checked(36).ok_or(())? {
            (id, "") => (id, KeyMark::Unkeyed),
            (id, suffix) => {
                let hex = suffix.strip_prefix('-').ok_or(())?;
                if hex.len() != 16
                    || !hex
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
                {
                    return Err(());
                }
                (
                    id,
                    KeyMark::Hash(u64::from_str_radix(hex, 16).map_err(|_| ())?),
                )
            },
        };
        Ok(Self {
            mark,
            due: due.parse().map_err(|_| ())?,
            id: MessageId::try_from(id).map_err(|_| ())?,
            priority: Priority::try_from(priority).map_err(|_| ())?,
        })
    }
}

impl Display for MailName {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}-{}", self.due, self.priority, self.id)?;
        if let KeyMark::Hash(hash) = self.mark {
            write!(f, "-{hash:016x}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::MailName;
    use crate::shared_fixture::VERSION_4;
    use crate::shared_fixture::VERSION_7;

    #[test]
    fn due_time_precedes_id_and_priority() {
        let early = format!("9-routine-{VERSION_7}");
        let later = "10-urgent-01900000-0000-7000-8000-000000000001";
        let last = format!("10-routine-{VERSION_7}");
        let mut names =
            [last.as_str(), &early, later].map(|text| MailName::try_from(text).unwrap());
        names.sort_unstable();
        assert_eq!(
            names.map(|name| name.to_string()),
            [early, later.to_owned(), last]
        );
    }

    #[test]
    fn only_canonical_names_are_mail() {
        let marked = format!("1-urgent-{VERSION_7}-0123456789abcdef");
        assert_eq!(
            MailName::try_from(marked.as_str()).unwrap().to_string(),
            marked
        );
        for name in [
            format!("1-urgent-{VERSION_7}-0123456789abcdeF"),
            format!("1-urgent-{VERSION_7}-0123456789abcde"),
            format!("1-urgent-{VERSION_7}-0123456789abcdef0"),
            format!("1-urgent-{VERSION_7}-"),
            format!("1-routine-{VERSION_4}"),
            format!("1-other-{VERSION_7}"),
            format!("+1-urgent-{VERSION_7}"),
            format!("01-urgent-{VERSION_7}"),
            format!("1-urgent-{VERSION_7}.part"),
            "1-urgent".to_owned(),
        ] {
            assert!(MailName::try_from(name.as_str()).is_err(), "{name}");
        }
    }
}
