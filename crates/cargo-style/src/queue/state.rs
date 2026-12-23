//! Read the selection inputs supplied by the production adapter.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;

use super::constants::SCHEMA;
use super::proposals::ProposalSource;
use super::request::QueueError;
use crate::outside_reads;
use crate::rule_snapshot::Family;

#[derive(Deserialize)]
pub(crate) struct QueueState {
    schema:                         u32,
    pub(crate) unit:                Unit,
    pub(crate) branch_point:        String,
    pub(crate) families:            Vec<Family>,
    pub(crate) family_pilot_scopes: HashMap<Family, PilotScope>,
    pub(super) first_files:         HashSet<String>,
    pub(crate) board:               Board,
    pub(super) unit_file_holders:   HashMap<String, HashSet<String>>,
    #[serde(default)]
    pub(crate) proposals:           ProposalSource,
}

#[derive(Deserialize)]
pub(crate) struct Unit {
    pub(crate) staff_id: String,
    pub(crate) branch:   String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum PilotScope {
    AllCrates,
    Crates { crates: HashSet<String> },
}

impl PilotScope {
    pub(crate) fn includes(&self, member: &str) -> bool {
        match self {
            Self::AllCrates => true,
            Self::Crates { crates } => crates.contains(member),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum Board {
    Available { reservations: Vec<Reservation> },
    Unavailable { reason: String },
}

#[derive(Deserialize)]
pub(crate) struct Reservation {
    pub(super) scopes:               Vec<String>,
    pub(super) edit_blocking_status: EditBlockingStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EditBlockingStatus {
    Blocking,
    Clear,
}

impl QueueState {
    pub(super) fn read(path: &Path, unit: &str) -> Result<Self, QueueError> {
        let state: Self = read_state(path)?;
        state.check_unit(unit)?;
        Ok(state)
    }

    pub(crate) fn check_unit(&self, unit: &str) -> Result<(), QueueError> {
        if self.schema != SCHEMA {
            return Err(QueueError::StateSchema(self.schema));
        }
        if self.unit.staff_id != unit {
            return Err(QueueError::WrongUnit(
                self.unit.staff_id.clone(),
                unit.to_owned(),
            ));
        }
        Ok(())
    }

    pub(crate) fn in_pilot_scope(&self, member: &str) -> bool {
        self.families
            .first()
            .and_then(|family| self.family_pilot_scopes.get(family))
            .is_none_or(|scope| scope.includes(member))
    }
}

pub(crate) fn read_state<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, QueueError> {
    let bytes = outside_reads::read(path).map_err(QueueError::OpenState)?;
    serde_json::from_slice(&bytes).map_err(QueueError::DecodeState)
}
