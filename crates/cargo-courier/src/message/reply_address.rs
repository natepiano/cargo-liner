//! The address of a reply.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use crate::constants::STAFF_PREFIX;
use crate::identity::IdentityError;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::identity::serde_through_text;

serde_through_text!(ReplyAddress);

/// An address that names one sender. A name is no reply address, because two agents can have it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReplyAddress {
    /// The address is valid on each machine.
    Staff(StaffId),
    /// The address is valid only on the machine of the conversation.
    Conversation(NativeId),
}

impl TryFrom<&str> for ReplyAddress {
    type Error = IdentityError;

    fn try_from(text: &str) -> Result<Self, Self::Error> {
        text.strip_prefix(STAFF_PREFIX).map_or_else(
            || NativeId::try_from(text).map(Self::Conversation),
            |id| StaffId::try_from(id).map(Self::Staff),
        )
    }
}

impl Display for ReplyAddress {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Staff(staff_id) => write!(formatter, "{STAFF_PREFIX}{staff_id}"),
            Self::Conversation(native_id) => native_id.fmt(formatter),
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::ReplyAddress;

    #[test]
    fn only_an_address_of_one_sender_is_a_reply_address() {
        for text in ["staff:sffffffffff0", "session:b", "codex:a-1"] {
            let json = serde_json::to_string(text).unwrap();
            let address: ReplyAddress = serde_json::from_str(&json).unwrap();
            assert_eq!(serde_json::to_string(&address).unwrap(), json);
        }
        for text in ["", "builder", "staff:builder", "session:", "user"] {
            assert!(ReplyAddress::try_from(text).is_err(), "{text}");
        }
    }
}
