//! The forms of a recipient address.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use crate::constants::CLAUDE_CONVERSATION;
use crate::constants::CODEX_CONVERSATION;
use crate::constants::CONVERSATION_MARK;
use crate::constants::OTHER_PREFIXES;
use crate::constants::PROGRAM;
use crate::constants::SEND_HINT;
use crate::constants::STAFF_PREFIX;
use crate::constants::USER;
use crate::constants::WORKER_HINT;
use crate::constants::WORKER_PREFIX;
use crate::identity;
use crate::identity::IdentityError;
use crate::identity::NativeId;
use crate::identity::StaffId;

pub(crate) enum Destination<'a> {
    Individual(Address),
    Worker { unit: &'a str, name: &'a str },
}

impl<'a> TryFrom<&'a str> for Destination<'a> {
    type Error = AddressError;

    fn try_from(text: &'a str) -> Result<Self, Self::Error> {
        let Some(path) = without_prefix(text, WORKER_PREFIX) else {
            return Address::try_from(text).map(Self::Individual);
        };
        let (unit, name) = path
            .split_once('/')
            .filter(|(unit, name)| !unit.is_empty() && !name.is_empty() && !name.contains('/'))
            .ok_or(AddressError::InvalidWorker)?;
        Ok(Self::Worker { unit, name })
    }
}

/// An individual address without a unit qualifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Address {
    /// A current or former name of a staff member.
    Name(String),
    Staff(StaffId),
    /// A conversation. In an address, its ID is a UUID.
    Conversation(NativeId),
}

impl TryFrom<&str> for Address {
    type Error = AddressError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        if text.eq_ignore_ascii_case(USER) {
            return Err(AddressError::NotDelivered(USER));
        }
        if let Some(prefix) = OTHER_PREFIXES
            .into_iter()
            .find(|prefix| without_prefix(text, prefix).is_some())
        {
            return Err(AddressError::NotDelivered(prefix));
        }
        if let Some(id) = without_prefix(text, STAFF_PREFIX) {
            return Ok(Self::Staff(StaffId::try_from(id)?));
        }
        let conversation = text.split_once(CONVERSATION_MARK).and_then(|(word, id)| {
            [CLAUDE_CONVERSATION, CODEX_CONVERSATION]
                .into_iter()
                .find(|family| family.eq_ignore_ascii_case(word))
                .map(|family| (family, id))
        });
        match conversation {
            Some((family, id)) => {
                let text = format!("{family}{CONVERSATION_MARK}{id}");
                if identity::canonical_uuid(id).is_none() {
                    return Err(AddressError::NoConversation(text));
                }
                Ok(Self::Conversation(NativeId::try_from(text.as_str())?))
            },
            None => Ok(Self::Name(text.to_owned())),
        }
    }
}

impl Display for Address {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => formatter.write_str(name),
            Self::Staff(staff_id) => write!(formatter, "{STAFF_PREFIX}{staff_id}"),
            Self::Conversation(native_id) => native_id.fmt(formatter),
        }
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AddressError {
    #[error("invalid worker address. {WORKER_HINT}")]
    InvalidWorker,
    #[error(transparent)]
    Identity(#[from] IdentityError),
    /// A conversation address whose ID has another form, such as `undefined`.
    #[error("no conversation has the ID {0}; the ID must be a lower-case UUID")]
    NoConversation(String),
    #[error("{PROGRAM} does not deliver to `{0}`. {SEND_HINT}")]
    NotDelivered(&'static str),
}

fn without_prefix<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let (start, rest) = text.split_at_checked(prefix.len())?;
    start.eq_ignore_ascii_case(prefix).then_some(rest)
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::Address;
    use super::AddressError;
    use crate::identity::NativeId;
    use crate::identity::StaffId;
    use crate::shared_fixture::VERSION_4;
    use crate::shared_fixture::VERSION_7;

    #[test]
    fn each_prefix_gives_its_form_in_upper_and_lower_case() {
        let staff_id = StaffId::try_from("s0a1b2c3d4e5").unwrap();
        for (text, address) in [
            ("builder", Address::Name("builder".to_owned())),
            ("users", Address::Name("users".to_owned())),
            ("é: x", Address::Name("é: x".to_owned())),
            ("staff:s0a1b2c3d4e5", Address::Staff(staff_id.clone())),
            ("Staff:s0a1b2c3d4e5", Address::Staff(staff_id)),
            (
                format!("session:{VERSION_4}").as_str(),
                Address::Conversation(NativeId::Claude(VERSION_4.to_owned())),
            ),
            (
                format!("CODEX:{VERSION_4}").as_str(),
                Address::Conversation(NativeId::Codex(VERSION_4.to_owned())),
            ),
        ] {
            assert_eq!(Address::try_from(text), Ok(address), "{text}");
        }
    }

    #[test]
    fn only_a_uuid_is_the_id_of_a_conversation() {
        for prefix in ["session:", "codex:"] {
            for id in ["c232ab00-9414-11ec-b3c8-9f68deced846", VERSION_4, VERSION_7] {
                let address = Address::try_from(format!("{prefix}{id}").as_str());
                assert!(matches!(address, Ok(Address::Conversation(_))), "{id}");
            }
            for id in [
                "undefined",
                "",
                "a b",
                "a/b",
                &VERSION_4.to_uppercase(),
                &VERSION_4.replace('-', ""),
            ] {
                let text = format!("{prefix}{id}");
                assert_eq!(
                    Address::try_from(text.as_str()),
                    Err(AddressError::NoConversation(text))
                );
            }
        }
    }

    #[test]
    fn a_reserved_form_is_never_a_name() {
        for (text, form) in [
            ("user", "user"),
            ("USER", "user"),
            ("uds:/run/a.sock", "uds:"),
            ("Worker:unit/one", "worker:"),
        ] {
            assert_eq!(
                Address::try_from(text),
                Err(AddressError::NotDelivered(form)),
                "{text}"
            );
        }
        for text in ["staff:", "staff:builder"] {
            assert!(
                matches!(Address::try_from(text), Err(AddressError::Identity(_))),
                "{text}"
            );
        }
    }
}
