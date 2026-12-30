//! Check the rule rows that the queue reads and writes.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "support/search.rs"]
mod search;
#[path = "support/parity.rs"]
mod support;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Barrier;
use std::thread;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use rusqlite::Connection;
use rusqlite::params;
use serde_json::Value;
use support::STATE_DIRECTORY;
use support::TestResult;
use support::test_process;
use tempfile::TempDir;

const RULE: &str = "local:docs/style/structure.md";
const OLD: &str = r#"{"command":"cells"}"#;

struct Fixture {
    root:   TempDir,
    ledger: Connection,
    store:  Connection,
}

fn queue(root: &Path, state: &str) -> TestResult<Vec<u8>> {
    let case = root.join("ordering");
    let output = test_process::output(
        Command::new(env!("CARGO_BIN_EXE_cargo-style"))
            .current_dir(&case)
            .env("PATH", search::path()?)
            .env("HOME", root.join("home"))
            .env(STATE_DIRECTORY, root.join(state))
            .env_remove(PARSE_COUNT_ENV)
            .env("XDG_CONFIG_HOME", root.join("xdg-config"))
            .env("STYLE_HISTORY_NATE_STYLE_DIR", root.join("global-rules"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["queue", "--repo"])
            .arg(case.join("repo"))
            .arg("--ledger")
            .arg(case.join("ledger.sqlite"))
            .args(["--unit", "101", "--state"])
            .arg(case.join("state.json")),
    )?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

impl Fixture {
    fn new() -> TestResult<Self> {
        let root = test_process::private_directory("cell-rows-");
        let fixture = support::Fixture {
            group: "queue/ordering",
            names: &["ordering"],
        };
        let output = support::restore(root.path(), fixture)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let ledger = Connection::open(root.path().join("ordering/ledger.sqlite"))?;
        ledger.execute_batch(
            "CREATE TABLE IF NOT EXISTS ledger_revision(id INTEGER PRIMARY KEY,revision INTEGER NOT NULL);
             INSERT OR REPLACE INTO ledger_revision VALUES(1,1);",
        )?;
        let _ = queue(root.path(), "state")?;
        let store = Connection::open(root.path().join("state/repo").join(FACT_DATABASE_NAME))?;
        store.execute_batch(
            "CREATE TABLE writes(rule TEXT);
             CREATE TRIGGER added AFTER INSERT ON cell_summaries BEGIN
               INSERT INTO writes VALUES(json_extract(NEW.request,'$.rule')); END;
             CREATE TRIGGER changed AFTER UPDATE ON cell_summaries BEGIN
               INSERT INTO writes VALUES(json_extract(NEW.request,'$.rule')); END;",
        )?;
        assert!(rows(&store)?.len() > 1);
        Ok(Self {
            root,
            ledger,
            store,
        })
    }

    fn run(&self) -> TestResult<Vec<u8>> { queue(self.root.path(), "state") }

    fn answer(&self) -> TestResult<()> {
        assert_eq!(self.ledger.execute(
            r#"INSERT INTO judgments(rule,rule_blob,input_scope,input_fingerprint,path,"commit",
               verdict,verdict_detail,ticket,worker,recorded_at,generation)
               SELECT rule,rule_blob,input_scope,'changed','crates/zeta/src/lib.rs',"commit",'clean','','91','reader',
                      '2026-12-24',generation FROM judgments WHERE rule=?1 AND path='crates/delta/src/lib.rs'"#,
            [RULE],
        )?, 1);
        Ok(())
    }

    fn shared_change(&self) -> TestResult<()> {
        assert_eq!(
            self.ledger
                .execute("UPDATE sync SET style_branch='' WHERE id=1", [])?,
            1
        );
        Ok(())
    }

    fn writes(&self) -> TestResult<Vec<String>> {
        let mut query = self
            .store
            .prepare("SELECT rule FROM writes ORDER BY rule")?;
        Ok(query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Row {
    rule:  String,
    key:   String,
    cells: Vec<u8>,
}

fn rows(db: &Connection) -> TestResult<Vec<Row>> {
    let mut query = db.prepare(
        "SELECT json_extract(request,'$.rule'),summary_key,summary FROM cell_summaries
         WHERE json_extract(request,'$.rule') IS NOT NULL ORDER BY 1",
    )?;
    Ok(query
        .query_map([], |row| {
            Ok(Row {
                rule:  row.get(0)?,
                key:   row.get(1)?,
                cells: row.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

#[test]
fn one_answer_writes_one_rule() -> TestResult<()> {
    let fixture = Fixture::new()?;
    fixture.answer()?;
    let _ = fixture.run()?;
    assert_eq!(fixture.writes()?, [RULE]);
    Ok(())
}

#[test]
fn shared_input_writes_all_rules() -> TestResult<()> {
    let fixture = Fixture::new()?;
    let expected: Vec<_> = rows(&fixture.store)?
        .into_iter()
        .map(|row| row.rule)
        .collect();
    fixture.shared_change()?;
    let _ = fixture.run()?;
    assert_eq!(fixture.writes()?, expected);
    Ok(())
}

#[test]
fn assembled_cells_match_a_clean_calculation() -> TestResult<()> {
    let fixture = Fixture::new()?;
    let before = rows(&fixture.store)?;
    fixture.answer()?;
    let reply = fixture.run()?;
    assert_eq!(reply, queue(fixture.root.path(), "clean")?);
    let clean = Connection::open(
        fixture
            .root
            .path()
            .join("clean/repo")
            .join(FACT_DATABASE_NAME),
    )?;
    let after = rows(&fixture.store)?;
    assert!(before.iter().zip(&after).any(|(a, b)| a.cells != b.cells));
    assert_eq!(after, rows(&clean)?);
    Ok(())
}

#[test]
fn removed_rule_leaves_no_row() -> TestResult<()> {
    let fixture = Fixture::new()?;
    let mut expected = rows(&fixture.store)?;
    let name = "local:docs/style/names.md";
    assert!(expected.iter().any(|row| row.rule == name));
    expected.retain(|row| row.rule != name);
    fs::remove_file(
        fixture
            .root
            .path()
            .join("ordering/repo/docs/style/names.md"),
    )?;
    let _ = fixture.run()?;
    let actual = rows(&fixture.store)?;
    assert!(
        actual
            .iter()
            .map(|row| &row.rule)
            .eq(expected.iter().map(|row| &row.rule))
    );
    Ok(())
}

#[test]
fn two_readers_share_the_store() -> TestResult<()> {
    let fixture = Fixture::new()?;
    let root = fixture.root.path();
    let start = Barrier::new(2);
    let read = || {
        let _ = start.wait();
        queue(root, "state").map_err(|error| error.to_string())
    };
    let (first, second) = thread::scope(|scope| {
        let other = scope.spawn(read);
        (read(), other.join())
    });
    assert_eq!(first?, second.map_err(|_| "reader failed")??);
    assert_eq!(fixture.writes()?, [] as [std::string::String; 0]);
    Ok(())
}

#[test]
fn interrupted_commit_preserves_all_rows() -> TestResult<()> {
    let fixture = Fixture::new()?;
    let before = rows(&fixture.store)?;
    fixture.store.execute_batch(
        "CREATE TRIGGER interrupt BEFORE INSERT ON cell_summaries
         WHEN EXISTS(SELECT 1 FROM writes) BEGIN SELECT raise(ABORT,'interrupted'); END;",
    )?;
    fixture.shared_change()?;
    let reply = fixture.run()?;
    assert_eq!(rows(&fixture.store)?, before);
    assert_eq!(fixture.writes()?, [] as [std::string::String; 0]);
    fixture.store.execute_batch("DROP TRIGGER interrupt")?;
    assert_eq!(fixture.run()?, reply);
    assert_eq!(fixture.writes()?.len(), before.len());
    Ok(())
}

#[test]
fn damaged_row_is_calculated_again() -> TestResult<()> {
    let fixture = Fixture::new()?;
    let before = rows(&fixture.store)?;
    for damage in [
        "summary=x'ff'",
        "commits=CAST(x'ff' AS TEXT)",
        "summary='wrong type'",
        "request=CAST(request AS BLOB)",
        "request=CAST(substr(request,1,length(request)-2) || x'ff' || '\"}' AS TEXT)",
    ] {
        let sql =
            format!("UPDATE cell_summaries SET {damage} WHERE json_extract(request,'$.rule')=?1");
        assert_eq!(fixture.store.execute(&sql, [RULE])?, 1);
        fixture.store.execute_batch("DELETE FROM writes")?;
        let _ = fixture.run()?;
        assert_eq!(before, rows(&fixture.store)?, "{damage}");
        assert_eq!(fixture.writes()?, [RULE], "{damage}");
    }
    assert_eq!(fixture.store.execute(
        "INSERT INTO cell_summaries SELECT CAST(request AS BLOB),program_version,summary_key,commits,summary
         FROM cell_summaries WHERE json_extract(request,'$.rule')=?1",
        [RULE],
    )?, 1);
    fixture.store.execute_batch("DELETE FROM writes")?;
    let _ = fixture.run()?;
    assert_eq!(rows(&fixture.store)?, before);
    assert_eq!(fixture.writes()?, [] as [String; 0]);
    let blobs: i64 = fixture.store.query_row(
        "SELECT count(*) FROM cell_summaries WHERE typeof(request)='blob'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(blobs, 0);
    Ok(())
}

#[test]
fn old_and_new_requests_coexist() -> TestResult<()> {
    let fixture = Fixture::new()?;
    let expected: Value = serde_json::from_slice(&fixture.run()?)?;
    assert_eq!(fixture.store.execute(
        "INSERT INTO cell_summaries SELECT ?1,program_version,summary_key,commits,?2 FROM cell_summaries LIMIT 1",
        params![OLD, b"[]"],
    )?, 1);
    let _ = fixture
        .store
        .execute("DELETE FROM cell_summaries WHERE request!=?1", [OLD])?;
    fixture.store.execute_batch("DELETE FROM writes")?;
    assert_eq!(serde_json::from_slice::<Value>(&fixture.run()?)?, expected);
    let old_count: i64 = fixture.store.query_row(
        "SELECT count(*) FROM cell_summaries WHERE request=?1",
        [OLD],
        |row| row.get(0),
    )?;
    assert_eq!(old_count, 0);
    assert!(fixture.writes()?.len() > 1);
    // Simulate the old program saving its result again after a rollback.
    let current = rows(&fixture.store)?;
    assert_eq!(fixture.store.execute(
        "INSERT INTO cell_summaries SELECT ?1,program_version,summary_key,commits,?2 FROM cell_summaries LIMIT 1",
        params![OLD, b"[]"],
    )?, 1);
    fixture.store.execute_batch("DELETE FROM writes")?;
    assert_eq!(serde_json::from_slice::<Value>(&fixture.run()?)?, expected);
    assert_eq!(rows(&fixture.store)?, current);
    assert_eq!(fixture.writes()?, [] as [String; 0]);
    let old: Vec<u8> = fixture.store.query_row(
        "SELECT summary FROM cell_summaries WHERE request=?1",
        [OLD],
        |row| row.get(0),
    )?;
    assert_eq!(old, b"[]");
    Ok(())
}
