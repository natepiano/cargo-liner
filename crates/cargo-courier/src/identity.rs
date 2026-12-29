//! The IDs and names of messages, staff, conversations, mailboxes and machines.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use uuid::Uuid;
use uuid::Variant;
use uuid::Version;

use crate::constants::CLAUDE_CONVERSATION;
use crate::constants::CODEX_CONVERSATION;
use crate::constants::CONVERSATION_LENGTH;
use crate::constants::CONVERSATION_MARK;
use crate::constants::STAFF_ID_LENGTH;
use crate::constants::STAFF_ID_LETTER;

/// Serializes a type as its `Display` text and reads it back with `TryFrom<&str>`.
macro_rules! serde_through_text {
    ($($type:ty),+ $(,)?) => {$(
        impl serde::Serialize for $type {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> serde::Deserialize<'de> for $type {
            fn deserialize<D: serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                let text = <String as serde::Deserialize>::deserialize(deserializer)?;
                Self::try_from(text.as_str()).map_err(serde::de::Error::custom)
            }
        }
    )+};
}
pub(crate) use serde_through_text;

serde_through_text!(MessageId, StaffId, NativeId, Family, Priority, MachineName,);

/// The text is not in the form of the type that reads it.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{text}` is not {expected}")]
pub(crate) struct IdentityError {
    expected: &'static str,
    text:     String,
}

impl IdentityError {
    fn new(expected: &'static str, text: &str) -> Self {
        Self {
            expected,
            text: text.to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct MessageId(Uuid);

impl MessageId {
    pub(crate) const fn millis(self) -> u64 { self.0.as_u64_pair().0 >> 16 }

    pub(crate) fn new() -> Self { Self(Uuid::now_v7()) }
}

impl TryFrom<&str> for MessageId {
    type Error = IdentityError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        time_ordered_uuid(text)
            .map(Self)
            .ok_or_else(|| IdentityError::new("a message ID", text))
    }
}

impl Display for MessageId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { self.0.fmt(formatter) }
}

/// One row of the staff record: `s` and 11 lower-case letters or digits, or a lower-case UUID.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct StaffId(String);

impl TryFrom<&str> for StaffId {
    type Error = IdentityError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        let short = text.len() == STAFF_ID_LENGTH
            && text.starts_with(STAFF_ID_LETTER)
            && text
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
        if short || canonical_uuid(text).is_some() {
            Ok(Self(text.to_owned()))
        } else {
            Err(IdentityError::new("a staff ID", text))
        }
    }
}

impl Display for StaffId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

/// The agent program that runs a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Family {
    Claude,
    Codex,
}

impl TryFrom<&str> for Family {
    type Error = IdentityError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        match text {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            _ => Err(IdentityError::new("an agent family", text)),
        }
    }
}

impl Display for Family {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        })
    }
}

/// One conversation, by the ID that its own agent program gave it.
///
/// Text from outside the crate becomes a `NativeId` only through `TryFrom<&str>`, which keeps
/// path separators out of the ID.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum NativeId {
    Claude(String),
    Codex(String),
}

impl NativeId {
    /// Reads the `id` that the agent program of `family` gave.
    pub(crate) fn new(family: Family, id: &str) -> Result<Self, IdentityError> {
        let id = conversation(id).ok_or_else(|| IdentityError::new("a conversation ID", id))?;
        Ok(match family {
            Family::Claude => Self::Claude(id),
            Family::Codex => Self::Codex(id),
        })
    }

    pub(crate) const fn family(&self) -> Family {
        match self {
            Self::Claude(_) => Family::Claude,
            Self::Codex(_) => Family::Codex,
        }
    }

    fn read(text: &str, separator: char) -> Option<Self> {
        let (kind, id) = text.split_once(separator)?;
        let id = conversation(id)?;
        match kind {
            CLAUDE_CONVERSATION => Some(Self::Claude(id)),
            CODEX_CONVERSATION => Some(Self::Codex(id)),
            _ => None,
        }
    }

    fn write(&self, separator: char, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Claude(id) => write!(formatter, "{CLAUDE_CONVERSATION}{separator}{id}"),
            Self::Codex(id) => write!(formatter, "{CODEX_CONVERSATION}{separator}{id}"),
        }
    }
}

impl TryFrom<&str> for NativeId {
    type Error = IdentityError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        Self::read(text, CONVERSATION_MARK)
            .ok_or_else(|| IdentityError::new("a conversation ID", text))
    }
}

impl Display for NativeId {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        self.write(CONVERSATION_MARK, formatter)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Priority {
    Routine,
    Urgent,
}

impl TryFrom<&str> for Priority {
    type Error = IdentityError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        match text {
            "routine" => Ok(Self::Routine),
            "urgent" => Ok(Self::Urgent),
            _ => Err(IdentityError::new("a priority", text)),
        }
    }
}

impl Display for Priority {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Routine => "routine",
            Self::Urgent => "urgent",
        })
    }
}

/// An alias of a machine in `machines.conf`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct MachineName(String);

impl TryFrom<&str> for MachineName {
    type Error = IdentityError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        let allowed = text.starts_with(|first: char| first.is_ascii_alphanumeric())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
        if allowed {
            Ok(Self(text.to_owned()))
        } else {
            Err(IdentityError::new("a machine name", text))
        }
    }
}

impl Display for MachineName {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

/// Reads the lower-case form with hyphens, which is the one form that the crate writes.
pub(crate) fn canonical_uuid(text: &str) -> Option<Uuid> {
    Uuid::try_parse(text)
        .ok()
        .filter(|uuid| uuid.to_string() == text)
}

fn time_ordered_uuid(text: &str) -> Option<Uuid> {
    canonical_uuid(text).filter(|uuid| {
        uuid.get_variant() == Variant::RFC4122 && uuid.get_version() == Some(Version::SortRand)
    })
}

fn conversation(id: &str) -> Option<String> {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_');
    let fits = (1..=CONVERSATION_LENGTH).contains(&id.len());
    (fits && id.bytes().all(allowed)).then(|| id.to_owned())
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fmt::Debug;
    use std::fmt::Display;

    use serde::Serialize;
    use serde::de::DeserializeOwned;

    use super::Family;
    use super::MachineName;
    use super::MessageId;
    use super::NativeId;
    use super::Priority;
    use super::StaffId;
    use crate::constants::CONVERSATION_LENGTH;
    use crate::shared_fixture::VERSION_4;
    use crate::shared_fixture::VERSION_7;

    fn reads_only<T>(accepted: &[&str], refused: &[&str])
    where
        T: for<'a> TryFrom<&'a str> + Display + Debug + Serialize + DeserializeOwned,
    {
        for text in accepted {
            let json = serde_json::to_string(text).unwrap();
            let value: T = serde_json::from_str(&json).unwrap();
            assert_eq!(value.to_string(), *text);
            assert_eq!(serde_json::to_string(&value).unwrap(), json);
        }
        for text in refused {
            assert!(T::try_from(text).is_err(), "{text}");
        }
    }

    #[test]
    fn each_type_keeps_its_text_and_refuses_malformed_text() {
        let upper = VERSION_7.to_uppercase();
        let simple = VERSION_7.replace('-', "");
        reads_only::<MessageId>(&[VERSION_7], &["", VERSION_4, &upper, &simple]);
        reads_only::<StaffId>(
            &["s0a1b2c3d4e5", VERSION_4],
            &[
                "",
                "s0a1b2c3d4e",
                "s0a1b2c3d4E5",
                "t0a1b2c3d4e5",
                &upper,
                "../staff",
            ],
        );
        let longest = format!("session:{}", "a".repeat(CONVERSATION_LENGTH));
        reads_only::<NativeId>(
            &["session:a-B_9", "codex:01a", &longest],
            &[
                &format!("{longest}a"),
                "",
                "session:",
                "session:a/b",
                "session:a:b",
                "claude:a",
                "a",
            ],
        );
        reads_only::<Family>(&["claude", "codex"], &["", "Claude"]);
        reads_only::<Priority>(&["routine", "urgent"], &["", "URGENT"]);
        reads_only::<MachineName>(
            &["builder", "laptop-2"],
            &["", "-oProxyCommand", "a b", "a;b"],
        );
    }
}
