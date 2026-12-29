//! The record of one stored message and the facts that decide its delivery.

mod constants;
pub(crate) mod notice;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod notice_tests;
mod timestamp;
mod urgency;

use serde::Deserialize;
use serde::Serialize;
pub(crate) use timestamp::Timestamp;
pub(crate) use urgency::priority;

use crate::constants::PROGRAM;
use crate::identity::MessageId;
use crate::identity::NativeId;
use crate::identity::Priority;
use crate::identity::StaffId;

/// One message for one recipient, as the mailbox keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredMessage {
    pub(crate) id:        MessageId,
    pub(crate) from:      Sender,
    /// The recipient address as the sender wrote it.
    pub(crate) to:        String,
    pub(crate) recipient: StaffId,
    pub(crate) sent_at:   Timestamp,
    pub(crate) priority:  Priority,
    pub(crate) body:      String,
}

/// The original sender. A program that delivers the message is never the sender.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sender {
    pub(crate) name:     String,
    pub(crate) identity: SenderIdentity,
}

impl From<NativeId> for Sender {
    fn from(native_id: NativeId) -> Self {
        Self {
            name:     native_id.to_string(),
            identity: SenderIdentity::Session { native_id },
        }
    }
}

impl Sender {
    fn service_name(caller: &str) -> String { format!("{PROGRAM}, started by {caller}") }

    pub(crate) fn notice(agent: Self) -> Self {
        let identity = match agent.identity {
            SenderIdentity::Staff { native_id, .. } | SenderIdentity::Session { native_id } => {
                SenderIdentity::Session { native_id }
            },
            SenderIdentity::Unavailable { .. } => return Self::delivery_service(),
        };
        Self {
            name: Self::service_name(&agent.name),
            identity,
        }
    }

    pub(crate) fn delivery_service() -> Self {
        Self {
            name:     Self::service_name("an unknown caller"),
            identity: SenderIdentity::Unavailable {
                reason: UnavailableReason::ServiceNotice,
            },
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
    /// This program wrote the message as a notice.
    ServiceNotice,
}

/// The role that selects the prefix of urgent mail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecipientRole {
    Director,
    Other,
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use serde_json::Value;
    use serde_json::json;

    use super::Sender;
    use super::SenderIdentity;
    use super::StoredMessage;
    use super::Timestamp;
    use crate::identity::MessageId;
    use crate::identity::NativeId;
    use crate::identity::Priority;
    use crate::identity::StaffId;

    fn stored(message_id: MessageId, from: Sender) -> StoredMessage {
        StoredMessage {
            id: message_id,
            from,
            to: "director".to_owned(),
            recipient: StaffId::try_from("s0a1b2c3d4e5").unwrap(),
            sent_at: Timestamp::try_from("2026-02-28T23:59:59.000001Z").unwrap(),
            priority: Priority::Routine,
            body: "First line.\nSecond \"line\".".to_owned(),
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
            "to": "director",
            "recipient": "s0a1b2c3d4e5",
            "sent_at": "2026-02-28T23:59:59.000001Z",
            "priority": "routine",
            "body": "First line.\nSecond \"line\".",
        })
    }

    #[test]
    fn a_stored_message_has_a_fixed_form() {
        let message_id = MessageId::new();
        let message = stored(
            message_id,
            Sender {
                name:     "builder".to_owned(),
                identity: SenderIdentity::Staff {
                    staff_id:  StaffId::try_from("sffffffffff0").unwrap(),
                    native_id: NativeId::try_from("codex:a-1").unwrap(),
                },
            },
        );
        assert_eq!(serde_json::to_value(&message).unwrap(), record(message_id));
        assert_eq!(
            serde_json::from_value::<StoredMessage>(record(message_id)).unwrap(),
            message
        );
    }

    #[test]
    fn an_unknown_field_at_any_level_is_an_error() {
        for pointer in ["", "/from", "/from/identity"] {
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
        for sender in [
            Sender {
                name:     "session:b".to_owned(),
                identity: SenderIdentity::Session {
                    native_id: NativeId::try_from("session:b").unwrap(),
                },
            },
            Sender::delivery_service(),
        ] {
            let message = stored(MessageId::new(), sender);
            let text = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<StoredMessage>(&text).unwrap(),
                message
            );
        }
    }
}
