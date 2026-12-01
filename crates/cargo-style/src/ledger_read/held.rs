//! Read held findings with their states and rename dispositions, as Python `_held_rows` does.

use rusqlite::Connection;
use rusqlite::Row;

use super::LedgerReadFailure;
use super::invalid_row;
use super::read_column;
use super::read_finding_line;

/// One held finding with the fields that a phase reads.
pub(crate) struct HeldRow {
    pub(crate) finding_id: String,
    pub(crate) rule:       String,
    pub(crate) path:       String,
    pub(crate) line:       usize,
    pub(crate) text:       String,
    pub(crate) kind:       String,
    pub(crate) before:     String,
    pub(crate) after:      String,
    pub(crate) state:      HeldState,
    pub(crate) rename:     RenameDisposition,
}

/// The `held_findings.state` of a finding.
pub(crate) enum HeldState {
    Unfiled,
    Filed { proposal: String },
    Waived,
    Built,
    Withdrawn,
}

/// The `rename_dispositions` row of a finding.
pub(crate) enum RenameDisposition {
    /// No outer binding holds the rename back.
    Clear,
    /// An outer binding of the same name holds the rename back.
    Blocked { name: String, line: i64 },
    /// The reader could not prove that no outer binding holds the rename back.
    Unproved { reason: String },
}

/// Every held finding, in `created_at` and then `finding_id` order.
pub(crate) fn read_held(connection: &Connection) -> Result<Vec<HeldRow>, LedgerReadFailure> {
    let mut statement = connection.prepare(
        "SELECT h.finding_id, h.rule, h.path, h.line, h.text, h.kind, h.before, h.after, h.state, \
                h.proposal, COALESCE(r.name, '') AS rename_name, COALESCE(r.line, 0) AS rename_line, \
                COALESCE(r.kind, '') AS rename_kind, COALESCE(r.reason, '') AS rename_reason \
         FROM held_findings h LEFT JOIN rename_dispositions r ON r.finding_id = h.finding_id \
         ORDER BY h.created_at, h.finding_id",
    )?;
    let mut rows = statement.query([])?;
    let mut held = Vec::new();
    while let Some(row) = rows.next()? {
        held.push(HeldRow::read(row)?);
    }
    Ok(held)
}

impl HeldRow {
    fn read(row: &Row<'_>) -> Result<Self, LedgerReadFailure> {
        let table = "held_findings";
        let id: String = read_column(row, table, "held", "finding_id")?;
        Ok(Self {
            rule:       read_column(row, table, &id, "rule")?,
            path:       read_column(row, table, &id, "path")?,
            line:       read_finding_line(row, &id)?,
            text:       read_column(row, table, &id, "text")?,
            kind:       read_column(row, table, &id, "kind")?,
            before:     read_column(row, table, &id, "before")?,
            after:      read_column(row, table, &id, "after")?,
            state:      HeldState::read(row, &id)?,
            rename:     RenameDisposition::read(row, &id)?,
            finding_id: id,
        })
    }
}

impl HeldState {
    fn read(row: &Row<'_>, id: &str) -> Result<Self, LedgerReadFailure> {
        let state: String = read_column(row, "held_findings", id, "state")?;
        Ok(match state.as_str() {
            "unfiled" => Self::Unfiled,
            "filed" => Self::Filed {
                proposal: read_column(row, "held_findings", id, "proposal")?,
            },
            "waived" => Self::Waived,
            "built" => Self::Built,
            "withdrawn" => Self::Withdrawn,
            _ => {
                return Err(invalid_row(
                    "held_findings",
                    id,
                    "state",
                    &format!("unknown state {state:?}"),
                ));
            },
        })
    }
}

impl RenameDisposition {
    fn read(row: &Row<'_>, id: &str) -> Result<Self, LedgerReadFailure> {
        let table = "rename_dispositions";
        let kind: String = read_column(row, table, id, "rename_kind")?;
        Ok(match kind.as_str() {
            "" => Self::Clear,
            "unproved" => Self::Unproved {
                reason: read_column(row, table, id, "rename_reason")?,
            },
            _ => Self::Blocked {
                name: read_column(row, table, id, "rename_name")?,
                line: read_column(row, table, id, "rename_line")?,
            },
        })
    }
}
