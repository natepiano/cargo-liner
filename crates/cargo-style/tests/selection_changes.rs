//! Check the selection journal on private ledgers.

#[path = "support/parity.rs"]
mod parity;

use std::path::Path;
use std::process::Command;

use parity::TestResult;
use parity::test_process;
use parity::test_process::private_directory;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

const LEDGER: &str = include_str!("../src/ticket/extension/ledger.sql");

fn previous(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA synchronous=OFF; PRAGMA foreign_keys=ON; BEGIN;
        CREATE TABLE schema_version(version INTEGER NOT NULL);
        INSERT INTO schema_version VALUES(54);",
    )?;
    db.execute_batch(LEDGER)?;
    db.execute_batch("COMMIT")?;
    Ok(db)
}

fn objects(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare("SELECT sql FROM sqlite_schema WHERE name GLOB 'selection_*' ORDER BY name")?
        .query_map([], |row| row.get(0))?
        .collect()
}

fn number(db: &Connection, sql: &str) -> rusqlite::Result<i64> {
    db.query_row(sql, [], |row| row.get(0))
}

fn host(root: &Path, names: &[&str]) -> TestResult<()> {
    let library = std::env::var_os("CARGO_STYLE_TICKET_LIBRARY").ok_or("missing ticket library")?;
    let build = env!("CARGO_STYLE_PROGRAM_VERSION");
    let script = root.join("host.py");
    std::fs::write(
        &script,
        r#"
import sqlite3
import sys

for name in sys.argv[3:]:
    db = sqlite3.connect(name)
    db.enable_load_extension(True)
    db.load_extension(sys.argv[1], entrypoint='sqlite3_styleticket_init')
    db.enable_load_extension(False)
    assert db.execute("SELECT style_ticket_protocol(1)").fetchone() == (sys.argv[2],)
    db.execute("PRAGMA synchronous=OFF")
    with db:
        db.execute('BEGIN IMMEDIATE')
        db.execute("SELECT style_ticket_write('schema','{}')").fetchone()
        if name in ('fresh', 'previous'):
            db.execute("SELECT style_ticket_write('reserve-id','{}')").fetchone()
    before = db.total_changes
    with db:
        db.execute('BEGIN IMMEDIATE')
        db.execute("SELECT style_ticket_write('schema','{}')").fetchone()
    assert db.total_changes == before
    db.close()
"#,
    )?;
    let output = test_process::output(
        Command::new("python3")
            .current_dir(root)
            .args(["-I", "-B", "-S"])
            .arg(script)
            .arg(library)
            .arg(build)
            .args(names),
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn fresh_and_upgraded_ledgers_capture_both_writers() -> TestResult<()> {
    let root = private_directory("selection-");
    let path = root.path().join("previous");
    let db = previous(&path)?;
    assert_eq!(objects(&db)?, Vec::<String>::new());
    let restored = parity::restore(root.path(), "ledger_read/oracle")?;
    assert!(
        restored.status.success(),
        "{}",
        String::from_utf8_lossy(&restored.stderr)
    );
    host(root.path(), &["fresh", "previous", "ledger.sqlite"])?;
    let fresh = Connection::open(root.path().join("fresh"))?;
    let installed = objects(&fresh)?;
    assert_eq!(installed.len(), 68);
    assert_eq!(objects(&db)?, installed);
    let populated = Connection::open(root.path().join("ledger.sqlite"))?;
    assert_eq!(objects(&populated)?, installed);
    assert_eq!(number(&populated, "SELECT head FROM selection_epoch")?, 0);
    let output = test_process::output(
        Command::new(env!("CARGO_BIN_EXE_cargo-style"))
            .args(["ticket", "reserve-id", "--repo", ".", "--ledger"])
            .arg(path),
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(number(&db, "SELECT value FROM ticket_counter")?, 2);
    assert_eq!(
        number(
            &db,
            "SELECT head FROM selection_epoch WHERE length(epoch)=16"
        )?,
        2
    );
    assert_eq!(
        number(
            &db,
            "SELECT count(DISTINCT token) FROM selection_changes
        WHERE source='ticket_counter' AND op='update' AND old_key='[1]' AND new_key='[1]'
        AND seq IN (1,2) AND length(token)=16"
        )?,
        2
    );
    Ok(())
}

#[test]
fn replacement_identifies_the_displaced_judgment_and_a_gap_breaks_continuity() -> TestResult<()> {
    let root = private_directory("selection-");
    let db = previous(&root.path().join("ledger"))?;
    db.execute_batch(
        "PRAGMA recursive_triggers=OFF;
        INSERT INTO judgments(id,rule,path,\"commit\",rule_blob,input_scope,input_fingerprint,
            ticket,worker,verdict,verdict_detail,recorded_at)
        VALUES(11,'r','p','c','b','file','f','t','w','clean','','now');",
    )?;
    let (id, prior): (i64, String) = db.query_row(
        "SELECT id,json_array(rule,path,\"commit\",rule_blob,input_scope,input_fingerprint,ticket,worker)
         FROM judgments", [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    host(root.path(), &["ledger"])?;
    db.execute_batch("UPDATE ticket_counter SET value=1;
        INSERT OR REPLACE INTO judgments(id,rule,path,\"commit\",rule_blob,input_scope,input_fingerprint,
            ticket,worker,verdict,verdict_detail,recorded_at)
        VALUES(22,'r','p','c','b','file','f','t','w','fixed','','later');
        UPDATE ticket_counter SET value=2;")?;
    assert_eq!(number(&db, "SELECT id FROM judgments")?, 22);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM selection_changes WHERE source='judgments'"
        )?,
        1
    );
    let displaced: String = db.query_row(
        "SELECT json_array(new_links->>'rule',new_links->>'path',new_links->>'commit',
                new_links->>'rule_blob',new_links->>'input_scope',new_links->>'input_fingerprint',
                new_links->>'ticket',new_links->>'worker')
         FROM selection_changes WHERE seq=2 AND op='insert' AND old_key IS NULL
         AND old_links IS NULL AND new_key='[22]'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(displaced, prior);
    assert_eq!(number(&db, "SELECT count(*) FROM judgments")?, 1);
    assert_eq!(id, 11);
    let token: Vec<u8> = db.query_row(
        "SELECT token FROM selection_changes WHERE seq=2",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(token.len(), 16);
    db.execute("DELETE FROM selection_changes WHERE seq=2", [])?;
    assert_eq!(number(&db, "SELECT head FROM selection_epoch")?, 3);
    assert_eq!(
        number(
            &db,
            "SELECT count(*) FROM selection_changes WHERE seq IN (1,3)"
        )?,
        2
    );
    assert!(!db.query_row(
        "SELECT EXISTS(SELECT 1 FROM selection_changes WHERE seq=2 AND token=?)",
        [token],
        |row| row.get::<_, bool>(0)
    )?);
    Ok(())
}

#[test]
fn journal_records_each_source_key_and_link() -> TestResult<()> {
    let root = private_directory("selection-fields-");
    host(root.path(), &["ledger"])?;
    let db = Connection::open(root.path().join("ledger"))?;
    // Each column holds its name so that a wrong field reference changes the result.
    // The two singleton tables require the integer 1.
    db.execute_batch("PRAGMA foreign_keys=OFF; BEGIN")?;
    for (table, key, links) in [
        ("tickets", "id", "id unit rule state proposal"),
        ("ticket_proposals", "ticket proposal", "ticket proposal"),
        (
            "ticket_predecessors",
            "ticket predecessor",
            "ticket predecessor",
        ),
        ("ticket_counter", "id", "id"),
        ("ticket_reservations", "ticket", "ticket"),
        ("ticket_widened_paths", "ticket path", "ticket path"),
        ("ticket_yields", "ticket path", "ticket path"),
        ("sync", "id", "id tip"),
        (
            "held_findings",
            "finding_id",
            "finding_id rule path rule_blob ticket state proposal build_ticket",
        ),
        ("finding_needs", "finding_id path", "finding_id path"),
        (
            "blocked_finding_needs",
            "finding_id path",
            "finding_id path",
        ),
        ("bulk_workspace_tickets", "ticket", "ticket batch"),
        ("rule_texts", "blob", "blob"),
        ("rename_dispositions", "finding_id", "finding_id"),
        (
            "rule_body_withdrawals",
            "finding_id",
            "finding_id rule_blob",
        ),
        ("fold_withdrawals", "finding_id", "finding_id"),
        (
            "judgments",
            "id",
            "id rule path commit rule_blob input_scope input_fingerprint ticket worker generation",
        ),
        ("rule_generations", "rule", "rule rule_blob generation"),
        ("lint_runs", "id", "id tip tree tool scope config_hash"),
        ("listed_rules", "rule rule_blob tip", "rule rule_blob tip"),
        (
            "listed_sites",
            "rule rule_blob tip path line text",
            "rule rule_blob tip path line text",
        ),
        (
            "refill_candidates",
            "catalog rule partition",
            "catalog rule partition",
        ),
    ] {
        let values: String = db.query_row(
            "SELECT group_concat(CASE WHEN name='id' AND type='INTEGER' THEN '1'
                ELSE quote(name) END, ',' ORDER BY cid) FROM pragma_table_info(?)",
            [table],
            |row| row.get(0),
        )?;
        db.execute(
            &format!("INSERT OR REPLACE INTO {table} VALUES({values})"),
            [],
        )?;
        let (recorded_key, recorded_links): (String, String) = db.query_row(
            "SELECT new_key,new_links FROM selection_changes WHERE source=? AND op='insert'",
            [table],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let value = |field: &str| {
            if field == "id" && table != "tickets" {
                json!(1)
            } else {
                json!(field)
            }
        };
        let expected_key: Vec<_> = key.split_ascii_whitespace().map(value).collect();
        let expected_links: serde_json::Map<_, _> = links
            .split_ascii_whitespace()
            .map(|field| (field.to_owned(), value(field)))
            .collect();
        assert_eq!(
            serde_json::from_str::<Value>(&recorded_key)?,
            Value::Array(expected_key),
            "{table}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&recorded_links)?,
            Value::Object(expected_links),
            "{table}"
        );
    }
    Ok(())
}
