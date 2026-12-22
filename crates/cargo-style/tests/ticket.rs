//! Check independent ticket writes and writes in the caller's transaction.

#[path = "support/bulk.rs"]
mod bulk;
#[path = "support/git_command.rs"]
mod git_command;
#[path = "support/process.rs"]
mod process;
#[path = "support/test_files.rs"]
mod test_files;
#[path = "support/yield_couplings.rs"]
mod yield_couplings;
#[path = "support/yield_decisions.rs"]
mod yield_decisions;

use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::process::Output;
use std::time::Duration;
use std::time::Instant;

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
    CREATE TABLE ticket_reservations(ticket TEXT PRIMARY KEY, plan TEXT);
    CREATE TABLE ticket_publications(ticket TEXT PRIMARY KEY);
    CREATE TABLE ticket_predecessors(ticket TEXT, predecessor TEXT, PRIMARY KEY(ticket,predecessor));
    CREATE TABLE blocked_finding_needs(finding_id TEXT, path TEXT, PRIMARY KEY(finding_id,path));
    CREATE TABLE finding_needs(finding_id TEXT, path TEXT, recorded_at TEXT, PRIMARY KEY(finding_id,path));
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

// Cargo locks this directory while either test builds the separate workspace.
fn extension_target() -> PathBuf { Path::new(env!("CARGO_TARGET_TMPDIR")).join("ticket-extension") }

#[test]
#[ignore = "requires the host Python with SQLite extension support and the offline Cargo cache"]
fn ticket_writer_uses_the_callers_savepoint() -> TestResult<()> {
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
            "--offline",
            "--locked",
            "--manifest-path",
            "src/ticket/extension/Cargo.toml",
            "--target-dir",
        ])
        .arg(extension_target());
    let start = Instant::now();
    let build_output = fixture_output_with_deadline(&mut build, Duration::from_secs(180))?;
    eprintln!("extension build took {:?}", start.elapsed());
    assert!(
        build_output.status.success(),
        "{}",
        String::from_utf8_lossy(&build_output.stderr)
    );
    let filename = format!("libcargo_style_ticket{}", std::env::consts::DLL_SUFFIX);
    let library = extension_target().join("debug").join(&filename);
    let launcher =
        Path::new(&std::env::var_os("HOME").ok_or("missing HOME")?).join(".claude/scripts/lib/py");
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut install = FixtureCommand::new(&launcher);
    install
        .arg(manifest.join("tests/ticket_install.py"))
        .arg(manifest.join("../.."))
        .arg(env!("CARGO_BIN_EXE_cargo-style"))
        .arg(&library)
        .arg(&database)
        .arg(draft().to_string())
        .env("PYTHONDONTWRITEBYTECODE", "1");
    let start = Instant::now();
    let installed = fixture_output_with_deadline(&mut install, Duration::from_secs(60))?;
    eprintln!("installer took {:?}", start.elapsed());
    println!("{}", String::from_utf8_lossy(&installed.stdout));
    assert!(
        installed.status.success(),
        "{}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let script = root.path().join("host_proof.py");
    fs::write(&script, HOST_PROOF)?;
    let mut python = FixtureCommand::new(launcher);
    python
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg(script)
        .arg("--prepare")
        .arg(root.path().join("cargo/bin").join(filename))
        .arg(database)
        .arg(draft().to_string());
    let start = Instant::now();
    let output = fixture_output_with_deadline(&mut python, Duration::from_secs(120))?;
    eprintln!("host proof took {:?}", start.elapsed());
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    check_extension_format()
}

fn check_extension_format() -> TestResult<()> {
    let mut format = FixtureCommand::new("rustfmt");
    format.current_dir(env!("CARGO_MANIFEST_DIR")).args([
        "+nightly",
        "--edition",
        "2024",
        "--check",
        "src/ticket/extension/extension.rs",
    ]);
    let start = Instant::now();
    let formatted = format.output()?;
    eprintln!("format took {:?}", start.elapsed());
    assert!(
        formatted.status.success(),
        "{}{}",
        String::from_utf8_lossy(&formatted.stdout),
        String::from_utf8_lossy(&formatted.stderr)
    );
    Ok(())
}

#[test]
#[ignore = "requires Clippy and the offline Cargo cache for the separate extension workspace"]
fn ticket_extension_clippy() -> TestResult<()> {
    let mut lint = FixtureCommand::new(env!("CARGO"));
    lint.current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "clippy",
            "--offline",
            "--locked",
            "--message-format=short",
            "--manifest-path",
            "src/ticket/extension/Cargo.toml",
            "--target-dir",
        ])
        .arg(extension_target())
        .args(["--", "-D", "warnings"]);
    let start = Instant::now();
    let checked = fixture_output_with_deadline(&mut lint, Duration::from_secs(180))?;
    eprintln!("extension lint took {:?}", start.elapsed());
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    Ok(())
}

const HOST_PROOF: &str = r#"
"""Verify the ticket writer with the real selection transaction and ledger schema."""

from __future__ import annotations

from collections.abc import Generator
from contextlib import closing, contextmanager
from dataclasses import dataclass
from datetime import UTC, datetime
import hashlib
import json
from pathlib import Path
import os
import subprocess
import resource
import signal
import sqlite3
import sys
import unittest
from unittest import mock

root = Path(__file__).resolve().parent
if sys.argv[1] == "--prepare":
    checkout = Path(os.environ.get("STYLE_PARITY_CHECKOUT", Path.home() / ".claude")).resolve()
    if checkout == (Path.home() / ".claude").resolve():
        checkout = root / "python"
        subprocess.run(["git", "clone", "--quiet", "--shared", "--single-branch", "--no-tags",
                        "--config", "core.hooksPath=/dev/null", "--config", "maintenance.auto=false",
                        "--", Path.home() / ".claude", checkout], check=True)
    os.chdir(checkout)
    os.environ.update(PYTHONPATH=str(checkout), TMPDIR=str(root))
    launcher = str(checkout / "scripts/lib/py")
    # The fixture can start child processes. Keep their output in the private directory.
    with (root / "proof.log").open("w+b") as log:
        result = subprocess.run([launcher, __file__, *sys.argv[2:]], stdout=log, stderr=subprocess.STDOUT)
        log.seek(0)
        sys.stderr.buffer.write(log.read())
    sys.exit(result.returncode)

from scripts.production import staff
from scripts.style import style_config, style_ledger, style_next_adapter, style_plan, unit_files
from scripts.style import rules
from scripts.style.style_plan_test_support import PYTHON_LAUNCHER, REAL_RUN, StylePlanFixture


def load_ticket_extension(connection: sqlite3.Connection, extension: Path) -> None:
    connection.enable_load_extension(True)
    try:
        connection.load_extension(str(extension), entrypoint="sqlite3_styleticket_init")
    finally:
        connection.enable_load_extension(False)


@dataclass(frozen=True)
class ProposalTicketDraft:
    reserved_id: str
    finding_id: str
    unit: str
    crate_path: str
    rule_blob: str
    rule_path: Path

    def add(self, connection: sqlite3.Connection) -> None:
        rule, path, proposal = connection.execute(
            "SELECT rule,path,proposal FROM held_findings WHERE finding_id=?", (self.finding_id,)
        ).fetchone()
        draft = dict(id=self.reserved_id, unit=self.unit, member=self.crate_path, family="names",
                     kind="proposal", rule="", proposal=proposal, decisions=[proposal],
                     files=json.dumps([path]), rules=json.dumps([rule]), sites="[]", cells="[]",
                     finding_ids=json.dumps([self.finding_id]), recorded_at=datetime.now(UTC).isoformat(),
                     pins=[dict(rule=rule, blob=self.rule_blob, text=list(self.rule_path.read_bytes()))],
                     rule_blobs=json.dumps({rule: self.rule_blob}))
        reply, = connection.execute("SELECT style_ticket_write('add',?)", (json.dumps(draft),)).fetchone()
        assert json.loads(reply)["status"] == "queued", reply



@dataclass(frozen=True)
class ProposalTicketRows:
    tickets: list[tuple[object, ...]]
    proposals: list[tuple[object, ...]]
    findings: list[tuple[object, ...]]
    pins: list[tuple[object, ...]]


def ticket_rows(connection: sqlite3.Connection) -> ProposalTicketRows:
    return ProposalTicketRows(
        connection.execute("SELECT * FROM tickets ORDER BY id").fetchall(),
        connection.execute("SELECT * FROM ticket_proposals ORDER BY ticket,proposal").fetchall(),
        connection.execute("SELECT * FROM held_findings ORDER BY finding_id").fetchall(),
        connection.execute("SELECT * FROM rule_texts ORDER BY blob").fetchall(),
    )


def counter(connection: sqlite3.Connection) -> int:
    return connection.execute("SELECT value FROM ticket_counter WHERE id=1").fetchone()[0]


def competing_write(database: Path) -> None:
    with closing(sqlite3.connect(database, timeout=0)) as writer:
        writer.execute("BEGIN IMMEDIATE")
        writer.rollback()


def crash_after_insert(extension: Path, repo: Path, earlier_issue: Path, draft: ProposalTicketDraft) -> None:
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    with style_ledger.open_ledger(repo) as ledger:
        connection = ledger._connection
        load_ticket_extension(connection, extension)
        context = style_next_adapter.EffectContext(ledger, repo)
        with ledger.selection_write():
            style_next_adapter.apply_effects(context, [
                {"kind": "advance_ticket_counter", "value": int(draft.reserved_id)},
                {"kind": "close", "issue": str(earlier_issue), "reason": "Earlier external effect"},
            ])
            with ledger.selection_effect():
                draft.add(connection)
                claim = connection.execute(
                    "SELECT build_ticket FROM held_findings WHERE finding_id=?", (draft.finding_id,),
                ).fetchone()
                if claim != (draft.reserved_id,) or counter(connection) != int(draft.reserved_id):
                    raise AssertionError(f"Expected both uncommitted effects, found claim {claim}")
                try:
                    competing_write(ledger.database)
                except sqlite3.OperationalError as locked:
                    if locked.sqlite_errorcode != sqlite3.SQLITE_BUSY:
                        raise
                else:
                    raise AssertionError("The second connection acquired the write lock")
                print("Child sees the reserved ID and the claim before abort. The second writer is busy.", flush=True)
                os.abort()
                raise AssertionError("The native abort returned")


class SharedConnectionTests(StylePlanFixture):
    extension: Path

    def prepare_draft(self, ledger: style_ledger.Ledger) -> tuple[ProposalTicketDraft, style_ledger.HeldFinding, Path]:
        rule = self.rule("prototype")
        self.sync()
        issue = self.held_proposal(rule, self.sources[0])
        self.proposals_field(issue.parent)
        finding, = ledger.held_findings(style_ledger.AllHeldFindings())
        definition = next(item for item in rules.load_rules(self.repo) if item.rule_id == rule)
        owner = next(row for row in unit_files.unit_worktrees(self.doc) if row.unit == "names")
        return ProposalTicketDraft(str(counter(ledger._connection) + 1), finding.finding_id,
                                   str(owner.staff_id), "crates/alpha", definition.blob, definition.path), finding, issue

    def publish(self, ledger: style_ledger.Ledger, draft: ProposalTicketDraft, finding: style_ledger.HeldFinding,
                issue: Path, expected_pin: str) -> style_plan.NextPhase:
        config = style_config.config_for_unit("names", staff.snapshot())
        owner = next(row for row in unit_files.unit_worktrees(self.doc) if row.unit == "names")
        observed = style_next_adapter.live_observation(self.repo, ledger, config.route.branch_point, owner.branch)
        refill = style_plan.RustRefill(ledger, owner, config, self.doc, self.plan, self.repo,
                                     self.plan.read_text(), frozenset(), 1)
        reads: list[style_next_adapter.DecisionInput] = []
        style_plan._refill_decisions(style_config.proposals_folder(self.doc), ledger.unit_name(draft.unit), reads=reads)
        self.assertIn(issue, [decision.path for decision in reads])
        reply = {
            "status": "selected",
            "decisions_read": [
                {"path": str(decision.path), "store": None if decision.store is None else str(decision.store),
                 "production": None if decision.production is None else str(decision.production),
                 "source": decision.source, "sha256": hashlib.sha256(decision.path.read_bytes()).hexdigest()}
                for decision in reads
            ],
            "ticket": {"id": draft.reserved_id, "phase": {
                "rule_texts": [{"rule": finding.rule, "blob": expected_pin}],
                "read_windows": {}, "proposal_cells": [{"rule": finding.rule, "path": finding.path}],
                "held_findings": [{"finding_id": finding.finding_id, "path": finding.path, "line": finding.line}],
                "waived_findings": [], "finding_needs": {}, "crate_targets": "library", "review_scope": "production",
            }},
            "effects": [
                {"kind": "advance_ticket_counter", "value": int(draft.reserved_id)},
                {"kind": "ticket_add", "row": {
                    "id": draft.reserved_id, "unit": draft.unit, "kind": "proposal", "family": "names",
                    "crate": draft.crate_path, "files": [finding.path], "rules": [finding.rule], "rule": "",
                    "sites": [], "cells": [], "proposal": str(issue), "finding_ids": [finding.finding_id],
                    "rule_blobs": {finding.rule: expected_pin},
                }},
                {"kind": "ticket_assign", "ticket": draft.reserved_id, "branch": owner.branch},
            ],
        }
        with mock.patch.object(ledger, "ticket_add", side_effect=lambda *_args, **_kwargs: draft.add(ledger._connection)):
            return style_plan._publish_rust_reply(refill, reply, observed)

    def assert_writer_busy(self, database: Path) -> None:
        with self.assertRaises(sqlite3.OperationalError) as locked:
            competing_write(database)
        self.assertEqual(locked.exception.sqlite_errorcode, sqlite3.SQLITE_BUSY)

    def test_pin_refusal_rolls_back_only_the_add(self) -> None:
        ledger = self.ledger()
        draft, finding, issue = self.prepare_draft(ledger)
        connection = ledger._connection
        load_ticket_extension(connection, self.extension)
        self.assertEqual(connection.execute("PRAGMA journal_mode").fetchone(), ("delete",))
        self.assertEqual(connection.execute("PRAGMA foreign_keys").fetchone(), (1,))
        before = ticket_rows(connection)
        plan_before = self.plan.read_bytes()
        revision_before = ledger.selection_revision()
        pin_texts = ledger.pinned_rule_texts
        check_current = style_next_adapter.check_current
        effect = ledger.selection_effect
        stages: list[str] = []

        def confirm_lock(stage: str) -> None:
            self.assert_writer_busy(ledger.database)
            stages.append(stage)

        def check_observation(expected: style_next_adapter.Observation, live: style_next_adapter.Observation) -> None:
            check_current(expected, live)
            confirm_lock("observation")

        def probe_claim() -> None:
            confirm_lock("native claim")

        def read_pins(identity: str) -> tuple[style_ledger.PinnedRuleText, ...]:
            confirm_lock("pin check")
            self.assertEqual(ledger.ticket_proposals(identity), (issue,))
            claimed, = ledger.named_held([finding.finding_id])
            self.assertEqual(claimed.build_ticket, style_ledger.BuildTicket(identity))
            return pin_texts(identity)

        @contextmanager
        def check_rollback() -> Generator[None]:
            try:
                with effect():
                    yield
            except style_next_adapter.StaleSelection:
                confirm_lock("after savepoint rollback")
                self.assertEqual(ticket_rows(connection), before)
                self.assertEqual(counter(connection), int(draft.reserved_id))
                raise

        connection.create_function("probe_claim", 0, probe_claim)
        connection.execute(
            "CREATE TEMP TRIGGER probe_claim AFTER UPDATE OF build_ticket ON held_findings "
            "BEGIN SELECT probe_claim(); END"
        )
        with (mock.patch.object(style_next_adapter, "check_current", side_effect=check_observation),
              mock.patch.object(ledger, "selection_effect", side_effect=check_rollback),
              mock.patch.object(ledger, "pinned_rule_texts", side_effect=read_pins),
              self.assertRaisesRegex(style_next_adapter.StaleSelection, "pinned")):
            self.publish(ledger, draft, finding, issue, "0" * 40)

        self.assertEqual(stages, ["observation", "native claim", "pin check", "after savepoint rollback"])
        competing_write(ledger.database)
        with closing(sqlite3.connect(ledger.database)) as reopened:
            self.assertEqual(counter(reopened), int(draft.reserved_id))
            self.assertEqual(ticket_rows(reopened), before)
            self.assertNotEqual(reopened.execute("SELECT revision FROM ledger_revision").fetchone()[0], revision_before)
        self.assertEqual(self.plan.read_bytes(), plan_before)
        self.assertEqual(tuple(self.plan.parent.parent.glob("rules/**/*")), ())

    def test_native_abort_releases_lock_and_restart_reuses_id(self) -> None:
        ledger = self.ledger()
        draft, finding, issue = self.prepare_draft(ledger)
        connection = ledger._connection
        before = ticket_rows(connection)
        revision_before = ledger.selection_revision()
        plan_before = self.plan.read_bytes()
        earlier_issue = self.root / "earlier-proposal.md"
        earlier_issue.write_text("---\nstatus: open\n---\n")
        result = REAL_RUN(
            [PYTHON_LAUNCHER, str(Path(__file__).resolve()), str(self.extension), "--crash",
             str(self.repo), str(earlier_issue), draft.reserved_id, draft.finding_id,
             draft.unit, draft.crate_path, draft.rule_blob, str(draft.rule_path)],
            capture_output=True, text=True, check=False, timeout=30,
        )
        self.assertEqual(result.returncode, -signal.SIGABRT, result.stdout + result.stderr)
        self.assertIn("The second writer is busy.", result.stdout)
        self.assertIn("status: closed\n", earlier_issue.read_text())
        self.assertEqual(self.plan.read_bytes(), plan_before)
        self.assertEqual(tuple(self.plan.parent.parent.glob("rules/**/*")), ())
        competing_write(ledger.database)
        restarted = self.ledger()
        self.assertEqual(counter(restarted._connection), int(draft.reserved_id) - 1)
        self.assertEqual(ticket_rows(restarted._connection), before)
        self.assertEqual(restarted.selection_revision(), revision_before)
        self.assertEqual(restarted._connection.execute("PRAGMA integrity_check").fetchall(), [("ok",)])
        load_ticket_extension(restarted._connection, self.extension)
        self.assertEqual(self.publish(restarted, draft, finding, issue, draft.rule_blob),
                         style_plan.PhaseWritten(draft.reserved_id))
        self.assertNotEqual(self.plan.read_bytes(), plan_before)
        self.assertTrue(tuple(self.plan.parent.parent.glob("rules/**/*")))
        self.assertEqual(restarted.ticket_get(draft.reserved_id)["state"], "assigned")
        self.assertEqual(restarted.ticket_proposals(draft.reserved_id), (issue,))
        claimed, = restarted.named_held([finding.finding_id])
        self.assertEqual(claimed.build_ticket, style_ledger.BuildTicket(draft.reserved_id))
        self.assertEqual(counter(restarted._connection), int(draft.reserved_id))
        self.assertIn("status: closed\n", earlier_issue.read_text())


def check_ledger():
    library, ledger, draft = sys.argv[1:]
    db = sqlite3.connect(ledger)
    db.enable_load_extension(True)
    try:
        db.load_extension(library, entrypoint="sqlite3_styleticket_init")
    finally:
        db.enable_load_extension(False)

    def write(action, request):
        return json.loads(db.execute("SELECT style_ticket_write(?,?)", (action, request)).fetchone()[0])

    assert db.execute("SELECT style_ticket_protocol()").fetchone() == (2,)
    assert write("decide-reservation-base", json.dumps(["", "", "saved"])) == {
        "result": {"candidates": ["saved"], "required": "HEAD"}}

    try:
        write("reserve-id", "{}")
    except sqlite3.OperationalError as error:
        assert "write transaction" in str(error), error
    else:
        raise AssertionError("The extension accepted a write outside the caller's transaction")
    db.execute("BEGIN IMMEDIATE")
    def refused(action, request, reason):
        before = tuple(db.iterdump())
        try:
            write(action, json.dumps(request))
        except sqlite3.Error as error:
            assert reason in str(error), error
        else:
            raise AssertionError((action, request))
        assert tuple(db.iterdump()) == before

    cell = dict(path="a.rs", tier="C", family=None, state="open", **{"crate": "alpha"})
    entry = dict(cell=cell, pin="", judgment="", blob=None)
    refused("save-history", ["store", "tip", ["ancestor"], "catalog", 7,
            [dict(entry, scope="file", ids=[], verdict="")]], "missing field `rule`")
    refused("lookup-lint", ["catalog", "store", 7, [dict(entry, tool="clippy", run=None)]], "missing field `rule`")
    proof = [{"mark_built_at_merge": {"names": ["absent"], "merge": "tip"}}]
    db.execute("SAVEPOINT proof_errors")
    db.execute("ALTER TABLE ledger_revision ADD COLUMN id INTEGER DEFAULT 1")
    db.execute("CREATE TABLE sync(id INTEGER, tip TEXT)")
    db.execute("INSERT INTO sync VALUES(1,'tip')")
    assert write("decide-build-inputs", json.dumps(proof)) == {"result": {"status": "full_proof"}}
    refused("decide-build-inputs", [{"mark_built_at_merge": {"merge": "tip"}}], "missing field")
    db.execute("DROP TABLE sync")
    refused("decide-build-inputs", proof, "no such table")
    db.execute("ROLLBACK TO proof_errors")
    db.execute("RELEASE proof_errors")
    empty = dict(revision=0, recorded_at="now", effects=[])
    assert write("build-change", json.dumps(empty)) == {"status": "applied"}
    refused("build-change", dict(empty, revision=1), "ledger changed during verification")
    refused("build-change", dict(empty, revision=1, effects=[{"recheck": []}]), "ledger changed during verification")
    db.execute("UPDATE schema_version SET version=53")
    refused("build-change", empty, "ticket writes require ledger schema 54")
    db.execute("UPDATE schema_version SET version=54")
    assert write("reserve-id", "{}")["id"] == "1"
    db.execute("SAVEPOINT add_ticket")
    assert write("add", draft)["status"] == "queued"
    assert write("add", draft)["status"] == "matching"
    assert db.execute("SELECT build_ticket FROM held_findings").fetchone() == ("1",)
    candidate = dict(ticket="1", unit="names", path="a.rs", line=1, idea="test", now="now")
    write("candidate", json.dumps(candidate))
    write("candidate", json.dumps(candidate))
    assert db.execute("SELECT idea FROM rule_candidates").fetchall() == [("test",)]
    listing = dict(tip="tip", pins=[["rule", "pin"]], sites=[["rule", "pin", "a.rs", 1, "text"]])
    write("listed-sites", json.dumps(listing))
    assert db.execute("SELECT text FROM listed_sites").fetchall() == [("text",)]
    paths = [(path, path, True) for path in ("src/a.rs", "src/generated/b.rs", "src/vendor/c.rs", "src/d.rs")]
    sites = write("decide-record-site-paths", json.dumps([paths, ["src/generated"], ["src"], "."]))
    assert sites == {"result": ["src", None, None, "src"]}
    catalog = [["listed", "B", "partial"], ["module", "D", ""]]
    names = ["module", "listed#uncovered", "listed"]
    assert write("decide-record-rules", json.dumps([names, catalog])) == {"result": [[1, "D"], [0, "C"], [0, "B"]]}
    metadata = [["file", ".", True], ["module", ".", False]]
    components = write("decide-record-components", json.dumps([names + ["missing"], catalog, metadata]))
    assert components == {"result": [True, [["module", "D", "module", ".", False],
                                           ["listed#uncovered", "C", "file", ".", False],
                                           ["listed", "B", "file", ".", True]]]}
    for declared, path, expected in (("file", "src/a.rs", "module"), ("file", "src", "crate"),
                                     ("manifest", "src/a.rs", "manifest"), ("file", "src/a.txt", "file")):
        scope = write("decide-record-deletion-scope", json.dumps(["D", declared, path, ["src"]]))
        assert scope == {"result": expected}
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
    for table in ("rule_candidates", "listed_rules", "listed_sites"):
        assert not other.execute("SELECT * FROM " + table).fetchall(), table
    other.close()
    db.close()


if __name__ == "__main__":
    if "--crash" not in sys.argv:
        check_ledger()
        del sys.argv[2:]
    extension = Path(sys.argv.pop(1)).resolve(strict=True)
    if sys.argv[1:2] == ["--crash"]:
        _, _, repo, earlier, ticket, finding_id, unit, crate_path, blob, path = sys.argv
        crash_after_insert(extension, Path(repo), Path(earlier),
                           ProposalTicketDraft(ticket, finding_id, unit, crate_path, blob, Path(path)))
    else:
        print(f"Python {sys.version.split()[0]} at {sys.executable}, SQLite {sqlite3.sqlite_version}", flush=True)
        SharedConnectionTests.extension = extension
        unittest.main(verbosity=2)

"#;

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
