//! One row of the staff record.

use std::num::NonZeroU64;
use std::path::Path;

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
use crate::identity::Family;
use crate::identity::MachineName;
use crate::identity::NativeId;
use crate::identity::StaffId;
use crate::message::Hold;
use crate::message::QuietPeriod;
use crate::message::RecipientRole;

/// One staff member, with the fields of the staff record that the crate uses.
#[derive(Debug, Deserialize)]
pub(super) struct StaffRow {
    pub(super) id:              StaffId,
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
    /// The configuration folder of the account.
    home:                       Option<String>,
    launch_folder:              Option<Place>,
    worktree:                   Option<Place>,
    doc:                        Option<Place>,
    paused:                     Option<IgnoredAny>,
    exited:                     Option<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct Place {
    machine: Option<MachineName>,
}

impl StaffRow {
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
            .find_map(|place| place.as_ref()?.machine.as_ref())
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
