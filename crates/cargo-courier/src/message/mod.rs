//! The record of one stored message and the facts that decide its delivery.

mod constants;
mod key;
pub(crate) mod notice;
#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod notice_tests;
mod timestamp;
mod urgency;

use constants::STARTED_BY;
pub(crate) use key::MessageKey;
use serde::Deserialize;
use serde::Serialize;
pub(crate) use timestamp::Timestamp;
pub(crate) use urgency::priority;

use crate::constants::PROGRAM;
use crate::identity::MessageId;
use crate::identity::NativeId;
use crate::identity::Priority;
use crate::identity::StaffId;

pub(crate) fn priority_prefix_bytes() -> u64 {
    constants::DIRECTOR_URGENT_PREFIXES
        .iter()
        .map(|word| word.len() as u64)
        .max()
        .unwrap_or_default()
}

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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "key::read_key"
    )]
    pub(crate) key:       Option<MessageKey>,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SenderKind<'a> {
    Agent,
    Program(&'a str),
}

impl Sender {
    pub(crate) fn started_by(program: &str, caller: Self) -> Self {
        let identity = match caller.identity {
            SenderIdentity::Staff { native_id, .. } | SenderIdentity::Session { native_id } => {
                SenderIdentity::Session { native_id }
            },
            unavailable @ SenderIdentity::Unavailable { .. } => unavailable,
        };
        Self {
            name: format!("{program}{STARTED_BY}{}", caller.name),
            identity,
        }
    }

    pub(crate) const fn program(name: String) -> Self {
        Self {
            name,
            identity: SenderIdentity::Unavailable {
                reason: UnavailableReason::ServiceNotice,
            },
        }
    }

    pub(crate) fn delivery_service() -> Self {
        Self::started_by(PROGRAM, Self::program("an unknown caller".to_owned()))
    }

    pub(crate) fn failure_notice(mut self, to: &str) -> Self {
        let end = self.name.find(STARTED_BY).unwrap_or(self.name.len());
        let recipient = if to.chars().count() <= 200
            && !to.contains(char::is_control)
            && !to.contains(STARTED_BY)
        {
            format!(" for {to}")
        } else {
            // The colon keeps a literal address distinct from a shortened address.
            let prefix: String = to
                .chars()
                .take(32)
                .take_while(|ch| !ch.is_control() && *ch != ',')
                .collect();
            let hash = key::fnv1a(to.bytes());
            format!(" for: {prefix}…{hash:016x}")
        };
        self.name.insert_str(end, &recipient);
        Self::started_by(PROGRAM, self)
    }

    // Exclude the starting agent from the owner of a failure notice key.
    pub(crate) fn key_owner(&self) -> SenderKind<'_> {
        match self.kind() {
            SenderKind::Program(PROGRAM) => {
                let owner = self
                    .name
                    .match_indices(STARTED_BY)
                    .nth(1)
                    .map_or(self.name.as_str(), |(end, _)| &self.name[..end]);
                SenderKind::Program(owner)
            },
            kind => kind,
        }
    }

    pub(crate) fn kind(&self) -> SenderKind<'_> {
        match self.identity {
            SenderIdentity::Staff { .. } => SenderKind::Agent,
            SenderIdentity::Session { .. } => self
                .name
                .split_once(STARTED_BY)
                .map_or(SenderKind::Agent, |(name, _)| SenderKind::Program(name)),
            SenderIdentity::Unavailable { .. } => SenderKind::Program(
                self.name
                    .split_once(STARTED_BY)
                    .map_or(&self.name, |(name, _)| name),
            ),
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
    /// A program wrote the message without a known conversation.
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
    use super::SenderKind;
    use super::StoredMessage;
    use super::Timestamp;
    use crate::identity::MessageId;
    use crate::identity::NativeId;
    use crate::identity::Priority;
    use crate::identity::StaffId;

    fn stored(message_id: MessageId, from: Sender) -> StoredMessage {
        StoredMessage {
            id: message_id,
            key: None,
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
    fn program_names_preserve_the_caller_and_identify_the_outer_program() {
        let staff = Sender {
            name:     "builder".to_owned(),
            identity: SenderIdentity::Staff {
                staff_id:  StaffId::try_from("sffffffffff0").unwrap(),
                native_id: NativeId::try_from("codex:a-1").unwrap(),
            },
        };
        let session = Sender::from(NativeId::try_from("session:b").unwrap());
        assert_eq!(staff.kind(), SenderKind::Agent);
        assert_eq!(session.kind(), SenderKind::Agent);
        let alone = Sender::program("check".to_owned());
        assert_eq!(alone.kind(), SenderKind::Program("check"));
        let started = Sender::started_by("check", staff);
        assert_eq!(started.name, "check, started by builder");
        assert_eq!(started.kind(), SenderKind::Program("check"));
        for caller in [alone, started] {
            let notice = Sender::started_by("service", caller);
            assert_eq!(notice.kind(), SenderKind::Program("service"));
        }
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
