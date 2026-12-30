//! A program chooses a key to identify repeated deliveries.

use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct MessageKey(String);

impl TryFrom<String> for MessageKey {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        if !(1..=256).contains(&text.chars().count()) || text.contains(char::is_control) {
            return Err("a key needs 1 to 256 characters without control characters");
        }
        Ok(Self(text))
    }
}

impl MessageKey {
    pub(crate) fn mark(&self, program: &str) -> u64 {
        // The file name requires the same FNV-1a value on every machine.
        fnv1a(program.bytes().chain([0]).chain(self.0.bytes()))
    }
}

pub(super) fn fnv1a(bytes: impl Iterator<Item = u8>) -> u64 {
    bytes.fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

// Only an absent field permits a message without a key.
pub(super) fn read_key<'de, D: Deserializer<'de>>(
    reader: D,
) -> Result<Option<MessageKey>, D::Error> {
    MessageKey::deserialize(reader).map(Some)
}

#[cfg(test)]
mod tests {
    use super::MessageKey;

    #[test]
    fn stored_keys_use_the_same_character_limits_as_send() {
        for invalid in [String::new(), "é".repeat(257), "a\nb".to_owned()] {
            assert!(serde_json::from_value::<MessageKey>(invalid.into()).is_err());
        }
        assert!(serde_json::from_value::<MessageKey>("é".repeat(256).into()).is_ok());
    }
}
