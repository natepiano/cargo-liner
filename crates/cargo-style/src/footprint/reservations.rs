//! Read the saved edit footprint of other units' open tickets.

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Error as JsonError;

use super::paths;
use super::paths::OpenTicketReservations;
use crate::facts;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::NamingSearch;
use crate::finding_source::SearchFiles;
use crate::ledger_read;
use crate::ledger_read::LedgerReadFailure;

#[path = "reservation_plan.rs"]
mod reservation_plan;
pub(crate) use self::reservation_plan::ReservationRequest;

#[cfg(test)]
#[path = "reservations_tests.rs"]
mod tests;

/// The saved reservation with its paths, moves, names and roots in ledger order.
#[derive(Deserialize, Serialize)]
pub(crate) struct TicketReservation {
    #[serde(default)]
    base:       ReservationBase,
    paths:      Vec<ReservedPath>,
    #[serde(default)]
    moves:      Vec<ReservedMove>,
    #[serde(default)]
    names:      Vec<String>,
    #[serde(default)]
    attributes: PathAttributes,
    roots:      Vec<String>,
}

/// The commit used to plan the reservation, if recorded.
#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(from = "String")]
enum ReservationBase {
    Recorded(String),
    #[default]
    Unrecorded,
}

impl From<String> for ReservationBase {
    fn from(commit: String) -> Self {
        if commit.is_empty() {
            Self::Unrecorded
        } else {
            Self::Recorded(commit)
        }
    }
}

impl Serialize for ReservationBase {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Recorded(commit) => commit,
            Self::Unrecorded => "",
        })
    }
}

/// A path and its role in the reservation.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct ReservedPath(String, ReservationRole);

/// The source and destination of a move in the reservation.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct ReservedMove(String, String);

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(from = "bool")]
#[serde(into = "bool")]
enum PathAttributes {
    Scan,
    #[default]
    Skip,
}

impl From<bool> for PathAttributes {
    fn from(scan: bool) -> Self { if scan { Self::Scan } else { Self::Skip } }
}

impl From<PathAttributes> for bool {
    fn from(attributes: PathAttributes) -> Self { matches!(attributes, PathAttributes::Scan) }
}

// Python sorts paths by the serialized role when two entries share a path.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
enum ReservationRole {
    #[serde(rename = "checkpoint edit")]
    CheckpointEdit,
    #[serde(rename = "existing destination")]
    ExistingDestination,
    #[serde(rename = "new destination")]
    NewDestination,
    #[serde(rename = "recorded need")]
    RecordedNeed,
    #[serde(rename = "reference update")]
    ReferenceUpdate,
    Source,
    #[serde(rename = "widened path")]
    WidenedPath,
}

impl OpenTicketReservations {
    pub(crate) fn read(connection: &Connection, unit: &str) -> Result<Self, LedgerReadFailure> {
        let mut statement = connection.prepare(
            "SELECT t.id,r.plan FROM tickets t LEFT JOIN ticket_reservations r ON r.ticket=t.id
             WHERE t.state IN ('assigned','checkpointed') AND t.unit<>?1 ORDER BY t.created_at,t.id",
        )?;
        let mut rows = statement.query([unit])?;
        let mut reservations = Self::default();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let plan = row.get::<_, Option<String>>(1)?.ok_or_else(|| {
                ledger_read::invalid_row(
                    "ticket_reservations",
                    &id,
                    "plan",
                    &"missing saved reservation",
                )
            })?;
            let plan = TicketReservation::decode(&id, &plan)?;
            reservations
                .paths
                .extend(plan.paths.into_iter().map(|ReservedPath(path, _)| path));
            reservations.roots.extend(plan.roots);
        }
        Ok(reservations)
    }
}

impl TicketReservation {
    pub(crate) fn read(connection: &Connection, id: &str) -> Result<Self, LedgerReadFailure> {
        let plan: Option<String> = connection
            .query_row(
                "SELECT plan FROM ticket_reservations WHERE ticket=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(plan) = plan else {
            return Err(ledger_read::invalid_row(
                "ticket_reservations",
                id,
                "plan",
                &"missing saved reservation",
            ));
        };
        Self::decode(id, &plan)
    }

    fn decode(id: &str, plan: &str) -> Result<Self, LedgerReadFailure> {
        serde_json::from_str(plan)
            .map_err(|error| ledger_read::invalid_row("ticket_reservations", id, "plan", &error))
    }

    /// Encode the same JSON that Python stores in `ticket_reservations.plan`.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "The ticket writer will use the encoder.")
    )]
    pub(crate) fn encode(&self) -> Result<String, JsonError> { facts::spaced_python_json(self) }

    pub(crate) fn reserved_paths(&self) -> HashSet<String> {
        self.paths
            .iter()
            .map(|ReservedPath(path, _)| path.clone())
            .collect()
    }

    pub(crate) fn into_open_reservations(self) -> OpenTicketReservations {
        OpenTicketReservations {
            paths: self
                .paths
                .into_iter()
                .map(|ReservedPath(path, _)| path)
                .collect(),
            roots: self.roots.into_iter().collect(),
        }
    }

    pub(crate) fn crate_overlaps<'a>(
        &'a self,
        other: &'a Self,
        own_paths: &'a HashSet<String>,
        other_paths: &'a HashSet<String>,
    ) -> impl Iterator<Item = String> + 'a {
        crate_overlaps(own_paths, &self.roots, other_paths, &other.roots)
    }

    pub(crate) fn add_references<'a>(
        &self,
        source: &mut FindingSource<'_>,
        commits: impl IntoIterator<Item = &'a str>,
        paths: &mut HashSet<String>,
    ) -> Result<(), FindingSourceFailure> {
        Self::extend_paths(source, commits, &self.names, self.attributes.into(), paths)
    }

    pub(crate) fn extend_paths<'a>(
        source: &mut FindingSource<'_>,
        commits: impl IntoIterator<Item = &'a str>,
        reference_names: &[String],
        scan_attributes: bool,
        paths: &mut impl Extend<String>,
    ) -> Result<(), FindingSourceFailure> {
        let names = NamingSearch::Footprint(SearchFiles::RustAndMarkdown);
        let attributes = NamingSearch::Footprint(SearchFiles::Rust);
        for commit in commits {
            for name in reference_names {
                paths.extend(source.paths_naming(commit, name, names)?.iter().cloned());
            }
            if scan_attributes {
                paths.extend(
                    source
                        .paths_naming(commit, "path", attributes)?
                        .iter()
                        .cloned(),
                );
            }
        }
        Ok(())
    }
}

fn crate_overlaps<'a>(
    own: &'a HashSet<String>,
    roots: &'a [String],
    other: &'a HashSet<String>,
    other_roots: &'a [String],
) -> impl Iterator<Item = String> + 'a {
    own.iter()
        .chain(roots)
        .filter(move |path| paths::covers_crate(path, other_roots))
        .chain(
            other
                .iter()
                .chain(other_roots)
                .filter(move |path| paths::covers_crate(path, roots)),
        )
        .cloned()
}
