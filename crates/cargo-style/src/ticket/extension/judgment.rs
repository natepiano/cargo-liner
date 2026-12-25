//! Store a checked judgment or correct its verdict without replacing its evidence.

use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;

use super::store::Reply;
use super::write_error::WriteError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Judgment {
    rule:        String,
    blob:        String,
    scope:       String,
    fingerprint: String,
    path:        String,
    commit:      String,
    verdict:     String,
    detail:      String,
    ticket:      String,
    worker:      String,
    recorded_at: String,
    declared:    String,
    reads:       String,
    generation:  i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Correction {
    judgment:   i64,
    ticket:     String,
    rule:       String,
    path:       String,
    identities: String,
    now:        String,
}

pub(super) fn write(db: &Connection, action: &str, input: &str) -> Result<Reply, WriteError> {
    match action {
        "generation" => {
            let (rule, blob): (String, String) = serde_json::from_str(input)?;
            db.execute(
                "INSERT INTO rule_generations VALUES (?,?,0) ON CONFLICT(rule) DO NOTHING",
                params![rule, blob],
            )?;
        },
        "record" => record(db, &serde_json::from_str(input)?)?,
        "correct" => correct(db, &serde_json::from_str(input)?)?,
        _ => return Err(WriteError::Refused("unknown judgment operation".into())),
    }
    Ok(Reply::Applied)
}

fn record(db: &Connection, row: &Judgment) -> Result<(), WriteError> {
    let mut sql = String::from(
        r#"INSERT INTO judgments(rule,rule_blob,input_scope,input_fingerprint,path,"commit",
           verdict,verdict_detail,ticket,worker,recorded_at,declared_scope,read_files,generation)
           VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?)
           ON CONFLICT(rule,path,"commit",rule_blob,input_scope,input_fingerprint,ticket,worker)
           DO UPDATE SET verdict=excluded.verdict,verdict_detail=excluded.verdict_detail,
           recorded_at=excluded.recorded_at,generation=excluded.generation"#,
    );
    if row.verdict != "removed" {
        sql.push_str(",declared_scope=excluded.declared_scope,read_files=excluded.read_files");
    }
    db.execute(
        &sql,
        params![
            row.rule,
            row.blob,
            row.scope,
            row.fingerprint,
            row.path,
            row.commit,
            row.verdict,
            row.detail,
            row.ticket,
            row.worker,
            row.recorded_at,
            row.declared,
            row.reads,
            row.generation,
        ],
    )?;
    Ok(())
}

fn correct(db: &Connection, row: &Correction) -> Result<(), WriteError> {
    if db.execute(
        "UPDATE judgments SET verdict='held' WHERE id=? AND ticket=? AND rule=? AND path=? AND verdict='clean'",
        params![row.judgment, row.ticket, row.rule, row.path],
    )? != 1 {
        return Err(WriteError::Refused("clean judgment changed".into()));
    }
    db.execute(
        "INSERT INTO held_cell_corrections
         (judgment_id,ticket,rule,path,old_outcome,new_outcome,finding_ids,corrected_at)
         VALUES (?,?,?,?,'clean','held',?,?)",
        params![
            row.judgment,
            row.ticket,
            row.rule,
            row.path,
            row.identities,
            row.now
        ],
    )?;
    Ok(())
}
