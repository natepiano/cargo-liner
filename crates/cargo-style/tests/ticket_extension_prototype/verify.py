"""Verify the prototype with the real selection transaction and ledger schema."""

from __future__ import annotations

from collections.abc import Generator
from contextlib import closing, contextmanager
from dataclasses import dataclass
from datetime import UTC, datetime
import hashlib
import json
from pathlib import Path
import resource
import signal
import sqlite3
import sys
import unittest
from unittest import mock

from scripts.production import staff
from scripts.style import style_config, style_ledger, style_next_adapter, style_plan, unit_files
from scripts.style import rules
from scripts.style.style_plan_test_support import PYTHON_LAUNCHER, REAL_RUN, StylePlanFixture


def load_ticket_extension(connection: sqlite3.Connection, extension: Path) -> None:
    connection.enable_load_extension(True)
    try:
        connection.load_extension(str(extension), entrypoint="sqlite3_ticketprototype_init")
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
        connection.execute(
            "SELECT ticket_prototype_add(?, ?, ?, ?, ?, ?, ?)",
            (self.reserved_id, self.finding_id, self.unit, self.crate_path, self.rule_blob,
             self.rule_path.read_bytes(), datetime.now(UTC).isoformat()),
        ).fetchone()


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
                connection.execute("SELECT ticket_prototype_crash()").fetchone()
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


if __name__ == "__main__":
    extension = Path(sys.argv.pop(1)).resolve(strict=True)
    if sys.argv[1:2] == ["--crash"]:
        _, _, repo, earlier, ticket, finding_id, unit, crate_path, blob, path = sys.argv
        crash_after_insert(extension, Path(repo), Path(earlier),
                           ProposalTicketDraft(ticket, finding_id, unit, crate_path, blob, Path(path)))
    else:
        print(f"Python {sys.version.split()[0]} at {sys.executable}, SQLite {sqlite3.sqlite_version}", flush=True)
        SharedConnectionTests.extension = extension
        unittest.main()
