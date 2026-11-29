//! Read the saved edit footprint of other units' open tickets.

use std::collections::HashSet;

use rusqlite::Connection;
use serde::Deserialize;

use crate::ledger_read;
use crate::ledger_read::LedgerReadFailure;
use crate::tip_view;

#[derive(Deserialize)]
struct SavedReservation {
    paths: Vec<(String, ReservationRole)>,
    roots: Vec<String>,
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
        let mut paths = HashSet::new();
        let mut roots = HashSet::new();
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
            let plan: SavedReservation = serde_json::from_str(&plan).map_err(|error| {
                ledger_read::invalid_row("ticket_reservations", &id, "plan", &error)
            })?;
            paths.extend(plan.paths.into_iter().map(|(path, _)| path));
            roots.extend(plan.roots);
        }
        Ok(Self { paths, roots })
    }

    pub(crate) fn contains(&self, path: &str) -> bool {
        self.paths.contains(path) || self.roots.iter().any(|root| tip_view::under(path, root))
    }
}
