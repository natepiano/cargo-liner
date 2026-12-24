//! The forms of a recipient address.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use crate::constants::CONVERSATION_PREFIXES;
use crate::constants::OTHER_PREFIXES;
use crate::constants::PROGRAM;
use crate::constants::STAFF_PREFIX;
use crate::constants::USER;
use crate::identity::IdentityError;
use crate::identity::NativeId;
use crate::identity::StaffId;

/// A recipient that the crate can deliver to. A prefix is valid in upper or lower case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Address {
    /// A current or former name of a staff member.
    Name(String),
    Staff(StaffId),
    Conversation(NativeId),
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AddressError {
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("{PROGRAM} does not deliver to `{0}`; use send.py")]
    NotDelivered(&'static str),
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
        for prefix in CONVERSATION_PREFIXES {
            if let Some(id) = without_prefix(text, prefix) {
                let native_id = NativeId::try_from(format!("{prefix}{id}").as_str())?;
                return Ok(Self::Conversation(native_id));
            }
        }
        Ok(Self::Name(text.to_owned()))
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
                "session:A-1",
                Address::Conversation(NativeId::Claude("A-1".to_owned())),
            ),
            (
                "CODEX:a-1",
                Address::Conversation(NativeId::Codex("a-1".to_owned())),
            ),
        ] {
            assert_eq!(Address::try_from(text), Ok(address), "{text}");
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
        for text in ["staff:", "staff:builder", "session:", "codex:a/b"] {
            assert!(
                matches!(Address::try_from(text), Err(AddressError::Identity(_))),
                "{text}"
            );
        }
    }
}
