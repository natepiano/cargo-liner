//! Read the selection inputs supplied by the production adapter.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use serde::Deserialize;

use super::QueueError;
use crate::rule_snapshot::Family;

#[derive(Deserialize)]
pub(super) struct QueueState {
    schema:                         u32,
    pub(super) unit:                Unit,
    pub(super) branch_point:        String,
    pub(super) families:            Vec<Family>,
    pub(super) family_pilot_scopes: HashMap<Family, PilotScope>,
    pub(super) first_files:         HashSet<String>,
    pub(super) board:               Board,
    pub(super) unit_file_holders:   HashMap<String, HashSet<String>>,
}

#[derive(Deserialize)]
pub(super) struct Unit {
    pub(super) staff_id: String,
    pub(super) branch:   String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum PilotScope {
    AllCrates,
    Crates { crates: HashSet<String> },
}

impl PilotScope {
    pub(super) fn includes(&self, member: &str) -> bool {
        match self {
            Self::AllCrates => true,
            Self::Crates { crates } => crates.contains(member),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Board {
    Available { reservations: Vec<Reservation> },
    Unavailable { reason: String },
}

#[derive(Deserialize)]
pub(super) struct Reservation {
    pub(super) scopes:               Vec<String>,
    pub(super) edit_blocking_status: EditBlockingStatus,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum EditBlockingStatus {
    Blocking,
    Clear,
}

impl QueueState {
    pub(super) fn read(path: &Path, unit: &str) -> Result<Self, QueueError> {
        let file = File::open(path).map_err(QueueError::OpenState)?;
        let state: Self =
            serde_json::from_reader(BufReader::new(file)).map_err(QueueError::DecodeState)?;
        if state.schema != super::SCHEMA {
            return Err(QueueError::StateSchema(state.schema));
        }
        if state.unit.staff_id != unit {
            return Err(QueueError::WrongUnit(state.unit.staff_id, unit.to_owned()));
        }
        Ok(state)
    }

    pub(super) fn in_pilot_scope(&self, member: &str) -> bool {
        self.families
            .first()
            .and_then(|family| self.family_pilot_scopes.get(family))
            .is_none_or(|scope| scope.includes(member))
    }
}
