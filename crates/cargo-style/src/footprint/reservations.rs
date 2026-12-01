//! Read the saved edit footprint of other units' open tickets.

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;

use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::NamingSearch;
use crate::finding_source::SearchFiles;
use crate::ledger_read;
use crate::ledger_read::LedgerReadFailure;
use crate::tip_view;

#[derive(Deserialize)]
struct SavedReservation {
    paths:      Vec<(String, ReservationRole)>,
    roots:      Vec<String>,
    #[serde(default)]
    names:      Vec<String>,
    #[serde(default)]
    attributes: PathAttributes,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(from = "bool")]
enum PathAttributes {
    Scan,
    #[default]
    Skip,
}

impl From<bool> for PathAttributes {
    fn from(scan: bool) -> Self { if scan { Self::Scan } else { Self::Skip } }
}

pub(crate) struct TicketReservation {
    pub(crate) reserved: OpenTicketReservations,
    names:               Vec<String>,
    attributes:          PathAttributes,
}

#[derive(Deserialize)]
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
    pub(crate) paths: HashSet<String>,
    roots:            HashSet<String>,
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
            reservations.extend(&id, &plan)?;
        }
        Ok(reservations)
    }

    fn extend(&mut self, id: &str, plan: &str) -> Result<(), LedgerReadFailure> {
        let plan = decode(id, plan)?;
        self.paths
            .extend(plan.paths.into_iter().map(|(path, _)| path));
        self.roots.extend(plan.roots);
        Ok(())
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
        let plan = decode(id, &plan)?;
        Ok(Self {
            reserved:   OpenTicketReservations {
                paths: plan.paths.into_iter().map(|(path, _)| path).collect(),
                roots: plan.roots.into_iter().collect(),
            },
            names:      plan.names,
            attributes: plan.attributes,
        })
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

fn decode(id: &str, plan: &str) -> Result<SavedReservation, LedgerReadFailure> {
    serde_json::from_str(plan)
        .map_err(|error| ledger_read::invalid_row("ticket_reservations", id, "plan", &error))
}
