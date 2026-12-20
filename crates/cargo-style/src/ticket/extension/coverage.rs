//! Select workspace lint runs in the ledger snapshot.

use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::store::WriteError;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Request {
    Lint(String, String, String),
}

impl Request {
    pub(super) fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::Lint(tool, tree, config) => {
                let run = db.query_row("SELECT id,passed,diagnostics_json,rule_blobs_json FROM lint_runs
                    WHERE tool=? AND scope='workspace' AND tree=? AND config_hash=? ORDER BY id DESC LIMIT 1",
                    [&tool,&tree,&config], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,bool>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?))).optional()?;
                if let Some((id, passed, diagnostics, pins)) = run {
                    return Ok(json!([
                        true,
                        passed,
                        serde_json::from_str::<Value>(&diagnostics)?,
                        serde_json::from_str::<Value>(&pins)?,
                        id
                    ]));
                }
                let stale = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM lint_runs WHERE tool=? AND scope='workspace')",
                    [tool],
                    |r| r.get::<_, bool>(0),
                )?;
                Ok(json!([stale, false, {}, {}, null]))
            },
        }
    }
}
