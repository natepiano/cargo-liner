//! Compare the SQLite rows with FindingResults.store at 21e700fb72.

#[path = "../src/coverage/refill.rs"]
#[allow(
    dead_code,
    reason = "Only the finding writer uses this subset of the extension"
)]
mod cells;
#[path = "../src/facts/python_json.rs"]
#[allow(dead_code, reason = "The cell writer uses only the ASCII encoder")]
mod facts;
#[path = "../src/footprint/refill.rs"]
mod footprints;
#[path = "../src/footprint/paths.rs"]
#[allow(dead_code, reason = "The writer does not check reservations")]
mod paths;

// The executable links bundled SQLite. The extension uses the host SQLite API.
mod store {
    #[derive(Debug, thiserror::Error)]
    pub(super) enum WriteError {
        #[error("{0}")]
        Refused(String),
        #[error(transparent)]
        Database(#[from] rusqlite::Error),
        #[error(transparent)]
        Json(#[from] serde_json::Error),
    }
}

use rusqlite::Connection;
use serde_json::json;
use store::WriteError;

const VIEWS: [&str; 6] = [
    "built",
    "synced",
    "follow_quiet",
    "follow_unchanged",
    "follow_outcome",
    "footprint:synced",
];

fn save(db: &Connection, view: &str) -> Result<(), WriteError> {
    save_proof(db, view, "digest", "proof")
}

fn save_proof(db: &Connection, view: &str, digest: &str, proof: &str) -> Result<(), WriteError> {
    let searches = [["group", "commit"]];
    let edges = match view {
        "footprint:synced" => json!([["search_domain", "group", "commit"]]),
        "follow_unchanged" => json!([["held_findings", "f", ""], ["tickets", "t", ""]]),
        _ => {
            let source = json!({
                "finding":"f", "ticket":"t", "build_tickets":["b"], "rule_blob":"blob",
                "rule":"rule#uncovered", "built":view == "built"
            });
            footprints::read(
                db,
                "lookup-footprint-edges",
                &json!([[source], searches]).to_string(),
            )?
        },
    };
    let request = json!([{
        "versions": cells::versions(db)?, "edges": edges,
        "values": {
            "consumer_key":view, "catalog":"catalog", "finding_id":"f", "view":view,
            "input_identity":"identity", "dirty_version":0, "result":digest,
            "objects":"[]", "approvals":"[]", "crate":"", "old_name":"", "new_name":"",
            "owner":"", "footprint":"[]"
        }
    }, proof]);
    footprints::save(db, &request.to_string())
}

fn ledger() -> Result<Connection, WriteError> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(include_str!("../src/ticket/extension/ledger.sql"))?;
    for view in VIEWS {
        save(&db, view)?;
    }
    Ok(db)
}

#[test]
fn refill_views_store_the_python_edges() -> Result<(), WriteError> {
    let db = ledger()?;
    let mut query = db.prepare(
        "SELECT source_kind || '/' || source_key || '/' || source_identity AS edge
         FROM refill_dependencies WHERE consumer_table='refill_findings' AND consumer_key=?
         ORDER BY edge",
    )?;
    let follow = "built_membership/built/ held_findings/f/ judgment_rule/rule#uncovered/ judgment_rule/rule/ rule_texts/blob/ search_domain/group/commit tickets/b/ tickets/t/";
    for (view, expected) in VIEWS.into_iter().zip([
        "held_findings/f/ rule_texts/blob/ search_domain/group/commit tickets/b/ tickets/t/",
        follow,
        follow,
        "held_findings/f/ tickets/t/",
        follow,
        "finding_needs_membership/f/ search_domain/group/commit",
    ]) {
        let rows = query
            .query_map([view], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(rows.join(" "), expected, "{view}");
    }
    Ok(())
}

#[test]
fn refill_views_clear_only_the_saved_dirty_mark() -> Result<(), WriteError> {
    let db = ledger()?;
    db.execute("UPDATE refill_findings SET dirty_version=1", [])?;
    // Column order: built, follow_outcome, follow_quiet, follow_unchanged, footprint:synced,
    // synced.
    for (view, expected) in VIEWS.into_iter().zip([
        "0,1,1,1,1,1",
        "0,1,1,1,1,0",
        "0,1,0,1,1,0",
        "0,1,0,0,1,0",
        "0,0,0,0,1,0",
        "0,0,0,0,0,0",
    ]) {
        save(&db, view)?;
        let rows: String = db.query_row(
            "SELECT group_concat(dirty_version) FROM (SELECT dirty_version FROM refill_findings ORDER BY view)",
            [], |row| row.get(0),
        )?;
        assert_eq!(rows, expected, "{view}");
    }
    Ok(())
}

fn row_ids(db: &Connection) -> Result<Vec<String>, WriteError> {
    let mut query = db.prepare(
        "SELECT 'finding/' || rowid || '/' || consumer_key AS stored FROM refill_findings
         UNION ALL SELECT 'edge/' || rowid || '/' || consumer_key || '/' || source_kind || '/'
             || source_key FROM refill_dependencies
         UNION ALL SELECT 'proof/' || rowid || '/' || digest FROM refill_finding_results
         ORDER BY stored",
    )?;
    let rows = query
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

#[test]
fn refill_repeated_save_keeps_the_row_ids() -> Result<(), WriteError> {
    let db = ledger()?;
    let stored = row_ids(&db)?;
    assert!(
        stored.contains(&"finding/2/synced".to_owned()),
        "{stored:?}"
    );
    assert!(stored.contains(&"proof/1/digest".to_owned()), "{stored:?}");
    save(&db, "synced")?;
    assert_eq!(row_ids(&db)?, stored);
    db.execute(
        "UPDATE refill_findings SET dirty_version=1 WHERE view='synced'",
        [],
    )?;
    save(&db, "synced")?;
    assert_eq!(row_ids(&db)?, stored);
    Ok(())
}

#[test]
fn refill_changed_proof_leaves_no_unused_row() -> Result<(), WriteError> {
    let db = ledger()?;
    // The old proof stays until the last view that uses it has the new proof.
    for (view, expected) in VIEWS.into_iter().zip([
        "changed=new proof,digest=proof",
        "changed=new proof,digest=proof",
        "changed=new proof,digest=proof",
        "changed=new proof,digest=proof",
        "changed=new proof,digest=proof",
        "changed=new proof",
    ]) {
        save_proof(&db, view, "changed", "new proof")?;
        let rows: String = db.query_row(
            "SELECT group_concat(digest || '=' || result) FROM (SELECT digest,result FROM refill_finding_results ORDER BY digest)",
            [], |row| row.get(0),
        )?;
        assert_eq!(rows, expected, "{view}");
    }
    Ok(())
}
