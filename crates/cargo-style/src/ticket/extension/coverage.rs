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
    History(Vec<[String; 2]>),
}

impl Request {
    pub(super) fn read(self, db: &Connection) -> Result<Value, WriteError> {
        match self {
            Self::History(keys) => history(db, keys),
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

// Read the active generation and its dependencies before the caller releases the lock.
fn history(db: &Connection, keys: Vec<[String; 2]>) -> Result<Value, WriteError> {
    let (tip, branch) =
        db.query_row("SELECT tip,style_branch FROM sync WHERE id=1", [], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
    let mut query = db.prepare(
        r#"SELECT j.id,j.ticket,j.recorded_at,j.rule_blob,j."commit",
        j.input_fingerprint,j.input_scope,j.declared_scope,j.read_files,j.verdict,a.id IS NOT NULL
        FROM judgments j LEFT JOIN active_judgments a ON a.id=j.id
        WHERE j.rule=? AND j.path=? ORDER BY j.recorded_at DESC,j.id DESC"#,
    )?;
    let mut cells = Vec::new();
    for [rule, path] in keys {
        let mut rows = query.query([&rule, &path])?;
        let mut active = Vec::new();
        let mut inactive = false;
        let mut ids = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            ids.push(id);
            let verdict: String = row.get(9)?;
            if !row.get::<_, bool>(10)? {
                inactive |= verdict != "removed";
                continue;
            }
            let text = |index: usize| row.get::<_, String>(index);
            active.push(
                json!({"id":id,"ticket":text(1)?,"recorded_at":text(2)?,"pin":text(3)?,
                "commit":text(4)?,"fingerprint":text(5)?,"scope":text(6)?,"declared":text(7)?,
                "reads":serde_json::from_str::<Value>(&text(8)?)?,"verdict":verdict}),
            );
        }
        cells.push(json!({"rule":rule,"path":path,"rows":active,"inactive":inactive,"ids":ids}));
    }
    Ok(json!({"tip":tip,"branch":branch,"cells":cells}))
}
