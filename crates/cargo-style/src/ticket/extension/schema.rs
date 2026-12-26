//! Apply the ledger migrations inside the host's write transaction.

use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

pub(super) use self::inventory::owner;
pub(super) use self::ledger::cell_scope;
pub(super) use self::ledger::pin_matches;
use super::store::Reply;
use super::write_error::WriteError;

#[path = "../../tree_inventory/ledger.rs"]
mod inventory;
#[path = "../../coverage/comparison/ledger.rs"]
mod ledger;

const VERSION: i64 = 54;
/// The expanded migrations in numeric order, then the statements that run at each open.
const LEDGER: &str = include_str!("ledger.sql");
const EACH_OPEN: &str = "-- Each open\n";
const TIP_READS: &str = "ALTER TABLE refill_cells ADD COLUMN tip_reads TEXT NOT NULL DEFAULT '';";

pub(super) fn has_table(db: &Connection, table: &str) -> Result<bool, WriteError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
        [table],
        |row| row.get(0),
    )?)
}

#[derive(serde::Deserialize)]
pub(super) struct RuleCatalog(Vec<(String, String, String)>);

impl RuleCatalog {
    pub(super) fn select(&self, id: &str, component: bool) -> Result<(usize, &str), WriteError> {
        let base = if component {
            id.strip_suffix("#uncovered").unwrap_or(id)
        } else {
            id
        };
        let (index, (_, tier, surface)) = self
            .0
            .iter()
            .enumerate()
            .find(|(_, (name, _, _))| name == base)
            .ok_or_else(|| WriteError::Refused(format!("unknown rule {base}")))?;
        if tier == "unclassified" {
            return Err(WriteError::Refused(format!("unclassified rule {base}")));
        }
        if base == id {
            return Ok((index, tier));
        }
        if tier != "B" || surface != "partial" {
            return Err(WriteError::Refused(format!("unknown rule {id}")));
        }
        Ok((index, "C"))
    }
}

pub(super) fn decide(db: &Connection, action: &str, request: &str) -> Result<Value, WriteError> {
    match action {
        "decide-rule-checkout" => {
            let (repo, mut stack): (String, Vec<String>) = serde_json::from_str(request)?;
            Ok(Value::String(stack.pop().unwrap_or(repo)))
        },
        "decide-rule-unclassified" => {
            let [rules]: [Vec<(String, String)>; 1] = serde_json::from_str(request)?;
            Ok(json!(
                rules
                    .into_iter()
                    .filter_map(|(id, tier)| { (tier == "unclassified").then_some(id) })
                    .collect::<Vec<_>>()
            ))
        },
        "decide-rule-select" => {
            let (id, component, rules): (String, bool, RuleCatalog) =
                serde_json::from_str(request)?;
            Ok(json!(rules.select(&id, component)?))
        },
        "decide-rule-schema" => {
            let [preview]: [bool; 1] = serde_json::from_str(request)?;
            let minimum = if preview { 32 } else { VERSION };
            let supported: bool = db.query_row(
                "SELECT count(*)=1 AND min(version) BETWEEN ? AND ? AND min(version)=cast(min(version) AS INTEGER) FROM main.schema_version",
                [minimum, VERSION],
                |row| row.get(0),
            )?;
            if !supported {
                return Err(WriteError::Refused(
                    "read-only admission requires the current ledger schema; migrate separately"
                        .into(),
                ));
            }
            Ok(Value::Null)
        },
        name if name.starts_with("decide-rule-tree-") => inventory::decide(name, request),
        _ => ledger::decide(action, request),
    }
}

pub(super) fn open(db: &Connection) -> Result<Reply, WriteError> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)")?;
    let version: i64 = db.query_row(
        "SELECT coalesce((SELECT version FROM schema_version LIMIT 1),0)",
        [],
        |row| row.get(0),
    )?;
    if version > VERSION {
        return Err(WriteError::Refused(format!(
            "unsupported ledger schema version {version}"
        )));
    }
    let (migrations, guards) = LEDGER
        .split_once(EACH_OPEN)
        .ok_or_else(|| WriteError::Refused("missing ledger guards".into()))?;
    if version < VERSION {
        migrate(db, migrations, version)?;
    }
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS withdrawal_open_findings ON held_findings(rule,rule_blob) WHERE state IN ('unfiled','filed');
         CREATE INDEX IF NOT EXISTS withdrawal_open_tickets ON tickets(id) WHERE state IN ('queued','assigned');
         CREATE INDEX IF NOT EXISTS withdrawal_recent_judgments ON judgments(rule,recorded_at) WHERE verdict!='removed';
         CREATE INDEX IF NOT EXISTS judgments_ticket_cell ON judgments(ticket,rule,path,recorded_at DESC,id DESC);
         CREATE INDEX IF NOT EXISTS proposal_completion ON held_findings(proposal,state) WHERE proposal<>'' AND state<>'withdrawn';
         CREATE INDEX IF NOT EXISTS proposal_findings_order ON held_findings(proposal,created_at,finding_id);",
    )?;
    db.execute_batch(guards)?;
    Ok(Reply::Applied)
}

fn migrate(db: &Connection, migrations: &str, mut version: i64) -> Result<(), WriteError> {
    // Execute each migration as one batch to keep the trigger bodies intact.
    for migration in migrations.split("-- Version ").skip(1) {
        let (number, mut sql) = migration
            .split_once('\n')
            .ok_or_else(|| WriteError::Refused("missing migration body".into()))?;
        let next: i64 = serde_json::from_str(number)?;
        if next <= version {
            continue;
        }
        if next != version + 1 {
            return Err(WriteError::Refused("missing ledger migration".into()));
        }
        if next == 54
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('refill_cells') WHERE name='tip_reads')",
                [],
                |row| row.get::<_, bool>(0),
            )?
        {
            sql = sql.strip_prefix(TIP_READS).ok_or_else(|| {
                WriteError::Refused("missing tip_reads migration".into())
            })?;
        }
        db.execute_batch(sql)?;
        db.execute("DELETE FROM schema_version", [])?;
        db.execute("INSERT INTO schema_version VALUES (?)", [next])?;
        version = next;
    }
    if version != VERSION {
        return Err(WriteError::Refused("incomplete ledger migration".into()));
    }
    Ok(())
}
