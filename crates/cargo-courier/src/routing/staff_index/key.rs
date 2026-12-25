//! The texts that find staff rows.

use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;

use crate::address::Address;
use crate::identity::NativeId;
use crate::routing::staff_row::StaffRow;

/// One text that finds staff rows. The order of the kinds is the order in a block.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "key", rename_all = "snake_case")]
pub(in crate::routing) enum IndexKey {
    /// A current or former name in lower case.
    Name(String),
    Id(String),
    /// The ID of the current conversation without its family.
    Session(String),
    Duty(String),
}

impl From<&Address> for IndexKey {
    fn from(address: &Address) -> Self {
        match address {
            Address::Name(name) => Self::Name(name.to_lowercase()),
            Address::Staff(staff_id) => Self::Id(staff_id.to_string()),
            Address::Conversation(native_id) => Self::from(native_id),
        }
    }
}

impl From<&NativeId> for IndexKey {
    fn from(native_id: &NativeId) -> Self {
        let (NativeId::Claude(id) | NativeId::Codex(id)) = native_id;
        Self::Session(id.clone())
    }
}

impl IndexKey {
    /// Each key of one row, one time.
    pub(super) fn of_row(row: &StaffRow) -> impl Iterator<Item = Self> {
        let names = row.former_names.iter().chain([&row.name]);
        let session = (!row.current_session.is_empty()).then_some(&row.current_session);
        let mut keys: Vec<_> = names
            .map(|name| Self::Name(name.to_lowercase()))
            .chain([Self::Id(row.id.to_string())])
            .chain(session.cloned().map(Self::Session))
            .chain(row.duties.iter().cloned().map(Self::Duty))
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys.into_iter()
    }

    pub(super) fn finds(&self, row: &StaffRow) -> bool { Self::of_row(row).any(|key| key == *self) }

    /// The place of the block of this key in an index of `blocks` blocks.
    pub(super) fn block(&self, blocks: usize) -> usize {
        let (Self::Name(text) | Self::Id(text) | Self::Session(text) | Self::Duty(text)) = self;
        usize::from(Sha256::digest(text)[0]) % blocks
    }
}
