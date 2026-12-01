//! Project the held findings and observed rule pins for ticket selection.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::Connection;

use super::LedgerReadFailure;
use super::invalid_row;
use super::read_column;
use super::read_revision;
use crate::constants::UNCOVERED;

pub(crate) struct SelectionRows {
    pub(crate) findings:        Vec<OpenFinding>,
    pub(crate) latest_holds:    HashMap<(String, String), HeldJudgment>,
    pub(crate) historical_pins: HashMap<String, Vec<String>>,
}

pub(crate) struct OpenFinding {
    pub(crate) id:    String,
    pub(crate) rule:  String,
    pub(crate) path:  String,
    pub(crate) pin:   String,
    pub(crate) state: OpenFindingState,
}

pub(crate) enum OpenFindingState {
    Unfiled,
    Filed(PathBuf),
}

pub(crate) struct HeldJudgment {
    pub(crate) commit: String,
    pub(crate) pin:    String,
}

impl SelectionRows {
    pub(crate) fn read(connection: &Connection) -> Result<Self, LedgerReadFailure> {
        Ok(Self {
            findings:        open_findings(connection)?,
            latest_holds:    latest_holds(connection)?,
            historical_pins: historical_pins(connection)?,
        })
    }
}

fn open_findings(connection: &Connection) -> Result<Vec<OpenFinding>, LedgerReadFailure> {
    let mut statement = connection.prepare(
        "SELECT finding_id,rule,path,rule_blob,state,proposal FROM held_findings
         WHERE state IN ('unfiled','filed') ORDER BY created_at,finding_id",
    )?;
    let mut rows = statement.query([])?;
    let mut findings = Vec::new();
    let table = "held_findings";
    while let Some(row) = rows.next()? {
        let id: String = row.get("finding_id")?;
        let state = match read_column::<String>(row, table, &id, "state")?.as_str() {
            "unfiled" => OpenFindingState::Unfiled,
            "filed" => {
                OpenFindingState::Filed(read_column::<String>(row, table, &id, "proposal")?.into())
            },
            state => return Err(invalid_row(table, &id, "state", &state)),
        };
        findings.push(OpenFinding {
            rule: read_column(row, table, &id, "rule")?,
            path: read_column(row, table, &id, "path")?,
            pin: read_column(row, table, &id, "rule_blob")?,
            id,
            state,
        });
    }
    Ok(findings)
}

fn latest_holds(
    connection: &Connection,
) -> Result<HashMap<(String, String), HeldJudgment>, LedgerReadFailure> {
    let mut statement = connection.prepare(
        "SELECT j.id,j.rule,j.path,j.\"commit\",j.rule_blob FROM active_judgments j
         WHERE j.verdict='held' AND j.id=(
           SELECT latest.id FROM active_judgments latest
           WHERE latest.rule=j.rule AND latest.path=j.path
           ORDER BY latest.recorded_at DESC,latest.id DESC LIMIT 1
         )",
    )?;
    let mut rows = statement.query([])?;
    let mut holds = HashMap::new();
    let table = "active_judgments";
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>("id")?.to_string();
        let key = (
            read_column(row, table, &id, "rule")?,
            read_column(row, table, &id, "path")?,
        );
        let judgment = HeldJudgment {
            commit: read_revision(row, table, &id, "commit")?,
            pin:    read_column(row, table, &id, "rule_blob")?,
        };
        let _ = holds.insert(key, judgment);
    }
    Ok(holds)
}

fn historical_pins(
    connection: &Connection,
) -> Result<HashMap<String, Vec<String>>, LedgerReadFailure> {
    let mut statement = connection.prepare(
        "SELECT rule,rule_blob FROM active_judgments
         UNION SELECT rule,rule_blob FROM held_findings WHERE state IN ('filed','unfiled')
         UNION SELECT pins.key,pins.value FROM lint_runs AS run, json_each(
           CASE WHEN json_valid(run.rule_blobs_json) THEN run.rule_blobs_json ELSE '{}' END
         ) AS pins WHERE pins.type='text' AND typeof(pins.key)='text'",
    )?;
    let mut rows = statement.query([])?;
    let mut pins = HashMap::<String, Vec<String>>::new();
    while let Some(row) = rows.next()? {
        let rule: String = row.get(0)?;
        let base = rule.strip_suffix(UNCOVERED).unwrap_or(&rule);
        pins.entry(base.to_owned()).or_default().push(row.get(1)?);
    }
    for history in pins.values_mut() {
        history.sort_unstable();
        history.dedup();
    }
    Ok(pins)
}
