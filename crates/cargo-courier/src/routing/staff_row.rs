//! One row of the staff record.

use std::num::NonZeroU64;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use super::constants::CLAUDE_FOLDER;
use super::constants::CODEX_FOLDER;
use super::constants::DIRECTOR_KINDS;
use super::constants::PRODUCER;
use super::constants::TEST_KIND_PREFIX;
use super::error::RoutingError;
use crate::config::MachineSettings;
use crate::config::QuietSettings;
use crate::constants::STAFF_PREFIX;
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::RecipientRole;

/// A folder of a staff member. The first one that names a machine gives the machine of the member.
#[derive(Debug, Deserialize)]
struct MemberFolder {
    machine: Option<MachineName>,
}

/// An absent field leaves delivery with the old mailbox.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(try_from = "String")]
pub(super) enum StaffMailbox {
    Courier,
    #[default]
    Old,
}

impl TryFrom<String> for StaffMailbox {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "cargo-courier" => Ok(Self::Courier),
            _ => Err("mailbox must be cargo-courier"),
        }
    }
}

/// One staff member, with the fields of the staff record that the crate uses.
#[derive(Debug, Deserialize)]
pub(super) struct StaffRow {
    pub(super) id:              StaffId,
    #[serde(default)]
    pub(super) mailbox:         StaffMailbox,
    /// The staff record adds kinds, so each text is valid.
    pub(super) kind:            String,
    pub(super) name:            String,
    #[serde(default)]
    pub(super) former_names:    Vec<String>,
    /// The ID of the conversation without its family. The text is empty before the first one.
    #[serde(default)]
    pub(super) current_session: String,
    #[serde(default)]
    pub(super) duties:          Vec<String>,
    /// The number that grows with each change of the conversation, the account, the machine or
    /// the end of a duty holder. Only `delivery_generation` checks the value, because an
    /// ordinary recipient does not need one.
    #[serde(default)]
    delivery_generation:        Value,
    family:                     Option<Family>,
    home:                       Option<String>,
    launch_folder:              Option<MemberFolder>,
    worktree:                   Option<MemberFolder>,
    doc:                        Option<MemberFolder>,
    paused:                     Option<IgnoredAny>,
    exited:                     Option<IgnoredAny>,
}

impl StaffRow {
    /// The one row of `rows`. More than one row makes `key` ambiguous.
    pub(super) fn only(key: &str, mut rows: Vec<Self>) -> Result<Option<Self>, RoutingError> {
        if rows.len() > 1 {
            return Err(RoutingError::Ambiguous {
                key:        key.to_owned(),
                candidates: rows
                    .iter()
                    .map(|row| format!("{STAFF_PREFIX}{} ({})", row.id, row.kind))
                    .collect(),
            });
        }
        Ok(rows.pop())
    }

    /// The one staff member of `rows` whose current conversation is `native_id`.
    ///
    /// The index finds a conversation without its family, so a row of the other family can be the
    /// row of another conversation. A row that names no family is the member.
    pub(super) fn member(
        native_id: &NativeId,
        rows: Vec<Self>,
    ) -> Result<Option<Self>, RoutingError> {
        let mut members = Vec::new();
        for row in rows {
            let is_member = match row.native_id() {
                Ok(id) => id.as_ref() == Some(native_id),
                Err(RoutingError::NoFamily(_)) => true,
                Err(error) => return Err(error),
            };
            if is_member {
                members.push(row);
            }
        }
        Self::only(&native_id.to_string(), members)
    }

    pub(super) fn family(&self) -> Result<Family, RoutingError> {
        let folder = || Path::new(self.home.as_deref()?).file_name()?.to_str();
        self.family
            .or_else(|| match folder()? {
                name if name.starts_with(CLAUDE_FOLDER) => Some(Family::Claude),
                name if name.starts_with(CODEX_FOLDER) => Some(Family::Codex),
                _ => None,
            })
            .ok_or_else(|| RoutingError::NoFamily(self.id.clone()))
    }

    /// The configuration folder of the account.
    pub(super) fn account_home(&self) -> Result<PathBuf, RoutingError> {
        self.home
            .as_deref()
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .ok_or_else(|| RoutingError::NoAccountHome(self.id.clone()))
    }

    pub(super) fn native_id(&self) -> Result<Option<NativeId>, RoutingError> {
        if self.current_session.is_empty() {
            return Ok(None);
        }
        Ok(Some(NativeId::new(self.family()?, &self.current_session)?))
    }

    pub(super) fn delivery_generation(&self) -> Result<NonZeroU64, RoutingError> {
        self.delivery_generation
            .as_u64()
            .and_then(NonZeroU64::new)
            .ok_or_else(|| RoutingError::NoGeneration(self.id.clone()))
    }

    pub(super) fn machine(&self, machines: &MachineSettings) -> Result<MachineName, RoutingError> {
        [&self.launch_folder, &self.worktree, &self.doc]
            .into_iter()
            .find_map(|folder| folder.as_ref()?.machine.as_ref())
            .and_then(|name| machines.named(name))
            .cloned()
            .ok_or_else(|| RoutingError::NoMachine(self.id.clone()))
    }

    pub(super) const fn hold(&self) -> Hold {
        if self.exited.is_some() {
            Hold::Exited
        } else if self.paused.is_some() {
            Hold::Paused
        } else {
            Hold::Active
        }
    }

    pub(super) fn role(&self) -> RecipientRole {
        if DIRECTOR_KINDS.contains(&self.base_kind()) {
            RecipientRole::Director
        } else {
            RecipientRole::Other
        }
    }

    pub(super) fn quiet_period(&self, quiet: &QuietSettings) -> QuietPeriod {
        match self.role() {
            RecipientRole::Director if self.base_kind() == PRODUCER => {
                QuietPeriod::Minutes(quiet.producer_minutes)
            },
            RecipientRole::Director => QuietPeriod::Minutes(quiet.session_minutes),
            RecipientRole::Other => QuietPeriod::None,
        }
    }

    /// The kind of a member of a test production is the usual kind after a prefix.
    pub(super) fn base_kind(&self) -> &str {
        self.kind
            .strip_prefix(TEST_KIND_PREFIX)
            .unwrap_or(&self.kind)
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::RoutingError;
    use super::StaffRow;
    use crate::routing::fixture;

    #[test]
    fn the_mailbox_field_refuses_an_object_and_an_unknown_service() {
        for value in [
            json!({"cargo-courier": null}),
            json!("unknown"),
            json!(null),
        ] {
            let mut row = fixture::row(&json!({}));
            row["mailbox"] = value;
            assert!(serde_json::from_value::<StaffRow>(row).is_err());
        }
    }

    #[test]
    fn only_a_row_with_a_folder_gives_the_home_of_the_account() {
        let home = |changes| fixture::staff_rows(&[fixture::row(&changes)])[0].account_home();
        assert_eq!(home(json!({ "home": "/a" })).unwrap(), Path::new("/a"));
        for value in [json!(null), json!("")] {
            assert!(matches!(
                home(json!({ "home": value })),
                Err(RoutingError::NoAccountHome(_))
            ));
        }
    }
}
