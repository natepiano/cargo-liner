//! The incursions that one hook reader was told.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde::Serialize;

use crate::ids::ReservationId;
use crate::ledger::ForeignReservationIdSet;
use crate::ledger::IncursionIncidentId;
use crate::ledger::IncursionPathSet;
use crate::presentation;

/// The facts of one incursion line. A new path or a new holder is a new fact, but a commit is not.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ToldIncursion {
    pub(crate) reservation_id: ReservationId,
    pub(crate) incident_id:    IncursionIncidentId,
    pub(crate) paths:          IncursionPathSet,
    pub(crate) holders:        ForeignReservationIdSet,
}

impl ToldIncursion {
    /// The line that states this incursion with `context` after the incident id.
    pub(crate) fn line(&self, context: &str) -> String {
        presentation::outstanding_incursion_block(
            &self.reservation_id.to_string(),
            &self
                .paths
                .as_slice()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            &self
                .holders
                .as_slice()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            &self.incident_id.to_string(),
            context,
        )
    }
}

/// Each [`ToldIncursion`] of a reader, by the line that states it.
///
/// The comparison reads these facts and not the line, because a file name can contain any text of
/// the line.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct ToldIncursions(BTreeMap<String, ToldIncursion>);

impl ToldIncursions {
    /// The line that stated the same facts before.
    pub(crate) fn line_of(&self, incursion: &ToldIncursion) -> Option<&str> {
        self.0
            .iter()
            .find(|(_, told)| *told == incursion)
            .map(|(line, _)| line.as_str())
    }

    /// Whether a line stated this incident, also with other paths or holders.
    pub(crate) fn names_incident(&self, incident_id: IncursionIncidentId) -> bool {
        self.0.values().any(|told| told.incident_id == incident_id)
    }

    /// Record that `line` states `incursion`.
    pub(crate) fn insert(&mut self, line: String, incursion: ToldIncursion) {
        self.0.insert(line, incursion);
    }

    /// Add the incursions of `other` that one of `lines` states, and forget the others.
    pub(crate) fn update(&mut self, other: &Self, lines: &BTreeSet<String>) {
        self.0.extend(other.0.clone());
        self.retain_lines(lines);
    }

    /// Forget each incursion that none of `lines` states.
    pub(crate) fn retain_lines(&mut self, lines: &BTreeSet<String>) {
        self.0.retain(|line, _| lines.contains(line));
    }
}
