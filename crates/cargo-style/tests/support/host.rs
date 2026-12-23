//! Load the installed ticket library on the connection that owns the transaction.

use std::env;
use std::env::consts::DLL_SUFFIX;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::abort;
use std::time::Duration;

use cargo_berth_test_support::FixtureCommand;
use libc::SIGABRT;
use rusqlite::Connection;
use rusqlite::ErrorCode;
use rusqlite::LoadExtensionGuard;
use serde_json::Value;
use serde_json::json;

use super::process::TestResult;
use super::ticket_fixture;

#[allow(
    unsafe_code,
    reason = "SQLite requires an unsafe call to load the test library"
)]
fn load(root: &Path, db: &Connection) -> TestResult<()> {
    let library = root.join(format!("cargo/bin/libcargo_style_ticket{DLL_SUFFIX}"));
    // SAFETY: Only load the library from this test build. Run no SQL with loading enabled.
    unsafe {
        let _guard = LoadExtensionGuard::new(db)?;
        db.load_extension(library, Some("sqlite3_styleticket_init"))?;
    }
    assert_eq!(number(db, "SELECT style_ticket_protocol()")?, 5);
    Ok(())
}

fn number(db: &Connection, sql: &str) -> rusqlite::Result<i64> {
    db.query_row(sql, [], |row| row.get(0))
}

fn call(db: &Connection, action: &str, request: &Value) -> TestResult<Value> {
    let answer: String = db.query_row(
        "SELECT style_ticket_write(?,?)",
        (action, request.to_string()),
        |row| row.get(0),
    )?;
    Ok(serde_json::from_str(&answer)?)
}

fn refused(db: &Connection, action: &str, request: &Value, reason: &str) {
    let before = db.total_changes();
    let result = call(db, action, request);
    assert!(
        matches!(&result, Err(error) if error.to_string().contains(reason)),
        "{action}: {result:?}"
    );
    assert_eq!(db.total_changes(), before);
}

fn check_errors(db: &Connection) -> TestResult<()> {
    let cell = json!({"path":"a.rs","tier":"C","family":null,"state":"open","crate":"alpha"});
    refused(
        db,
        "save-history",
        &json!(["store","tip",["ancestor"],"catalog",7,
        [{"cell":cell,"pin":"","judgment":"","blob":null,"scope":"file","ids":[],"verdict":""}]]),
        "missing field `rule`",
    );
    refused(
        db,
        "lookup-lint",
        &json!(["catalog","store",7,
        [{"cell":cell,"pin":"","judgment":"","blob":null,"tool":"clippy","run":null}]]),
        "missing field `rule`",
    );
    let proof = json!([{"mark_built_at_merge":{"names":["absent"],"merge":"tip"}}]);
    db.execute_batch(
        "SAVEPOINT proof_errors;
        ALTER TABLE ledger_revision ADD COLUMN id INTEGER DEFAULT 1;
        CREATE TABLE sync(id INTEGER, tip TEXT);
        INSERT INTO sync VALUES(1,'tip');",
    )?;
    assert_eq!(
        call(db, "decide-build-inputs", &proof)?,
        json!({"result":{"status":"full_proof"}})
    );
    refused(
        db,
        "decide-build-inputs",
        &json!([{"mark_built_at_merge":{"merge":"tip"}}]),
        "missing field",
    );
    db.execute_batch("DROP TABLE sync")?;
    refused(db, "decide-build-inputs", &proof, "no such table");
    db.execute_batch("ROLLBACK TO proof_errors; RELEASE proof_errors")?;
    let empty = json!({"revision":0,"recorded_at":"now","effects":[]});
    assert_eq!(
        call(db, "build-change", &empty)?,
        json!({"status":"applied"})
    );
    for effects in [json!([]), json!([{"recheck":[]}])] {
        refused(
            db,
            "build-change",
            &json!({"revision":1,"recorded_at":"now","effects":effects}),
            "ledger changed during verification",
        );
    }
    db.execute_batch("UPDATE schema_version SET version=53")?;
    refused(
        db,
        "build-change",
        &empty,
        "ticket writes require ledger schema 54",
    );
    db.execute_batch("UPDATE schema_version SET version=54")?;
    Ok(())
}

fn check_rules(db: &Connection) -> TestResult<()> {
    let paths = [
        "src/a.rs",
        "src/generated/b.rs",
        "src/vendor/c.rs",
        "src/d.rs",
    ];
    let sites = call(
        db,
        "decide-rule-tree-files",
        &json!([paths, ["src/generated"]]),
    )?;
    assert_eq!(sites["result"], json!(["src/a.rs", "src/d.rs"]));
    assert_eq!(
        call(
            db,
            "decide-rule-tree-owners",
            &json!([["src"], sites["result"]])
        )?,
        json!({"result":["src","src"]})
    );
    let catalog = [["listed", "B", "partial"], ["module", "D", ""]];
    let mut names = vec!["module", "listed#uncovered", "listed"];
    assert_eq!(
        call(db, "decide-record-rules", &json!([names, catalog]))?,
        json!({"result":[[1,"D"],[0,"C"],[0,"B"]]})
    );
    names.push("missing");
    let metadata = json!([["file", ".", true], ["module", ".", false]]);
    assert_eq!(
        call(
            db,
            "decide-record-components",
            &json!([names, catalog, metadata])
        )?,
        json!({"result":[true,[["module","D","module",".",false],["listed#uncovered","C","file",".",false],["listed","B","file",".",true]]]})
    );
    for (declared, path, expected) in [
        ("file", "src/a.rs", "module"),
        ("file", "src", "crate"),
        ("manifest", "src/a.rs", "manifest"),
        ("file", "src/a.txt", "file"),
    ] {
        assert_eq!(
            call(
                db,
                "decide-record-deletion-scope",
                &json!(["D", declared, path, ["src"]])
            )?,
            json!({"result":expected})
        );
    }
    Ok(())
}

fn claim(db: &Connection, root: &Path) -> TestResult<()> {
    assert_eq!(call(db, "reserve-id", &json!({}))?["id"], "1");
    db.execute_batch("SAVEPOINT add_ticket")?;
    assert_eq!(
        call(db, "add", &ticket_fixture::draft())?["status"],
        "queued"
    );
    assert_eq!(
        call(db, "add", &ticket_fixture::draft())?["status"],
        "matching"
    );
    assert_eq!(number(db, "SELECT value FROM ticket_counter")?, 1);
    assert_eq!(number(db, "SELECT build_ticket='1' FROM held_findings")?, 1);
    let peer = Connection::open(root.join("ledger.sqlite"))?;
    peer.busy_timeout(Duration::ZERO)?;
    let result = peer.execute_batch("BEGIN IMMEDIATE");
    assert!(
        matches!(result, Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy))
    );
    Ok(())
}

pub(super) fn crash(root: &Path) -> TestResult<()> {
    let db = Connection::open(root.join("ledger.sqlite"))?;
    load(root, &db)?;
    db.execute_batch("BEGIN IMMEDIATE")?;
    claim(&db, root)?;
    eprintln!("Claim and lock verified");
    abort()
}

fn check_empty(db: &Connection, counter: i64) -> TestResult<()> {
    assert_eq!(number(db, "SELECT value FROM ticket_counter")?, counter);
    assert_eq!(number(db, "SELECT revision FROM ledger_revision")?, 0);
    assert_eq!(number(db, "SELECT build_ticket='' FROM held_findings")?, 1);
    for table in [
        "tickets",
        "ticket_proposals",
        "ticket_batch_owners",
        "rule_texts",
        "rule_candidates",
        "listed_rules",
        "listed_sites",
    ] {
        assert_eq!(
            number(db, &format!("SELECT count(*) FROM {table}"))?,
            0,
            "{table}"
        );
    }
    Ok(())
}

pub(super) fn check(root: &Path) -> TestResult<()> {
    let fresh = Connection::open_in_memory()?;
    load(root, &fresh)?;
    fresh.execute_batch("BEGIN IMMEDIATE")?;
    assert_eq!(
        call(&fresh, "schema", &json!({}))?,
        json!({"status":"applied"})
    );
    let output = FixtureCommand::new("sh")
        .args(["-c", r#"ulimit -c 0 && exec "$@" "#, "crash"])
        .arg(env::current_exe()?)
        .args([
            "--nocapture",
            "--exact",
            "installed_extension_respects_host_transactions",
        ])
        .env("TICKET_CRASH_ROOT", root)
        .output()?;
    assert_eq!(output.status.signal(), Some(SIGABRT), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("Claim and lock verified"));
    let path = root.join("ledger.sqlite");
    let db = Connection::open(&path)?;
    load(root, &db)?;
    assert_eq!(
        db.query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))?,
        "ok"
    );
    check_empty(&db, 0)?;
    assert_eq!(
        call(&db, "decide-reservation-base", &json!(["", "", "saved"]))?,
        json!({"result":{"candidates":["saved"],"required":"HEAD"}})
    );
    refused(&db, "reserve-id", &json!({}), "write transaction");
    db.execute_batch("BEGIN IMMEDIATE")?;
    check_errors(&db)?;
    claim(&db, root)?;
    let candidate =
        json!({"ticket":"1","unit":"names","path":"a.rs","line":1,"idea":"test","now":"now"});
    call(&db, "candidate", &candidate)?;
    call(&db, "candidate", &candidate)?;
    assert_eq!(
        number(
            &db,
            "SELECT count(*)=1 AND idea='test' FROM rule_candidates"
        )?,
        1
    );
    call(
        &db,
        "listed-sites",
        &json!({"tip":"tip","pins":[["rule","pin"]],"sites":[["rule","pin","a.rs",1,"text"]]}),
    )?;
    assert_eq!(
        number(&db, "SELECT count(*)=1 AND text='text' FROM listed_sites")?,
        1
    );
    check_rules(&db)?;
    db.execute_batch("ROLLBACK TO add_ticket; RELEASE add_ticket; COMMIT")?;
    check_empty(&Connection::open(path)?, 1)
}
