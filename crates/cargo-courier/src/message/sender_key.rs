//! The sender of a message as one short text.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use super::Sender;
use super::SenderIdentity;
use super::StoredMessage;
use super::constants::NAME_KEY_PREFIX;
use super::constants::STAFF_KEY_PREFIX;
use crate::identity::Checksum;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::identity::serde_through_text;

serde_through_text!(SenderKey);

/// The one key of a sender in the index, the receipts and the repeat record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SenderKey {
    /// The key stays the same when the staff member starts a new conversation.
    Staff(StaffId),
    Conversation(NativeId),
    /// The checksum of the name of a sender with no known conversation.
    Name(Checksum),
}

/// The text is not in a form that `SenderKey` writes.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is not the key of a sender")]
pub(crate) struct SenderKeyError(String);

impl From<&StoredMessage> for SenderKey {
    fn from(message: &StoredMessage) -> Self { Self::from(&message.from) }
}

impl From<&Sender> for SenderKey {
    fn from(sender: &Sender) -> Self {
        match &sender.identity {
            SenderIdentity::Staff { staff_id, .. } => Self::Staff(staff_id.clone()),
            SenderIdentity::Session { native_id } => Self::Conversation(native_id.clone()),
            SenderIdentity::Unavailable { .. } => Self::Name(Checksum::of(&sender.name)),
        }
    }
}

impl TryFrom<&str> for SenderKey {
    type Error = SenderKeyError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        let staff = text.strip_prefix(STAFF_KEY_PREFIX);
        let name = text.strip_prefix(NAME_KEY_PREFIX);
        let key = match (staff, name) {
            (Some(id), _) => StaffId::try_from(id).map(Self::Staff),
            (None, Some(checksum)) => Checksum::try_from(checksum).map(Self::Name),
            (None, None) => NativeId::try_from(text).map(Self::Conversation),
        };
        key.map_err(|_| SenderKeyError(text.to_owned()))
    }
}

impl Display for SenderKey {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Staff(id) => write!(formatter, "{STAFF_KEY_PREFIX}{id}"),
            Self::Conversation(native_id) => native_id.fmt(formatter),
            Self::Name(checksum) => write!(formatter, "{NAME_KEY_PREFIX}{checksum}"),
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::SenderKey;

    #[test]
    fn each_kind_keeps_its_text() {
        let name = "name:sha256:df6b07176a9b17cc4c9afc257bd404732e7d09b76436c7890f7b7be14e579794";
        for text in ["staff:sffffffffff0", "session:b", "codex:a-1", name] {
            assert_eq!(SenderKey::try_from(text).unwrap().to_string(), text);
        }
        for text in ["", "builder", "staff:a", "name:builder", "name:sha256:0a"] {
            assert!(SenderKey::try_from(text).is_err(), "{text}");
        }
    }
}
