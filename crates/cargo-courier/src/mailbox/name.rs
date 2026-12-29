use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use crate::identity::MessageId;
use crate::identity::Priority;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MailName {
    pub(crate) due:      u64,
    pub(crate) id:       MessageId,
    pub(super) priority: Priority,
}

impl TryFrom<&str> for MailName {
    type Error = ();

    fn try_from(name: &str) -> Result<Self, Self::Error> {
        let (due, rest) = name.split_once('-').ok_or(())?;
        let (priority, id) = rest.split_once('-').ok_or(())?;
        if due.starts_with('+') || (due.len() > 1 && due.starts_with('0')) {
            return Err(());
        }
        Ok(Self {
            due:      due.parse().map_err(|_| ())?,
            id:       MessageId::try_from(id).map_err(|_| ())?,
            priority: Priority::try_from(priority).map_err(|_| ())?,
        })
    }
}

impl Display for MailName {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}-{}", self.due, self.priority, self.id)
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
        for name in [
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
