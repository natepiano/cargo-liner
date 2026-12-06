//! Read the saved edit footprint of other units' open tickets.

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Error as JsonError;

use crate::facts;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::NamingSearch;
use crate::finding_source::SearchFiles;
use crate::ledger_read;
use crate::ledger_read::LedgerReadFailure;
use crate::tip_view;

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
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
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

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum ReservationRole {
    Source,
    #[serde(rename = "existing destination")]
    ExistingDestination,
    #[serde(rename = "new destination")]
    NewDestination,
    #[serde(rename = "reference update")]
    ReferenceUpdate,
    #[serde(rename = "recorded need")]
    RecordedNeed,
    #[serde(rename = "widened path")]
    WidenedPath,
    #[serde(rename = "checkpoint edit")]
    CheckpointEdit,
}

#[derive(Clone, Default)]
pub(crate) struct OpenTicketReservations {
    paths: HashSet<String>,
    roots: HashSet<String>,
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

    pub(crate) fn overlaps(&self, paths: &HashSet<String>, roots: &[&str]) -> HashSet<String> {
        paths
            .iter()
            .filter(|path| self.contains(path.as_str()))
            .cloned()
            .chain(
                self.paths
                    .iter()
                    .filter(|path| roots.iter().any(|root| tip_view::under(path, root)))
                    .cloned(),
            )
            .chain(roots.iter().flat_map(|root| {
                self.roots.iter().filter_map(move |saved| {
                    if tip_view::under(saved, root) {
                        Some(saved.clone())
                    } else if tip_view::under(root, saved) {
                        Some((*root).to_owned())
                    } else {
                        None
                    }
                })
            }))
            .collect()
    }

    fn covers_crate(&self, path: &str) -> bool {
        self.roots.iter().any(|root| tip_view::under(path, root))
    }

    pub(crate) fn contains(&self, path: &str) -> bool {
        self.paths.contains(path) || self.covers_crate(path)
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
        own_paths
            .iter()
            .chain(&self.roots)
            .filter(move |path| other.covers_crate(path))
            .chain(
                other_paths
                    .iter()
                    .chain(&other.roots)
                    .filter(move |path| self.covers_crate(path)),
            )
            .cloned()
    }

    fn covers_crate(&self, path: &str) -> bool {
        self.roots.iter().any(|root| tip_view::under(path, root))
    }

    pub(crate) fn add_references<'a>(
        &self,
        source: &mut FindingSource<'_>,
        commits: impl IntoIterator<Item = &'a str>,
        paths: &mut HashSet<String>,
    ) -> Result<(), FindingSourceFailure> {
        let names = NamingSearch::Footprint(SearchFiles::RustAndMarkdown);
        let attributes = NamingSearch::Footprint(SearchFiles::Rust);
        for commit in commits {
            for name in &self.names {
                paths.extend(source.paths_naming(commit, name, names)?.iter().cloned());
            }
            if matches!(self.attributes, PathAttributes::Scan) {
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
