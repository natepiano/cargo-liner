//! Check independent ticket writes and writes in the caller's transaction.

#[path = "support/process.rs"]
mod process;

use std::path::Path;
use std::process::Output;
use std::time::Duration;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_output_with_deadline;
use cargo_berth_test_support::fixture_tempdir;
use process::TestResult;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;

const SCHEMA: &str = "
    CREATE TABLE schema_version(version INTEGER NOT NULL);
    INSERT INTO schema_version VALUES(54);
    CREATE TABLE ticket_counter(id INTEGER PRIMARY KEY, value INTEGER NOT NULL);
    INSERT INTO ticket_counter VALUES(1, 0);
    CREATE TABLE tickets(id TEXT PRIMARY KEY, unit TEXT, kind TEXT, family TEXT, rule TEXT,
        crate TEXT, files TEXT, sites TEXT, rules TEXT, rule_blobs TEXT, state TEXT,
        branch TEXT, checkpoint TEXT, created_at TEXT, updated_at TEXT, proposal TEXT,
        cells TEXT, finding_ids TEXT, base TEXT DEFAULT '');
    CREATE TABLE ticket_proposals(ticket TEXT, proposal TEXT, PRIMARY KEY(ticket, proposal));
    CREATE TABLE ticket_batch_owners(ticket TEXT PRIMARY KEY, batch TEXT);
    CREATE TABLE rule_texts(blob TEXT PRIMARY KEY, text BLOB);
    CREATE TABLE held_findings(finding_id TEXT PRIMARY KEY, rule TEXT, path TEXT, state TEXT,
        proposal TEXT, build_ticket TEXT, updated_at TEXT);
    INSERT INTO held_findings VALUES('finding','rule','src/lib.rs','filed','proposal.md','','');
    CREATE TABLE ledger_revision(revision INTEGER);
    INSERT INTO ledger_revision VALUES(0);
    CREATE TRIGGER ticket_revision AFTER INSERT ON tickets BEGIN
        UPDATE ledger_revision SET revision=revision+1;
    END;";

fn draft() -> Value {
    let blob = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
    json!({
        "id": "1", "unit": "names", "kind": "proposal", "family": "names", "member": ".",
        "files": "[\"src/lib.rs\"]", "rules": "[\"rule\"]", "rule": "", "sites": "[]",
        "cells": "[]", "proposal": "proposal.md", "decisions": ["proposal.md"],
        "batch": "batch", "recorded_at": "stamp", "finding_ids": "[\"finding\"]",
        "pins": [{"rule": "rule", "text": [], "blob": blob}],
        "rule_blobs": format!("{{\"rule\": \"{blob}\"}}")
    })
}

fn call(database: &Path, action: &str, request: &Value) -> TestResult<Output> {
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .args(["ticket", action, "--repo", ".", "--ledger"])
        .arg(database);
    Ok(process::start(&mut command)?.output_with_input(&serde_json::to_vec(request)?)?)
}

fn successful(output: &Output) -> TestResult<Value> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

#[test]
fn ticket_add_keeps_the_first_claim_and_repeats_without_writes() -> TestResult<()> {
    let root = fixture_tempdir("ticket-add-");
    let database = root.path().join("ledger.sqlite");
    let ledger = Connection::open(&database)?;
    ledger.execute_batch(SCHEMA)?;
    let mut request = draft();
    assert_eq!(
        successful(&call(&database, "add", &request)?)?["status"],
        "queued"
    );
    assert_eq!(
        successful(&call(&database, "add", &request)?)?["status"],
        "matching"
    );
    assert_eq!(
        successful(&call(&database, "reserve-id", &Value::Null)?)?["id"],
        "2"
    );
    request["id"] = json!("2");
    let conflict = call(&database, "add", &request)?;
    assert!(!conflict.status.success());
    assert!(
        String::from_utf8_lossy(&conflict.stderr).contains("build ticket 1 already holds finding")
    );
    let rows: (String, String, String, Vec<u8>, i64) = ledger.query_row(
        "SELECT h.build_ticket,b.batch,p.proposal,r.text,l.revision FROM held_findings h
         JOIN ticket_batch_owners b ON b.ticket=h.build_ticket
         JOIN ticket_proposals p ON p.ticket=b.ticket CROSS JOIN rule_texts r CROSS JOIN ledger_revision l",
        [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
    )?;
    assert_eq!(
        rows,
        (
            "1".into(),
            "batch".into(),
            "proposal.md".into(),
            Vec::new(),
            1
        )
    );
    Ok(())
}

#[test]
fn ticket_counter_serializes_competing_writers_and_rejects_old_schemas() -> TestResult<()> {
    let root = fixture_tempdir("ticket-counter-");
    let database = root.path().join("ledger.sqlite");
    let ledger = Connection::open(&database)?;
    ledger.execute_batch(SCHEMA)?;
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .args(["ticket", "reserve-id", "--repo", ".", "--ledger"])
        .arg(&database);
    let first = process::start(&mut command)?;
    let second = process::start(&mut command)?;
    let mut numbers = [
        successful(&first.output_with_input(&[])?)?["id"].to_string(),
        successful(&second.output_with_input(&[])?)?["id"].to_string(),
    ];
    numbers.sort();
    assert_eq!(numbers, ["\"1\"", "\"2\""]);
    ledger.execute_batch("UPDATE schema_version SET version=53")?;
    let refused = call(&database, "reserve-id", &Value::Null)?;
    assert!(!refused.status.success());
    assert_eq!(
        ledger.query_row("SELECT value FROM ticket_counter", [], |row| row
            .get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[test]
#[ignore = "requires the host Python with SQLite extension support and the offline Cargo cache"]
fn ticket_writer_uses_the_callers_savepoint() -> TestResult<()> {
    let root = fixture_tempdir("ticket-host-");
    let database = root.path().join("ledger.sqlite");
    Connection::open(&database)?.execute_batch(SCHEMA)?;
    let mut build = FixtureCommand::new(env!("CARGO"));
    build
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--offline",
            "--locked",
            "--manifest-path",
            "src/ticket/extension/Cargo.toml",
            "--target-dir",
        ])
        .arg(root.path());
    let built = fixture_output_with_deadline(&mut build, Duration::from_secs(180))?;
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let library = root.path().join("debug").join(format!(
        "libcargo_style_ticket{}",
        std::env::consts::DLL_SUFFIX
    ));
    let mut python = FixtureCommand::new(
        Path::new(&std::env::var_os("HOME").ok_or("missing HOME")?).join(".claude/scripts/lib/py"),
    );
    python
        .args(["-c", HOST_PROOF])
        .arg(library)
        .arg(database)
        .arg(draft().to_string());
    let output = python.output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

const HOST_PROOF: &str = r#"
import json, sqlite3, sys
library, ledger, draft = sys.argv[1:]
db = sqlite3.connect(ledger)
db.enable_load_extension(True)
try:
    db.load_extension(library, entrypoint="sqlite3_styleticket_init")
finally:
    db.enable_load_extension(False)

def write(action, request):
    return json.loads(db.execute("SELECT style_ticket_write(?,?)", (action, request)).fetchone()[0])

assert db.execute("SELECT style_ticket_protocol()").fetchone() == (1,)
try:
    write("reserve-id", "{}")
except sqlite3.OperationalError as error:
    assert "write transaction" in str(error), error
else:
    raise AssertionError("The extension accepted a write outside the caller's transaction")
db.execute("BEGIN IMMEDIATE")
assert write("reserve-id", "{}")["id"] == "1"
db.execute("SAVEPOINT add_ticket")
assert write("add", draft)["status"] == "queued"
assert write("add", draft)["status"] == "matching"
assert db.execute("SELECT build_ticket FROM held_findings").fetchone() == ("1",)
other = sqlite3.connect(ledger, timeout=0)
try:
    other.execute("BEGIN IMMEDIATE")
except sqlite3.OperationalError as error:
    assert error.sqlite_errorcode == sqlite3.SQLITE_BUSY
else:
    raise AssertionError("A second writer acquired the write lock")
db.execute("ROLLBACK TO add_ticket")
db.execute("RELEASE add_ticket")
db.commit()
assert other.execute("SELECT value FROM ticket_counter").fetchone() == (1,)
assert other.execute("SELECT revision FROM ledger_revision").fetchone() == (0,)
assert other.execute("SELECT build_ticket FROM held_findings").fetchone() == ("",)
for table in ("tickets", "ticket_proposals", "ticket_batch_owners", "rule_texts"):
    assert not other.execute("SELECT * FROM " + table).fetchall(), table
other.close()
db.close()
"#;
