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
use gix::ObjectId;
use gix::actor::SignatureRef;
use gix::objs::tree::EntryKind;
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
    ledger:  Connection,
    store:   Connection,
    initial: Value,
    root:    TempDir,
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

// Two source files expose a reader that returns only the first cell of each rule.
fn small_repository(repo: &Path) -> TestResult<String> {
    fs::create_dir_all(repo)?;
    let repository = gix::init(repo)?;
    fs::create_dir_all(repo.join("crates/zeta/src"))?;
    fs::create_dir_all(repo.join("docs/style"))?;
    let mut tree = repository.empty_tree().edit()?;
    for (path, text) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/zeta\"]\n"),
        (
            "crates/zeta/Cargo.toml",
            "[package]\nname = \"zeta\"\nversion = \"0.1.0\"\n",
        ),
        ("crates/zeta/src/lib.rs", "pub mod sample;\n"),
        ("crates/zeta/src/sample.rs", "pub fn example() {}\n"),
    ] {
        fs::write(repo.join(path), text)?;
        tree.upsert(path, EntryKind::Blob, repository.write_blob(text)?)?;
    }
    let author = SignatureRef {
        name:  "Queue Test".into(),
        email: "queue@example.invalid".into(),
        time:  "1 +0000",
    };
    Ok(repository
        .commit_as(
            author,
            author,
            "refs/heads/main",
            "Add zeta",
            tree.write()?,
            None::<ObjectId>,
        )?
        .to_string())
}

impl Fixture {
    fn new() -> TestResult<Self> {
        let root = test_process::private_directory("cell-rows-");
        let case = root.path().join("ordering");
        let repo = case.join("repo");
        let commit = small_repository(&repo)?;
        fs::create_dir(root.path().join("home"))?;
        fs::write(
            case.join("state.json"),
            r#"{
            "schema":1,"unit":{"staff_id":"101","branch":"main"},"branch_point":"main",
            "families":["names","modules"],"first_files":[],"unit_file_holders":{},
            "family_pilot_scopes":{"names":{"kind":"all_crates"},"modules":{"kind":"all_crates"}},
            "board":{"status":"available","reservations":[]}
        }"#,
        )?;
        for name in ["bindings", "fields", "items", "names", "types", "structure"] {
            let policy = if name == "structure" {
                "tier: D\nfamily: modules"
            } else {
                "tier: C\nfamily: names"
            };
            fs::write(
                repo.join(format!("docs/style/{name}.md")),
                format!("---\n{policy}\ninput_scope: file\n---\n\nCheck {name}.\n"),
            )?;
        }
        let ledger = Connection::open(case.join("ledger.sqlite"))?;
        ledger.execute_batch("PRAGMA synchronous=OFF; PRAGMA journal_mode=MEMORY; BEGIN")?;
        // Each generated trigger occupies one line. Only judgments and sync change in this ledger.
        let schema = include_str!("../src/ticket/extension/ledger.sql")
            .split_inclusive('\n')
            .filter(|line| {
                let Some(trigger) = line.strip_prefix("CREATE TRIGGER IF NOT EXISTS ") else {
                    return true;
                };
                trigger.starts_with("ledger_revision_judgments_insert ")
                    || trigger.starts_with("ledger_revision_sync_insert ")
                    || trigger.starts_with("ledger_revision_sync_update ")
            })
            .collect::<String>();
        ledger.execute_batch(&schema)?;
        ledger.execute_batch(
            "CREATE TABLE schema_version(version INTEGER NOT NULL);
             INSERT INTO schema_version VALUES(54);",
        )?;
        let _ = ledger.execute(
            "INSERT INTO sync(id,tip,style_branch) VALUES(1,?1,'refs/heads/main')",
            [commit],
        )?;
        ledger.execute_batch("COMMIT")?;
        Self::prepare(root, ledger)
    }

    fn ordering() -> TestResult<Self> {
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
        // Use the four recorded structure sites in listed_sites. The answer changes no source file.
        ledger.execute_batch("PRAGMA synchronous=OFF; DELETE FROM refill_candidates;")?;
        Self::prepare(root, ledger)
    }

    fn prepare(root: TempDir, ledger: Connection) -> TestResult<Self> {
        // Keep the WAL open and skip disk syncs only on the fixture connection.
        let directory = root.path().join("state/repo");
        fs::create_dir_all(&directory)?;
        let store = Connection::open(directory.join(FACT_DATABASE_NAME))?;
        store.execute_batch(
            "PRAGMA synchronous=OFF;
             PRAGMA journal_mode=WAL;
             CREATE TABLE writes(rule TEXT);",
        )?;
        let initial = serde_json::from_slice(&queue(root.path(), "state")?)?;
        store.execute_batch(
            "BEGIN;
             CREATE TRIGGER added AFTER INSERT ON cell_summaries BEGIN
               INSERT INTO writes VALUES(json_extract(NEW.request,'$.rule')); END;
             CREATE TRIGGER changed AFTER UPDATE ON cell_summaries BEGIN
               INSERT INTO writes VALUES(json_extract(NEW.request,'$.rule')); END;
             COMMIT;",
        )?;
        assert!(rows(&store)?.len() > 1);
        Ok(Self {
            ledger,
            store,
            initial,
            root,
        })
    }

    fn run(&self) -> TestResult<Vec<u8>> { queue(self.root.path(), "state") }

    fn answer(&self) -> TestResult<()> {
        let pin = self.initial["observed"]["rule_pins"][RULE]
            .as_str()
            .ok_or("missing pin")?;
        assert_eq!(self.ledger.execute(
            r#"INSERT INTO judgments(rule,rule_blob,input_scope,input_fingerprint,path,"commit",
               verdict,verdict_detail,ticket,worker,recorded_at,generation)
               SELECT ?1,?2,'module','changed','crates/zeta/src/lib.rs',tip,'clean','','91','reader',
                      '2026-12-24',0 FROM sync WHERE id=1"#,
            params![RULE, pin],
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
    let fixture = Fixture::ordering()?;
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
    for row in &before {
        let cells: Vec<Value> = serde_json::from_slice(&row.cells)?;
        assert!(cells.len() >= 2, "{}", row.rule);
    }
    fixture.answer()?;
    let root = fixture.root.path();
    // The clean reader checks that the queue creates the store on first use.
    let (reply, clean_reply) = thread::scope(|scope| {
        let reader = scope.spawn(|| queue(root, "clean").map_err(|error| error.to_string()));
        (fixture.run(), reader.join())
    });
    assert_eq!(reply?, clean_reply.map_err(|_| "clean reader failed")??);
    let clean = Connection::open(root.join("clean/repo").join(FACT_DATABASE_NAME))?;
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

fn check_damage(damage: &str) -> TestResult<()> {
    let fixture = Fixture::new()?;
    let before = rows(&fixture.store)?;
    assert!(before.len() > 5);
    let sql = format!("UPDATE cell_summaries SET {damage} WHERE json_extract(request,'$.rule')=?1");
    assert_eq!(fixture.store.execute(&sql, [RULE])?, 1, "{damage}");
    fixture.store.execute_batch("DELETE FROM writes")?;
    let _ = fixture.run()?;
    assert_eq!(before, rows(&fixture.store)?);
    assert_eq!(fixture.writes()?, [RULE]);
    Ok(())
}

#[test]
fn damaged_row_is_calculated_again() -> TestResult<()> { check_damage("summary=x'ff'") }

#[test]
fn invalid_commit_text_replaces_one_row() -> TestResult<()> {
    check_damage("commits=CAST(x'ff' AS TEXT)")
}

#[test]
fn text_summary_replaces_one_row() -> TestResult<()> { check_damage("summary='wrong type'") }

#[test]
fn blob_request_replaces_one_row() -> TestResult<()> {
    check_damage("request=CAST(request AS BLOB)")
}

#[test]
fn invalid_request_text_replaces_one_row() -> TestResult<()> {
    check_damage("request=CAST(substr(request,1,length(request)-2) || x'ff' || '\"}' AS TEXT)")
}

#[test]
fn duplicate_blob_request_preserves_the_text_row() -> TestResult<()> {
    let fixture = Fixture::new()?;
    let before = rows(&fixture.store)?;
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
    assert_eq!(fixture.store.execute(
        "INSERT INTO cell_summaries SELECT ?1,program_version,summary_key,commits,?2 FROM cell_summaries LIMIT 1",
        params![OLD, b"[]"],
    )?, 1);
    let _ = fixture
        .store
        .execute("DELETE FROM cell_summaries WHERE request!=?1", [OLD])?;
    fixture.store.execute_batch("DELETE FROM writes")?;
    assert_eq!(
        serde_json::from_slice::<Value>(&fixture.run()?)?,
        fixture.initial
    );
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
    assert_eq!(
        serde_json::from_slice::<Value>(&fixture.run()?)?,
        fixture.initial
    );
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
