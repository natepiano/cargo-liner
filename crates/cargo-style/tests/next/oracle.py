"""Run pinned Python selection on copies of the native fixtures."""

from __future__ import annotations

from contextlib import closing, redirect_stdout
from dataclasses import asdict, dataclass, field, replace
from errno import ENOENT
from io import StringIO
import json
import os
from pathlib import Path
import pwd
import re
import shutil
import socket
import sqlite3
import subprocess
import sys
from types import FrameType
from unittest.mock import patch

from oracle import ALPHA, BETA, BRANCH, SOURCE, STAMP, Fixture, Selection
from oracle import board_value, fixture, git, missing_pushed_branch, save_open_ticket, source_path, write_state
from scripts.agents import remote
from scripts.copies.copies_test_support import copies_environment
from scripts.lib import berth_board
from scripts.production import staff, unit_config
from scripts.production.staff_test_support import fixture_unit_location, isolated_staff_file, recorded_showrunner
from scripts.style import rules, style_config, style_ledger, style_plan, style_proposals
from scripts.style.ledger_test_support import write_style_units
from scripts.style.style_plan_test_support import CLASS_RULES
from scripts.style.unit_files import UnitWorktree
from scripts.style.unit_plans import AllCrates, PilotCrates

UNIT_NAME = "names"
PLAN = Path("docs/style-production/units/names.md")
STYLE = "style/main"
KEEP = source_path(ALPHA)
OTHER = source_path(ALPHA, "other")
BETA_FILE = source_path(BETA)
TICKET_FIELDS = ("id", "unit", "kind", "family", "crate", "files", "rules", "rule", "sites",
                 "cells", "rule_blobs", "state", "branch", "proposal", "finding_ids", "checkpoint")
SELECTION_FIELDS = ("kind", "family", "crate", "files", "rules", "rule", "sites", "cells")
INSERT_FIELDS = ("id", "unit", *SELECTION_FIELDS, "rule_blobs")
Board = berth_board.Board | berth_board.BoardUnavailable


def point_unit(unit: str, repo: Path) -> None:
    identity = staff.StaffId(unit)
    row = staff.snapshot().by_id(identity)
    assert row is not None, unit
    _ = staff.set_worktree(identity, staff.PresentWorktree(remote.local_machine(), repo), expected=row.worktree)


def ticket_value(ticket: style_ledger.TicketRecord) -> dict[str, object]:
    reading = dict(ticket)
    return {key: reading[key] for key in TICKET_FIELDS}


def pending_path(repo: Path) -> Path:
    return style_ledger.publication_path(repo, "pending-sync")


def pending_value(path: Path) -> str | None:
    return path.read_text() if path.exists() else None


def projection(repo: Path, database: Path) -> dict[str, object]:
    with closing(sqlite3.connect(database)) as connection:
        ids = [row[0] for row in connection.execute("SELECT id FROM tickets ORDER BY id")]
        waits = [row[0] for row in connection.execute("SELECT unit FROM sync_waits ORDER BY unit")]
        counter, = connection.execute("SELECT value FROM ticket_counter WHERE id=1").fetchone()
    with style_ledger.Ledger(repo, database, access=style_ledger.LedgerAccess.READ_ONLY) as ledger:
        tickets = {identity: ticket_value(ledger.ticket_get(identity)) for identity in ids}
    return {"tickets": tickets, "sync_waits": waits, "pending_sync": pending_value(pending_path(repo)),
            "ticket_counter": counter}


@dataclass
class Effects:
    pending: Path
    values: list[dict[str, object]] = field(default_factory=list)

    def trace(self, frame: FrameType, event: str, result: object) -> None:
        if event != "return":
            return
        locals_ = frame.f_locals
        match frame.f_code.co_name:
            case "next_ticket_id" if isinstance(locals_.get("self"), style_ledger.Ledger) and isinstance(result, str):
                self.values.append({"kind": "advance_ticket_counter", "value": int(result)})
            case "ticket_add" if isinstance(ledger := locals_.get("self"), style_ledger.Ledger):
                row = ticket_value(ledger.ticket_get(locals_["id"]))
                self.values.append({"kind": "ticket_add", "row": {key: row[key] for key in INSERT_FIELDS}})
            case "ticket_assign" if isinstance(locals_.get("self"), style_ledger.Ledger):
                self.values.append({"kind": "ticket_assign", "ticket": locals_["id"], "branch": locals_["branch"]})
            case "ticket_drop" if isinstance(locals_.get("self"), style_ledger.Ledger):
                self.values.append({"kind": "ticket_drop", "ticket": locals_["id"]})
            case "wait_for_sync" | "clear_sync_wait" if isinstance(locals_.get("self"), style_ledger.Ledger):
                self.values.append({"kind": frame.f_code.co_name, "unit": locals_["unit"]})
            case "atomic_write" if locals_.get("path") == self.pending:
                self.values.append({"kind": "write_pending_sync", "target": self.pending.read_text().strip()})
            case "unlink" if locals_.get("self") == self.pending and not self.pending.exists():
                self.values.append({"kind": "delete_pending_sync"})

    def notes(self, repo: Path, output: str) -> list[dict[str, str]]:
        notes = []
        for line in output.splitlines():
            if line.startswith("dropped "):
                ticket, reason = line.removeprefix("dropped ").split(": ", 1)
                effect = next(value for value in self.values if value["kind"] == "ticket_drop"
                              and value["ticket"] == ticket)
                effect["reason"] = reason
            elif ranked := re.fullmatch(r"waiting \w+: (.+) has open (\w+) work", line):
                path, higher = ranked.groups()
                notes.append({"kind": "rank_wait", "path": path, "higher_family": higher})
            elif unsynced := re.fullmatch(r"waiting for sync: (.+): (.+) changed in ([0-9a-f]+), not in the synced tip ([0-9a-f]+)", line):
                ticket, path, commit, synced = unsynced.groups()
                notes.append({"kind": "unsynced_change", "ticket": ticket, "path": path,
                              "commit": git(repo, "rev-parse", commit), "synced_tip": git(repo, "rev-parse", synced)})
            elif line.startswith("waiting "):
                raise AssertionError(f"unrecognized Python note {line!r}")
        return notes


@dataclass
class Case:
    fixture: Fixture
    unit: str
    selection: Selection = field(default_factory=Selection)
    limit: int = 1
    second_board: Board | None = None

    @property
    def repo(self) -> Path:
        return self.fixture.repo

    def use(self, *families: rules.Family, scope: AllCrates | PilotCrates = AllCrates()) -> None:
        self.selection = replace(self.selection, families=families,
                                 family_scopes={family: scope for family in families})

    def start(self) -> str:
        doc = self.fixture.root.parent / "production.md"
        _ = doc.write_text(f"# Style fixture\n- **Kind:** style\n- **Merge branch:** {STYLE}\n"
                           + f"- **Showrunner checkout:** {self.repo}\n- **Branch point:** main\n", encoding="utf-8")
        owned = style_config.StyleUnitAssignment(UNIT_NAME, self.selection.families, self.limit)
        others = tuple(style_config.StyleUnitAssignment(f"fixture-{family}", (family,))
                       for family in style_plan.FAMILIES if family not in owned.families)
        write_style_units(doc, (owned, *others))
        tip = self.fixture.start()
        _ = git(self.repo, "branch", STYLE, tip)
        _ = git(self.repo, "switch", "-q", BRANCH)
        point_unit(self.unit, self.repo)
        self.sync(tip)
        return tip

    def sync(self, tip: str) -> None:
        with closing(sqlite3.connect(self.fixture.database)) as connection, connection:
            _ = connection.execute("INSERT OR REPLACE INTO sync VALUES (1, ?, ?, ?)",
                                   (tip, "refs/heads/" + STYLE, STAMP))

    def queue(self, identity: str, path: str, rule: str, *, crate: str = ALPHA) -> None:
        with style_ledger.Ledger(self.repo, self.fixture.database) as ledger:
            ledger.ticket_add(identity, self.unit, "read", "names", crate, [path], [rule])

    def assign(self, identity: str) -> None:
        with style_ledger.Ledger(self.repo, self.fixture.database) as ledger:
            ledger.ticket_assign(identity, BRANCH)
            _ = ledger.ticket_base(identity)

    def wait_for_sync(self) -> None:
        with style_ledger.Ledger(self.repo, self.fixture.database) as ledger:
            ledger.wait_for_sync(self.unit)

    def board(self, *paths: str) -> berth_board.Board:
        return berth_board.Board(tuple(
            berth_board.Reservation(str(index), "refs/heads/main", self.repo, "product", (path,), "active", "blocking")
            for index, path in enumerate(paths)))

    def main_change(self, path: str = KEEP) -> str:
        _ = git(self.repo, "switch", "-q", "main")
        self.fixture.write(path, "fn main_change() {}\n")
        tip = self.fixture.commit("Change source on main")
        _ = git(self.repo, "switch", "-q", BRANCH)
        return tip

    def checkpoint(self, identity: str, path: str, rule: str) -> str:
        self.queue(identity, path, rule)
        self.assign(identity)
        self.fixture.write(path, f"fn checkpoint_{identity}() {{}}\n")
        tip = self.fixture.commit("Finish read ticket " + identity)
        with style_ledger.Ledger(self.repo, self.fixture.database) as ledger:
            pin = next(item.blob for item in rules.load_rules(self.repo) if item.rule_id == rule)
            ledger.record(rule, path, tip, pin, "clean", ticket=identity, worker="fixture",
                          input_scope=style_ledger.DeclaredInputScope.RULE)
            ledger.ticket_checkpoint(identity, tip)
        return tip


def configure(case: Case, repo: Path, doc: Path) -> Path:
    first = case.selection.families[0]
    scope = case.selection.family_scopes[first]
    pilot = "" if isinstance(scope, AllCrates) else (
        "- **Pilot scope:** " + ", ".join(Path(path).name for path in sorted(scope.members)) + "\n")
    plan = repo / PLAN
    plan.parent.mkdir(parents=True, exist_ok=True)
    _ = plan.write_text("# Standing names\n\n## Delegation Context\n\n- **Project:** fixture\n" + pilot +
                        "\n## Phases\n", encoding="utf-8")
    _ = unit_config.write(repo, unit_config.UnitConfig(unit_config.PlanFile(PLAN), unit_config.NoAppPort(), ()))
    _ = doc.write_text("# Style production\n- **Kind:** style\n", encoding="utf-8")
    return plan


def outcome_value(result: style_plan.NextPhase, repo: Path, database: Path,
                  before: dict[str, object]) -> dict[str, object]:
    match result:
        case style_plan.PhaseWritten(ticket_id=identity):
            with style_ledger.Ledger(repo, database, access=style_ledger.LedgerAccess.READ_ONLY) as ledger:
                saved = ledger.ticket_get(identity)
            row = ticket_value(saved)
            selected = {key: row[key] for key in SELECTION_FIELDS}
            return {"status": "selected", "ticket": {**selected, "id": identity,
                    "origin": "retained" if identity in before["tickets"] else "new",
                    "base": saved["base"]}}
        case style_plan.Resumed(ticket_id=identity):
            return {"status": "resume", "ticket": identity}
        case style_plan.WaitingForMerge():
            return {"status": "merge_wait", "ticket": result.ticket_id, "checkpoint": result.checkpoint,
                    "reason": result.reason, "families": [asdict(item) for item in result.families]}
        case style_plan.WaitingForSync():
            return {"status": "sync_wait", "count": result.unclassified, "reason": result.reason,
                    "families": [asdict(item) for item in result.families]}
        case style_plan.WaitingForStructure():
            return {"status": "structure_wait", "crates": result.crates, "count": result.unclassified,
                    "families": [asdict(item) for item in result.families]}
        case style_plan.MergeStyleBranchFirst():
            return {"status": "merge_style_branch_first", "cell_count": result.cell_count, "unit_tip": result.unit_tip,
                    "style_branch": result.style_branch, "families": [asdict(item) for item in result.families]}
        case style_plan.UnitNeedsSyncedTip():
            return {"status": "unit_needs_synced_tip", "unit_tip": result.unit_tip, "synced_tip": result.synced_tip,
                    "families": [asdict(item) for item in result.families]}
        case berth_board.BoardUnavailable(reason=reason):
            return {"status": "unavailable", "prerequisite": {"kind": "board", "reason": reason}}
        case _:
            raise AssertionError(f"unexpected Python outcome {result!r}")


def state_value(case: Case) -> None:
    state_path = case.fixture.root / "state.json"
    write_state(case.fixture, case.selection)
    state = json.loads(state_path.read_text())
    state["unit"]["staff_id"] = case.unit
    state["open_tickets"] = case.limit
    state["worktree"] = str(case.repo)
    state["proposals_folder"] = str(case.fixture.proposals)
    state["production_id"] = production_owner(case.unit).id
    if (text := pending_value(pending_path(case.repo))) is not None:
        state["pending_sync"] = text.strip()
    if case.second_board is not None:
        state["second_board"] = board_value(case.second_board)
    _ = state_path.write_text(json.dumps(state), encoding="utf-8")


def select(case: Case, expected: str, *, reason: str = "") -> dict[str, object]:
    state_value(case)
    reference = case.fixture.root / "reference"
    repo = reference / "repo"
    _ = shutil.copytree(case.repo, repo)
    state_dir = reference / "state"
    database = state_dir / repo.name / "ledger.sqlite"
    database.parent.mkdir(parents=True)
    with (closing(sqlite3.connect(case.fixture.database)) as source,
          closing(sqlite3.connect(database)) as destination):
        source.backup(destination)
    doc = reference / "production.md"
    plan = configure(case, repo, doc)
    point_unit(case.unit, repo)
    row = UnitWorktree(staff.StaffId(case.unit), UNIT_NAME, BRANCH, repo, STYLE)
    config = style_config.StyleRepositoryConfig(
        (style_config.StyleUnitAssignment(UNIT_NAME, case.selection.families, case.limit),),
        style_config.StyleShowrunnerRoute(STYLE, case.selection.branch_point, doc, repo),
    )
    before = projection(repo, database)
    with closing(sqlite3.connect(database)) as connection:
        synced = connection.execute("SELECT tip FROM sync WHERE id=1").fetchone()
    observed = {"main_tip": style_ledger.pushed_branch_point_tip(repo, case.selection.branch_point),
                "synced_tip": synced[0] if synced else None, "unit_tip": git(repo, "rev-parse", BRANCH),
                "rule_pins": {rule.rule_id: rule.blob for rule in rules.load_rules(repo)}, "ledger_revision": "absent"}
    effects = Effects(pending_path(repo))
    output = StringIO()
    boards = iter((case.selection.board, case.second_board if case.second_board is not None else case.selection.board))
    board_reads = 0

    def read_board(_repo: Path) -> Board:
        nonlocal board_reads
        board_reads += 1
        if board_reads == 2:
            with closing(sqlite3.connect(database)) as connection:
                assert connection.execute("SELECT unit FROM sync_waits WHERE unit=?", (case.unit,)).fetchone()
        return next(boards)

    with (patch.dict(os.environ, {"STYLE_LEDGER_STATE_DIR": str(state_dir)}),
          patch.object(style_config, "config_for_unit", return_value=config),
          patch.object(style_plan, "unit_worktrees", return_value=(row,)),
          patch.object(style_plan, "family_pilot_scopes", return_value=case.selection.family_scopes),
          patch.object(style_plan, "unit_file_holders", return_value=case.selection.holders),
          patch.object(berth_board, "read_board", side_effect=read_board),
          redirect_stdout(output)):
        previous = sys.getprofile()
        sys.setprofile(effects.trace)
        try:
            result = style_plan._next_phase(UNIT_NAME, plan, repo, style_plan.NoWorkerDispatch())
        except style_ledger.LedgerError as error:
            if expected != "refusal" or reason not in str(error):
                raise
            assert projection(repo, database) == before, error
            return {"name": case.fixture.root.name, "unit": case.unit, "expectation": "refusal",
                    "exit_code": 1, "diagnostic": [reason]}
        finally:
            sys.setprofile(previous)
    after = projection(repo, database)
    notes = effects.notes(repo, output.getvalue())
    outcome = outcome_value(result, repo, database, before)
    assert outcome["status"] == expected, (case.fixture.root.name, outcome, effects.values, notes)
    if reason:
        assert reason in outcome["reason"], outcome
    return {"name": case.fixture.root.name, "unit": case.unit, "expectation": "parity", "outcome": outcome,
            "observed": observed,
            "before": before, "after": after, "effects": effects.values, "notes": notes,
            "board_reads": board_reads}


def selected_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for name in ("new-read", "retained-read", "structure"):
        case = Case(fixture(root, name), unit)
        case.fixture.write(KEEP, SOURCE)
        if name == "structure":
            case.use("modules")
            rule = case.fixture.regex_rule("structure", "D", "modules", "sample")
        else:
            rule = case.fixture.read_rule()
        _ = case.start()
        if name == "retained-read":
            case.queue("7", KEEP, rule)
        reply = select(case, "selected")
        assert reply["outcome"]["ticket"]["files"] == [KEEP], reply
        assert reply["outcome"]["ticket"]["origin"] == ("retained" if name == "retained-read" else "new"), reply
        assert [item["kind"] for item in reply["effects"]] == (
            ["ticket_assign", "clear_sync_wait"] if name == "retained-read"
            else ["advance_ticket_counter", "ticket_add", "ticket_assign", "clear_sync_wait"]), reply
        cases.append(reply)
    return cases


def retained_listed_case(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "retained-listed-additional-rule"), unit)
    canonical = case.fixture.regex_rule("listed", "B", "names", "sample")
    other = case.fixture.read_rule()
    case.fixture.write(KEEP, SOURCE)
    _ = case.start()
    sites = [{"rule": canonical, "path": KEEP, "line": 1, "text": SOURCE.strip()}]
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "listed", "names", ALPHA, [KEEP], [canonical, other], canonical, sites)
    reply = select(case, "selected")
    ticket = reply["outcome"]["ticket"]
    assert ticket["origin"] == "retained" and ticket["rules"] == [canonical, other], reply
    assert ticket["rule"] == canonical and ticket["sites"] == sites, reply
    return [reply]


def crate_reservation_case(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "empty-structure-with-reserved-file"), unit)
    case.use("modules")
    rule = case.fixture.regex_rule("structure", "D", "modules", "sample")
    case.fixture.write(KEEP, SOURCE)
    _ = case.start()
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("1", unit, "structure", "modules", ALPHA, [], [rule])
    peer = fixture_unit_location(production_owner(unit), "peer", case.fixture.root / "peer-checkout")
    save_open_ticket(case.fixture, str(peer.id), "2", rule, ALPHA, KEEP)
    return [select(case, "refusal", reason=f"overlap: {KEEP} held by ticket 2")]


def ticket_counter_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for name in ("advance-ticket-counter", "legacy-ticket-id"):
        case = Case(fixture(root, name), unit)
        rule = case.fixture.read_rule()
        case.fixture.write(KEEP, SOURCE)
        _ = case.start()
        with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
            _ = connection.execute("UPDATE ticket_counter SET value=40 WHERE id=1")
        if name == "legacy-ticket-id":
            case.queue("1", KEEP, rule)
            with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
                _ = connection.execute("UPDATE tickets SET id='legacy-ticket', state='dropped' WHERE id='1'")
            reply = select(case, "refusal",
                           reason="legacy ticket ids remain; run migrate-staff-ids before creating tickets")
        else:
            reply = select(case, "selected")
            assert reply["before"]["ticket_counter"] == 40 and reply["after"]["ticket_counter"] == 41, reply
            assert reply["outcome"]["ticket"]["id"] == "41", reply
            assert reply["effects"][0] == {"kind": "advance_ticket_counter", "value": 41}, reply
        cases.append(reply)
    return cases


def queued_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for name in ("busy-drop", "rank-drop", "scope-drop", "extra-drop", "extra-kept"):
        case = Case(fixture(root, name, ("alpha", "beta")), unit)
        rule = case.fixture.read_rule()
        for path in (KEEP, OTHER, BETA_FILE):
            case.fixture.write(path, SOURCE)
        if name == "busy-drop":
            case.selection = replace(case.selection, board=case.board(KEEP))
        elif name == "rank-drop":
            _ = case.fixture.read_rule("type-review", "types", "alpha")
            case.selection = replace(case.selection, family_scopes={"names": AllCrates(), "types": AllCrates()})
        elif name == "scope-drop":
            case.use("names", scope=PilotCrates(frozenset({ALPHA})))
        elif name == "extra-kept":
            case.limit = 2
        _ = case.start()
        path = BETA_FILE if name == "scope-drop" else KEEP
        case.queue("1", path, rule, crate=BETA if name == "scope-drop" else ALPHA)
        if name.startswith("extra-"):
            case.queue("2", OTHER, rule)
        reply = select(case, "selected")
        drops = [(item["ticket"], item["reason"]) for item in reply["effects"] if item["kind"] == "ticket_drop"]
        assert drops == {
            "busy-drop": [("1", "files busy")], "rank-drop": [("1", f"{KEEP} has open types work")],
            "scope-drop": [("1", "outside pilot scope")], "extra-drop": [("2", "files busy")], "extra-kept": [],
        }[name], reply
        if name == "extra-drop":
            assert [item["kind"] for item in reply["effects"]] == [
                "ticket_assign", "ticket_drop", "clear_sync_wait"], reply
        if name == "extra-kept":
            assert reply["after"]["tickets"]["2"]["state"] == "queued", reply
        cases.append(reply)
    return cases


def resume_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for name in ("at-limit", "pending-merged", "pending-unmerged"):
        case = Case(fixture(root, name), unit)
        rule = case.fixture.read_rule()
        case.fixture.write(KEEP, SOURCE)
        if name != "at-limit":
            case.limit = 2
            case.fixture.write(OTHER, SOURCE)
        tip = case.start()
        for identity, path in (("1", KEEP), ("2", OTHER))[:case.limit]:
            case.queue(identity, path, rule)
            case.assign(identity)
        if name != "at-limit":
            target = tip if name == "pending-merged" else case.main_change(BETA_FILE)
            if name == "pending-unmerged":
                case.sync(target)
            _ = pending_path(case.repo).write_text(target + "\n", encoding="utf-8")
        case.wait_for_sync()
        reply = select(case, "resume")
        assert reply["outcome"]["ticket"] == "1", reply
        assert [item["kind"] for item in reply["effects"]] == (
            ["delete_pending_sync", "clear_sync_wait"] if name == "pending-merged" else ["clear_sync_wait"]), reply
        if name == "pending-unmerged":
            assert reply["after"]["pending_sync"] == target + "\n", reply
        cases.append(reply)
    return cases


def merge_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for name in ("two-checkpoints", "checkpoint-overlap", "no-disjoint", "unknown-footprint"):
        case = Case(fixture(root, name), unit)
        case.limit = 2
        rule = case.fixture.read_rule()
        case.fixture.write(KEEP, SOURCE)
        if name == "two-checkpoints":
            case.fixture.write(OTHER, SOURCE)
        _ = case.start()
        checkpoint = case.checkpoint("1", KEEP, rule)
        if name == "two-checkpoints":
            _ = case.checkpoint("2", OTHER, rule)
        elif name == "checkpoint-overlap":
            case.queue("2", KEEP, rule)
        elif name == "no-disjoint":
            case.selection = replace(case.selection, board=case.board(KEEP))
        elif name == "unknown-footprint":
            with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
                _ = connection.execute("UPDATE tickets SET base='' WHERE id='1'")
        reply = select(case, "merge_wait", reason={
            "two-checkpoints": "two waiting checkpoints", "checkpoint-overlap": f"overlap: {KEEP}",
            "no-disjoint": "no disjoint ticket available", "unknown-footprint": "footprint unknown",
        }[name])
        assert reply["outcome"]["ticket"] == "1" and reply["outcome"]["checkpoint"] == checkpoint, reply
        cases.append(reply)
    return cases


def merged_predecessor_case(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "merged-predecessor-overlap"), unit)
    case.limit = 2
    rule = case.fixture.read_rule()
    for path in (KEEP, OTHER):
        case.fixture.write(path, SOURCE)
    _ = case.start()
    predecessor = case.checkpoint("1", KEEP, rule)
    case.queue("2", OTHER, rule)
    case.assign("2")
    _ = git(case.repo, "branch", "-f", STYLE, predecessor)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        _ = ledger.ticket_merge("1")
        assert ledger.ticket_get("1")["state"] == "merged"
        assert ledger.ticket_get("2")["state"] == "assigned"
    case.sync(predecessor)
    case.fixture.write(KEEP, "fn successor_edits_predecessor_path() {}\n")
    _ = case.fixture.commit("Edit the merged predecessor's path")
    reply = select(case, "merge_wait", reason=f"overlap: {KEEP}")
    assert reply["outcome"]["ticket"] == "2" and reply["effects"] == [], reply
    return [reply]


def merged_predecessor_reference_case(root: Path, unit: str) -> list[dict[str, object]]:
    return [merged_predecessor_reference(root, unit, commit=True),
            merged_predecessor_reference(root, unit, commit=False),
            expanded_worktree_reference(root, unit)]


def queue_rename(case: Case, identity: str, rule: str, path: str, declaration: str, old: str, new: str) -> None:
    issue = case.fixture.proposals / f"renamed-{identity}.md"
    _ = issue.write_text("---\nstatus: closed\n---\n", encoding="utf-8")
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        pin = next(item.blob for item in rules.load_rules(case.repo) if item.rule_id == rule)
        finding = ledger.hold(rule, path, 2, f"    {old},", "rename",
                              f"{declaration}::{old}", f"{declaration}::{new}", pin, "outside")
        ledger.file_held(finding.finding_id, issue)
        ledger.ticket_add(identity, case.unit, "proposal", "names", ALPHA, [path], [rule],
                          proposal=str(issue), finding_ids=(finding.finding_id,))


def checkpoint_rename(case: Case, rule: str) -> str:
    queue_rename(case, "1", rule, KEEP, "Outcome", "Old", "New")
    case.assign("1")
    case.fixture.write(KEEP, "pub enum Outcome {\n    New,\n}\n")
    predecessor = case.fixture.commit("Rename the enum variant")
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_checkpoint("1", predecessor)
    return predecessor


def merge_rename(case: Case, predecessor: str) -> None:
    _ = git(case.repo, "branch", "-f", STYLE, predecessor)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        _ = ledger.ticket_merge("1")
        assert ledger.ticket_get("1")["state"] == "merged" and ledger.ticket_get("2")["state"] == "assigned"
    case.sync(predecessor)


def select_overlap(case: Case, path: str) -> dict[str, object]:
    case.limit = 1
    with patch.object(style_proposals, "renumber"):
        reply = select(case, "merge_wait", reason=f"overlap: {path}")
    assert reply["outcome"]["ticket"] == "2" and reply["effects"] == [], reply
    return reply


def merged_predecessor_reference(root: Path, unit: str, *, commit: bool) -> dict[str, object]:
    name = "merged-predecessor-new-reference" if commit else "merged-predecessor-worktree-reference"
    case = Case(fixture(root, name), unit)
    case.limit = 2
    rule = case.fixture.read_rule()
    case.fixture.write(KEEP, "pub enum Outcome {\n    Old,\n}\n")
    case.fixture.write(OTHER, SOURCE)
    base = case.start()
    predecessor = checkpoint_rename(case, rule)
    case.queue("2", OTHER, rule)
    case.assign("2")
    merge_rename(case, predecessor)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        saved = ledger.ticket_get("1")
        reservation = ledger.open_ticket_reservation(saved)
        assert reservation.reference_names == frozenset({"Old"}) and OTHER not in reservation.paths
        assert OTHER not in ledger.pipeline_footprint(saved, frozenset({base, predecessor}))
    case.fixture.write(OTHER, "use crate::Outcome::Old;\n")
    if commit:
        successor = case.fixture.commit("Reference the old name from the successor")
        assert git(case.repo, "diff", "--name-only", predecessor, successor) == OTHER
        with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
            assert OTHER in ledger.pipeline_footprint(ledger.ticket_get("1"), frozenset({base, predecessor, successor}))
    else:
        assert git(case.repo, "symbolic-ref", "HEAD") == f"refs/heads/{BRANCH}"
        assert git(case.repo, "diff", "--cached", "--name-only") == ""
        assert git(case.repo, "diff", "--name-only") == OTHER
        assert git(case.repo, "show", f"HEAD:{OTHER}") == SOURCE.strip()
    return select_overlap(case, OTHER)


def expanded_worktree_reference(root: Path, unit: str) -> dict[str, object]:
    case = Case(fixture(root, "merged-predecessor-expanded-worktree-reference"), unit)
    case.limit = 2
    rule = case.fixture.read_rule()
    third = source_path(ALPHA, "uses")
    case.fixture.write(KEEP, "pub enum Outcome {\n    Old,\n}\n")
    case.fixture.write(OTHER, "pub enum Followup {\n    Bar,\n}\n")
    case.fixture.write(third, SOURCE)
    base = case.start()
    predecessor = checkpoint_rename(case, rule)
    queue_rename(case, "2", rule, OTHER, "Followup", "Bar", "Baz")
    case.assign("2")
    merge_rename(case, predecessor)
    case.fixture.write(OTHER, "pub enum Followup {\n    Baz,\n}\n")
    reference = "use crate::other::Followup::Bar;\n"
    case.fixture.write(third, reference)
    successor = case.fixture.commit("Add a reference to the successor rename")
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        prior = ledger.ticket_get("1")
        current = ledger.ticket_get("2")
        reservation = ledger.open_ticket_reservation(current)
        assert reservation.reference_names == frozenset({"Bar"}) and third not in reservation.paths
        assert third not in ledger.pipeline_footprint(current, frozenset({base, predecessor}))
        tips = frozenset({base, predecessor, successor})
        assert third in ledger.pipeline_footprint(current, tips)
        assert third not in ledger.pipeline_footprint(prior, tips)
    case.fixture.write(third, reference + "use crate::Outcome::Old;\n")
    assert git(case.repo, "symbolic-ref", "HEAD") == f"refs/heads/{BRANCH}"
    assert git(case.repo, "diff", "--cached", "--name-only") == ""
    assert git(case.repo, "diff", "--name-only") == third
    return select_overlap(case, third)


def sync_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for name in ("no-tip", "unknown-main", "main-moved", "ticket-file-changed", "unsynced-unit-file", "second-board"):
        case = Case(fixture(root, name), unit)
        rule = case.fixture.read_rule()
        case.fixture.write(KEEP, SOURCE)
        _ = case.start()
        if name == "no-tip":
            with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
                _ = connection.execute("DELETE FROM sync")
        elif name == "unknown-main":
            case.fixture.write(KEEP, "fn unit_change() {}\n")
            case.sync(case.fixture.commit("Save a synced tip outside main ancestry"))
            _ = case.main_change()
        elif name == "main-moved":
            case.limit = 2
            case.queue("1", KEEP, rule)
            case.assign("1")
            _ = case.main_change()
        elif name == "ticket-file-changed":
            case.queue("1", KEEP, rule)
            _ = case.main_change()
        elif name == "unsynced-unit-file":
            case.fixture.write(KEEP, "fn changed_in_unit() {}\n")
            _ = case.fixture.commit("Change source in the unit only")
        else:
            case.selection = replace(case.selection, board=case.board(KEEP))
            case.second_board = case.board()
        reply = select(case, "selected" if name == "second-board" else "sync_wait", reason={
            "no-tip": "no synced tip", "unknown-main": "synced tip is not an ancestor of main",
            "main-moved": "main moved while tickets are assigned", "ticket-file-changed": f"main touched {KEEP}",
        }.get(name, ""))
        if name == "main-moved":
            assert [item["kind"] for item in reply["effects"]] == ["write_pending_sync", "wait_for_sync"], reply
        if name == "unsynced-unit-file":
            assert any(item["kind"] == "unsynced_change" and item["path"] == KEEP for item in reply["notes"]), reply
        if name == "second-board":
            assert reply["board_reads"] == 2, reply
            assert [item["kind"] for item in reply["effects"]] == [
                "wait_for_sync", "advance_ticket_counter", "ticket_add", "ticket_assign", "clear_sync_wait"], reply
        cases.append(reply)
    return cases


def idle_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for name in ("structure-wait", "merge-style", "unit-needs-tip", "board-unavailable", "family-idle"):
        case = Case(fixture(root, name), unit)
        rule = case.fixture.read_rule(scope="crate" if name == "merge-style" else "file")
        case.fixture.write(KEEP, SOURCE)
        if name == "merge-style":
            case.fixture.write(OTHER, SOURCE)
        if name == "structure-wait":
            _ = case.fixture.regex_rule("structure", "D", "modules", "sample")
        if name == "family-idle":
            case.use("names", "types")
        tip = case.start()
        if name == "board-unavailable":
            case.selection = replace(case.selection, board=berth_board.BoardUnavailable("fixture board unavailable"))
        elif name == "family-idle":
            case.fixture.judgment(rule, KEEP, tip)
        elif name == "unit-needs-tip":
            pushed = case.main_change()
            _ = git(case.repo, "branch", "-f", STYLE, pushed)
            case.sync(pushed)
        elif name == "merge-style":
            case.fixture.judgment(rule, OTHER, tip)
            case.fixture.write(KEEP, "fn judged_in_unit() {}\n")
            unit_tip = case.fixture.commit("Judge the cell at the unit tip")
            case.fixture.judgment(rule, KEEP, unit_tip)
            _ = git(case.repo, "switch", "-q", STYLE)
            _ = git(case.repo, "merge", "-q", "--ff-only", BRANCH)
            case.fixture.write(OTHER, "fn change_on_style_branch() {}\n")
            _ = case.fixture.commit("Change the crate inputs on the style branch")
            _ = git(case.repo, "switch", "-q", BRANCH)
        reply = select(case, {
            "structure-wait": "structure_wait", "merge-style": "merge_style_branch_first",
            "unit-needs-tip": "unit_needs_synced_tip", "board-unavailable": "unavailable",
            "family-idle": "sync_wait",
        }[name])
        if name == "family-idle":
            assert reply["outcome"]["families"] == [
                {"family": "names", "reason": "no available work"}, {"family": "types", "reason": "no available work"},
            ], reply
        cases.append(reply)
    return cases


def decision_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for name in ("approved-decision", "queued-proposal"):
        case = Case(fixture(root, name), unit)
        rule = case.fixture.read_rule()
        case.fixture.write(KEEP, SOURCE)
        _ = case.start()
        issue = case.fixture.proposals / "proposal.md"
        with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
            pin = next(item.blob for item in rules.load_rules(case.repo) if item.rule_id == rule)
            finding = ledger.hold(rule, KEEP, 1, SOURCE.strip(), "rename", "sample", "changed", pin, "outside")
            ledger.file_held(finding.finding_id, issue)
            plan = "approved" if name == "approved-decision" else "todo"
            _ = issue.write_text(f"---\nstatus: open\ntags: [proposal, style]\nunit: {unit}\nplan: {plan}\n"
                                 + f"style_rule: {rule}\nstyle_crate: {ALPHA}\nstyle_rule_blob: {pin}\n---\n",
                                 encoding="utf-8")
            if name == "queued-proposal":
                ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [KEEP], [rule],
                                  proposal=str(issue), finding_ids=(finding.finding_id,))
        if name == "approved-decision":
            config = style_config.StyleRepositoryConfig(
                (style_config.StyleUnitAssignment(UNIT_NAME, case.selection.families),),
                style_config.StyleShowrunnerRoute(STYLE, case.selection.branch_point, issue, case.repo),
            )
            with patch.object(style_config, "config_for_unit", return_value=config):
                assert [item.path for item in style_proposals.approved_decisions(
                    case.fixture.proposals, UNIT_NAME)] == [issue]
        state_value(case)
        cases.append({"name": name, "unit": unit, "expectation": "outcome_only",
                      "outcome": {"status": "decisions_not_ported"}})
    return cases


def production_owner(unit: str) -> staff.StaffRow:
    members = staff.snapshot()
    holder = members.by_id(staff.StaffId(unit))
    assert holder is not None, unit
    owner = members.parent_of(holder)
    assert owner is not None, unit
    return owner


def register_proposal_folder(case: Case, owner: staff.StaffId, folder: Path) -> None:
    folder.mkdir()
    registry = case.fixture.root / "showrunners" / "review-folders" / owner / "proposal.json"
    registry.parent.mkdir(parents=True)
    _ = registry.write_text(json.dumps([str(folder)]), encoding="utf-8")


def write_approved_store_issue(case: Case, folder: Path, rule: str, tip: str, ownership: str) -> Path:
    issue = folder / "decision.md"
    pin = git(case.repo, "rev-parse", f"{tip}:{rule.removeprefix('local:')}")
    _ = issue.write_text(
        f"---\nstatus: open\ntags: [proposal, style]\nunit: {case.unit}\nplan: approved\n"
        + f"{ownership}\nstyle_rule: {rule}\nstyle_crate: {ALPHA}\nstyle_rule_blob: {pin}\n---\n",
        encoding="utf-8",
    )
    return issue


def approved_store_paths(case: Case, doc: Path) -> list[Path]:
    config = style_config.StyleRepositoryConfig(
        (style_config.StyleUnitAssignment(UNIT_NAME, case.selection.families),),
        style_config.StyleShowrunnerRoute(STYLE, case.selection.branch_point, doc, case.repo),
    )
    with (patch.dict(os.environ, {"SHOWRUNNER_STATE_DIR": str(case.fixture.root / "showrunners")}),
          patch.object(style_config, "config_for_unit", return_value=config)):
        return [item.path for item in style_proposals.approved_decisions(case.fixture.proposals, UNIT_NAME)]


def decision_store_cases(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    owner = production_owner(unit)
    other = recorded_showrunner("other-style", root / "other-production.md")
    for name in ("decision-in-former-store", "decision-for-other-production"):
        case = Case(fixture(root, name), unit)
        rule = case.fixture.read_rule()
        case.fixture.write(KEEP, SOURCE)
        tip = case.start()
        folder = case.fixture.proposals
        decision_owner = other.id
        if name == "decision-in-former-store":
            folder = case.fixture.root / "former-proposals"
            register_proposal_folder(case, owner.id, folder)
            decision_owner = owner.id
        issue = write_approved_store_issue(case, folder, rule, tip, f"production_id: {decision_owner}")
        approved = approved_store_paths(case, root / "production.md")
        if name == "decision-in-former-store":
            assert approved == [issue], approved
            state_value(case)
            cases.append({"name": name, "unit": unit, "expectation": "outcome_only",
                          "outcome": {"status": "decisions_not_ported"}})
        else:
            assert approved == [], approved
            cases.append(select(case, "selected"))
    return cases


def moved_proposer(root: Path, unit: str) -> tuple[staff.StaffId, staff.StaffId]:
    owner = production_owner(unit)
    former_doc = root / "former-production.md"
    _ = former_doc.write_text("# Former production\n", encoding="utf-8")
    former = recorded_showrunner("former-style", former_doc)
    moved = fixture_unit_location(former, "moved-names", root / "moved-checkout")
    assert production_owner(moved.id).id == former.id
    _ = staff.move(moved.id, staff.ReportsTo(owner.id))
    assert production_owner(moved.id).id == owner.id
    return former.id, moved.id


def legacy_decision_fixture(root: Path, unit: str, name: str, store: staff.StaffId,
                            proposer: staff.StaffId) -> tuple[Case, Path]:
    case = Case(fixture(root, name), unit)
    rule = case.fixture.read_rule()
    case.fixture.write(KEEP, SOURCE)
    tip = case.start()
    folder = case.fixture.root / "registered-proposals"
    register_proposal_folder(case, store, folder)
    issue = write_approved_store_issue(case, folder, rule, tip, f"proposed_by: {proposer}")
    return case, issue


def legacy_decision_store_cases(root: Path, unit: str) -> list[dict[str, object]]:
    former, moved = moved_proposer(root, unit)
    doc = root / "production.md"
    case, issue = legacy_decision_fixture(root, unit, "legacy-decision-for-moved-unit", former, moved)
    assert approved_store_paths(case, doc) == [issue]
    state_value(case)
    selected, _ = legacy_decision_fixture(
        root, unit, "legacy-decision-for-foreign-proposer", production_owner(unit).id, former)
    assert approved_store_paths(selected, doc) == []
    return [decision_not_ported(case), select(selected, "selected")]


def decision_not_ported(case: Case, staff_source: str | dict[str, str] = "local") -> dict[str, object]:
    return {"name": case.fixture.root.name, "unit": case.unit, "expectation": "outcome_only",
            "outcome": {"status": "decisions_not_ported"}, "staff_source": staff_source}


def visitor_staff_case(root: Path, unit: str) -> list[dict[str, object]]:
    former, moved = moved_proposer(root, unit)
    case, issue = legacy_decision_fixture(root, unit, "legacy-decision-with-visitor", former, moved)
    state_value(case)
    staff_file = case.fixture.root / "staff.json"
    snapshot = json.loads(staff.snapshot().encode())
    snapshot["rows"].insert(0, {"id": "visitor", "kind": "visitor", "name": "visitor", "parent": None})
    _ = staff_file.write_text(json.dumps(snapshot), encoding="utf-8")
    with patch.dict(os.environ, {"STAFF_FILE": str(staff_file)}):
        assert staff.snapshot().by_id(staff.StaffId("visitor")) is None
        assert approved_store_paths(case, root / "production.md") == [issue]
    return [decision_not_ported(case, "case_file")]


def remote_staff_cases(root: Path, unit: str) -> list[dict[str, object]]:
    former, moved = moved_proposer(root, unit)
    cases = []
    for name in ("legacy-decision-from-natedev", "staff-authority-unreachable",
                 "host-override-uses-natedev", "missing-remote-staff-config", "named-home-remote-staff-config",
                 "empty-home-remote-staff-config"):
        case, issue = legacy_decision_fixture(root, unit, name, former, moved)
        state_value(case)
        directory = case.fixture.root
        config = directory / "config"
        config.mkdir()
        home = directory / "home"
        home.mkdir()
        local, other = ("darwin", "linux") if sys.platform == "darwin" else ("linux", "darwin")
        stale = home / ".local/state/staff/staff.json"
        if name == "host-override-uses-natedev":
            hostname = socket.gethostname().partition(".")[0]
            platforms = (f"natedev.platform={local}\nmac.platform={other}\n"
                         + f"natedev.platform.{hostname}={other}\nmac.platform.{hostname}={local}\n")
            stale.parent.mkdir(parents=True)
            _ = stale.write_text('{"schema":2,"rows":[]}', encoding="utf-8")
        else:
            platforms = f"natedev.platform={other}\nmac.platform={local}\n"
        _ = (config / "machines.conf").write_text(
            "aliases=natedev mac\nnatedev.hosts=natedev\nmac.hosts=mac\n" + platforms, encoding="utf-8")
        staff_config = config / "staff.conf"
        if name != "missing-remote-staff-config":
            _ = staff_config.write_text("# range: 0.001..\nREMOTE_SECONDS=20\n", encoding="utf-8")
        tools = directory / "bin"
        tools.mkdir()
        if name == "host-override-uses-natedev":
            hostname_command = tools / "hostname"
            _ = hostname_command.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            hostname_command.chmod(0o700)
        ssh = tools / "ssh"
        _ = ssh.write_text('#!/bin/sh\ncase " $* " in\n'
                           '  *" natedev "*"show --snapshot"*) ;;\n'
                           '  *) exit 97 ;;\nesac\n'
                           'snapshot="${0%/*}/staff-snapshot.json"\n'
                           '[ -f "$snapshot" ] || exit 255\nexec cat "$snapshot"\n', encoding="utf-8")
        ssh.chmod(0o700)
        if name != "staff-authority-unreachable":
            _ = (tools / "staff-snapshot.json").write_text(staff.snapshot().encode(), encoding="utf-8")
        home_directory = str(home)
        config_directory = str(config)
        staff_source: str | dict[str, str] = "remote"
        if name == "named-home-remote-staff-config":
            account = pwd.getpwuid(os.getuid())
            relative_config = os.path.relpath(config.resolve(), Path(account.pw_dir).resolve())
            config_directory = f"~{account.pw_name}/{relative_config}"
            assert Path(config_directory).expanduser().resolve() == config.resolve()
            staff_source = {"remote_named_home": config_directory}
        elif name == "empty-home-remote-staff-config":
            home_directory = ""
            relative_config = config.resolve().relative_to("/")
            account_home = Path(pwd.getpwuid(os.getuid()).pw_dir)
            # Some hosts also mount the fixture directory under the account home.
            if (account_home / relative_config).exists():
                relative_config = Path("..") / relative_config
            assert not (account_home / relative_config).exists()
            config_directory = f"~/{relative_config}"
            staff_source = {"remote_empty_home": config_directory}
        with patch.dict(os.environ, {"PATH": str(tools) + os.pathsep + os.environ["PATH"],
                                     "CONF_DIR": config_directory, "HOME": home_directory}):
            del os.environ["STAFF_FILE"]
            os.environ.pop("STAFF_CONFIG", None)
            assert remote.other_machine() == "natedev"
            if name == "empty-home-remote-staff-config":
                assert Path(config_directory).expanduser().resolve() == config.resolve()
            else:
                assert staff.record_path() == stale
                assert stale.is_file() == (name == "host-override-uses-natedev")
            if name == "missing-remote-staff-config":
                cases.append(missing_remote_staff_config(case, staff_config))
            elif name == "staff-authority-unreachable":
                try:
                    _ = staff.authority_snapshot()
                except staff.StaffUnreadable as error:
                    assert str(error) == "natedev not reached", error
                else:
                    raise AssertionError("Python accepted an unreachable staff authority")
                cases.append({"name": name, "unit": unit, "expectation": "refusal",
                              "exit_code": 1, "diagnostic": ["natedev not reached"], "staff_source": "remote"})
            else:
                assert approved_store_paths(case, root / "production.md") == [issue]
                cases.append(decision_not_ported(case, staff_source))
    return cases


def missing_remote_staff_config(case: Case, path: Path) -> dict[str, object]:
    assert not path.exists()
    result = subprocess.run([sys.executable, "-m", "scripts.production.staff", "show", "--snapshot", "--json"],
                            capture_output=True, text=True, check=False)
    assert result.returncode == 1 and not result.stdout, result
    detail = result.stderr.splitlines()[-1]
    assert detail.startswith("scripts.lib.conf.Unusable: ") and "REMOTE_SECONDS" in detail, detail
    fragments = [str(path), os.strerror(ENOENT)]
    assert all(fragment in detail for fragment in fragments), detail
    return {"name": case.fixture.root.name, "unit": case.unit, "expectation": "refusal",
            "exit_code": result.returncode, "diagnostic": fragments, "staff_source": "remote"}


def unsupported_staff_schema_case(root: Path, unit: str) -> list[dict[str, object]]:
    former, moved = moved_proposer(root, unit)
    case, _ = legacy_decision_fixture(root, unit, "unsupported-staff-schema", former, moved)
    state_value(case)
    staff_file = case.fixture.root / "staff.json"
    _ = staff_file.write_text('{"schema":99,"rows":[]}', encoding="utf-8")
    with patch.dict(os.environ, {"STAFF_FILE": str(staff_file)}):
        try:
            _ = staff.authority_snapshot()
        except staff.StaffUnreadable as error:
            diagnostic = str(error)
            assert diagnostic == "unsupported staff schema: 99", diagnostic
        else:
            raise AssertionError("Python accepted staff schema 99")
    return [{"name": case.fixture.root.name, "unit": unit, "expectation": "refusal",
             "exit_code": 1, "diagnostic": [diagnostic], "staff_source": "case_file"}]


def missing_branch_case(root: Path, unit: str) -> list[dict[str, object]]:
    refusal = missing_pushed_branch(root)
    case = Case(Fixture(root / refusal["name"]), unit, replace(Selection(), branch_point="release"))
    state_value(case)
    return [{"name": refusal["name"], "unit": unit, "expectation": "refusal",
             "exit_code": 1, "diagnostic": [refusal["diagnostic"]]}]


def main(root: Path, group: str) -> None:
    catalog = Path(os.environ["STYLE_HISTORY_NATE_STYLE_DIR"]) / "rust"
    catalog.mkdir(parents=True)
    for rule in CLASS_RULES:
        _ = (catalog / f"{rule}.md").write_text(f"---\ntier: E\n---\n# {rule}\n", encoding="utf-8")
    with patch.dict(os.environ, copies_environment(root)), isolated_staff_file(root / "staff.json", {}):
        doc = root / "production.md"
        _ = doc.write_text("# Style fixture\n", encoding="utf-8")
        owner = recorded_showrunner("sample-style", doc)
        holder = fixture_unit_location(owner, UNIT_NAME, root)
        build = {"selected": selected_cases, "queued": queued_cases, "resume": resume_cases, "merge": merge_cases,
                 "sync": sync_cases, "idle": idle_cases, "decisions": decision_cases,
                 "missing-branch": missing_branch_case, "retained-listed": retained_listed_case,
                 "crate-reservation": crate_reservation_case, "ticket-counter": ticket_counter_cases,
                 "merged-predecessor": merged_predecessor_case, "decision-stores": decision_store_cases,
                 "legacy-decision-stores": legacy_decision_store_cases,
                 "visitor-staff": visitor_staff_case, "remote-staff": remote_staff_cases,
                 "unsupported-staff-schema": unsupported_staff_schema_case,
                 "merged-predecessor-reference": merged_predecessor_reference_case}[group]
        print(json.dumps(build(root, str(holder.id)), ensure_ascii=False, sort_keys=True))


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
