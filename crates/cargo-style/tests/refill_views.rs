//! Check footprint proofs and their dependencies in a temporary ledger.

#[path = "../src/footprint/footprint_paths.rs"]
mod footprint_paths;
#[path = "../src/footprint/refill.rs"]
mod footprints;
#[path = "../src/coverage/refill_rows.rs"]
mod refill_rows;
#[path = "../src/ticket/write_error.rs"]
mod write_error;

use rusqlite::Connection;
use serde_json::json;
use write_error::WriteError;

const VIEWS: [&str; 3] = [
    "footprint:recorded",
    "footprint:synced",
    "footprint:synced-and-unit",
];

fn save(db: &Connection, view: &str) -> Result<(), WriteError> {
    save_proof(db, view, "digest", "proof")
}

fn save_proof(db: &Connection, view: &str, digest: &str, proof: &str) -> Result<(), WriteError> {
    let edges = footprints::read(
        db,
        "lookup-footprint-edges",
        &json!([[], [["group", "commit"]]]).to_string(),
    )?;
    let request = json!([{
        "versions": refill_rows::versions(db)?, "edges": edges,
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
    let sources = json!([[{"finding":"f"}], []]);
    assert!(matches!(
        footprints::read(&db, "lookup-footprint-edges", &sources.to_string()),
        Err(WriteError::Refused(message)) if message == "footprint sources must be empty"
    ));
    let mut query = db.prepare(
        "SELECT source_kind || '/' || source_key || '/' || source_identity AS edge
         FROM refill_dependencies WHERE consumer_table='refill_findings' AND consumer_key=?
         ORDER BY edge",
    )?;
    for view in VIEWS {
        let rows = query
            .query_map([view], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            rows.join(" "),
            "finding_needs_membership/f/ search_domain/group/commit",
            "{view}"
        );
    }
    Ok(())
}

#[test]
fn refill_views_clear_only_the_saved_dirty_mark() -> Result<(), WriteError> {
    let db = ledger()?;
    db.execute("UPDATE refill_findings SET dirty_version=1", [])?;
    for (view, expected) in VIEWS.into_iter().zip(["0,1,1", "0,0,1", "0,0,0"]) {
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
        stored.contains(&"finding/2/footprint:synced".to_owned()),
        "{stored:?}"
    );
    assert!(stored.contains(&"proof/1/digest".to_owned()), "{stored:?}");
    save(&db, "footprint:synced")?;
    assert_eq!(row_ids(&db)?, stored);
    db.execute(
        "UPDATE refill_findings SET dirty_version=1 WHERE view='footprint:synced'",
        [],
    )?;
    save(&db, "footprint:synced")?;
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

#[test]
fn refill_refuses_old_views_without_writing() -> Result<(), WriteError> {
    let db = ledger()?;
    db.execute(
        "INSERT INTO refill_findings VALUES
         ('built','catalog','f','built','identity',1,'digest','[]','[]','','','','','[]')",
        [],
    )?;
    for view in [
        "built",
        "synced",
        "follow_quiet",
        "follow_unchanged",
        "follow_outcome",
    ] {
        let before = db.total_changes();
        let result = save_proof(&db, view, "changed", "new proof");
        assert!(matches!(
            result,
            Err(WriteError::Refused(message)) if message == "footprint view must start with footprint:"
        ));
        assert_eq!(db.total_changes(), before, "{view}");
    }
    Ok(())
}
