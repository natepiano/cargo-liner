//! The record of one stored message and the facts that decide its delivery.

mod constants;
pub(crate) mod notice;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod notice_tests;
mod reply_address;
mod sender_key;
mod timestamp;
mod urgency;

use std::time::Duration;
use std::time::TryFromFloatSecsError;

pub(crate) use reply_address::ReplyAddress;
pub(crate) use sender_key::SenderKey;
use serde::Deserialize;
use serde::Serialize;
pub(crate) use timestamp::Timestamp;
pub(crate) use timestamp::TimestampError;
pub(crate) use urgency::UrgentFlag;
pub(crate) use urgency::priority;

use self::constants::SERVICE_NAME;
use crate::address::Address;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::MailboxId;
use crate::identity::MessageId;
use crate::identity::NativeId;
use crate::identity::Priority;
use crate::identity::StaffId;

/// One message for one recipient, as the mailbox keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredMessage {
    pub(crate) id:            MessageId,
    pub(crate) from:          Sender,
    /// Absent when no conversation of the sender is known.
    pub(crate) sender_family: Option<Family>,
    /// The recipient address as the sender wrote it.
    pub(crate) to:            String,
    pub(crate) address_type:  AddressType,
    pub(crate) recipient:     BoundRecipient,
    /// Absent when a reply cannot reach the sender.
    pub(crate) reply_route:   Option<ReplyRoute>,
    pub(crate) sent_at:       Timestamp,
    pub(crate) priority:      Priority,
    pub(crate) body:          String,
}

impl StoredMessage {
    /// The mailbox of the recipient.
    pub(crate) fn mailbox(&self) -> MailboxId {
        match &self.recipient {
            BoundRecipient::Staff { staff_id: id } | BoundRecipient::Role { holder: id, .. } => {
                MailboxId::Staff(id.clone())
            },
            BoundRecipient::Conversation { native_id } => {
                MailboxId::Conversation(native_id.clone())
            },
        }
    }
}

/// The original sender. A program that delivers the message is never the sender.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sender {
    pub(crate) name:     String,
    pub(crate) identity: SenderIdentity,
}

impl Sender {
    /// The sender of each notice of this program.
    pub(crate) fn delivery_service() -> Self {
        Self {
            name:     SERVICE_NAME.to_owned(),
            identity: SenderIdentity::Unavailable {
                reason: UnavailableReason::ServiceNotice,
            },
        }
    }

    /// Whether this program wrote the message as a notice.
    pub(crate) const fn is_delivery_service(&self) -> bool {
        matches!(
            self.identity,
            SenderIdentity::Unavailable {
                reason: UnavailableReason::ServiceNotice,
            }
        )
    }

    /// The agent family of the sender, or `None` when its conversation is not known.
    pub(crate) const fn family(&self) -> Option<Family> {
        match &self.identity {
            SenderIdentity::Staff { native_id, .. } | SenderIdentity::Session { native_id } => {
                Some(native_id.family())
            },
            SenderIdentity::Unavailable { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SenderIdentity {
    Staff {
        staff_id:  StaffId,
        native_id: NativeId,
    },
    Session {
        native_id: NativeId,
    },
    Unavailable {
        reason: UnavailableReason,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UnavailableReason {
    /// No agent conversation started the sender.
    NoSession,
    /// The variable that names the conversation of the sender has no valid ID.
    InvalidSession,
    /// The record that names the sender cannot be read.
    RecordUnreadable,
    /// This program wrote the message as a notice.
    ServiceNotice,
}

/// The form of the address that the sender wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AddressType {
    Name,
    Staff,
    Session,
    Codex,
}

impl From<&Address> for AddressType {
    fn from(address: &Address) -> Self {
        match address {
            Address::Name(_) => Self::Name,
            Address::Staff(_) => Self::Staff,
            Address::Conversation(NativeId::Claude(_)) => Self::Session,
            Address::Conversation(NativeId::Codex(_)) => Self::Codex,
        }
    }
}

/// The recipient that the address named when the message was accepted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum BoundRecipient {
    Staff { staff_id: StaffId },
    Conversation { native_id: NativeId },
    Role { role: String, holder: StaffId },
}

/// Where a reply goes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplyRoute {
    pub(crate) address: ReplyAddress,
    /// The machine of the sender.
    pub(crate) machine: MachineName,
}

/// The role that selects the prefix of urgent mail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RecipientRole {
    Director,
    Other,
}

/// How long routine mail waits after the last user prompt of the recipient.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "minutes", rename_all = "snake_case")]
pub(crate) enum QuietPeriod {
    /// Each message goes at once, alone.
    None,
    Minutes(f64),
}

impl QuietPeriod {
    /// The time of `Self::Minutes`. A number that is below zero or too large is an error.
    pub(crate) fn time(minutes: f64) -> Result<Duration, TryFromFloatSecsError> {
        Duration::try_from_secs_f64(minutes * 60.0)
    }
}

impl From<QuietPeriod> for Duration {
    fn from(quiet: QuietPeriod) -> Self {
        match quiet {
            QuietPeriod::None => Self::ZERO,
            // A period that is too long for a `Duration` is never no period.
            QuietPeriod::Minutes(minutes) => QuietPeriod::time(minutes)
                .unwrap_or(if minutes > 0.0 { Self::MAX } else { Self::ZERO }),
        }
    }
}

/// The hold of the staff row at the time of the read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Hold {
    Active,
    Paused,
    Exited,
}

/// Whether the repeat rule can hold the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Protection {
    Normal,
    /// A person wrote the message, or it is a notice of this program. The repeat rule never holds
    /// it.
    Protected,
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::time::Duration;

    use serde_json::Value;
    use serde_json::json;

    use super::AddressType;
    use super::BoundRecipient;
    use super::Hold;
    use super::Protection;
    use super::QuietPeriod;
    use super::ReplyAddress;
    use super::ReplyRoute;
    use super::Sender;
    use super::SenderIdentity;
    use super::SenderKey;
    use super::StoredMessage;
    use super::Timestamp;
    use super::UnavailableReason;
    use crate::identity::Family;
    use crate::identity::MachineName;
    use crate::identity::MessageId;
    use crate::identity::NativeId;
    use crate::identity::Priority;
    use crate::identity::StaffId;

    fn stored(message_id: MessageId, identity: SenderIdentity) -> StoredMessage {
        StoredMessage {
            id:            message_id,
            from:          Sender {
                name: "builder".to_owned(),
                identity,
            },
            sender_family: Some(Family::Codex),
            to:            "director".to_owned(),
            address_type:  AddressType::Name,
            recipient:     BoundRecipient::Role {
                role:   "director".to_owned(),
                holder: StaffId::try_from("s0a1b2c3d4e5").unwrap(),
            },
            reply_route:   Some(ReplyRoute {
                address: ReplyAddress::try_from("staff:sffffffffff0").unwrap(),
                machine: MachineName::try_from("laptop").unwrap(),
            }),
            sent_at:       Timestamp::try_from("2026-02-28T23:59:59.000001Z").unwrap(),
            priority:      Priority::Routine,
            body:          "First line.\nSecond \"line\".".to_owned(),
        }
    }

    fn record(message_id: MessageId) -> Value {
        json!({
            "id": message_id,
            "from": {
                "name": "builder",
                "identity": {
                    "kind": "staff", "staff_id": "sffffffffff0", "native_id": "codex:a-1",
                },
            },
            "sender_family": "codex",
            "to": "director",
            "address_type": "name",
            "recipient": { "kind": "role", "role": "director", "holder": "s0a1b2c3d4e5" },
            "reply_route": { "address": "staff:sffffffffff0", "machine": "laptop" },
            "sent_at": "2026-02-28T23:59:59.000001Z",
            "priority": "routine",
            "body": "First line.\nSecond \"line\".",
        })
    }

    #[test]
    fn a_message_names_the_mailbox_and_the_key_of_its_sender() {
        let staff = SenderIdentity::Staff {
            staff_id:  StaffId::try_from("sffffffffff0").unwrap(),
            native_id: NativeId::try_from("codex:a-1").unwrap(),
        };
        let session = SenderIdentity::Session {
            native_id: NativeId::try_from("session:b").unwrap(),
        };
        let unavailable = SenderIdentity::Unavailable {
            reason: UnavailableReason::NoSession,
        };
        for (identity, key) in [
            (staff.clone(), "staff:sffffffffff0"),
            (session, "session:b"),
            (
                unavailable,
                "name:sha256:df6b07176a9b17cc4c9afc257bd404732e7d09b76436c7890f7b7be14e579794",
            ),
        ] {
            let message = stored(MessageId::new(), identity);
            assert_eq!(SenderKey::from(&message).to_string(), key);
        }

        let mut message = stored(MessageId::new(), staff);
        assert_eq!(message.mailbox().to_string(), "staff-s0a1b2c3d4e5");
        message.recipient = BoundRecipient::Staff {
            staff_id: StaffId::try_from("sffffffffff0").unwrap(),
        };
        assert_eq!(message.mailbox().to_string(), "staff-sffffffffff0");
        message.recipient = BoundRecipient::Conversation {
            native_id: NativeId::try_from("codex:a-1").unwrap(),
        };
        assert_eq!(message.mailbox().to_string(), "codex-a-1");
    }

    #[test]
    fn a_stored_message_has_a_fixed_form() {
        let message_id = MessageId::new();
        let message = stored(
            message_id,
            SenderIdentity::Staff {
                staff_id:  StaffId::try_from("sffffffffff0").unwrap(),
                native_id: NativeId::try_from("codex:a-1").unwrap(),
            },
        );
        assert_eq!(serde_json::to_value(&message).unwrap(), record(message_id));
        assert_eq!(
            serde_json::from_value::<StoredMessage>(record(message_id)).unwrap(),
            message
        );
    }

    #[test]
    fn a_quiet_period_that_is_too_long_is_the_longest_one() {
        for (minutes, time) in [
            (0.5, Duration::from_secs(30)),
            (1e300, Duration::MAX),
            (-1.0, Duration::ZERO),
        ] {
            assert_eq!(Duration::from(QuietPeriod::Minutes(minutes)), time);
        }
    }

    #[test]
    fn an_unknown_field_at_any_level_is_an_error() {
        for pointer in ["", "/from", "/from/identity", "/recipient", "/reply_route"] {
            let mut record = record(MessageId::new());
            let object = record
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap();
            object.insert("extra".to_owned(), json!(1));
            assert!(
                serde_json::from_value::<StoredMessage>(record).is_err(),
                "{pointer}"
            );
        }
    }

    #[test]
    fn each_kind_survives_a_round_trip() {
        for identity in [
            SenderIdentity::Session {
                native_id: NativeId::try_from("session:b").unwrap(),
            },
            SenderIdentity::Unavailable {
                reason: UnavailableReason::NoSession,
            },
            SenderIdentity::Unavailable {
                reason: UnavailableReason::RecordUnreadable,
            },
        ] {
            let message = stored(MessageId::new(), identity);
            let text = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<StoredMessage>(&text).unwrap(),
                message
            );
        }
        for (quiet_period, json) in [
            (QuietPeriod::None, json!({ "kind": "none" })),
            (
                QuietPeriod::Minutes(0.5),
                json!({ "kind": "minutes", "minutes": 0.5 }),
            ),
        ] {
            assert_eq!(serde_json::to_value(quiet_period).unwrap(), json);
            assert_eq!(
                serde_json::from_value::<QuietPeriod>(json).unwrap(),
                quiet_period
            );
        }
        assert_eq!(
            serde_json::to_value([Hold::Active, Hold::Paused, Hold::Exited]).unwrap(),
            json!(["active", "paused", "exited"])
        );
        assert_eq!(
            serde_json::to_value([Protection::Normal, Protection::Protected]).unwrap(),
            json!(["normal", "protected"])
        );
    }
}
