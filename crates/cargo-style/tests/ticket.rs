//! Check independent ticket writes and writes in the caller's transaction.

#[path = "support/bulk.rs"]
mod bulk;
#[path = "../src/child_wait.rs"]
mod child_wait;
// The extension is a separate workspace. cargo fmt follows this module,
// so it checks the extension files. Nothing compiles it.
#[cfg(false)]
#[path = "../src/ticket/extension/extension.rs"]
mod extension;
#[path = "support/git_command.rs"]
mod git_command;
#[path = "support/host.rs"]
mod host;
#[path = "support/ledger_schema.rs"]
mod ledger_schema;
#[path = "support/test_files.rs"]
mod test_files;
#[path = "../src/test_process.rs"]
mod test_process;
#[path = "support/test_result.rs"]
mod test_result;
#[path = "support/ticket_fixture.rs"]
mod ticket_fixture;
#[path = "support/ticket_writer.rs"]
mod ticket_writer;
#[path = "support/yield_couplings.rs"]
mod yield_couplings;
#[path = "support/yield_decisions.rs"]
mod yield_decisions;

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Output;
use std::time::Duration;

use ledger_schema::SCHEMA;
use rusqlite::Connection;
use serde_json::Value;
use serde_json::json;
use test_process::TestProcess;
use test_process::output_within;
use test_process::private_directory;
use test_result::TestResult;
use ticket_fixture::draft;
use ticket_writer::call;
use ticket_writer::fixture_ledger;
use ticket_writer::successful;

/// nextest sets this variable to the path of the checked ticket library.
const TICKET_LIBRARY_ENV: &str = "CARGO_STYLE_TICKET_LIBRARY";

const PYTHON_DEADLINE: Duration = Duration::from_secs(60);
const RESERVE_ID_ARGS: [&str; 5] = ["ticket", "reserve-id", "--repo", ".", "--ledger"];

fn start_reserve_id(database: &Path) -> std::io::Result<TestProcess> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command.args(RESERVE_ID_ARGS).arg(database);
    TestProcess::start(&mut command)
}

#[test]
fn ticket_add_keeps_the_first_claim_and_repeats_without_writes() -> TestResult<()> {
    let root = private_directory("ticket-add-");
    let database = root.path().join("ledger.sqlite");
    let ledger = fixture_ledger(&database, SCHEMA)?;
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
        successful(&start_reserve_id(&database)?.output_with_input(&[])?)?["id"],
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
    let root = private_directory("ticket-counter-");
    let database = root.path().join("ledger.sqlite");
    let ledger = fixture_ledger(&database, SCHEMA)?;
    let first = start_reserve_id(&database)?;
    let second = start_reserve_id(&database)?;
    let mut numbers = [
        successful(&first.output_with_input(&[])?)?["id"].to_string(),
        successful(&second.output_with_input(&[])?)?["id"].to_string(),
    ];
    numbers.sort();
    assert_eq!(numbers, ["\"1\"", "\"2\""]);
    ledger.execute_batch("UPDATE schema_version SET version=53")?;
    let refused = start_reserve_id(&database)?.output_with_input(&[])?;
    assert!(!refused.status.success());
    assert_eq!(
        ledger.query_row("SELECT value FROM ticket_counter", [], |row| row
            .get::<_, i64>(0))?,
        2
    );
    Ok(())
}

#[derive(Clone, Copy)]
enum InstallPart {
    Empty,
    Previous,
    Success,
}

fn checked_extension() -> TestResult<PathBuf> {
    let library =
        PathBuf::from(std::env::var_os(TICKET_LIBRARY_ENV).ok_or_else(|| {
            format!("setup-ticket-extension.sh did not set {TICKET_LIBRARY_ENV}")
        })?);
    let bytes = std::fs::read(&library).map_err(|error| {
        format!(
            "Cannot read {} from setup-ticket-extension.sh. {error}",
            library.display()
        )
    })?;
    let build = env!("CARGO_STYLE_PROGRAM_VERSION");
    let pattern = regex::bytes::Regex::new(&regex::escape(build))?;
    assert!(
        pattern.is_match(&bytes),
        "{} lacks the cargo-style build ID {build}",
        library.display()
    );
    Ok(library)
}

#[test]
fn ticket_install_faults_leave_no_files() -> TestResult<()> {
    let root = private_directory("ticket-empty-");
    install_extension(root.path(), InstallPart::Empty)
}

#[test]
fn ticket_install_faults_restore_previous_files() -> TestResult<()> {
    let root = private_directory("ticket-previous-");
    install_extension(root.path(), InstallPart::Previous)
}

#[test]
fn installed_extension_respects_host_transactions() -> TestResult<()> {
    if let Some(root) = std::env::var_os(host::CLAIM_ROOT_ENV) {
        return host::hold_claim(Path::new(&root));
    }
    let root = private_directory("ticket-host-");
    let database = root.path().join("ledger.sqlite");
    {
        let ledger = fixture_ledger(&database, SCHEMA)?;
        ledger.execute_batch(
            "CREATE TABLE rule_candidates(ticket,unit,path,line,idea,created_at,
                PRIMARY KEY(ticket,path,line,idea));
             CREATE TABLE listed_rules(rule,rule_blob,tip,PRIMARY KEY(rule,rule_blob,tip));
             CREATE TABLE listed_sites(rule,rule_blob,tip,path,line,text,
                PRIMARY KEY(rule,rule_blob,tip,path,line,text),
                FOREIGN KEY(rule,rule_blob,tip) REFERENCES listed_rules ON DELETE CASCADE);",
        )?;
    }
    install_extension(root.path(), InstallPart::Success)?;
    let filename = format!("libcargo_style_ticket{}", std::env::consts::DLL_SUFFIX);
    host::check(root.path())?;
    let checks = ledger_checks(root.path(), &filename)?;
    check_guards(&checks["guards"])?;
    check_held_judgments(&checks["judgments"]);
    Ok(())
}

fn install_extension(root: &Path, install_part: InstallPart) -> TestResult<()> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut install = Command::new("python3");
    install
        .args(["-I", "-B", "-S"])
        .env("HOME", root)
        // Keep the installer's staging files in the test folder.
        // If the build is on another disk, the installer copies the library.
        .env("TMPDIR", root)
        .arg(manifest.join("tests/ticket_install.py"))
        .arg(manifest.join("../.."))
        .arg(env!("CARGO_BIN_EXE_cargo-style"))
        .arg(checked_extension()?)
        .arg(root)
        .arg(match install_part {
            InstallPart::Empty => "empty",
            InstallPart::Previous => "previous",
            InstallPart::Success => "success",
        })
        .env("PYTHONDONTWRITEBYTECODE", "1");
    let installed = output_within(&mut install, PYTHON_DEADLINE)?;
    println!("{}", String::from_utf8_lossy(&installed.stdout));
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    Ok(())
}

/// Open a ledger with the installed extension, and call the extension.
const LEDGER_EXTENSION: &str = r#"
import json
import sqlite3
import sys

library, database = sys.argv[1:]


def opened(path):
    db = sqlite3.connect(path, isolation_level=None)
    db.execute("PRAGMA synchronous=OFF")
    db.enable_load_extension(True)
    db.load_extension(library, entrypoint="sqlite3_styleticket_init")
    db.enable_load_extension(False)
    db.execute("BEGIN IMMEDIATE")
    call(db, "schema", {})
    db.execute("COMMIT")
    return db


def call(db, action, request):
    row = db.execute("SELECT style_ticket_write(?,?)", (action, json.dumps(request))).fetchone()
    return json.loads(row[0])
"#;

/// Run `OPEN_LEDGERS` and `HELD_JUDGMENTS` after `LEDGER_EXTENSION` in one Python process.
/// Each script opens its own ledgers.
fn ledger_checks(root: &Path, library: &str) -> TestResult<Value> {
    let script = format!(
        "{LEDGER_EXTENSION}{OPEN_LEDGERS}{HELD_JUDGMENTS}\nprint(json.dumps(dict(guards=guards, judgments=judgments)))"
    );
    let mut command = Command::new("python3");
    command
        .args(["-I", "-c", &script])
        .arg(root.join("cargo/bin").join(library))
        .arg(root.join("guards.sqlite"));
    successful(&output_within(&mut command, PYTHON_DEADLINE)?)
}

/// Open a new ledger, a ledger without the guards, and that ledger a second time.
const OPEN_LEDGERS: &str = r#"

def guarded():
    db = opened(database)
    rows = db.execute("SELECT type,name,sql FROM sqlite_schema WHERE name GLOB 'guard_*' ORDER BY name").fetchall()
    version = db.execute("PRAGMA schema_version").fetchone()
    return db, rows, version


db, new, _ = guarded()
for _, name, _ in new:
    db.execute(f"DROP TRIGGER {name}")
db.close()
db, old, first = guarded()
db.close()
db, again, second = guarded()
db.close()
guards = {"new": new, "old": old, "again": again, "unchanged": first == second}
"#;

fn check_guards(ledgers: &Value) -> TestResult<()> {
    let triggers: Vec<_> = ledgers["new"]
        .as_array()
        .ok_or("missing the guards")?
        .iter()
        .map(|guard| (&guard[0], &guard[1]))
        .collect();
    let kind = json!("trigger");
    let names = [
        "guard_finding_delete",
        "guard_finding_withdrawal",
        "guard_ticket_decision",
        "guard_withdrawing_judgment_delete",
    ]
    .map(|name| json!(name));
    assert_eq!(triggers, names.each_ref().map(|name| (&kind, name)));
    assert_eq!(ledgers["old"], ledgers["new"]);
    assert_eq!(ledgers["again"], ledgers["new"]);
    assert_eq!(ledgers["unchanged"], true);
    Ok(())
}

/// Change a clean judgment that withdrew findings to held, by a correction and by a new record.
const HELD_JUDGMENTS: &str = r#"
WITHDRAWN = "state='withdrawn',withdrawn_by=1"
# A second clean judgment of ticket 1, and a clean judgment of ticket 2.
LATER_ROWS = (("later", "1"), ("base", "2"))
TWO_ROWS = {"first": WITHDRAWN, "second": "state='withdrawn',withdrawn_by=2",
            "other_ticket": "state='withdrawn',withdrawn_by=3"}
# Judgment 1 is an exception, judgment 2 already says held, and judgment 3 is clean.
OTHER_VERDICTS = ({"exception": WITHDRAWN, "held": "state='withdrawn',withdrawn_by=2",
                   "clean": "state='withdrawn',withdrawn_by=3"},
                  (("later", "1"), ("latest", "1")), ((1, "exception"), (2, "held")))


def record(db, verdict, commit="base", ticket="1"):
    call(db, "record", {
        "rule": "rule", "blob": "blob", "scope": "file", "fingerprint": "inputs", "path": "a.rs",
        "commit": commit, "verdict": verdict, "detail": "", "ticket": ticket, "worker": "worker",
        "recorded_at": "then", "declared": "rule", "reads": "null", "generation": 0})


def judged(findings, later_rows=(), verdicts=()):
    db = opened(":memory:")
    db.execute("BEGIN IMMEDIATE")
    db.execute("""INSERT INTO tickets(id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,
        state,branch,checkpoint,created_at,updated_at,proposal,finding_ids)
        VALUES('1','names','read','names','','.','["a.rs"]','[]','["rule"]','{"rule":"blob"}',
        'merged','refs/heads/test','tip','then','then','','[]')""")
    record(db, "clean")
    for commit, ticket in later_rows:
        record(db, "clean", commit, ticket)
    for identity, change in findings.items():
        db.execute("""INSERT INTO held_findings(finding_id,rule,path,line,text,kind,before,after,
            rule_blob,ticket,state,proposal,created_at,updated_at)
            VALUES(?,'rule','a.rs',1,'text','rename','','','blob','reader','unfiled','','then',
            'then')""", (identity,))
        if change:
            db.execute(f"UPDATE held_findings SET {change} WHERE finding_id=?", (identity,))
    for judgment, verdict in verdicts:
        db.execute("UPDATE judgments SET verdict=? WHERE id=?", (verdict, judgment))
    return db


def rows(db):
    findings = dict(db.execute("SELECT finding_id,state FROM held_findings"))
    return {"findings": findings,
            "judgments": db.execute("SELECT id,verdict FROM judgments").fetchall(),
            "named": db.execute("SELECT finding_ids FROM held_cell_corrections").fetchall()}


def corrected(sent, findings, judgment=1, later_rows=(), verdicts=()):
    db = judged(findings, later_rows, verdicts)
    before = db.total_changes, rows(db)
    decision = call(db, "decide-record-correctable", ["1", "rule", "a.rs", sent])
    unchanged = before == (db.total_changes, rows(db))
    if "result" in decision:
        call(db, "correct", {"judgment": judgment, "ticket": "1", "rule": "rule", "path": "a.rs",
                             "identities": json.dumps(sent), "now": "now"})
    return {"decision": decision, "unchanged": unchanged, **rows(db)}


def recorded(verdict):
    db = judged({"closed": WITHDRAWN})
    record(db, verdict)
    return rows(db)


def recorded_at_a_new_commit():
    db = judged(TWO_ROWS, LATER_ROWS)
    record(db, "held", "newest")
    return rows(db)


def recorded_again():
    db = judged(*OTHER_VERDICTS)
    record(db, "held", "later")
    return rows(db)


def recorded_outside(commit):
    db = judged({"earlier": "state='withdrawn',withdrawn_by=2",
                 "changed": "state='withdrawn',withdrawn_by=3"},
                (("base", "outside"), ("later", "outside")))
    record(db, "held", commit, "outside")
    return rows(db)["findings"]


judgments = {
    "only": corrected([], {"closed": WITHDRAWN}),
    "one_of_two": corrected(["open"], {
        "open": "", "closed": WITHDRAWN, "equal": WITHDRAWN + ",duplicate_of='open'"}),
    "without_finding": corrected([], {}),
    "recorded_held": recorded("held"),
    "recorded_clean": recorded("clean"),
    "two_rows": corrected([], TWO_ROWS, 2, LATER_ROWS),
    "two_rows_and_open": corrected(["open"], {"open": "", **TWO_ROWS}, 2, LATER_ROWS),
    "recorded_at_a_new_commit": recorded_at_a_new_commit(),
    "other_verdicts": corrected([], OTHER_VERDICTS[0], 3, *OTHER_VERDICTS[1:]),
    "recorded_again": recorded_again(),
    "outside": [recorded_outside("later"), recorded_outside("newest")],
}
"#;

fn check_held_judgments(cells: &Value) {
    let held = json!([[1, "held"]]);
    let clean = json!([[1, "clean"]]);
    assert_eq!(
        cells["only"],
        json!({"decision":{"result":["closed"]},"unchanged":true,"judgments":held,
            "findings":{"closed":"unfiled"},"named":[["[\"closed\"]"]]})
    );
    assert_eq!(
        cells["one_of_two"],
        json!({"decision":{"result":["open","closed"]},"unchanged":true,"judgments":held,
            "findings":{"open":"unfiled","closed":"unfiled","equal":"withdrawn"},
            "named":[["[\"open\", \"closed\"]"]]})
    );
    let refusal = "1: rule a.rs: cannot correct clean to held without open held rows";
    assert_eq!(
        cells["without_finding"],
        json!({"decision":{"refused":refusal},"unchanged":true,"judgments":clean,
            "findings":{},"named":[]})
    );
    assert_eq!(
        cells["recorded_held"],
        json!({"judgments":held,"findings":{"closed":"unfiled"},"named":[]})
    );
    assert_eq!(
        cells["recorded_clean"],
        json!({"judgments":clean,"findings":{"closed":"withdrawn"},"named":[]})
    );
    // Ticket 1 opens what each of its clean rows withdrew. Ticket 2 keeps its own.
    let corrected = json!([[1, "clean"], [2, "held"], [3, "clean"]]);
    assert_eq!(
        cells["two_rows"],
        json!({"decision":{"result":["first","second"]},"unchanged":true,"judgments":corrected,
            "findings":{"first":"unfiled","second":"unfiled","other_ticket":"withdrawn"},
            "named":[["[\"first\", \"second\"]"]]})
    );
    assert_eq!(
        cells["two_rows_and_open"],
        json!({"decision":{"result":["open","first","second"]},"unchanged":true,
            "judgments":corrected,"findings":{"open":"unfiled","first":"unfiled",
                "second":"unfiled","other_ticket":"withdrawn"},
            "named":[["[\"open\", \"first\", \"second\"]"]]})
    );
    assert_eq!(
        cells["recorded_at_a_new_commit"],
        json!({"judgments":[[1,"clean"],[2,"clean"],[3,"clean"],[4,"held"]],"named":[],
            "findings":{"first":"unfiled","second":"unfiled","other_ticket":"withdrawn"}})
    );
    // An exception stays correct, and only the restore opens what an earlier held row withdrew.
    let findings = json!({"exception":"withdrawn","held":"withdrawn","clean":"unfiled"});
    assert_eq!(
        cells["other_verdicts"],
        json!({"decision":{"result":["clean"]},"unchanged":true,"findings":findings,
            "judgments":[[1,"exception"],[2,"held"],[3,"held"]],"named":[["[\"clean\"]"]]})
    );
    assert_eq!(
        cells["recorded_again"],
        json!({"findings":findings,"judgments":[[1,"exception"],[2,"held"],[3,"clean"]],
            "named":[]})
    );
    // Unrelated judgments share the ticket name "outside", so only the changed row counts.
    assert_eq!(
        cells["outside"],
        json!([{"earlier":"withdrawn","changed":"unfiled"},
            {"earlier":"withdrawn","changed":"withdrawn"}])
    );
}

#[test]
fn ticket_extension_clippy() -> TestResult<()> {
    // setup-ticket-extension.sh publishes the library only after Clippy passes.
    checked_extension()?;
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
    let root = private_directory("ticket-assignment-");
    let database = root.path().join("ledger.sqlite");
    let ledger = fixture_ledger(&database, SCHEMA)?;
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
    let root = private_directory("ticket-race-");
    let database = root.path().join("ledger.sqlite");
    let _ledger = fixture_ledger(&database, SCHEMA)?;
    successful(&call(&database, "add", &draft())?)?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-style"));
    command
        .args(["ticket", "assign", "--repo", ".", "--ledger"])
        .arg(&database);
    let first = TestProcess::start(&mut command)?;
    let second = TestProcess::start(&mut command)?;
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

/// The ticket that holds a finding again.
const READER: &str = "2";

const HOLD_COLUMNS: &str = "
    ALTER TABLE held_findings ADD COLUMN moved_from TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN anchor_commit TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN line INTEGER DEFAULT 1;
    ALTER TABLE held_findings ADD COLUMN text TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN followed_from TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN followed_from_line INTEGER DEFAULT 0;
    ALTER TABLE held_findings ADD COLUMN followed_at TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN followed_from_commit TEXT DEFAULT '';
";

/// The columns and tables that record why a finding is withdrawn.
const WITHDRAWAL_RECORDS: &str = "
    ALTER TABLE held_findings ADD COLUMN withdrawn_by INTEGER DEFAULT 0;
    ALTER TABLE held_findings ADD COLUMN duplicate_of TEXT DEFAULT '';
    ALTER TABLE held_findings ADD COLUMN declaration_gone_at TEXT DEFAULT '';
    CREATE TABLE rule_body_withdrawals(finding_id PRIMARY KEY,rule_blob);
    CREATE TABLE fold_withdrawals(finding_id TEXT PRIMARY KEY,unfolded_at TEXT NOT NULL);
";

/// Hold a stored finding again for the ticket `READER` at the current revision.
fn take_over(database: &Path, identity: &str, anchor: &str) -> TestResult<Output> {
    let revision: i64 = Connection::open(database)?.query_row(
        "SELECT revision FROM ledger_revision",
        [],
        |row| row.get(0),
    )?;
    let request = json!({
        "revision": revision, "identity": identity, "ticket": READER, "anchor": anchor,
        "path": "src/lib.rs", "line": 5, "text": "", "recorded_at": "now",
        "change": "take_over"
    });
    call(database, "hold", &request)
}

fn edit_fixture(database: &Path) -> TestResult<Connection> {
    let db = fixture_ledger(database, SCHEMA)?;
    successful(&call(database, "add", &draft())?)?;
    successful(&call(database, "assign", &assignment("refs/heads/test"))?)?;
    db.execute_batch(r#"
        CREATE TABLE ticket_yields(ticket,path,recorded_at,PRIMARY KEY(ticket,path));
        CREATE TABLE ticket_finding_yields(ticket,finding_id,reason,recorded_at,PRIMARY KEY(ticket,finding_id));
        CREATE TABLE ticket_widened_paths(ticket,path,reason,widened_by,widened_at,PRIMARY KEY(ticket,path));
        CREATE TABLE judgments(id INTEGER PRIMARY KEY,ticket,rule,path,verdict);
        CREATE TABLE bulk_refusals(finding_id,ticket,reason,at,PRIMARY KEY(finding_id,ticket));
        CREATE TABLE rename_dispositions(finding_id PRIMARY KEY,name,line,text,kind,reason);
        ALTER TABLE held_findings ADD COLUMN ticket TEXT DEFAULT '';
        INSERT INTO held_findings VALUES('b','rule','b.rs','filed','proposal.md','1','',''),
        ('c','rule','c.rs','filed','proposal.md','1','',''),('d','other','d.rs','filed','other.md','1','','');
        INSERT INTO ticket_proposals VALUES('1','other.md');
        UPDATE tickets SET finding_ids='["finding","b","c","d"]', rules='["rule","other"]',
            rule_blobs='{"rule":"one","other":"two"}';
    "#)?;
    db.execute_batch(WITHDRAWAL_RECORDS)?;
    Ok(db)
}

fn edit(edit: &Value) -> Value {
    json!({"id":"1","revision":1,"recorded_at":"now","edit":edit,
        "plan":json!({"base":"start","paths":[["d.rs","edit"]]}).to_string()})
}

#[test]
fn ticket_edit_closure_replaces_primary_and_preserves_pins() -> TestResult<()> {
    let root = private_directory("ticket-closure-");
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
fn ticket_edit_refuses_an_old_revision_without_writes() -> TestResult<()> {
    let root = private_directory("ticket-revision-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    let mut request = edit(&json!({"action":"yield-findings","named":["finding"],
        "paths":{"finding":["x"],"b":["x","y"],"c":["y"],"d":["z"]}}));
    request["revision"] = json!(0);
    // SQLite changes this value when another connection commits a write.
    let data_version = || db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0));
    let before = data_version()?;
    let refused = call(&path, "yield-findings", &request)?;
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("1: ledger changed before edit"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(data_version()?, before);
    request["revision"] = json!(1);
    assert_eq!(
        successful(&call(&path, "yield-findings", &request)?)?["status"],
        "applied"
    );
    assert_ne!(data_version()?, before);
    Ok(())
}

#[test]
fn ticket_edit_widen_checks_approval_and_reservation() -> TestResult<()> {
    let root = private_directory("ticket-widen-");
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
    let root = private_directory("ticket-refuse-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    db.execute_batch("INSERT INTO judgments(ticket,path) VALUES('1','b.rs');")?;
    let request = edit(&json!({"action":"yield-path","path":"b.rs"}));
    successful(&call(&path, "yield-path", &request)?)?;
    let remaining: String = db.query_row("SELECT finding_ids FROM tickets", [], |r| r.get(0))?;
    assert_eq!(remaining, r#"["finding", "c", "d"]"#);
    let missing_rules = edit(&json!({
        "action":"refuse",
        "entries":[{"identity":"c","reason":"first"},{"identity":"finding","reason":"second"}]
    }));
    let mut null_rules = missing_rules.clone();
    null_rules["edit"]["decision_rules"] = Value::Null;
    let mut release = missing_rules.clone();
    release["edit"]["decision_rules"] = json!({"proposal.md":"rule","other.md":"other"});
    for request in [&release, &null_rules, &missing_rules] {
        assert!(
            !call(&path, "refuse", request)?.status.success(),
            "{request}"
        );
    }
    let (findings, proposals, refusals): (String, String, i64) = db.query_row(
        "SELECT finding_ids,
            (SELECT group_concat(proposal) FROM
                (SELECT proposal FROM ticket_proposals WHERE ticket='1' ORDER BY proposal)),
            (SELECT count(*) FROM bulk_refusals)
         FROM tickets WHERE id='1'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(findings, remaining);
    assert_eq!(proposals, "other.md,proposal.md");
    assert_eq!(refusals, 0);
    db.execute_batch(
        "INSERT INTO held_findings(finding_id,rule,path,state,proposal,build_ticket,updated_at,ticket)
         VALUES('e','rule','e.rs','filed','proposal.md','1','','');
         UPDATE tickets SET finding_ids=json_insert(finding_ids,'$[#]','e') WHERE id='1';",
    )?;
    for status in ["applied", "matching"] {
        assert_eq!(
            successful(&call(&path, "refuse", &release)?)?["status"],
            status
        );
    }
    let rows:(i64,i64,String)=db.query_row("SELECT (SELECT count(*) FROM judgments),(SELECT count(*) FROM held_findings WHERE build_ticket='1'),(SELECT group_concat(finding_id) FROM (SELECT finding_id FROM bulk_refusals ORDER BY finding_id))",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert_eq!(rows, (0, 2, "c,finding".into()));
    let decisions: (String, String) = db.query_row(
        "SELECT proposal,(SELECT group_concat(proposal) FROM
            (SELECT proposal FROM ticket_proposals ORDER BY proposal)) FROM tickets",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(
        decisions,
        ("proposal.md".into(), "other.md,proposal.md".into())
    );
    Ok(())
}

#[test]
fn path_yield_drops_a_decision_without_findings() -> TestResult<()> {
    let root = private_directory("ticket-path-decision-");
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
    let root = private_directory("ticket-path-waived-");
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
fn path_yield_keeps_each_finding_and_its_fold() -> TestResult<()> {
    let root = private_directory("ticket-path-fold-");
    let path = root.path().join("db");
    let db = edit_fixture(&path)?;
    db.execute_batch(HOLD_COLUMNS)?;
    db.execute_batch(
        r#"
        ALTER TABLE held_findings ADD COLUMN built_at TEXT DEFAULT '';
        UPDATE tickets SET kind='read',files='["a_tests.rs"]',finding_ids='[]';
        INSERT INTO judgments(ticket,path) VALUES('1','a_tests.rs');
        INSERT INTO held_findings(finding_id,rule,path,state,proposal,build_ticket,updated_at,ticket,duplicate_of)
        VALUES('fold','rule','a_tests.rs','unfiled','','','old','1',''),
        ('earlier-fold','rule','a_tests.rs','withdrawn','','','old','1','fold'),
        ('own','rule','a_tests.rs','withdrawn','','','old','1','fold'),
        ('other-ticket','rule','a_tests.rs','withdrawn','','','old','3','fold'),
        ('other-ticket-filed','rule','a_tests.rs','withdrawn','proposal.md','','old','3','fold'),
        ('other-ticket-earlier','rule','a_tests.rs','withdrawn','','','old','3','earlier-fold'),
        ('other-path','rule','moved_tests.rs','withdrawn','','','old','1','fold');
    "#,
    )?;
    let findings = || -> TestResult<Value> {
        let rows: String = db.query_row(
            "SELECT json_group_array(json_array(finding_id,state,ticket,duplicate_of,updated_at))
             FROM (SELECT * FROM held_findings WHERE updated_at='old' OR ticket='2'
             ORDER BY finding_id)",
            [],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str(&rows)?)
    };
    let before = findings()?;
    let request = edit(&json!({"action":"yield-path","path":"a_tests.rs"}));
    successful(&call(&path, "yield-path", &request)?)?;
    assert_eq!(findings()?, before);
    let judgments: i64 = db.query_row("SELECT count(*) FROM judgments", [], |r| r.get(0))?;
    assert_eq!(judgments, 0);

    // The next reader takes over the live finding. A member stays in its fold.
    successful(&take_over(&path, "fold", "base")?)?;
    let refused = take_over(&path, "own", "base")?;
    assert!(!refused.status.success());
    assert_eq!(
        String::from_utf8(refused.stderr)?.trim(),
        "own: the finding stays withdrawn: it is equal to finding fold"
    );
    let mut after = before;
    let fold = after
        .as_array_mut()
        .and_then(|rows| rows.iter_mut().find(|row| row[0] == "fold"))
        .ok_or("missing the fold")?;
    fold[2] = json!(READER);
    fold[4] = json!("now");
    assert_eq!(findings()?, after);
    Ok(())
}

fn publication_fixture(path: &Path) -> TestResult<Connection> {
    let db = fixture_ledger(path, SCHEMA)?;
    successful(&call(path, "add", &draft())?)?;
    successful(&call(path, "assign", &assignment("refs/heads/test"))?)?;
    db.execute_batch("
        DROP TABLE ticket_publications;
        CREATE TABLE ticket_publications(ticket PRIMARY KEY,branch UNIQUE,parent,candidate,index_paths,session_dir,phase);
        ALTER TABLE tickets ADD COLUMN reservation_session_dir TEXT DEFAULT '';
        ALTER TABLE tickets ADD COLUMN reservation_phase TEXT DEFAULT '';
        ALTER TABLE held_findings ADD COLUMN built_at TEXT DEFAULT '';
        CREATE TRIGGER publication_revision AFTER INSERT ON ticket_publications BEGIN
            UPDATE ledger_revision SET revision=revision+1;
        END;
    ")?;
    db.execute_batch(WITHDRAWAL_RECORDS)?;
    Ok(db)
}

/// Findings that are withdrawn for each recorded reason, also through a fold.
fn withdrawn_fixture(path: &Path) -> TestResult<Connection> {
    let db = publication_fixture(path)?;
    db.execute_batch(HOLD_COLUMNS)?;
    db.execute_batch(
        "ALTER TABLE held_findings ADD COLUMN ticket TEXT DEFAULT '';
         CREATE TABLE judgments(id INTEGER PRIMARY KEY,ticket,rule,path,verdict);
         INSERT INTO judgments VALUES(7,'3','rule','src/lib.rs','exception');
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
    Ok(db)
}

fn finding_row(db: &Connection, identity: &str) -> rusqlite::Result<String> {
    db.query_row(
        "SELECT json_array(state,ticket,proposal,withdrawn_by,declaration_gone_at,duplicate_of,
         line,updated_at) FROM held_findings WHERE finding_id=?",
        [identity],
        |row| row.get(0),
    )
}

#[test]
fn hold_reopens_only_a_finding_without_a_standing_withdrawal() -> TestResult<()> {
    let root = private_directory("ticket-hold-again-");
    let path = root.path().join("db");
    let db = withdrawn_fixture(&path)?;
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
        assert_eq!(
            successful(&take_over(&path, identity, anchor)?)?["status"],
            "applied"
        );
        assert_eq!(
            finding_row(&db, identity)?,
            json!(["unfiled", "2", "", 0, "", "", line, "now"]).to_string(),
            "{identity}"
        );
    }
    Ok(())
}

#[test]
fn hold_refuses_a_finding_that_stays_withdrawn() -> TestResult<()> {
    let root = private_directory("ticket-hold-refused-");
    let path = root.path().join("db");
    let db = withdrawn_fixture(&path)?;
    // The duplicate stays withdrawn because its finding is live again.
    successful(&take_over(&path, "judged", "base")?)?;
    // Each other withdrawal stands. The refusal names its recorded reason.
    for (identity, reason) in [
        ("rule-text", "its rule text changed"),
        ("rule-text-fold", "its rule text changed"),
        ("duplicate", "it is equal to finding judged"),
        ("exception", "judgment 7 closed its decision"),
        ("unfolded", "its members are separate again"),
        ("no-reason", "the ledger has no reason for it"),
        ("waived-fold-member", "it is equal to finding waived-fold"),
        ("built-fold-member", "it is equal to finding built-fold"),
        ("exception-member", "it is equal to finding exception"),
        ("unfolded-member", "it is equal to finding unfolded"),
    ] {
        let before = finding_row(&db, identity)?;
        let refused = take_over(&path, identity, "base")?;
        assert!(!refused.status.success(), "{identity}");
        assert_eq!(
            String::from_utf8(refused.stderr)?.trim(),
            format!("{identity}: the finding stays withdrawn: {reason}")
        );
        assert_eq!(finding_row(&db, identity)?, before, "{identity}");
    }
    let unknown = take_over(&path, "missing", "base")?;
    assert!(!unknown.status.success());
    assert_eq!(
        String::from_utf8(unknown.stderr)?.trim(),
        "missing: unknown held finding"
    );
    Ok(())
}

#[test]
fn ticket_publication_recovers_before_and_after_branch_move() -> TestResult<()> {
    let root = private_directory("ticket-publication-");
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
    let root = private_directory("ticket-restore-");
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
    // The record goes, so it cannot permit a later withdrawal.
    let records: i64 = db.query_row("SELECT count(*) FROM rule_body_withdrawals", [], |r| {
        r.get(0)
    })?;
    assert_eq!(records, 0);
    Ok(())
}

#[test]
fn ticket_merge_checks_evidence_and_releases_only_the_confirmed_phase() -> TestResult<()> {
    let root = private_directory("ticket-merge-");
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
    let root = private_directory("ticket-share-");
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
    let root = private_directory("ticket-withdraw-");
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
    let root = private_directory("ticket-need-");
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
    let root = private_directory("recheck-");
    let path = root.path().join("db");
    let db = fixture_ledger(&path, SCHEMA)?;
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
    let root = private_directory("candidate-");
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
    let root = private_directory("candidate-cache-");
    let path = root.path().join("db");
    let db = fixture_ledger(
        &path,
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
