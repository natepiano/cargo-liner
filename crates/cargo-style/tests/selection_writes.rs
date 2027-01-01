//! Measure writes when the selector reuses cells and follow results.

#[path = "../src/cache_constants.rs"]
mod cache_constants;
#[path = "support/next_command.rs"]
mod next_command;
#[path = "../src/stage_times_constants.rs"]
mod stage_times_constants;
mod support;

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use cache_constants::FACT_DATABASE_NAME;
use cache_constants::PARSE_COUNT_ENV;
use rusqlite::Connection;
use rusqlite::params;
use serde::Deserialize;
use serde_json::Value;
use stage_times_constants::STAGE_TIMES_ENV;
use stage_times_constants::STAGE_TIMES_SCHEMA;
use support::TestResult;
use support::parity::STATE_DIRECTORY;
use support::parity::test_process;
use tempfile::TempDir;

#[derive(Deserialize)]
struct Case {
    name: String,
    unit: String,
}

struct Selection {
    root:      TempDir,
    directory: PathBuf,
    unit:      String,
    ledger:    Connection,
}

#[derive(Debug, PartialEq, Eq)]
struct MarkedRow {
    id:      i64,
    request: String,
    key:     String,
    mark:    String,
}

#[derive(Debug, PartialEq, Eq)]
struct Projection {
    request: String,
    key:     String,
    cells:   Vec<u8>,
}

impl Selection {
    fn restore(group: &str) -> TestResult<Self> {
        let root = test_process::private_directory("selection-writes-");
        fs::create_dir(root.path().join("home"))?;
        let output = support::restore(root.path(), &format!("next/{group}"))?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let cases: Vec<Case> = serde_json::from_slice(&output.stdout)?;
        let case = cases.into_iter().next().ok_or("missing selection case")?;
        let directory = root.path().join(case.name);
        let ledger = Connection::open(directory.join("ledger.sqlite"))?;
        // Fixtures can include revision triggers. Start each case at the same revision.
        ledger.execute_batch(
            "CREATE TABLE IF NOT EXISTS ledger_revision(id INTEGER PRIMARY KEY, revision INTEGER NOT NULL);
             INSERT OR REPLACE INTO ledger_revision VALUES(1,1);",
        )?;
        Ok(Self {
            root,
            directory,
            unit: case.unit,
            ledger,
        })
    }

    fn command(&self, command: &mut Command, store: &str) -> TestResult<Vec<u8>> {
        let root = self.root.path();
        next_command::prepare(command, root, &self.directory, &self.unit)?;
        let output = test_process::output(
            command
                .env_remove(PARSE_COUNT_ENV)
                .env(STATE_DIRECTORY, root.join(store)),
        )?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    }

    fn change(&self, sql: &str, pin: &str) -> TestResult<()> {
        let mut statement = self.ledger.prepare(sql)?;
        let parameters = std::iter::repeat_n(pin, statement.parameter_count());
        let _ = statement.execute(rusqlite::params_from_iter(parameters))?;
        Ok(())
    }

    fn next(&self, store: &str) -> TestResult<Vec<u8>> {
        self.command(&mut Command::new(env!("CARGO_BIN_EXE_cargo-style")), store)
    }

    fn store(&self) -> TestResult<Connection> { self.open_store("store") }

    fn open_store(&self, name: &str) -> TestResult<Connection> {
        Ok(Connection::open(
            self.root
                .path()
                .join(name)
                .join("repo")
                .join(FACT_DATABASE_NAME),
        )?)
    }

    fn projections(&self, name: &str) -> TestResult<Vec<Projection>> {
        let store = self.open_store(name)?;
        let mut query = store
            .prepare("SELECT request,summary_key,summary FROM cell_summaries ORDER BY request")?;
        Ok(query
            .query_map([], |row| {
                Ok(Projection {
                    request: row.get(0)?,
                    key:     row.get(1)?,
                    cells:   row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn marked_rows(&self) -> TestResult<Vec<MarkedRow>> {
        let store = self.store()?;
        let mut query = store.prepare(
            "SELECT rowid,request,summary_key,mark FROM cell_summaries ORDER BY request",
        )?;
        Ok(query
            .query_map([], |row| {
                Ok(MarkedRow {
                    id:      row.get(0)?,
                    request: row.get(1)?,
                    key:     row.get(2)?,
                    mark:    row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}

#[test]
fn ticket_and_finding_changes_preserve_the_stored_row() -> TestResult<()> {
    let selection = Selection::restore("selected")?;
    let reply: Value = serde_json::from_slice(&selection.next("store")?)?;
    let rule = "local:docs/style/names.md";
    let pin = reply["observed"]["rule_pins"][rule]
        .as_str()
        .ok_or("missing rule pin")?;
    // A replacement loses the mark. A payload update clears it even if the bytes stay equal.
    selection.store()?.execute_batch(
        "ALTER TABLE cell_summaries ADD COLUMN mark TEXT;
         UPDATE cell_summaries SET mark = summary_key;
         CREATE TRIGGER summary_write AFTER UPDATE OF summary ON cell_summaries
         BEGIN UPDATE cell_summaries SET mark=NULL WHERE rowid=NEW.rowid; END;",
    )?;
    let before = selection.marked_rows()?;
    assert!(before.len() > 1);
    assert!(before.iter().all(|row| row.mark == row.key));
    let changes = [
        ("new ticket", "INSERT INTO tickets(id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,
                             state,branch,checkpoint,created_at,updated_at)
         VALUES('91','peer','read','names','','crates/alpha','[]','[]','[]','{}',
                'queued','','','2026-01-01','2026-01-01')"),
        ("dropped ticket", "UPDATE tickets SET state='dropped' WHERE id='91'"),
        ("new finding", "INSERT INTO held_findings(finding_id,rule,path,line,text,kind,before,after,
                                               rule_blob,ticket,state,proposal,created_at,updated_at)
                     VALUES('new','local:docs/style/names.md','crates/alpha/src/lib.rs',1,
                            'item','rename','item','new_item',?1,'91','unfiled','','2026-01-01','2026-01-01')"),
    ];
    for (change, sql) in changes {
        selection.change(sql, pin)?;
        let _ = selection.next("store")?;
        assert_eq!(selection.marked_rows()?, before, "{change}");
    }
    Ok(())
}

#[test]
fn each_coverage_input_invalidates_cells_at_the_same_revision() -> TestResult<()> {
    let selection = Selection::restore("selected")?;
    let reply: Value = serde_json::from_slice(&selection.next("store")?)?;
    let rule = "local:docs/style/names.md";
    let path = "crates/alpha/src/lib.rs";
    let pin = reply["observed"]["rule_pins"][rule]
        .as_str()
        .ok_or("missing rule pin")?;
    let tip: String = selection
        .ledger
        .query_row("SELECT tip FROM sync WHERE id=1", [], |row| row.get(0))?;
    let blob = support::git(
        &selection.directory.join("repo"),
        &["rev-parse", &format!("{tip}:{path}")],
    )?;
    for (group, sql, parameters) in [
        (
            "branch",
            "UPDATE sync SET style_branch='refs/heads/main'",
            params![],
        ),
        (
            "judgment",
            "INSERT INTO judgments(rule,rule_blob,input_scope,input_fingerprint,path,
                         \"commit\",verdict,verdict_detail,ticket,worker,recorded_at,generation)
             VALUES(?1,?2,'file',?3,?4,?5,'clean','','91','reader','2026-01-01',
                    coalesce((SELECT generation FROM rule_generations WHERE rule=?1),0))",
            params![rule, pin, blob, path, tip],
        ),
        (
            "generation",
            "INSERT INTO rule_generations(rule,rule_blob,generation)
                        VALUES(?1,?2,1)
                        ON CONFLICT(rule) DO UPDATE SET generation=generation+1",
            params![rule, pin],
        ),
        (
            "lint",
            "INSERT INTO lint_runs(tip,tree,tool,scope,config_hash,passed,
                                        diagnostics_json,rule_blobs_json)
                  SELECT tip,'tree','clippy','workspace','config',1,'{}','{}' FROM sync",
            params![],
        ),
    ] {
        let before = selection.projections("store")?;
        let _ = selection.ledger.execute(sql, parameters)?;
        selection
            .ledger
            .execute_batch("UPDATE ledger_revision SET revision=1")?;
        let warm = selection.next("store")?;
        assert_eq!(warm, selection.next(group)?, "{group}");
        let after = selection.projections("store")?;
        assert_eq!(after, selection.projections(group)?, "{group}");
        assert!(before.len() > 1);
        assert_eq!(before.len(), after.len(), "{group}");
        let local = matches!(group, "judgment" | "generation");
        let mut changed = 0;
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(old.request, new.request, "{group}");
            let request: Value = serde_json::from_str(&new.request)?;
            if local && request["rule"] != rule {
                assert_eq!(old, new, "{group}");
                continue;
            }
            assert_ne!(old.key, new.key, "{group} {}", new.request);
            changed += 1;
            if !local {
                continue;
            }
            let cells: Vec<Value> = serde_json::from_slice(&new.cells)?;
            let cell = cells
                .iter()
                .find(|cell| cell["rule"] == rule && cell["path"] == path)
                .ok_or("missing judgment cell")?;
            let expected = if group == "judgment" {
                "current"
            } else {
                "stale"
            };
            assert_eq!(cell["state"], expected, "{group}");
        }
        assert_eq!(changed, if local { 1 } else { before.len() }, "{group}");
    }
    Ok(())
}

const WRITE_CALLS: &str = "trace=write,writev,pwrite64,pwritev,pwritev2";

#[derive(Clone, Copy)]
enum WriteTrace {
    Available,
    Unavailable,
}

#[derive(Clone, Copy)]
enum ExpectedMemo {
    Fresh,
    Hit,
}

fn probe_trace() -> WriteTrace {
    let available = cfg!(target_os = "linux")
        && Command::new("strace")
            .args([
                "-yy",
                "-f",
                "-e",
                WRITE_CALLS,
                "-o",
                "/dev/null",
                "--",
                "true",
            ])
            .output()
            .is_ok_and(|output| output.status.success());
    if available {
        WriteTrace::Available
    } else {
        eprintln!("Skip the write observation. strace cannot trace a child process.");
        WriteTrace::Unavailable
    }
}

impl Selection {
    fn unrelated_commit(&self) -> TestResult<String> {
        let repo = self.directory.join("repo");
        fs::write(repo.join("unrelated.txt"), "unrelated change\n")?;
        let _ = support::git(&repo, &["add", "--", "unrelated.txt"])?;
        let _ = support::git(
            &repo,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "Add an unrelated file",
            ],
        )?;
        let tip = support::git(&repo, &["rev-parse", "HEAD"])?;
        for branch in ["refs/heads/main", "refs/heads/style/main"] {
            let _ = support::git(&repo, &["update-ref", branch, &tip])?;
        }
        self.change("UPDATE sync SET tip=?1", &tip)?;
        Ok(tip)
    }

    fn follow(&self, name: &str, trace: WriteTrace, expected: ExpectedMemo) -> TestResult<Vec<u8>> {
        let root = self.root.path();
        let reports = root.join(name);
        fs::create_dir(&reports)?;
        let file = root.join(format!("{name}.trace"));
        let binary = env!("CARGO_BIN_EXE_cargo-style");
        let mut command = if matches!(trace, WriteTrace::Available) {
            let mut command = Command::new("strace");
            command
                .args(["-yy", "-f", "-e", WRITE_CALLS, "-s", "128", "-o"])
                .arg(&file)
                .arg("--")
                .arg(binary);
            command
        } else {
            Command::new(binary)
        };
        let reply = self.command(command.env(STAGE_TIMES_ENV, &reports), "store")?;
        if matches!(expected, ExpectedMemo::Hit) {
            let report = fs::read_dir(reports)?
                .next()
                .ok_or("missing stage report")??;
            let stages: Value = serde_json::from_slice(&fs::read(report.path())?)?;
            assert_eq!(stages["schema"], STAGE_TIMES_SCHEMA);
            let counts = &stages["reuse"]["follow_memos"];
            let hits = counts["hits"].as_u64().ok_or("missing hit count")?;
            let misses = counts["misses"].as_u64().ok_or("missing miss count")?;
            assert_eq!(misses, 0, "{name}");
            let stored: u32 =
                self.store()?
                    .query_row("SELECT count(*) FROM follow_memos", [], |row| row.get(0))?;
            assert!(hits > 0 && hits == u64::from(stored));
        }
        if matches!(trace, WriteTrace::Available) {
            // A cold call must show the anonymous file that stores a fresh memo.
            let writes = fs::read_to_string(file)?;
            // The test runner also sends stdout and stderr to anonymous files.
            let mut temporary = writes.lines().filter(|line| {
                line.contains("(deleted)")
                    && line.split_once('(').is_some_and(|(_, args)| {
                        !matches!(args.split(['<', ',']).next(), Some("1" | "2"))
                    })
            });
            match expected {
                ExpectedMemo::Fresh => assert!(
                    temporary.any(|line| line.contains(r#"{\"anchor\":"#)),
                    "{name}"
                ),
                ExpectedMemo::Hit => {
                    for line in temporary {
                        assert!(
                            !line.contains(r#"{\"anchor\":"#)
                                && !line.contains(r#"{\"status\":\"refused\""#)
                                && !line.contains(r#"{\"status\":\"not_proven\""#),
                            "{name}: {line}"
                        );
                    }
                },
            }
        }
        Ok(reply)
    }
}

#[test]
fn a_follow_hit_writes_no_memo_to_a_temporary_file() -> TestResult<()> {
    let selection = Selection::restore("left-missing-declaration")?;
    let trace = probe_trace();
    let cold = selection.follow("cold", trace, ExpectedMemo::Fresh)?;
    let warm = selection.follow("warm", trace, ExpectedMemo::Hit)?;
    assert_eq!(warm, cold);

    // A replacement loses the mark. An update of either payload clears it.
    selection.store()?.execute_batch(
        "ALTER TABLE follow_memos ADD COLUMN mark TEXT;
         UPDATE follow_memos SET mark=memo_key;
         CREATE TRIGGER payload_write AFTER UPDATE OF reads,result ON follow_memos
         BEGIN UPDATE follow_memos SET mark=NULL WHERE rowid=NEW.rowid; END;",
    )?;
    let tip = selection.unrelated_commit()?;
    let advanced = selection.follow("advanced", trace, ExpectedMemo::Hit)?;
    assert_eq!(advanced, selection.next("empty")?);
    let unchanged: bool = selection.store()?.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM follow_memos WHERE tip!=?1 OR mark IS NOT memo_key)",
        [&tip],
        |row| row.get(0),
    )?;
    assert!(unchanged);
    assert_eq!(
        selection.follow("repeated", trace, ExpectedMemo::Hit)?,
        advanced
    );
    Ok(())
}
