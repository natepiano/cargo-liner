//! Check independent ticket writes and writes in the caller's transaction.

#[path = "support/bulk.rs"]
mod bulk;
// The extension is a separate workspace. cargo fmt follows this module,
// so it checks the extension files. Nothing compiles it.
#[cfg(false)]
#[path = "../src/ticket/extension/extension.rs"]
mod extension;
#[path = "support/git_command.rs"]
mod git_command;
#[path = "support/host.rs"]
mod host;
#[path = "support/process.rs"]
mod process;
#[path = "support/test_files.rs"]
mod test_files;
#[path = "support/ticket_fixture.rs"]
mod ticket_fixture;
#[path = "support/yield_couplings.rs"]
mod yield_couplings;
#[path = "support/yield_decisions.rs"]
mod yield_decisions;

use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;

use cargo_berth_test_support::FixtureCommand;
use cargo_berth_test_support::fixture_output_with_deadline;
use cargo_berth_test_support::fixture_tempdir;
use process::TestResult;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;
use ticket_fixture::SCHEMA;
use ticket_fixture::draft;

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

fn extension_target() -> PathBuf { Path::new(env!("CARGO_TARGET_TMPDIR")).join("ticket-extension") }

#[test]
fn installed_extension_respects_host_transactions() -> TestResult<()> {
    if let Some(root) = std::env::var_os(host::CLAIM_ROOT_ENV) {
        return host::hold_claim(Path::new(&root));
    }
    let root = fixture_tempdir("ticket-host-");
    let database = root.path().join("ledger.sqlite");
    {
        let ledger = Connection::open(&database)?;
        ledger.execute_batch(SCHEMA)?;
        ledger.execute_batch(
            "CREATE TABLE rule_candidates(ticket,unit,path,line,idea,created_at,
                PRIMARY KEY(ticket,path,line,idea));
             CREATE TABLE listed_rules(rule,rule_blob,tip,PRIMARY KEY(rule,rule_blob,tip));
             CREATE TABLE listed_sites(rule,rule_blob,tip,path,line,text,
                PRIMARY KEY(rule,rule_blob,tip,path,line,text),
                FOREIGN KEY(rule,rule_blob,tip) REFERENCES listed_rules ON DELETE CASCADE);",
        )?;
    }
    let mut build = FixtureCommand::new(env!("CARGO"));
    build
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--locked",
            "--manifest-path",
            "src/ticket/extension/Cargo.toml",
            "--target-dir",
        ])
        .arg(extension_target());
    let build_output = fixture_output_with_deadline(&mut build, Duration::from_secs(180))?;
    assert!(
        build_output.status.success(),
        "{}",
        String::from_utf8_lossy(&build_output.stderr)
    );
    let filename = format!("libcargo_style_ticket{}", std::env::consts::DLL_SUFFIX);
    let library = extension_target().join("debug").join(&filename);
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut install = FixtureCommand::new("python3");
    install
        .args(["-I", "-B", "-S"])
        .env("HOME", root.path())
        .arg(manifest.join("tests/ticket_install.py"))
        .arg(manifest.join("../.."))
        .arg(env!("CARGO_BIN_EXE_cargo-style"))
        .arg(&library)
        .arg(&database)
        .env("PYTHONDONTWRITEBYTECODE", "1");
    let installed = fixture_output_with_deadline(&mut install, Duration::from_secs(60))?;
    println!("{}", String::from_utf8_lossy(&installed.stdout));
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    host::check(root.path())?;
    Ok(())
}

#[test]
fn ticket_extension_clippy() -> TestResult<()> {
    let mut lint = FixtureCommand::new(env!("CARGO"));
    lint.current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "clippy",
            "--locked",
            "--message-format=short",
            "--manifest-path",
            "src/ticket/extension/Cargo.toml",
            "--target-dir",
        ])
        .arg(extension_target())
        .args(["--", "-D", "warnings"]);
    let checked = fixture_output_with_deadline(&mut lint, Duration::from_secs(180))?;
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    Ok(())
}

fn assignment(branch: &str) -> Value {
    json!({
        "id":"1", "branch":branch, "tip":"", "recorded_at":"now",
        "plan":json!({"base":"start","paths":[["src/lib.rs","edit"]],"moves":[],
                      "names":[],"attributes":false,"roots":[]}).to_string(),
        "predecessors":{}
    })
}

#[test]
fn ticket_assignment_rechecks_peers_and_batch_before_release() -> TestResult<()> {
    let root = fixture_tempdir("ticket-assignment-");
    let database = root.path().join("ledger.sqlite");
    let ledger = Connection::open(&database)?;
    ledger.execute_batch(SCHEMA)?;
    successful(&call(&database, "add", &draft())?)?;
    ledger.execute_batch(
        "INSERT INTO blocked_finding_needs VALUES('finding','src/other.rs');
         INSERT INTO tickets(id,unit,state,base) VALUES('2','names','assigned','');",
    )?;
    let mut request = assignment("refs/heads/first");
    request["tip"] = json!("tip");
    request["predecessors"] = json!({"2":"peer", "3":null});
    assert!(!call(&database, "assign", &request)?.status.success());
    let unchanged: (String, i64, i64) = ledger.query_row(
        "SELECT base,(SELECT count(*) FROM ticket_reservations),
         (SELECT count(*) FROM blocked_finding_needs) FROM tickets WHERE id='2'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(unchanged, (String::new(), 0, 1));
    request["predecessors"] = json!({"2":"peer"});
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&database, "assign", &request)?)?["status"],
            status
        );
    }
    let rows: (String, String, String, String, String) = ledger.query_row(
        "SELECT t.base,p.base,n.path,r.plan,h.predecessor FROM tickets t
         JOIN ticket_predecessors h ON h.ticket=t.id JOIN tickets p ON p.id=h.predecessor
         JOIN ticket_reservations r ON r.ticket=t.id CROSS JOIN finding_needs n",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    assert_eq!(
        rows,
        (
            "tip".into(),
            "peer".into(),
            "src/other.rs".into(),
            request["plan"].as_str().ok_or("missing plan")?.into(),
            "2".into()
        )
    );
    let mut release = json!({"id":"1","state":"assigned","batch":"wrong","recorded_at":"later"});
    assert!(!call(&database, "recover", &release)?.status.success());
    release["batch"] = json!("batch");
    ledger.execute_batch("INSERT INTO ticket_publications VALUES('1')")?;
    assert!(!call(&database, "recover", &release)?.status.success());
    ledger.execute_batch("DELETE FROM ticket_publications")?;
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&database, "recover", &release)?)?["status"],
            status
        );
    }
    let owner: String = ledger.query_row("SELECT build_ticket FROM held_findings", [], |row| {
        row.get(0)
    })?;
    assert_eq!(owner, "");
    Ok(())
}

#[test]
fn ticket_assignment_race_keeps_one_branch_and_first_base() -> TestResult<()> {
    let root = fixture_tempdir("ticket-race-");
    let database = root.path().join("ledger.sqlite");
    let ledger = Connection::open(&database)?;
    ledger.execute_batch(SCHEMA)?;
    successful(&call(&database, "add", &draft())?)?;
    let mut command = FixtureCommand::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .args(["ticket", "assign", "--repo", ".", "--ledger"])
        .arg(&database);
    let first = process::start(&mut command)?;
    let second = process::start(&mut command)?;
    let a = serde_json::to_vec(&assignment("refs/heads/a"))?;
    let b = serde_json::to_vec(&assignment("refs/heads/b"))?;
    let (left, right) = std::thread::scope(|scope| {
        let left = scope.spawn(|| first.output_with_input(&a));
        let right = second.output_with_input(&b);
        (left.join(), right)
    });
    let won = left
        .map_err(|_| "assignment thread failed")??
        .status
        .success();
    assert_ne!(won, right?.status.success());
    let branch = if won { "refs/heads/a" } else { "refs/heads/b" };
    let mut base =
        json!({"id":"1","branch":"refs/heads/stale","base":"initial","recorded_at":"now"});
    assert!(!call(&database, "base", &base)?.status.success());
    base["branch"] = json!(branch);
    for tip in ["initial", "later"] {
        base["base"] = json!(tip);
        assert_eq!(
            successful(&call(&database, "base", &base)?)?["base"],
            "initial"
        );
    }
    let drop = json!({"id":"1","state":"assigned","recorded_at":"later"});
    assert_eq!(
        successful(&call(&database, "drop", &drop)?)?["status"],
        "applied"
    );
    Ok(())
}

const HOLD_COLUMNS: &str = "
    ALTER TABLE held_findings ADD COLUMN moved_from TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN anchor_commit TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN line INTEGER DEFAULT 1;
    ALTER TABLE held_findings ADD COLUMN text TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN followed_from TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN followed_from_line INTEGER DEFAULT 0;
    ALTER TABLE held_findings ADD COLUMN followed_at TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN followed_from_commit TEXT DEFAULT '';
    CREATE TABLE fold_withdrawals(finding_id TEXT PRIMARY KEY,unfolded_at TEXT NOT NULL);
";

fn edit_fixture(database: &Path) -> TestResult<Connection> {
    let db = Connection::open(database)?;
    db.execute_batch(SCHEMA)?;
    successful(&call(database, "add", &draft())?)?;
    successful(&call(database, "assign", &assignment("refs/heads/test"))?)?;
    db.execute_batch(r#"
        CREATE TABLE ticket_yields(ticket,path,recorded_at,PRIMARY KEY(ticket,path));
        CREATE TABLE ticket_finding_yields(ticket,finding_id,reason,recorded_at,PRIMARY KEY(ticket,finding_id));
        CREATE TABLE ticket_widened_paths(ticket,path,reason,widened_by,widened_at,PRIMARY KEY(ticket,path));
        CREATE TABLE judgments(ticket,path);
        CREATE TABLE bulk_refusals(finding_id,ticket,reason,at,PRIMARY KEY(finding_id,ticket));
        CREATE TABLE rename_dispositions(finding_id PRIMARY KEY,name,line,text,kind,reason);
        ALTER TABLE held_findings ADD COLUMN ticket TEXT DEFAULT '';
        INSERT INTO held_findings VALUES('b','rule','b.rs','filed','proposal.md','1','',''),
        ('c','rule','c.rs','filed','proposal.md','1','',''),('d','other','d.rs','filed','other.md','1','','');
        ALTER TABLE held_findings ADD COLUMN duplicate_of TEXT DEFAULT '';
        INSERT INTO ticket_proposals VALUES('1','other.md');
        UPDATE tickets SET finding_ids='["finding","b","c","d"]', rules='["rule","other"]',
            rule_blobs='{"rule":"one","other":"two"}';
    "#)?;
    Ok(db)
}

fn edit(edit: &Value) -> Value {
    json!({"id":"1","revision":1,"recorded_at":"now","edit":edit,
        "plan":json!({"base":"start","paths":[["d.rs","edit"]]}).to_string()})
}

#[test]
fn ticket_edit_closure_replaces_primary_and_preserves_pins() -> TestResult<()> {
    let root = fixture_tempdir("ticket-closure-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    let mut request = edit(&json!({"action":"yield-findings","named":["finding"],
        "paths":{"finding":["x"],"b":["x","y"],"c":["y"],"d":["y"]}}));
    assert!(!call(&path, "yield-findings", &request)?.status.success());
    request["edit"]["paths"]["d"] = json!(["z"]);
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "yield-findings", &request)?)?["status"],
            status
        );
    }
    let result: (String, String, String, String) = db.query_row(
        "SELECT proposal,rules,rule_blobs,finding_ids FROM tickets",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    assert_eq!(
        result,
        (
            "other.md".into(),
            r#"["other"]"#.into(),
            r#"{"other": "two"}"#.into(),
            r#"["d"]"#.into()
        )
    );
    let reason: String = db.query_row(
        "SELECT reason FROM ticket_finding_yields WHERE finding_id='c'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(reason, "coupled through y");
    Ok(())
}

#[test]
fn ticket_edit_widen_checks_approval_and_reservation() -> TestResult<()> {
    let root = fixture_tempdir("ticket-widen-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    let mut request = edit(
        &json!({"action":"widen","paths":["extra.rs"],"reason":"test","by":"writer","approved":false,"allowed":[]}),
    );
    request["plan"] = json!(r#"{"base":"start","paths":[["extra.rs","edit"]]}"#);
    assert!(!call(&path, "widen", &request)?.status.success());
    request["edit"]["approved"] = json!(true);
    request["revision"] = json!(0);
    assert!(!call(&path, "widen", &request)?.status.success());
    request["revision"] = json!(1);
    assert_eq!(
        successful(&call(&path, "widen", &request)?)?["status"],
        "applied"
    );
    request["edit"]["reason"] = json!("different");
    assert!(!call(&path, "widen", &request)?.status.success());
    let plan: String = db.query_row("SELECT plan FROM ticket_reservations", [], |r| r.get(0))?;
    assert_eq!(request["plan"], plan);
    Ok(())
}

#[test]
fn ticket_edit_path_and_refusal_keep_decisions() -> TestResult<()> {
    let root = fixture_tempdir("ticket-refuse-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    db.execute_batch("INSERT INTO judgments VALUES('1','b.rs');")?;
    let request = edit(&json!({"action":"yield-path","path":"b.rs"}));
    successful(&call(&path, "yield-path", &request)?)?;
    let remaining: String = db.query_row("SELECT finding_ids FROM tickets", [], |r| r.get(0))?;
    assert_eq!(remaining, r#"["finding", "c", "d"]"#);
    let mut release = edit(
        &json!({"action":"refuse","entries":[{"identity":"c","reason":"first"},{"identity":"finding","reason":"second"}],
        "decision_rules":{"proposal.md":"rule","other.md":"other"}}),
    );
    assert!(!call(&path, "refuse", &release)?.status.success());
    release["edit"]["decision_rules"] = Value::Null;
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "refuse", &release)?)?["status"],
            status
        );
    }
    let rows:(i64,i64,String)=db.query_row("SELECT (SELECT count(*) FROM judgments),(SELECT count(*) FROM held_findings WHERE build_ticket='1'),(SELECT group_concat(finding_id) FROM (SELECT finding_id FROM bulk_refusals ORDER BY finding_id))",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert_eq!(rows, (0, 1, "c,finding".into()));
    Ok(())
}

#[test]
fn path_yield_drops_a_decision_without_findings() -> TestResult<()> {
    let root = fixture_tempdir("ticket-path-decision-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    let request = edit(&json!({"action":"yield-path","path":"d.rs"}));
    successful(&call(&path, "yield-path", &request)?)?;
    let kept: (String, String, String) = db.query_row(
        "SELECT rules,rule_blobs,(SELECT group_concat(proposal) FROM ticket_proposals)
         FROM tickets",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(
        kept,
        (
            r#"["rule"]"#.into(),
            r#"{"rule": "one"}"#.into(),
            "proposal.md".into()
        )
    );
    // The refusal checks each decision that the ticket still lists.
    let refusal = edit(
        &json!({"action":"refuse","entries":[{"identity":"c","reason":"first"}],
        "decision_rules":{"proposal.md":"rule"}}),
    );
    successful(&call(&path, "refuse", &refusal)?)?;
    Ok(())
}

#[test]
fn path_yield_that_keeps_only_waived_findings_names_the_drop_command() -> TestResult<()> {
    let root = fixture_tempdir("ticket-path-waived-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    db.execute_batch("UPDATE held_findings SET state='waived' WHERE finding_id!='b'")?;
    let request = json!({"operation":"yield_path","id":"1","path":"b.rs"});
    let output = call(&path, "yield-path", &request)?;
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "1: b.rs holds every finding the ticket has left; drop the ticket with style_ledger.py ticket drop"
    );
    Ok(())
}

#[test]
fn path_yield_leaves_one_live_finding_for_each_member_that_is_held_again() -> TestResult<()> {
    let root = fixture_tempdir("ticket-path-fold-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    db.execute_batch(HOLD_COLUMNS)?;
    db.execute_batch(
        r#"
        ALTER TABLE held_findings ADD COLUMN withdrawn_by INTEGER DEFAULT 0;
        ALTER TABLE held_findings ADD COLUMN declaration_gone_at TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN built_at TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN kind TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN before TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN after TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN rule_blob TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN created_at TEXT DEFAULT '';
        CREATE TABLE rule_body_withdrawals(finding_id PRIMARY KEY,rule_blob);
        UPDATE tickets SET kind='read',files='["a_tests.rs"]',finding_ids='[]';
        INSERT INTO held_findings(finding_id,rule,path,state,proposal,build_ticket,updated_at,ticket,duplicate_of)
        VALUES('fold','rule','a_tests.rs','unfiled','','','old','1',''),
        ('earlier-fold','rule','a_tests.rs','withdrawn','','','old','1','fold'),
        ('own','rule','a_tests.rs','withdrawn','','','old','1','fold'),
        ('other-ticket','rule','a_tests.rs','withdrawn','','','old','2','fold'),
        ('other-ticket-filed','rule','a_tests.rs','withdrawn','proposal.md','','old','2','fold'),
        ('other-ticket-earlier','rule','a_tests.rs','withdrawn','','','old','2','earlier-fold'),
        ('other-path','rule','moved_tests.rs','withdrawn','','','old','1','fold');
        UPDATE held_findings SET line=3 WHERE finding_id='own';
        UPDATE held_findings SET line=7 WHERE finding_id='other-ticket';
    "#,
    )?;
    let request = edit(&json!({"action":"yield-path","path":"a_tests.rs"}));
    successful(&call(&path, "yield-path", &request)?)?;
    let findings: String = db.query_row(
        "SELECT json_group_array(json_array(finding_id,state,duplicate_of)) FROM
         (SELECT * FROM held_findings WHERE path LIKE '%_tests.rs' ORDER BY finding_id)",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&findings)?,
        json!([
            ["other-path", "unfiled", ""],
            ["other-ticket", "unfiled", ""],
            ["other-ticket-earlier", "unfiled", ""],
            ["other-ticket-filed", "filed", ""]
        ])
    );

    // The ledger extension selects "new" for a free identity and "take_over" for a stored one.
    let new = json!({"new": {
        "rule": "rule", "rule_blob": "", "kind": "restructure", "before": "", "after": ""
    }});
    for (identity, line, change) in [("own", 3, new), ("other-ticket", 7, json!("take_over"))] {
        let request = json!({
            "revision": 1, "identity": identity, "ticket": "3", "anchor": "base",
            "path": "a_tests.rs", "line": line, "text": "", "recorded_at": "later",
            "change": change
        });
        successful(&call(&path, "hold", &request)?)?;
    }
    let held: String = db.query_row(
        "SELECT json_group_array(json_array(line,finding_id,state,ticket)) FROM
         (SELECT * FROM held_findings WHERE line IN (3,7) ORDER BY line)",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        serde_json::from_str::<Value>(&held)?,
        json!([
            [3, "own", "unfiled", "3"],
            [7, "other-ticket", "unfiled", "3"]
        ])
    );
    Ok(())
}

fn publication_fixture(path: &Path) -> TestResult<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(SCHEMA)?;
    successful(&call(path, "add", &draft())?)?;
    successful(&call(path, "assign", &assignment("refs/heads/test"))?)?;
    db.execute_batch("
        DROP TABLE ticket_publications;
        CREATE TABLE ticket_publications(ticket PRIMARY KEY,branch UNIQUE,parent,candidate,index_paths,session_dir,phase);
        ALTER TABLE tickets ADD COLUMN reservation_session_dir TEXT DEFAULT '';
        ALTER TABLE tickets ADD COLUMN reservation_phase TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN withdrawn_by INTEGER DEFAULT 0;
        ALTER TABLE held_findings ADD COLUMN duplicate_of TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN declaration_gone_at TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN built_at TEXT DEFAULT '';
        CREATE TABLE rule_body_withdrawals(finding_id PRIMARY KEY,rule_blob);
        CREATE TRIGGER publication_revision AFTER INSERT ON ticket_publications BEGIN
            UPDATE ledger_revision SET revision=revision+1;
        END;
    ")?;
    Ok(db)
}

#[test]
fn hold_reopens_only_a_finding_without_a_standing_withdrawal() -> TestResult<()> {
    let root = fixture_tempdir("ticket-hold-again-");
    let path = root.path().join("db");
    let db = publication_fixture(&path)?;
    db.execute_batch(HOLD_COLUMNS)?;
    db.execute_batch(
        "ALTER TABLE held_findings ADD COLUMN ticket TEXT DEFAULT '';
         INSERT INTO held_findings(finding_id,rule,path,state,proposal,build_ticket,updated_at,
             withdrawn_by,duplicate_of,declaration_gone_at,ticket) VALUES
             ('judged','rule','src/lib.rs','withdrawn','','','old',7,'','','1'),
             ('judged-no-base','rule','src/lib.rs','withdrawn','','','old',7,'','','1'),
             ('gone','rule','src/lib.rs','withdrawn','','','old',0,'','tip','1'),
             ('gone-filed','rule','src/lib.rs','withdrawn','proposal.md','','old',0,'','tip','1'),
             ('gone-same-ticket','rule','src/lib.rs','withdrawn','','','old',0,'','tip','2'),
             ('missing-fold','rule','src/lib.rs','withdrawn','','','old',0,'removed','','1'),
             ('missing-fold-filed','rule','src/lib.rs','withdrawn','proposal.md','','old',0,'removed','','1'),
             ('judged-fold','rule','src/lib.rs','withdrawn','','','old',7,'','','1'),
             ('gone-fold','rule','src/lib.rs','withdrawn','proposal.md','','old',0,'','tip','1'),
             ('judged-fold-member','rule','src/lib.rs','withdrawn','','','old',0,'judged-fold','','1'),
             ('gone-fold-member','rule','src/lib.rs','withdrawn','proposal.md','','old',0,'gone-fold','','1'),
             ('inner-fold','rule','src/lib.rs','withdrawn','','','old',0,'judged-fold','','1'),
             ('inner-fold-member','rule','src/lib.rs','withdrawn','','','old',0,'inner-fold','','1'),
             ('rule-text-fold','rule','src/lib.rs','withdrawn','','','old',0,'','','1'),
             ('rule-text-fold-member','rule','src/lib.rs','withdrawn','','','old',0,'rule-text-fold','','1'),
             ('waived-fold','rule','src/lib.rs','waived','','','old',0,'','','1'),
             ('waived-fold-member','rule','src/lib.rs','withdrawn','','','old',0,'waived-fold','','1'),
             ('built-fold','rule','src/lib.rs','built','proposal.md','','old',0,'','','1'),
             ('built-fold-member','rule','src/lib.rs','withdrawn','','','old',0,'built-fold','','1'),
             ('exception-member','rule','src/lib.rs','withdrawn','','','old',0,'exception','','1'),
             ('unfolded-member','rule','src/lib.rs','withdrawn','','','old',0,'unfolded','','1'),
             ('rule-text','rule','src/lib.rs','withdrawn','','','old',7,'','tip','1'),
             ('duplicate','rule','src/lib.rs','withdrawn','','','old',7,'judged','tip','1'),
             ('exception','rule','src/lib.rs','withdrawn','proposal.md','','old',7,'','','1'),
             ('unfolded','rule','src/lib.rs','withdrawn','','','old',7,'','tip','1'),
             ('no-reason','rule','src/lib.rs','withdrawn','','','old',0,'','','1');
         INSERT INTO rule_body_withdrawals VALUES('rule-text','blob'),('rule-text-fold','blob');
         INSERT INTO fold_withdrawals VALUES('unfolded','old');",
    )?;
    let revision: i64 =
        db.query_row("SELECT revision FROM ledger_revision", [], |row| row.get(0))?;
    let row = |identity: &str| -> TestResult<String> {
        Ok(db.query_row(
            "SELECT json_array(state,ticket,proposal,withdrawn_by,declaration_gone_at,duplicate_of,
             line,updated_at) FROM held_findings WHERE finding_id=?",
            [identity],
            |row| row.get(0),
        )?)
    };
    let hold = |identity: &str, anchor: &str| -> TestResult<()> {
        let request = json!({
            "revision": revision, "identity": identity, "ticket": "2", "anchor": anchor,
            "path": "src/lib.rs", "line": 5, "text": "", "recorded_at": "now",
            "change": "take_over"
        });
        assert_eq!(
            successful(&call(&path, "hold", &request)?)?["status"],
            "applied"
        );
        Ok(())
    };
    // A ticket without a base keeps the proved line.
    for (identity, anchor, line) in [
        ("judged", "base", 5),
        ("judged-no-base", "", 1),
        ("gone", "base", 5),
        ("gone-filed", "base", 5),
        ("gone-same-ticket", "base", 5),
        ("missing-fold", "base", 5),
        ("missing-fold-filed", "base", 5),
        ("judged-fold-member", "base", 5),
        ("gone-fold-member", "base", 5),
        ("inner-fold-member", "base", 5),
        ("rule-text-fold-member", "base", 5),
    ] {
        hold(identity, anchor)?;
        assert_eq!(
            row(identity)?,
            json!(["unfiled", "2", "", 0, "", "", line, "now"]).to_string(),
            "{identity}"
        );
    }
    for identity in [
        "rule-text",
        "rule-text-fold",
        "duplicate",
        "exception",
        "unfolded",
        "no-reason",
        "waived-fold-member",
        "built-fold-member",
        "exception-member",
        "unfolded-member",
    ] {
        let before = row(identity)?;
        hold(identity, "base")?;
        assert_eq!(row(identity)?, before, "{identity}");
    }
    Ok(())
}

#[test]
fn ticket_publication_recovers_before_and_after_branch_move() -> TestResult<()> {
    let root = fixture_tempdir("ticket-publication-");
    let path = root.path().join("db");
    let db = publication_fixture(&path)?;
    let mut prepare = json!({
        "id":"1","branch":"refs/heads/test","candidate":"new","parent":"old",
        "index_paths":"[\"src/lib.rs\"]","session_dir":"run","phase":"phase",
        "revision":1,"plan":assignment("refs/heads/test")["plan"]
    });
    let finish = json!({"id":"1","candidate":"new"});
    successful(&call(&path, "prepare-publication", &prepare)?)?;
    assert!(
        !call(&path, "prepare-publication", &prepare)?
            .status
            .success()
    );
    successful(&call(&path, "finish-publication", &finish)?)?;
    prepare["revision"] = json!(2);
    successful(&call(&path, "prepare-publication", &prepare)?)?;
    let mut checkpoint = prepare;
    let fields = checkpoint
        .as_object_mut()
        .ok_or("missing candidate object")?;
    fields.remove("parent");
    fields.remove("index_paths");
    checkpoint["restamps"] = json!([]);
    checkpoint["recorded_at"] = json!("now");
    assert!(!call(&path, "checkpoint", &checkpoint)?.status.success());
    checkpoint["revision"] = json!(3);
    checkpoint["phase"] = json!("foreign");
    assert!(!call(&path, "checkpoint", &checkpoint)?.status.success());
    checkpoint["phase"] = json!("phase");
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "checkpoint", &checkpoint)?)?["status"],
            status
        );
    }
    let old = json!({"id":"1","candidate":"old"});
    successful(&call(&path, "finish-publication", &old)?)?;
    let values: (String,String,String,String) = db.query_row(
        "SELECT state,checkpoint,reservation_phase,candidate FROM tickets JOIN ticket_publications ON ticket=id",
        [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    )?;
    assert_eq!(
        values,
        (
            "checkpointed".into(),
            "new".into(),
            "phase".into(),
            "new".into()
        )
    );
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "finish-publication", &finish)?)?["status"],
            status
        );
    }
    Ok(())
}

#[test]
fn ticket_publication_restore_requires_the_same_withdrawal() -> TestResult<()> {
    let root = fixture_tempdir("ticket-restore-");
    let path = root.path().join("db");
    let db = publication_fixture(&path)?;
    db.execute_batch(
        "
        UPDATE tickets SET state='dropped',checkpoint='new',updated_at='dropped';
        UPDATE held_findings SET state='withdrawn',build_ticket='',updated_at='other';
    ",
    )?;
    let restore = json!({"id":"1","revision":1,"recorded_at":"restored"});
    assert!(
        !call(&path, "restore-checkpoint", &restore)?
            .status
            .success()
    );
    db.execute_batch("UPDATE held_findings SET updated_at='dropped'")?;
    assert!(
        !call(&path, "restore-checkpoint", &restore)?
            .status
            .success()
    );
    db.execute_batch("INSERT INTO rule_body_withdrawals VALUES('finding','blob')")?;
    successful(&call(&path, "restore-checkpoint", &restore)?)?;
    let result: (String,String,String) = db.query_row(
        "SELECT t.state,h.state,h.build_ticket FROM tickets t JOIN held_findings h ON h.build_ticket=t.id",
        [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    )?;
    assert_eq!(result, ("checkpointed".into(), "filed".into(), "1".into()));
    Ok(())
}

#[test]
fn ticket_merge_checks_evidence_and_releases_only_the_confirmed_phase() -> TestResult<()> {
    let root = fixture_tempdir("ticket-merge-");
    let path = root.path().join("db");
    let db = publication_fixture(&path)?;
    db.execute_batch(r#"
        UPDATE tickets SET state='checkpointed',checkpoint='tip',reservation_session_dir='run',reservation_phase='phase';
        ALTER TABLE held_findings ADD COLUMN person_read_by TEXT DEFAULT 'reader';
        ALTER TABLE held_findings ADD COLUMN line INTEGER DEFAULT 5;
        ALTER TABLE held_findings ADD COLUMN text TEXT;
        ALTER TABLE held_findings ADD COLUMN followed_from TEXT;
        ALTER TABLE held_findings ADD COLUMN followed_from_line INTEGER;
        ALTER TABLE held_findings ADD COLUMN followed_from_commit TEXT;
        ALTER TABLE held_findings ADD COLUMN followed_at TEXT;
        CREATE TABLE rename_dispositions(finding_id PRIMARY KEY,name,line,text,kind,reason);
        INSERT INTO held_findings(finding_id,path,state) VALUES('types','src/lib.rs','unfiled');
        INSERT INTO held_findings(finding_id,state,build_ticket) VALUES('rename','filed','1');
        CREATE TABLE judgments(id INTEGER PRIMARY KEY,rule,rule_blob,input_scope,input_fingerprint,path,
            "commit",verdict,verdict_detail,ticket,worker,recorded_at,declared_scope,read_files,generation,
            UNIQUE(rule,path,"commit",rule_blob,input_scope,input_fingerprint,ticket,worker));
        CREATE VIEW active_judgments AS SELECT * FROM judgments;
        INSERT INTO judgments VALUES(1,'rule','blob','scope','old','src/lib.rs','base','ok','','1','worker','then','file','[]',1);
    "#)?;
    let mut request = json!({
        "id":"1","checkpoint":"tip","revision":0,"recorded_at":"now",
        "restamps":[{"judgment_id":1,"scope":"scope","fingerprint":"new"}],
        "moves":[{"identity":"types","path":"src/lib.rs","old_line":5,"line":8,"text":"new","from_commit":"base"}],
        "checks":[{"identity":"finding","outcome":"applied"},
                  {"identity":"rename","outcome":{"blocked":{"kind":"invalid","reason":"outer","name":"n","line":1,"text":"t"}}}]
    });
    assert!(!call(&path, "merge", &request)?.status.success());
    request["revision"] = json!(1);
    assert!(!call(&path, "merge", &request)?.status.success());
    assert_eq!(
        db.query_row("SELECT count(*) FROM judgments", [], |r| r.get::<_, i64>(0))?,
        1
    );
    request["checks"][1]["outcome"]["blocked"]["kind"] = json!("blocked");
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "merge", &request)?)?["status"],
            status
        );
    }
    let count: i64 = db.query_row(
        r#"SELECT count(*) FROM tickets t, judgments j, held_findings f,
        held_findings m, held_findings r JOIN rename_dispositions d ON d.finding_id=r.finding_id
        WHERE t.state='merged' AND j."commit"='tip' AND j.input_fingerprint='new'
        AND f.finding_id='finding' AND f.state='built' AND f.person_read_by='' AND f.built_at='now'
        AND m.finding_id='types' AND m.line=8 AND m.followed_from_line=5 AND m.followed_at='tip'
        AND r.finding_id='rename' AND r.build_ticket='' AND d.kind='blocked'"#,
        [],
        |r| r.get(0),
    )?;
    assert_eq!(count, 1);
    let mut release = json!({"id":"1","session_dir":"run","phase":"other"});
    assert!(!call(&path, "release-berth", &release)?.status.success());
    release["phase"] = json!("phase");
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "release-berth", &release)?)?["status"],
            status
        );
    }
    Ok(())
}

#[test]
fn ticket_merge_shares_only_complete_workspace_proofs() -> TestResult<()> {
    let root = fixture_tempdir("ticket-share-");
    let path = root.path().join("db");
    let db = publication_fixture(&path)?;
    db.execute_batch(
        "
        CREATE TABLE bulk_workspace_tickets(ticket TEXT PRIMARY KEY,batch TEXT);
        UPDATE tickets SET state='merged',base='base',checkpoint='tip';
        INSERT INTO tickets(id,kind,family,crate,rules,state,base,branch,checkpoint)
            SELECT '2',kind,family,crate,rules,'checkpointed',base,branch,'other' FROM tickets;
    ",
    )?;
    let group = json!(["2", "1", "1"]);
    assert!(!call(&path, "share-checkpoint", &group)?.status.success());
    db.execute_batch("UPDATE tickets SET checkpoint='tip'")?;
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "share-checkpoint", &group)?)?["status"],
            status
        );
    }
    assert!(
        !call(&path, "share-checkpoint", &json!(["2"]))?
            .status
            .success()
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM bulk_workspace_tickets WHERE batch='1'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    Ok(())
}

#[test]
fn ticket_maintenance_protects_accepted_builds_and_rolls_back_stale_evidence() -> TestResult<()> {
    let root = fixture_tempdir("ticket-withdraw-");
    let path = root.path().join("db");
    let db = publication_fixture(&path)?;
    db.execute_batch(
        "
        CREATE TABLE rule_generations(rule PRIMARY KEY,rule_blob,generation);
        INSERT INTO rule_generations VALUES('rule','old',2);
        CREATE TABLE judgments(id INTEGER PRIMARY KEY,rule,verdict,generation);
        INSERT INTO judgments VALUES(7,'rule#uncovered','ok',2);
        UPDATE tickets SET state='checkpointed';
    ",
    )?;
    let mut request = json!({
        "revision":1,"recorded_at":"now","cancelled":["1"],
        "generations":[{"rule":"rule","generation":2,"current_blob":"new","fresh_judgments":[7]}],
        "withdrawn":[{"identity":"finding","reason":{"rule_body_changed":"new"}}]
    });
    assert!(
        !call(&path, "withdraw-superseded", &request)?
            .status
            .success()
    );
    request["cancelled"] = json!([]);
    assert!(
        !call(&path, "withdraw-superseded", &request)?
            .status
            .success()
    );
    db.execute_batch("UPDATE tickets SET state='assigned'")?;
    request["cancelled"] = json!(["1"]);
    request["withdrawn"][0]["identity"] = json!("missing");
    assert!(
        !call(&path, "withdraw-superseded", &request)?
            .status
            .success()
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM tickets t,held_findings f,rule_generations g,judgments j
         WHERE t.state='assigned' AND f.build_ticket=t.id AND g.generation=2 AND j.generation=2",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    request["withdrawn"][0]["identity"] = json!("finding");
    successful(&call(&path, "withdraw-superseded", &request)?)?;
    assert_eq!(db.query_row(
        "SELECT count(*) FROM tickets t,held_findings f,rule_generations g,judgments j,rule_body_withdrawals w
         WHERE t.state='dropped' AND t.updated_at=f.updated_at AND f.build_ticket='' AND f.state='withdrawn'
         AND w.finding_id=f.finding_id AND w.rule_blob='new' AND g.rule_blob=w.rule_blob
         AND g.generation=3 AND j.generation=3", [], |row| row.get::<_,i64>(0))?,1);
    Ok(())
}

#[test]
fn ticket_maintenance_acquires_a_blocked_need_with_its_reservation() -> TestResult<()> {
    let root = fixture_tempdir("ticket-need-");
    let path = root.path().join("db");
    let db = publication_fixture(&path)?;
    let mut request = json!({
        "revision":1,"identity":"finding","path":"src/new.rs","recorded_at":"now","blocked":true
    });
    successful(&call(&path, "finding-need", &request)?)?;
    request["blocked"] = json!(false);
    request["plan"] = assignment("refs/heads/test")["plan"].clone();
    assert!(!call(&path, "finding-need", &request)?.status.success());
    assert_eq!(
        db.query_row("SELECT count(*) FROM blocked_finding_needs", [], |row| row
            .get::<_, i64>(
            0
        ))?,
        1
    );
    let mut plan: Value = serde_json::from_str(request["plan"].as_str().ok_or("missing plan")?)?;
    plan["paths"]
        .as_array_mut()
        .ok_or("expected an array of paths")?
        .push(json!(["src/new.rs", "recorded need"]));
    request["plan"] = json!(plan.to_string());
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "finding-need", &request)?)?["status"],
            status
        );
    }
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM finding_needs n,ticket_reservations r WHERE n.path='src/new.rs'
         AND r.plan=? AND NOT EXISTS(SELECT 1 FROM blocked_finding_needs)",
            [plan.to_string()],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    Ok(())
}

#[test]
fn merged_recheck_preserves_unchecked_claims_and_replaces_gate_rows() -> TestResult<()> {
    let root = fixture_tempdir("recheck-");
    let path = root.path().join("db");
    let db = Connection::open(&path)?;
    db.execute_batch(SCHEMA)?;
    db.execute_batch("CREATE TABLE rename_gate_refusals(ticket,finding_id,reason,PRIMARY KEY(ticket,finding_id));
        CREATE TABLE rename_dispositions(finding_id PRIMARY KEY,name,line,text,kind,reason);
        ALTER TABLE held_findings ADD COLUMN person_read_by TEXT DEFAULT 'reader';
        ALTER TABLE held_findings ADD COLUMN built_at TEXT DEFAULT '';
        UPDATE held_findings SET build_ticket='1';
        INSERT INTO held_findings(finding_id,state,build_ticket) VALUES('other','filed','1');")?;
    let block =
        json!({"kind":"blocked","name":"new","line":2,"text":"let new = 1;","reason":"conflict"});
    let write = |effect: Value| -> TestResult<()> {
        successful(&call(
            &path,
            "build-change",
            &json!({"revision":0,"recorded_at":"now","effect":effect}),
        )?)?;
        Ok(())
    };
    write(json!({"block":{"identity":"finding","disposition":block}}))?;
    for refusals in [
        json!([["finding", "first"], ["other", "second"]]),
        json!([["other", "changed"]]),
    ] {
        write(json!({"gate":{"ticket":"1","refusals":refusals}}))?;
    }
    let rows: String = db.query_row(
        "SELECT group_concat(ticket||finding_id||reason) FROM rename_gate_refusals",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(rows, "1otherchanged");
    for (outcome, count) in [
        (json!("unchecked"), 2),
        (json!({"blocked":block}), 0),
        (json!("not_applied"), 0),
        (json!("applied"), 2),
    ] {
        db.execute("UPDATE held_findings SET build_ticket='1'", [])?;
        write(
            json!({"recheck":[{"identity":"finding","outcome":outcome},{"identity":"other","outcome":outcome}]}),
        )?;
        let claims: i64 = db.query_row(
            "SELECT count(*) FROM held_findings WHERE build_ticket='1'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(claims, count);
    }
    let built:i64=db.query_row("SELECT count(*) FROM held_findings WHERE state='built' AND person_read_by='' AND built_at='now' AND NOT EXISTS(SELECT 1 FROM rename_dispositions)",[],|row|row.get(0))?;
    assert_eq!(built, 2);
    let empty = successful(&call(
        &path,
        "checkpoint",
        &json!({"operation":"recheck_merged"}),
    )?)?;
    assert_eq!(empty["effect"]["recheck"], json!([]));
    Ok(())
}

#[test]
fn candidate_decisions_check_the_ticket_and_exact_idea() -> TestResult<()> {
    let root = fixture_tempdir("candidate-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    db.execute_batch("CREATE TABLE rule_candidates(ticket,unit,path,line,idea,created_at);
        INSERT INTO rule_candidates VALUES('1','names','a',1,'idea',''),('1','names','b',2,'idea',''),('1','names','c',1,'idea.','');")?;
    let request = |ticket: &str, file: &str, line: i64, idea: &str| json!({"operation":"candidates","decision":{"record_candidate":{"ticket":ticket,"path":file,"line":line,"idea":idea}}});
    let valid = request("1", "./src//./lib.rs", 3, "idea\r\n");
    for _ in 0..2 {
        let answer = successful(&call(&path, "checkpoint", &valid)?)?;
        assert_eq!(
            answer["candidate"],
            json!({"ticket":"1","unit":"names","path":"src/lib.rs","line":3,"idea":"idea\r\n"})
        );
    }
    let invalid = "candidate requires a positive line and one line of text";
    for (input, reason) in [
        (request("1", "x", 0, "idea"), invalid),
        (request("1", "x", 1, " \u{1f}"), invalid),
        (request("1", "x", 1, "one\u{2028}two"), invalid),
        (
            request("1", "/x", 1, "idea"),
            "path must be relative to the repository: /x",
        ),
        (
            request("1", "x/../z", 1, "idea"),
            "path must be relative to the repository: x/../z",
        ),
        (request("35001", "x", 1, "idea"), "unknown ticket 35001"),
        (
            json!({"operation":"candidates","decision":{"drop_candidates":{"idea":"isn't"}}}),
            "no rule candidate has the idea \"isn't\"",
        ),
    ] {
        let output = call(&path, "checkpoint", &input)?;
        assert!(!output.status.success());
        assert_eq!(String::from_utf8(output.stderr)?.trim(), reason);
    }
    let drop_request =
        json!({"operation":"candidates","decision":{"drop_candidates":{"idea":"idea"}}});
    assert_eq!(
        successful(&call(&path, "checkpoint", &drop_request)?)?["count"],
        2
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM rule_candidates", [], |row| row
            .get::<_, i64>(0))?,
        3
    );
    Ok(())
}

#[test]
fn candidate_decisions_preserve_legacy_and_matching_listings() -> TestResult<()> {
    let root = fixture_tempdir("candidate-cache-");
    let path = root.path().join("db");
    let db = Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE listed_rules(rule,rule_blob,tip); CREATE TABLE refill_candidates(catalog);",
    )?;
    let mut current = json!({"commit":"tip","catalog":"rules","pins":[],"regex_tool":"tool"});
    let read = |observation: &Value, previous: &Value| -> TestResult<Value> {
        let request = json!({"operation":"candidates","decision":{"refresh_candidate_sites":{"checkout":".","current":observation,"previous":previous}}});
        successful(&call(&path, "checkpoint", &request)?)
    };
    assert_eq!(read(&current, &Value::Null)?["status"], "empty");
    current["pins"] = json!([["a", "blob"]]);
    db.execute_batch("INSERT INTO listed_rules VALUES('a','blob','tip'); INSERT INTO refill_candidates VALUES('other')")?;
    assert_eq!(read(&current, &Value::Null)?["status"], "legacy");
    db.execute_batch("INSERT INTO refill_candidates VALUES('rules')")?;
    assert_eq!(read(&current, &current)?["status"], "matching");
    Ok(())
}
