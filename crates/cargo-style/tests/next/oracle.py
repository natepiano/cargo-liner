"""Run pinned Python selection on copies of the native fixtures."""

from __future__ import annotations

from contextlib import ExitStack, closing, nullcontext, redirect_stdout
from collections import Counter
from collections.abc import Callable, Iterable, Mapping
from dataclasses import asdict, dataclass, field, replace
from errno import ENOENT
from enum import Enum
from functools import partial
from hashlib import sha256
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
from types import FrameType, MappingProxyType
from typing import Concatenate, Literal, TypedDict, cast
from unittest.mock import patch

from declaration import evidence_fields, outcome_fields
from oracle import ALPHA, BETA, BRANCH, SOURCE, STAMP, Fixture, Selection
from oracle import board_value, fixture, git, missing_pushed_branch, save_open_ticket, source_path, write_state
from outside_rename import outside_fields
from scripts.agents import remote
from scripts.copies.copies_test_support import copies_environment
from scripts.lib import berth_board
from scripts.production import proposal_issue, record_store, staff, unit_config
from scripts.production.issues import Issue
from scripts.production.staff_test_support import (
    fixture_member, fixture_unit_location, isolated_staff_file, recorded_showrunner,
)
from scripts.style import declarations, mechanical_classes, rules, style_config, style_ledger, style_plan, style_proposals
from scripts.style.add_style import NoStyleProduction
from scripts.style.approved_renames import OuterBindingBlocked, OuterBindingUnproved
from scripts.style.style_reader import json_integer, json_object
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
RULE_LINK_ORIGIN = "git@github.com:example/nate_style.git"
TICKET_FIELDS = ("id", "unit", "kind", "family", "crate", "files", "rules", "rule", "sites",
                 "cells", "rule_blobs", "state", "branch", "proposal", "finding_ids", "checkpoint")
SELECTION_FIELDS = ("kind", "family", "crate", "files", "rules", "rule", "sites", "cells")
INSERT_FIELDS = ("id", "unit", *SELECTION_FIELDS, "rule_blobs")
PROPOSAL_FIELDS = ("proposal", "proposals", "finding_ids")
Board = berth_board.Board | berth_board.BoardUnavailable


def finding_effect_stamp(index: int) -> str:
    # Match the replay clock in next.rs.
    return f"2100-01-01T00:00:00.{index:06d}+00:00"


def point_unit(unit: str, repo: Path) -> None:
    identity = staff.StaffId(unit)
    row = staff.snapshot().by_id(identity)
    assert row is not None, unit
    _ = staff.set_worktree(identity, staff.PresentWorktree(remote.local_machine(), repo), expected=row.worktree)


def ticket_value(ticket: style_ledger.TicketRecord) -> dict[str, object]:
    reading = dict(ticket)
    return {key: reading[key] for key in TICKET_FIELDS}


def proposal_value(ledger: style_ledger.Ledger, identity: str) -> dict[str, object]:
    """The decision columns that a proposal ticket reply carries."""
    ticket = ledger.ticket_get(identity)
    if ticket["kind"] != "proposal":
        return {}
    return {"proposal": ticket["proposal"], "proposals": [str(issue) for issue in ledger.ticket_proposals(identity)],
            "finding_ids": ticket["finding_ids"]}


def stamped[**P](method: Callable[Concatenate[style_ledger.Ledger, P], None],
                 effects: "Effects") -> Callable[Concatenate[style_ledger.Ledger, P], None]:
    """Run a ledger write on the replay clock of its effect, as next.rs does."""

    def call(ledger: style_ledger.Ledger, *args: P.args, **kwargs: P.kwargs) -> None:
        with patch.object(style_ledger, "_now", return_value=finding_effect_stamp(len(effects.values))):
            method(ledger, *args, **kwargs)

    return call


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
                self.values.append({"kind": "ticket_add", "row": {**{key: row[key] for key in INSERT_FIELDS},
                                                                  **proposal_value(ledger, locals_["id"])}})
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

    def notes(self, repo: Path, output: str, decision: DecisionRun | None) -> list[dict[str, object]]:
        notes = []
        for line in output.splitlines():
            if line.startswith("dropped ") or re.match(r"skipped \d+: ", line):
                ticket, reason = line.split(" ", 1)[1].split(": ", 1)
                effect = next(value for value in self.values if value["kind"] == "ticket_drop"
                              and value["ticket"] == ticket)
                effect["reason"] = reason
            elif ranked := re.fullmatch(r"waiting \w+: (.+) has open (\w+) work", line):
                path, higher = ranked.groups()
                notes.append({"kind": "rank_wait", "path": path, "higher_family": higher})
            elif overlap := re.fullmatch(r"waiting (\d+): (overlap: .+ held by ticket \d+)", line):
                notes.append({"kind": "assignment_wait", "ticket": overlap[1], "reason": overlap[2]})
            elif unsynced := re.fullmatch(r"waiting for sync: (.+): (.+) changed in ([0-9a-f]+), not in the synced tip ([0-9a-f]+)", line):
                ticket, path, commit, synced = unsynced.groups()
                notes.append({"kind": "unsynced_change", "ticket": ticket, "path": path,
                              "commit": git(repo, "rev-parse", commit), "synced_tip": git(repo, "rev-parse", synced)})
            elif decision is not None and (note := decision.note(line)) is not None:
                notes.append(note)
            elif decision is not None and line.startswith(("follow ", "withdraw ", "built ", "left ", "kept ",
                                                           "skipped ", "waived ", "close ", "closed ")):
                raise AssertionError(f"unrecognized Python decision note {line!r}")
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
        # The style configuration reads the receiving checkout from the Git checkout that holds the document.
        if not (doc.parent / ".git").exists():
            _ = git(doc.parent, "init", "-q", "-b", "main")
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

    def set_rule_link_origin(self) -> None:
        branch = self.selection.branch_point.removeprefix("refs/heads/")
        pushed = f"refs/remotes/origin/{branch}"
        _ = git(self.repo, "remote", "add", "origin", RULE_LINK_ORIGIN)
        _ = git(self.repo, "update-ref", pushed, f"refs/heads/{branch}")
        _ = git(self.repo, "symbolic-ref", "refs/remotes/origin/HEAD", pushed)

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


class Reconciliation(Enum):
    RUN = "run"
    FINISHED = "finished"


def outside_evidence_line(evidence: style_ledger.OutsideRenameNotProven) -> dict[str, object]:
    proof = outside_fields(evidence)
    if isinstance(evidence.candidates, style_ledger.OutsideCandidates):
        items = evidence.candidates.items
        no_checks = sum(not item.checks for item in items)
        proof["candidates"] = {"kind": "examined_candidates", "total": len(items), "passed": no_checks,
                               "check_counts": dict(Counter(check for item in items for check in set(item.checks))),
                               "no_checks": no_checks}
    return proof


def follow_note(outcome: style_proposals.DeclarationChange, tip: str, answer: dict[str, object]) -> dict[str, object]:
    finding = outcome.finding
    evidence = getattr(outcome, "evidence", None)
    refusal = ({"status": "refused", "proof": outside_evidence_line(evidence),
                "summary": style_ledger.outside_evidence_line(evidence)}
               if isinstance(evidence, style_ledger.OutsideRenameNotProven) else {"status": "none"})
    return {"kind": "follow", "finding_id": finding.finding_id, "rule": finding.rule, "path": finding.path,
            "line": finding.line, "tip": tip, "outcome": answer, "outside_refusal": refusal}


@dataclass
class DecisionRun:
    former: tuple[Path, ...] = ()
    reconciliation: Reconciliation = Reconciliation.RUN
    stores: tuple[Path, ...] = field(init=False, default=())
    commands: list[list[str]] = field(init=False, default_factory=list)
    follow_notes: dict[str, dict[str, object]] = field(init=False, default_factory=dict)
    declarations: dict[str, dict[str, object]] = field(init=False, default_factory=dict)

    def note(self, line: str) -> dict[str, object] | None:
        if line in self.follow_notes:
            return self.follow_notes[line]
        if match := re.fullmatch(r"waiting ([0-9]+): made before decisions; .*", line):
            return {"kind": "made_before_decisions", "ticket": match[1]}
        if match := re.fullmatch(r"waived (\d+) findings in (.+\.md): (.+)", line):
            return {"kind": "decision_waive", "count": int(match[1]), "issue": match[2], "reason": match[3]}
        if match := re.fullmatch(r"waiting (.+\.md): (\S+) (.+) \((\d+) findings?\)", line):
            return {"kind": "finding_wait", "issue": match[1], "path": match[2], "reason": match[3], "count": int(match[4])}
        if match := re.fullmatch(r"(skipped|close|closed|waiting) (.+?\.md): (.+)", line):
            kind = {"skipped": "decision_skip", "close": "decision_close", "closed": "decision_close", "waiting": "decision_wait"}[match[1]]
            reason = f"{match[2]}: {match[3]}" if kind == "decision_skip" and not match[3].startswith(match[2]) else match[3]
            return {"kind": kind, "issue": match[2], "reason": reason}
        return None

    def copy_inputs(self, case: Case, reference: Path, doc: Path, database: Path) -> None:
        root = case.fixture.root
        self.stores = tuple(reference / folder.relative_to(root)
                            for folder in (case.fixture.proposals, *self.former))
        for source, copy in zip((case.fixture.proposals, *self.former), self.stores, strict=True):
            _ = shutil.copytree(source, copy, symlinks=True)
        with doc.open("a", encoding="utf-8") as file:
            _ = file.write(f"- **Proposals:** {self.stores[0]}\n")
        registry = root / "showrunners"
        if registry.is_dir():
            copied_registry = reference / registry.name
            _ = shutil.copytree(registry, copied_registry)
            for entry in copied_registry.glob("review-folders/*/proposal.json"):
                folders = json.loads(entry.read_text())
                _ = entry.write_text(json.dumps([str(reference / Path(path).relative_to(root)) for path in folders]))
        with closing(sqlite3.connect(database)) as connection, connection:
            for table in ("held_findings", "tickets", "ticket_proposals"):
                _ = connection.execute(f"UPDATE {table} SET proposal=? || substr(proposal, ?) WHERE proposal LIKE ?",
                                       (str(reference), len(str(root)) + 1, str(root) + "/%"))

    @staticmethod
    def native_paths(value: dict[str, object], case: Case, reference: Path) -> dict[str, object]:
        source, target = str(reference), str(case.fixture.root)

        def replace_paths(item: object) -> object:
            if isinstance(item, str):
                return item.replace(source, target)
            if isinstance(item, dict):
                return {replace_paths(key): replace_paths(value) for key, value in item.items()}
            if isinstance(item, (tuple, list)):
                return [replace_paths(value) for value in item]
            return item

        return {key: replace_paths(item) for key, item in value.items()}

    def record(self, stack: ExitStack, effects: Effects) -> None:
        original_read = style_ledger.Ledger.declaration_reading
        original_follow = style_ledger.Ledger.follow_declarations
        original_decline = style_ledger.Ledger.decline_findings
        original_refresh = style_proposals.DecisionWriter.refresh
        planned: dict[str, dict[str, object]] = {}

        def read(ledger: style_ledger.Ledger, finding_ids: Iterable[str],
                 approved: Callable[[Path], bool]) -> style_ledger.DeclarationReading:
            approvals: dict[str, str] = {}

            def observe(path: Path) -> bool:
                result = approved(path)
                approvals[str(path)] = "approved" if result else "unanswered"
                return result

            reading = original_read(ledger, finding_ids, observe)
            evidence = ledger.finding_sites((outcome.finding for outcome in reading.outcomes), reading.tip)
            for outcome in reading.outcomes:
                finding = outcome.finding
                site = evidence_fields(evidence[finding.finding_id])
                anchor = ledger.finding_anchor(finding)
                serialized_anchor = ({"status": "anchored", **asdict(anchor)} if isinstance(anchor, style_ledger.FindingAnchor)
                                     else {"status": "needs_judgment", "reason": anchor.reason})
                used = [{"path": path, "answer": answer} for path, answer in sorted(approvals.items())
                        if isinstance(finding.state, style_ledger.Filed) and finding.state.proposal == Path(path)]
                declaration = outcome_fields(outcome)
                self.declarations[finding.finding_id] = declaration
                answer = {"declaration": declaration, "site_evidence": site, "approvals": used}
                planned[finding.finding_id] = {"finding_id": finding.finding_id, "anchor": serialized_anchor, **answer}
                if not isinstance(outcome, (style_ledger.DeclarationNotRead, style_ledger.DeclarationInPlace,
                                            style_ledger.RenameAwaitingApproval)):
                    change = cast(style_proposals.DeclarationChange, outcome)
                    self.follow_notes[style_proposals.follow_line(change, reading.tip)] = follow_note(
                        change, reading.tip, answer)
            return reading

        def follow(ledger: style_ledger.Ledger, finding_ids: Iterable[str], tip: str,
                   approved: Callable[[Path], bool], *,
                   reading: style_ledger.DeclarationReading | None = None) -> style_ledger.DeclarationReading:
            identities = tuple(finding_ids)
            with patch.object(style_ledger, "_now", return_value=finding_effect_stamp(len(effects.values))):
                applied = original_follow(ledger, identities, tip, approved, reading=reading)
            outcomes = [planned[outcome.finding.finding_id] for outcome in applied.outcomes]
            assert all(row["declaration"] == outcome_fields(outcome)
                       for row, outcome in zip(outcomes, applied.outcomes, strict=True))
            effects.values.append({"kind": "follow_declarations", "finding_ids": identities,
                                   "tip": tip, "outcomes": outcomes})
            return applied

        def decline(ledger: style_ledger.Ledger, finding_ids: Iterable[str], reason: str,
                    actor: style_ledger.DeclineActor) -> dict[str, style_ledger.DeclineOutcome]:
            identities = tuple(finding_ids)
            assert isinstance(actor, style_ledger.WaiveByLedger), actor
            with patch.object(style_ledger, "_now", return_value=finding_effect_stamp(len(effects.values))):
                result = original_decline(ledger, identities, reason, actor)
            effects.values.append({"kind": "waive", "finding_ids": identities, "reason": reason})
            return result

        def command(*args: str) -> None:
            self.commands.append(list(args))
            match args:
                case ("close", issue, "--reason", reason):
                    effects.values.append({"kind": "close", "issue": issue, "reason": reason})
                case ("start", issue):
                    effects.values.append({"kind": "start", "issue": issue})
                case _:
                    raise AssertionError(args)

        add = stamped(style_ledger.Ledger.ticket_add, effects)
        drop = stamped(style_ledger.Ledger.ticket_drop, effects)

        def refresh(writer: style_proposals.DecisionWriter, issue: Issue) -> None:
            original_refresh(writer, issue)
            self.commands.append(["refresh", str(issue.path), "--parent", writer.parent])
            effects.values.append({"kind": "refresh", "issue": str(issue.path), "parent": writer.parent})

        def renumber() -> None:
            self.commands.append(["renumber"])
            effects.values.append({"kind": "renumber"})

        # Keep the site evidence for this parity test.
        _ = stack.enter_context(patch.object(style_ledger.Ledger, "follow_outcomes", return_value=nullcontext()))
        _ = stack.enter_context(patch.object(style_ledger.Ledger, "declaration_reading", read))
        _ = stack.enter_context(patch.object(style_ledger.Ledger, "follow_declarations", follow))
        _ = stack.enter_context(patch.object(style_ledger.Ledger, "decline_findings", decline))
        _ = stack.enter_context(patch.object(style_ledger.Ledger, "ticket_drop", drop))
        _ = stack.enter_context(patch.object(style_ledger.Ledger, "ticket_add", add))
        _ = stack.enter_context(patch.object(style_proposals.DecisionWriter, "refresh", refresh))
        _ = stack.enter_context(patch.object(style_proposals, "proposal_command", command))
        _ = stack.enter_context(patch.object(style_proposals, "renumber", renumber))
        if self.reconciliation is Reconciliation.FINISHED:
            _ = stack.enter_context(patch.object(style_ledger.Ledger, "withdraw_superseded"))


def run_projection(repo: Path, database: Path, decision: DecisionRun | None) -> dict[str, object]:
    result = projection(repo, database)
    if decision is None:
        return result
    with closing(sqlite3.connect(database)) as connection:
        connection.row_factory = sqlite3.Row
        findings = connection.execute("SELECT finding_id,path,line,state,build_ticket,followed_at,followed_from,"
                                      "followed_from_line,followed_from_commit,declaration_gone_at,waive_provenance,"
                                      "waived_by,updated_at,built_at,person_read_by "
                                      "FROM held_findings")
        result["findings"] = {row["finding_id"]: dict(row) for row in findings}
        result["judgments"] = judgment_projection(connection)
    result["decision_commands"] = list(decision.commands)
    result["decision_files"] = {str(file): list(file.read_bytes()) for folder in decision.stores
                                for file in sorted(folder.glob("*.md"))}
    return result


def judgment_projection(connection: sqlite3.Connection) -> dict[int, dict[str, object]]:
    rows = connection.execute("SELECT id,rule,path,verdict,verdict_detail,recorded_at FROM judgments")
    return {identity: {"rule": rule, "path": path, "verdict": verdict, "verdict_detail": detail, "recorded_at": stamp}
            for identity, rule, path, verdict, detail, stamp in rows}


def replay_effect(root: Path, value: str) -> None:
    request = json.loads(value)
    effect = request["effect"]
    replay = root / "replay"
    replay.mkdir(exist_ok=True)
    database = replay / "ledger.sqlite"
    fixture = Fixture(root)
    if not database.exists():
        with (closing(sqlite3.connect(fixture.database)) as source,
              closing(sqlite3.connect(database)) as destination):
            source.backup(destination)
    with closing(sqlite3.connect(database)) as connection, connection:
        for finding_id, row in request["findings"].items():
            fields = ", ".join(f"{name}=:{name}" for name in row)
            update = connection.execute(f"UPDATE held_findings SET {fields} WHERE finding_id=:finding_id",
                                        {**row, "finding_id": finding_id})
            assert update.rowcount == 1, finding_id
    with patch.dict(os.environ, {"STAFF_FILE": str(root.parent / "staff.json"),
                                 "SHOWRUNNER_STATE_DIR": str(replay / "showrunners")}):
        if effect["kind"] == "waive":
            with (style_ledger.Ledger(fixture.repo, database) as ledger,
                  patch.object(style_ledger, "_now", return_value=effect["updated_at"])):
                _ = ledger.decline_findings(effect["finding_ids"], effect["reason"], style_ledger.WaiveByLedger())
            with closing(sqlite3.connect(database)) as connection:
                print(json.dumps(judgment_projection(connection)))
        else:
            assert effect["kind"] == "refresh", effect
            print(json.dumps(replay_refresh(fixture, database, effect)))


def replay_refresh(fixture: Fixture, database: Path, effect: dict[str, str]) -> list[int]:
    root = fixture.root
    replay = database.parent
    original = Path(effect["issue"])
    copy = replay / original.relative_to(root)
    if not copy.parent.exists():
        _ = shutil.copytree(original.parent, copy.parent)
    with closing(sqlite3.connect(database)) as connection, connection:
        _ = connection.execute("UPDATE held_findings SET proposal=? WHERE proposal=?", (str(copy), str(original)))
    state = json.loads((root / "state.json").read_text(encoding="utf-8"))
    holders = {unit: frozenset(paths) for unit, paths in state["unit_file_holders"].items()}
    repo = fixture.repo
    owner = staff.StaffId(state["production_id"])
    with (style_ledger.Ledger(repo, database, access=style_ledger.LedgerAccess.READ_ONLY) as ledger,
          redirect_stdout(sys.stderr)):
        writer = style_proposals.DecisionWriter(
            ledger, replay / fixture.proposals.name, effect["parent"],
            {rule.rule_id: rule for rule in rules.load_rules(repo)}, holders, style_proposals.RuleLinker(repo),
            repo.name, NoStyleProduction(repo, "sample-style"), owner,
            style_proposals.ProjectGoals(replay / fixture.proposals.name, owner),
        )
        writer.refresh(Issue(copy, style_proposals.frontmatter(copy)))
    return list(copy.read_bytes())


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


def held_value(finding: style_ledger.HeldFinding) -> dict[str, object]:
    """The fields of a held finding that phase_text reads."""
    blocked = finding.rename_disposition
    return {
        "finding_id": finding.finding_id, "rule": finding.rule, "path": finding.path, "line": finding.line,
        "text": finding.text, "kind": finding.kind, "before": finding.before, "after": finding.after,
        "proposal": str(finding.state.proposal) if isinstance(finding.state, style_ledger.Filed) else None,
        "rename_block": blocked.reason if isinstance(blocked, OuterBindingBlocked | OuterBindingUnproved) else None,
    }


@dataclass
class PhaseInputs:
    """Record the inputs that write_phase passes to phase_text, by ticket id."""

    values: dict[str, dict[str, object]] = field(default_factory=dict)

    def phase_text(self, ticket: style_ledger.TicketRecord, texts: tuple[style_ledger.PinnedRuleText, ...], plan: Path,
                   context: str, held_findings: tuple[style_ledger.HeldFinding, ...] = (),
                   file_windows: Mapping[str, tuple[style_plan.ReadWindow, ...]] = MappingProxyType({}),
                   crate_targets: style_plan.CrateTargets = style_plan.CrateTargets.LIBRARY,
                   proposal_cells: tuple[style_ledger.ProposalCell, ...] = (),
                   waived_findings: tuple[style_ledger.HeldFinding, ...] = (),
                   review_scope: style_plan.ReviewScope = style_plan.ReviewScope.PRODUCTION,
                   needs_by_finding: Mapping[str, tuple[str, ...]] = MappingProxyType({})) -> str:
        self.values[ticket["id"]] = {
            "rule_texts": [{"rule": text.rule_id, "blob": text.blob, "text": text.text.decode()} for text in texts],
            "crate_targets": crate_targets.value,
            "read_windows": {path: [{"start": window.start, "end": window.end} for window in windows]
                             for path, windows in file_windows.items()},
            "held_findings": [held_value(finding) for finding in held_findings],
            "waived_findings": [held_value(finding) for finding in waived_findings],
            "proposal_cells": [{"rule": cell.rule, "path": cell.path} for cell in proposal_cells],
            "review_scope": review_scope.value,
            "finding_needs": {identity: list(paths) for identity, paths in needs_by_finding.items()},
            "widened": [dict(widened) for widened in ticket["widened"]],
        }
        return ORIGINAL_PHASE_TEXT(ticket, texts, plan, context, held_findings, file_windows, crate_targets,
                                   proposal_cells, waived_findings, review_scope, needs_by_finding)


ORIGINAL_PHASE_TEXT = style_plan.phase_text


def outcome_value(result: style_plan.NextPhase, repo: Path, database: Path,
                  before: dict[str, object], phases: PhaseInputs) -> dict[str, object]:
    match result:
        case style_plan.PhaseWritten(ticket_id=identity):
            with style_ledger.Ledger(repo, database, access=style_ledger.LedgerAccess.READ_ONLY) as ledger:
                saved = ledger.ticket_get(identity)
                decisions = proposal_value(ledger, identity)
            row = ticket_value(saved)
            selected = {**{key: row[key] for key in SELECTION_FIELDS}, **decisions}
            return {"status": "selected", "ticket": {**selected, "id": identity,
                    "origin": "retained" if identity in before["tickets"] else "new",
                    "base": saved["base"], "phase": phases.values[identity]}}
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
    state["mechanical_rules"] = sorted({name for entry in mechanical_classes.classes() for name in entry.rules})
    if (text := pending_value(pending_path(case.repo))) is not None:
        state["pending_sync"] = text.strip()
    if case.second_board is not None:
        state["second_board"] = board_value(case.second_board)
    _ = state_path.write_text(json.dumps(state), encoding="utf-8")


def select(case: Case, expected: str, *, reason: str = "", decision: DecisionRun | None = None,
           check_resume: bool = False) -> dict[str, object]:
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
    if decision is not None:
        decision.copy_inputs(case, reference, doc, database)
    point_unit(case.unit, repo)
    row = UnitWorktree(staff.StaffId(case.unit), UNIT_NAME, BRANCH, repo, STYLE)
    config = style_config.StyleRepositoryConfig(
        (style_config.StyleUnitAssignment(UNIT_NAME, case.selection.families, case.limit),),
        style_config.StyleShowrunnerRoute(STYLE, case.selection.branch_point, doc, repo),
    )
    before = run_projection(repo, database, decision)
    with closing(sqlite3.connect(database)) as connection:
        synced = connection.execute("SELECT tip FROM sync WHERE id=1").fetchone()
    observed = {"main_tip": style_ledger.pushed_branch_point_tip(repo, case.selection.branch_point),
                "synced_tip": synced[0] if synced else None, "unit_tip": git(repo, "rev-parse", BRANCH),
                "rule_pins": {rule.rule_id: rule.blob for rule in rules.load_rules(repo)}, "ledger_revision": "absent"}
    effects = Effects(pending_path(repo))
    phases = PhaseInputs()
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

    with (patch.dict(os.environ, {"STYLE_LEDGER_STATE_DIR": str(state_dir),
                                  "SHOWRUNNER_STATE_DIR": str(reference / "showrunners")}),
          patch.object(style_config, "config_for_unit", return_value=config),
          patch.object(style_plan, "unit_worktrees", return_value=(row,)),
          patch.object(style_plan, "family_pilot_scopes", return_value=case.selection.family_scopes),
          patch.object(style_plan, "unit_file_holders", return_value=case.selection.holders),
          patch.object(berth_board, "read_board", side_effect=read_board),
          patch.object(style_plan, "phase_text", side_effect=phases.phase_text),
          redirect_stdout(output), ExitStack() as stack):
        if decision is not None:
            decision.record(stack, effects)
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
        else:
            outcome = outcome_value(result, repo, database, before, phases)
        finally:
            sys.setprofile(previous)
        if check_resume:
            saved_plan = plan.read_bytes()
            saved_projection = run_projection(repo, database, decision)
            with patch.object(berth_board, "read_board", return_value=case.selection.board):
                resumed = style_plan._next_phase(UNIT_NAME, plan, repo, style_plan.NoWorkerDispatch())
            assert isinstance(resumed, style_plan.Resumed) and resumed.ticket_id == outcome["ticket"]["id"], resumed
            assert plan.read_bytes() == saved_plan, plan
            assert run_projection(repo, database, decision) == saved_projection, resumed
    after = run_projection(repo, database, decision)
    notes = effects.notes(repo, output.getvalue(), decision)
    assert outcome["status"] == expected, (case.fixture.root.name, outcome, effects.values, notes)
    if reason:
        assert reason in outcome["reason"], outcome
    reply = {"name": case.fixture.root.name, "unit": case.unit, "expectation": "parity", "outcome": outcome,
             "observed": observed, "before": before, "after": after, "effects": effects.values, "notes": notes,
             "board_reads": board_reads}
    return reply if decision is None else decision.native_paths(reply, case, reference)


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


def resume_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    cases = []
    for name in names:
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


def sync_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    cases = []
    for name in names:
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


def modules_style_merge(root: Path, unit: str) -> list[dict[str, object]]:
    cases = []
    for merged in (False, True):
        case = Case(fixture(root, f"modules-style-merge-{merged}"), unit)
        case.use("modules")
        rule = case.fixture.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
        for path in (KEEP, OTHER):
            case.fixture.write(path, SOURCE)
        unit_tip = case.start()
        for path in (KEEP, OTHER):
            case.fixture.judgment(rule, path, unit_tip)
        synced = case.main_change()
        _ = git(case.repo, "branch", "-f", STYLE, synced)
        case.sync(synced)
        if merged:
            _ = git(case.repo, "merge", "--ff-only", STYLE)
            reply = select(case, "selected")
            ticket = reply["outcome"]["ticket"]
            assert (ticket["kind"], ticket["base"], ticket["files"], ticket["cells"]) == (
                "structure", synced, [KEEP, OTHER], [[rule, KEEP], [rule, OTHER]],
            ), reply
        else:
            reply = select(case, "unit_needs_synced_tip")
            outcome = reply["outcome"]
            assert (outcome["unit_tip"], outcome["synced_tip"]) == (unit_tip, synced), reply
            assert not reply["after"]["tickets"], reply
        cases.append(reply)
    return cases


def names_style_merge_then_sync(root: Path, unit: str) -> list[dict[str, object]]:
    replies = []
    for stage in ("before-merge", "after-merge", "after-sync"):
        case = Case(fixture(root, f"names-merge-{stage}"), unit)
        rule = case.fixture.read_rule(scope="crate")
        for path in (KEEP, OTHER):
            case.fixture.write(path, SOURCE)
        base = case.start()
        case.fixture.judgment(rule, OTHER, base)
        case.fixture.write(KEEP, "pub fn judged_in_unit() {}\n")
        unit_tip = case.fixture.commit("Judge the cell at the unit tip")
        case.fixture.judgment(rule, KEEP, unit_tip)
        _ = git(case.repo, "switch", "-q", STYLE)
        _ = git(case.repo, "merge", "-q", "--ff-only", BRANCH)
        case.fixture.write(OTHER, "pub fn changed_on_style() {}\n")
        style_tip = case.fixture.commit("Change the inputs on style")
        _ = git(case.repo, "switch", "-q", BRANCH)
        case.wait_for_sync()

        if stage == "before-merge":
            reply = select(case, "merge_style_branch_first")
            assert reply["outcome"]["cell_count"] == 1, reply
            assert not reply["after"]["sync_waits"], reply
        else:
            _ = git(case.repo, "merge", "-q", "--ff-only", STYLE)
            if stage == "after-merge":
                reply = select(case, "sync_wait")
                assert any(note["kind"] == "unsynced_change" and note["path"] == KEEP
                           for note in reply["notes"]), reply
                assert reply["after"]["sync_waits"] == [unit], reply
            else:
                _ = git(case.repo, "branch", "-f", "main", style_tip)
                case.sync(style_tip)
                reply = select(case, "selected")
                ticket = reply["outcome"]["ticket"]
                assert (ticket["kind"], ticket["base"], ticket["files"], ticket["rules"]) == (
                    "read", style_tip, [KEEP, OTHER], [rule],
                ), reply
        if stage != "after-sync":
            assert not reply["after"]["tickets"], reply
        replies.append(reply)
    return replies


def judged_names_case(root: Path, unit: str, name: str) -> tuple[Case, str, str]:
    case = Case(fixture(root, name), unit)
    rule = case.fixture.read_rule(scope="crate")
    for path in (KEEP, OTHER):
        case.fixture.write(path, SOURCE)
    base = case.start()
    return case, rule, base


def assert_names_read(reply: dict[str, object], rule: str, base: str, files: list[str]) -> None:
    ticket = reply["outcome"]["ticket"]
    assert (ticket["kind"], ticket["base"], ticket["files"], ticket["rules"]) == ("read", base, files, [rule]), reply


def names_wait_for_style_and_unit_sync(root: Path, unit: str) -> list[dict[str, object]]:
    replies = []
    for stage in ("style-behind", "style-only", "unit-synced"):
        case, rule, base = judged_names_case(root, unit, f"names-style-catchup-{stage}")
        for path in (KEEP, OTHER):
            case.fixture.judgment(rule, path, base)
        synced = case.main_change(OTHER)
        case.sync(synced)
        if stage != "style-behind":
            _ = git(case.repo, "branch", "-f", STYLE, synced)
        if stage == "unit-synced":
            _ = git(case.repo, "merge", "-q", "--ff-only", STYLE)
            reply = select(case, "selected")
            assert_names_read(reply, rule, synced, [KEEP, OTHER])
        elif stage == "style-only":
            case.wait_for_sync()
            reply = select(case, "unit_needs_synced_tip")
            assert reply["outcome"]["synced_tip"] == synced, reply
            assert not reply["after"]["sync_waits"] and not reply["after"]["tickets"], reply
        else:
            _ = git(case.repo, "merge", "-q", "--ff-only", STYLE)
            assert git(case.repo, "rev-parse", "HEAD") == base
            reply = select(case, "sync_wait")
            assert reply["after"]["sync_waits"] == [unit] and not reply["after"]["tickets"], reply
        replies.append(reply)
    return replies


def names_require_synced_tip_when_branches_diverge(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule, base = judged_names_case(root, unit, "names-diverged")
    for path in (KEEP, OTHER):
        case.fixture.judgment(rule, path, base)
    case.fixture.write("notes.txt", "A change on the unit branch.\n")
    unit_tip = case.fixture.commit("Change the unit branch")
    synced = case.main_change(OTHER)
    _ = git(case.repo, "branch", "-f", STYLE, synced)
    assert git(case.repo, "merge-base", unit_tip, synced) == base
    case.sync(synced)
    reply = select(case, "unit_needs_synced_tip")
    assert (reply["outcome"]["unit_tip"], reply["outcome"]["synced_tip"]) == (unit_tip, synced), reply
    assert not reply["after"]["tickets"], reply
    return [reply]


def names_reissue_after_crate_inputs_change_at_the_unit_tip(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule, base = judged_names_case(root, unit, "names-unit-inputs-changed")
    case.fixture.judgment(rule, OTHER, base)
    notes = "crates/alpha/README.md"
    case.fixture.write(notes, "Read by the crate judgment.\n")
    judged = case.fixture.commit("Record the inputs before judgment")
    case.fixture.judgment(rule, KEEP, judged)
    _ = git(case.repo, "switch", "-q", STYLE)
    _ = git(case.repo, "merge", "-q", "--ff-only", BRANCH)
    case.fixture.write(OTHER, "fn changed_on_style() {}\n")
    _ = case.fixture.commit("Change another input on style")
    _ = git(case.repo, "switch", "-q", BRANCH)
    case.fixture.write(notes, "The unit changed an input after the judgment.\n")
    unit_tip = case.fixture.commit("Change the judged crate input")

    reply = select(case, "selected")
    assert_names_read(reply, rule, unit_tip, [KEEP])
    return [reply]


def names_reissue_judgment_outside_unit_tip(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule, base = judged_names_case(root, unit, "names-judgment-outside-unit")
    case.fixture.judgment(rule, OTHER, base)
    _ = git(case.repo, "switch", "-q", STYLE)
    case.fixture.write("notes.txt", "Only the style branch has these notes.\n")
    judged = case.fixture.commit("Change an input outside the crate on style")
    case.fixture.judgment(rule, KEEP, judged)
    case.fixture.write(OTHER, "fn changed_after_judgment() {}\n")
    _ = case.fixture.commit("Make the style judgment stale")
    _ = git(case.repo, "switch", "-q", BRANCH)
    assert git(case.repo, "merge-base", judged, BRANCH) == base

    reply = select(case, "selected")
    assert_names_read(reply, rule, base, [KEEP])
    return [reply]


def names_reissue_judgment_outside_style_tip(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule, _ = judged_names_case(root, unit, "names-judgment-outside-style")
    synced = case.main_change(OTHER)
    _ = git(case.repo, "branch", "-f", STYLE, synced)
    _ = git(case.repo, "merge", "-q", "--ff-only", STYLE)
    case.sync(synced)
    case.fixture.judgment(rule, OTHER, synced)
    case.fixture.write("notes.txt", "Only the unit branch has these notes.\n")
    judged = case.fixture.commit("Change an input outside the crate in the unit")
    case.fixture.judgment(rule, KEEP, judged)
    assert git(case.repo, "merge-base", judged, STYLE) == synced

    reply = select(case, "selected")
    assert_names_read(reply, rule, judged, [KEEP])
    return [reply]


def names_sync_without_style_branch(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "names-sync-without-style-branch"), unit)
    rule = case.fixture.read_rule(scope="crate")
    for path in (KEEP, OTHER):
        case.fixture.write(path, SOURCE)
    base = case.start()
    for path in (KEEP, OTHER):
        case.fixture.judgment(rule, path, base)
    synced = case.main_change(OTHER)
    case.sync(synced)
    with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
        _ = connection.execute("UPDATE sync SET style_branch = ''")
    reply = select(case, "sync_wait")
    assert reply["observed"]["synced_tip"] == synced, reply
    assert reply["after"]["sync_waits"] == [unit], reply
    assert not reply["after"]["tickets"], reply
    return [reply]


def idle_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    cases = []
    for name in names:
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


DECLARATION = "pub struct Parent {\n    old: u32,\n}\n"
DESTINATION = source_path(ALPHA, "moved")


@dataclass(frozen=True)
class FindingInput:
    path: str
    line: int
    text: str
    kind: style_ledger.FindingKind = "type"
    before: str = "u32"
    after: str = "u64"


def write_decision(case: Case, rule: str, tip: str, sites: tuple[FindingInput, ...], *, name: str = "decision",
                   approved: bool = True, body: bool = True, anchored: bool = False,
                   former: tuple[Path, ...] = (), judge_clean: bool = False) -> tuple[Path, tuple[style_ledger.HeldFinding, ...]]:
    folder = former[0] if former else case.fixture.proposals
    issue = folder / f"{name}.md"
    pin = git(case.repo, "rev-parse", f"{tip}:{rule.removeprefix('local:')}")
    plan = "approved" if approved else "todo"
    owner = production_owner(case.unit).id
    approval = f"unit: {case.unit}\n" if approved else ""
    text = (f"---\nstatus: open\ntags: [proposal, style]\n{approval}plan: {plan}\n"
            + f"production_id: {owner}\nstyle_rule: {rule}\nstyle_crate: {ALPHA}\nstyle_rule_blob: {pin}\n"
            + 'project: "[[sample]]"\n---\n')
    if body:
        text += f"{proposal_issue.GENERATED_START}\nParent: fixture parent\n{proposal_issue.GENERATED_END}\n"
    _ = issue.write_text(text, encoding="utf-8")
    family = next(item.family for item in rules.load_rules(case.repo) if item.rule_id == rule)
    assert family is not None
    finding_ids = []
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ticket = ledger.next_ticket_id() if anchored else "outside"
        if anchored:
            paths = sorted({site.path for site in sites})
            ledger.ticket_add(ticket, case.unit, "read", family, ALPHA, paths, [rule])
            ledger.ticket_assign(ticket, STYLE)
            _ = ledger.ticket_base(ticket)
            if judge_clean:
                for path in paths:
                    ledger.record(rule, path, tip, pin, "clean", ticket=ticket, worker="fixture",
                                  input_scope=style_ledger.DeclaredInputScope.RULE)
        for site in sites:
            finding = ledger.hold(rule, site.path, site.line, site.text, site.kind, site.before, site.after, pin, ticket)
            ledger.file_held(finding.finding_id, issue)
            finding_ids.append(finding.finding_id)
        if anchored:
            ledger.ticket_drop(ticket)
        findings = ledger.named_held(tuple(finding_ids))
    return issue, findings


def advance_tip(case: Case, changes: dict[str, str], removals: tuple[str, ...] = ()) -> str:
    _ = git(case.repo, "switch", "-q", "main")
    for path in removals:
        _ = git(case.repo, "rm", "-q", path)
    for path, source in changes.items():
        case.fixture.write(path, source)
    tip = case.fixture.commit("Change the synced decision inputs")
    _ = git(case.repo, "branch", "-f", STYLE, tip)
    _ = git(case.repo, "branch", "-f", BRANCH, tip)
    _ = git(case.repo, "switch", "-q", BRANCH)
    case.sync(tip)
    return tip


def decision_case(root: Path, unit: str, name: str, *, members: tuple[str, ...] = ("alpha",),
                  source: str = SOURCE) -> tuple[Case, str]:
    case = Case(fixture(root, name, members), unit)
    case.fixture.write(KEEP, source)
    return case, case.fixture.read_rule()


# A new proposal ticket ends with these effects; a retained one only assigns and starts.
NEW_PROPOSAL = ("advance_ticket_counter", "ticket_add", "ticket_assign", "start", "clear_sync_wait")
RETAINED_PROPOSAL = ("ticket_assign", "start", "clear_sync_wait")


def effect_kinds(reply: dict[str, object]) -> list[str]:
    return [effect["kind"] for effect in reply["effects"]]


def assert_effects(reply: dict[str, object], *kinds: str) -> None:
    actual = [effect["kind"] for effect in reply["effects"]]
    assert actual[:len(kinds)] == list(kinds), (reply["name"], actual, kinds, reply["notes"])


def assert_note(reply: dict[str, object], fragment: str) -> None:
    assert any(fragment in item.get("reason", "") for item in reply["notes"]), (reply["name"], fragment, reply["notes"])


def eligibility_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    cases = []
    former_owner, moved = moved_proposer(root, unit)
    for name in names:
        case, rule = decision_case(root, unit, name)
        if name == "other-family":
            rule = case.fixture.read_rule("types", "types")
        tip = case.start()
        former = ()
        if name == "former-store":
            former = (case.fixture.root / "former-store",)
            register_proposal_folder(case, former_owner, former[0])
        issue, (finding,) = write_decision(case, rule, tip, (FindingInput(KEEP, 1, SOURCE.strip()),),
                                           approved=name != "unapproved-decision", former=former)
        if former:
            _ = issue.write_text(issue.read_text().replace(f"production_id: {production_owner(unit).id}", f"proposed_by: {moved}"))
        if name == "stale-finding":
            rule_path = rule.removeprefix("local:")
            _ = advance_tip(case, {rule_path: (case.repo / rule_path).read_text() + "\nA new rule body.\n"})
            assert style_ledger.rule_changed_since_judged(finding, {item.rule_id: item for item in rules.load_rules(case.repo)})
        if name == "other-family":
            case.fixture.judgment(rule, KEEP, tip)
        # The Python caller owns reconciliation before native selection starts.
        reconciliation = Reconciliation.FINISHED if name == "stale-finding" else Reconciliation.RUN
        reply = select(case, "selected", decision=DecisionRun(former, reconciliation))
        assert str(issue) in reply["before"]["decision_files"], reply
        assert reply["after"]["findings"][finding.finding_id]["state"] == "filed"
        cases.append(reply)
    return cases


def follow_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    cases = []
    for name in names:
        case, rule = decision_case(root, unit, name, source=DECLARATION)
        sites = (FindingInput(KEEP, 2, "old: u32,"),)
        if name.startswith("withdrawal-"):
            case.fixture.write(OTHER, DECLARATION)
        if name == "withdrawal-refreshes":
            sites += (FindingInput(OTHER, 2, "old: u32,"),)
        tip = case.start()
        issue, findings = write_decision(case, rule, tip, sites, anchored=True, body=name != "missing-generated-body")
        moved = name in ("moved-declaration", "missing-generated-body")
        after_tip = advance_tip(case, {DESTINATION: DECLARATION} if moved else {}, (KEEP,))
        if name in ("moved-declaration", "withdrawal-refreshes"):
            case.set_rule_link_origin()
        reply = select(case, "selected", decision=DecisionRun())
        after = reply["after"]
        row = after["findings"][next(finding.finding_id for finding in findings if finding.path == KEEP)]
        if name == "moved-declaration":
            assert (row["path"], row["line"], row["followed_at"]) == (DESTINATION, 2, after_tip), reply
            assert_effects(reply, "follow_declarations", "refresh")
        elif name.startswith("withdrawal-"):
            assert (row["state"], row["declaration_gone_at"]) == ("withdrawn", after_tip), (name, row, reply["notes"])
            assert_effects(reply, "follow_declarations", *(('close', 'renumber') if name == "withdrawal-closes" else ('refresh',)))
        else:
            assert_note(reply, "missing generated decision body")
            assert (row["state"], row["path"]) == ("filed", KEEP), reply
            assert "follow_declarations" not in effect_kinds(reply), reply
        if name in ("moved-declaration", "withdrawal-refreshes"):
            assert after["decision_files"][str(issue)] != reply["before"]["decision_files"][str(issue)], reply
        cases.append(reply)
    return cases


def awaiting_rename_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "rename-awaiting-approval", source=DECLARATION)
    moving = DECLARATION.replace("Parent", "Moving")
    case.fixture.write(OTHER, moving)
    tip = case.start()
    site = FindingInput(KEEP, 1, "pub struct Parent {", "rename", "Parent", "Fresh")
    issue, (finding,) = write_decision(case, rule, tip, (site,), anchored=True, approved=False)
    _ = write_decision(case, rule, tip, (FindingInput(OTHER, 2, "old: u32,"),), name="moving", anchored=True)
    _ = advance_tip(case, {KEEP: DECLARATION.replace("Parent", "Fresh"), DESTINATION: moving}, (OTHER,))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [KEEP], [rule],
                          proposal=str(issue), finding_ids=(finding.finding_id,))
    with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
        # A legacy queue row can still name a finding after its build link clears.
        _ = connection.execute("UPDATE held_findings SET build_ticket='' WHERE finding_id=?", (finding.finding_id,))
    case.selection = replace(case.selection, board=case.board(KEEP))
    case.set_rule_link_origin()
    run = DecisionRun()
    reply = select(case, "selected", decision=run)
    assert run.declarations[finding.finding_id] == {"status": "rename_awaiting_approval"}, run.declarations
    assert_effects(reply, "follow_declarations", "refresh", "ticket_drop")
    assert any(row["finding_id"] == finding.finding_id and row["declaration"] == {"status": "rename_awaiting_approval"}
               for row in reply["effects"][0]["outcomes"])
    assert reply["after"]["findings"][finding.finding_id]["state"] == "filed"
    return [reply]


def refresh_without_origin_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "refresh-without-origin", source=DECLARATION)
    base = case.start()
    assert case.selection.branch_point == "main"
    assert not git(case.repo, "remote")
    issue, (finding,) = write_decision(case, rule, base, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
    tip = advance_tip(case, {DESTINATION: DECLARATION}, (KEEP,))
    reply = select(case, "selected", decision=DecisionRun())
    assert_effects(reply, "follow_declarations")
    assert not any(effect["kind"] == "refresh" for effect in reply["effects"]), reply
    assert any(note["kind"] == "decision_skip" and note["issue"] == str(issue)
               and "cannot read origin" in note["reason"] for note in reply["notes"]), reply
    assert {"kind": "decision_wait", "issue": str(issue), "reason": "skipped by the declaration step"} in reply["notes"], reply
    row = reply["after"]["findings"][finding.finding_id]
    assert (row["path"], row["line"], row["followed_at"], row["state"]) == (DESTINATION, 2, tip, "filed"), row
    assert reply["after"]["decision_files"][str(issue)] == reply["before"]["decision_files"][str(issue)], reply
    return [reply]


def followed_rename_build_fields_case(root: Path, unit: str, name: str, built_at: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, name, source=DECLARATION)
    base = case.start()
    site = FindingInput(KEEP, 1, "pub struct Parent {", "rename", "Parent", "Fresh")
    _, (finding,) = write_decision(case, rule, base, (site,), anchored=True)
    identity = finding.finding_id
    tip = advance_tip(case, {KEEP: DECLARATION.replace("Parent", "Fresh")})
    with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
        _ = connection.execute("UPDATE held_findings SET built_at=?,person_read_by=? WHERE finding_id=?",
                               (built_at, "prior-reader", identity))
    run = DecisionRun()
    reply = select(case, "selected", decision=run)
    assert_effects(reply, "follow_declarations")
    assert run.declarations[identity]["status"] == "declaration_renamed", run.declarations
    before, after = (reply[state]["findings"][identity] for state in ("before", "after"))
    assert (before["state"], before["built_at"], before["person_read_by"]) == ("filed", built_at, "prior-reader")
    assert (after["state"], after["built_at"], after["person_read_by"], after["followed_at"]) == (
        "built", built_at or finding_effect_stamp(0), "", tip), after
    return [reply]


def left_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    replies = []
    routes = {"several-files": ({OTHER: DECLARATION, DESTINATION: DECLARATION}, "declared in 2 files"),
              "another-crate": ({BETA_FILE: DECLARATION}, "declared in another crate"),
              "kept-file": ({KEEP: SOURCE}, "declaration gone")}
    for name in names:
        changes, reason = routes[name]
        case, rule = decision_case(root, unit, name, members=("alpha", "beta"), source=DECLARATION)
        if name == "kept-file":
            case.fixture.write(OTHER, DECLARATION)
        tip = case.start()
        _, (finding,) = write_decision(case, rule, tip, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
        if name == "several-files":
            follow_diagnostic_rendering(finding, tip)
        _ = advance_tip(case, changes, () if name == "kept-file" else (KEEP,))
        reply = select(case, "selected", decision=DecisionRun())
        assert_note(reply, reason)
        assert reply["after"]["findings"][finding.finding_id] == reply["before"]["findings"][finding.finding_id]
        replies.append(reply)
    return replies


def follow_note_line_with_counts(note: dict[str, object]) -> str:
    refusal = json_object(note["outside_refusal"])
    if refusal["status"] != "refused":
        return style_plan._note_line(note)
    proof = json_object(refusal["proof"])
    counts = json_object(proof["candidates"])
    if counts["kind"] != "examined_candidates":
        return style_plan._note_line(note)
    mapped_proof = {**proof, "candidates": {"kind": "no_candidates"}}
    mapped_refusal = {**refusal, "proof": mapped_proof}
    outcome = json_object(json_object(note["outcome"])["declaration"])
    if outcome["status"] != "outside_rename_unresolved":
        return style_plan._note_line({**note, "outside_refusal": mapped_refusal})
    evidence = style_plan._follow_outside_refusal(mapped_refusal)
    assert isinstance(evidence, style_ledger.OutsideRenameNotProven)
    passed = json_integer(counts["passed"])
    assert passed == json_integer(counts["no_checks"])
    check_counts = json_object(counts["check_counts"])
    checks = [f"passed: {passed}"] if passed else []
    checks.extend(f"{check}: {check_counts[check]}" for check in style_ledger.OutsideFailure if check in check_counts)
    candidates = f"{json_integer(counts['total'])} ({', '.join(checks)})"
    reason = f"outside rename not proved: {', '.join(evidence.reasons)}"
    mapped = style_ledger.mapped_evidence_line(evidence.mapped)
    line = f"left {note['finding_id']} {note['rule']} {note['path']}:{note['line']}"
    return f"{line}: {reason}; candidates: {candidates}; {mapped}"


def follow_diagnostic_rendering(finding: style_ledger.HeldFinding, tip: str) -> None:
    item = declarations.Declaration("fn", "probe", declarations.ImplOrTraitItem("Owner"))
    target = declarations.Declaration("fn", "replacement", declarations.ImplOrTraitItem("Owner"))
    failure = style_ledger.OutsideFailure
    candidates = style_ledger.OutsideCandidates((
        style_ledger.OutsideCandidate(OTHER, target, 1, 0, 2, (failure.BODY_FAILED,)),
        style_ledger.OutsideCandidate(DESTINATION, target, 1, 2, 2, ()),
    ))
    refusal = style_ledger.OutsideRenameNotProven(
        declarations.MappedDeclaration(OTHER, 1, target), candidates, (failure.CHILD_UNPROVED,))
    outcomes = (
        style_ledger.OutsideRenameUnresolved(finding, item, refusal),
        style_ledger.DeclarationGoneFromFile(finding, item, refusal),
        style_ledger.StatementNotFollowed(finding, item, OTHER, declarations.StatementRefusal.TEXT_NOT_FOUND),
        style_ledger.TraitIdentityUncertain(finding, item),
        style_ledger.DeclaredInAnotherCrate(finding, item, BETA_FILE, refusal),
        style_ledger.DeclaredInSeveralFiles(finding, item, (OTHER, DESTINATION), refusal),
    )
    for outcome in outcomes:
        answer = {"declaration": outcome_fields(outcome), "site_evidence": {}, "approvals": []}
        note = follow_note(outcome, tip, answer)
        decoded = json.loads(json.dumps(note))
        assert follow_note_line_with_counts(decoded) == style_proposals.follow_line(outcome, tip), note


def waiver_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    replies = []
    for name in names:
        ranked = name in ("judged-again", "not-judged-again")
        source = DECLARATION if ranked else "moved_away!(1);\nstays_here!(2);\n"
        case, rule = decision_case(root, unit, name, source=source)
        case.fixture.write(OTHER, SOURCE)
        if ranked:
            case.selection = replace(case.selection, family_scopes={"names": AllCrates(), "types": AllCrates()})
        tip = case.start()
        site = FindingInput(KEEP, 2, "old: u32,") if ranked else FindingInput(KEEP, 1, "moved_away!(1);")
        _, (finding,) = write_decision(case, rule, tip, (site,), anchored=name != "file-removed", body=not ranked,
                                       judge_clean=ranked)
        if name == "file-removed":
            _ = advance_tip(case, {}, (KEEP,))
            reason = "is not in synced commit"
        elif name == "site-moved":
            _ = advance_tip(case, {KEEP: "stays_here!(2);\n", OTHER: "moved_away!(1);\n"})
            reason = f"site moved to {OTHER}"
        else:
            tip = advance_tip(case, {KEEP: DECLARATION.replace("old: u32", "old: u16")})
            if name == "judged-again":
                with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
                    ticket = ledger.next_ticket_id()
                    ledger.ticket_add(ticket, case.unit, "read", "names", ALPHA, [KEEP], [rule])
                    ledger.ticket_assign(ticket, STYLE)
                    ledger.record(rule, KEEP, ledger.ticket_base(ticket), finding.rule_blob, "clean", ticket=ticket,
                                  worker="fixture", input_scope=style_ledger.DeclaredInputScope.RULE)
                    ledger.ticket_drop(ticket)
                reason = "judged again in judgment"
            else:
                reason = "changed since it was judged"
        reply = select(case, "selected", decision=DecisionRun())
        assert_note(reply, reason)
        if name != "not-judged-again":
            assert_effects(reply, "waive", "close", "renumber")
            assert reply["after"]["findings"][finding.finding_id]["state"] == "waived"
        else:
            assert reply["after"]["findings"][finding.finding_id]["state"] == "filed"
        replies.append(reply)
    return replies


def waiver_updates_newest_held_judgment(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "waiver-updates-newest-held-judgment", source="moved_away!(1);\nstays_here!(2);\n")
    case.fixture.write(OTHER, SOURCE)
    base = case.start()
    _, (finding,) = write_decision(case, rule, base, (FindingInput(KEEP, 1, "moved_away!(1);"),), anchored=True)
    tip = advance_tip(case, {KEEP: "stays_here!(2);\n", OTHER: "moved_away!(1);\n"})
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        for worker in ("older", "newer"):
            ledger.record(rule, KEEP, tip, finding.rule_blob, "held", worker=worker,
                          input_scope=style_ledger.DeclaredInputScope.RULE)
        newest = ledger.newest_held_judgment(rule, KEEP)
        assert isinstance(newest, style_ledger.NewestHeldJudgment), newest
    reply = select(case, "selected", decision=DecisionRun())
    assert_effects(reply, "waive", "close", "renumber")
    reason = reply["effects"][0]["reason"]
    assert f"site moved to {OTHER}" in reason, reply
    before, after = (reply[state]["judgments"] for state in ("before", "after"))
    assert len(before) == 2 and all(row["verdict"] == "held" for row in before.values()), before
    assert after == {**before, newest.judgment_id: {**before[newest.judgment_id], "verdict": "waived",
                                                   "verdict_detail": reason, "recorded_at": finding_effect_stamp(0)}}, reply
    return [reply]


def decision_peer_reservation_paths(root: Path, unit: str) -> list[dict[str, object]]:
    replies = []
    for role in ("widened path", "reference update"):
        case, rule = decision_case(root, unit, "decision-peer-" + role.replace(" ", "-"), members=("alpha", "beta"),
                                   source=DECLARATION)
        case.fixture.write(OTHER, SOURCE)
        case.fixture.write(BETA_FILE, SOURCE)
        tip = case.start()
        _, (finding,) = write_decision(case, rule, tip, (FindingInput(KEEP, 2, "old: u32,"),),
                                       anchored=True, judge_clean=True)
        peer = fixture_unit_location(production_owner(unit), "peer", case.fixture.root / "peer-checkout")
        save_open_ticket(case.fixture, str(peer.id), "8", rule, ALPHA, OTHER, extra_paths=((KEEP, role),))
        case.set_rule_link_origin()
        reply = select(case, "selected", decision=DecisionRun())
        assert_note(reply, f"{KEEP} busy")
        ticket = reply["outcome"]["ticket"]
        assert (ticket["kind"], ticket["files"]) == ("read", [BETA_FILE]), reply
        assert reply["after"]["findings"][finding.finding_id]["build_ticket"] == "", reply
        assert reply["after"]["tickets"]["8"] == reply["before"]["tickets"]["8"], reply
        replies.append(reply)
    return replies


def blocked_decision_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    replies = []
    enum = "pub enum Outcome {\n    Old,\n}\n"
    binding = "fn sample() {\n    let old = 1;\n    consume(old);\n}\n"
    for name in names:
        source = {"busy-footprint": enum, "rank-exempt-binding": binding,
                  "rank-glob-binding": "use super::*;\n" + binding,
                  "rank-moved-binding": "// The finding line moved down.\n" + binding}.get(name, SOURCE)
        case, rule = decision_case(root, unit, name, members=("alpha", "beta"), source=source)
        case.fixture.write(OTHER, "use crate::Outcome::Old;\n" if name == "busy-footprint" else SOURCE)
        case.fixture.write(BETA_FILE, SOURCE)
        if name == "outside-scope":
            case.use("names", scope=PilotCrates(frozenset({BETA})))
        if name in ("lower-rank", "rank-exempt-binding", "rank-glob-binding", "rank-moved-binding"):
            _ = case.fixture.read_rule("types", "types")
            case.selection = replace(case.selection, family_scopes={"names": AllCrates(), "types": PilotCrates(frozenset({ALPHA}))})
        if name == "pending-structure":
            _ = case.fixture.regex_rule("structure", "D", "modules", "structure_probe")
            case.fixture.write(KEEP, SOURCE + "pub fn structure_probe() {}\n")
        tip = case.start()
        if name == "busy-footprint":
            site = FindingInput(KEEP, 2, "Old,", "rename", "Outcome::Old", "Outcome::New")
        elif name in ("rank-exempt-binding", "rank-glob-binding", "rank-moved-binding"):
            # A glob import refuses the whole-file proof. A moved finding line is found by its nearest text.
            site = FindingInput(KEEP, 3 if name == "rank-glob-binding" else 2, "let old = 1;", "rename", "old", "fresh")
        else:
            site = FindingInput(KEEP, 1, SOURCE.strip())
        _, (finding,) = write_decision(case, rule, tip, (site,))
        if name in ("busy-file", "busy-footprint"):
            case.selection = replace(case.selection, board=case.board(KEEP if name == "busy-file" else OTHER))
        if name == "unsynced-file":
            case.fixture.write(KEEP, "pub fn unmerged() {}\n")
            _ = case.fixture.commit("Change a decision member on the unit branch")
        expected = "structure_wait" if name == "pending-structure" else "selected"
        reply = select(case, expected, decision=DecisionRun())
        if name not in ("rank-exempt-binding", "rank-moved-binding"):
            reason = {"outside-scope": "outside pilot scope", "pending-structure": "structure work",
                      "busy-file": f"{KEEP} busy", "unsynced-file": "not in the synced tip",
                      "busy-footprint": f"edits {OTHER}, busy", "lower-rank": "", "rank-glob-binding": ""}[name]
            if reason:
                assert_note(reply, reason)
            else:
                assert {"kind": "rank_wait", "path": KEEP, "higher_family": "types"} in reply["notes"]
        assert reply["after"]["findings"][finding.finding_id]["state"] == "filed"
        replies.append(reply)
    return replies


def decision_wait_cases(root: Path, unit: str) -> list[dict[str, object]]:
    replies = []
    for name in ("decision-checkpoint-wait", "decision-sync-wait"):
        case, rule = decision_case(root, unit, name)
        tip = case.start()
        _ = write_decision(case, rule, tip, (FindingInput(KEEP, 1, SOURCE.strip()),))
        if name == "decision-checkpoint-wait":
            case.queue("1", KEEP, rule)
            case.assign("1")
            _ = git(case.repo, "commit", "--allow-empty", "-qm", "Checkpoint the read without a source edit")
            checkpoint = git(case.repo, "rev-parse", "HEAD")
            with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
                pin = ledger.ticket_get("1")["rule_blobs"][rule]
                ledger.record(rule, KEEP, checkpoint, pin, "clean", ticket="1", worker="fixture",
                              input_scope=style_ledger.DeclaredInputScope.RULE)
                ledger.ticket_checkpoint("1", checkpoint)
            reply = select(case, "merge_wait", reason=f"overlap: {KEEP}", decision=DecisionRun())
            assert reply["outcome"]["checkpoint"] == checkpoint
        else:
            _ = case.main_change()
            reply = select(case, "sync_wait", reason=f"proposal {ALPHA} {rule}: main touched {KEEP}", decision=DecisionRun())
            assert_effects(reply, "wait_for_sync")
        replies.append(reply)
    return replies


def queued_structure_decision_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "queued-structure-with-approved-finding")
    case.use("names", "modules")
    structure = case.fixture.regex_rule("structure", "D", "modules", "structure_probe")
    case.fixture.write(OTHER, "pub fn structure_probe() {}\n")
    tip = case.start()
    _, (finding,) = write_decision(case, rule, tip, (FindingInput(KEEP, 1, SOURCE.strip()),))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "structure", "modules", ALPHA, [OTHER], [structure],
                          cells=((structure, OTHER),))
        assert ledger.pipeline_footprint(ledger.ticket_get("7"), frozenset({tip})) == {OTHER}
    with closing(sqlite3.connect(case.fixture.database)) as connection:
        assert connection.execute("SELECT plan FROM ticket_reservations WHERE ticket='7'").fetchone() is None
    reply = select(case, "selected", decision=DecisionRun())
    assert reply["outcome"]["ticket"]["id"] == "7", reply
    assert reply["outcome"]["ticket"]["kind"] == "structure", reply
    assert_effects(reply, "ticket_assign")
    assert reply["after"]["findings"][finding.finding_id]["state"] == "filed", reply
    return [reply]


def unreadable_candidate_keeps_checkpoint_wait(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "unreadable-candidate-for-checkpoint"), unit)
    case.limit = 2
    rule = case.fixture.read_rule()
    outside = "tools/unowned.rs"
    case.fixture.write(KEEP, SOURCE)
    case.fixture.write(outside, "fn tool() {}\n")
    _ = case.start()
    checkpoint = case.checkpoint("1", KEEP, rule)
    case.queue("2", outside, rule)
    reply = select(case, "merge_wait", reason=f"unknown crate for {outside}")
    assert reply["outcome"]["checkpoint"] == checkpoint, reply
    assert reply["outcome"]["ticket"] == "1", reply
    assert reply["after"]["tickets"] == reply["before"]["tickets"], reply
    assert reply["after"]["tickets"]["2"]["state"] == "queued", reply
    return [reply]


def build_turn_reads_after_a_sync_wait(root: Path, unit: str) -> list[dict[str, object]]:
    replies = []
    for later_busy in (False, True):
        case = Case(fixture(root, f"build-turn-after-sync-{later_busy}", ("alpha", "beta")), unit)
        case.use("modules")
        structure = case.fixture.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
        rule = case.fixture.read_rule("read", "modules")
        for path in (KEEP, OTHER, BETA_FILE):
            case.fixture.write(path, SOURCE)
        tip = case.start()
        for path in (KEEP, OTHER, BETA_FILE):
            case.fixture.judgment(structure, path, tip)
        _, (finding,) = write_decision(case, rule, tip, (FindingInput(OTHER, 1, SOURCE.strip()),))
        with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
            ledger.ticket_add("7", unit, "structure", "modules", ALPHA, [KEEP], [structure],
                              cells=((structure, KEEP),))
            ledger.ticket_assign("7", BRANCH)
            ledger.ticket_drop("7")
        _ = case.main_change(KEEP)
        case.selection = replace(case.selection, board=case.board(OTHER, BETA_FILE) if later_busy else case.board(OTHER))
        if later_busy:
            reply = select(case, "sync_wait", reason=f"main touched {KEEP}", decision=DecisionRun())
            assert reply["after"]["tickets"] == reply["before"]["tickets"], reply
        else:
            reply = select(case, "selected", decision=DecisionRun())
            ticket = reply["outcome"]["ticket"]
            assert (ticket["kind"], ticket["files"]) == ("read", [BETA_FILE]), reply
        assert reply["after"]["findings"][finding.finding_id]["build_ticket"] == "", reply
        replies.append(reply)
    return replies


def structure_ignores_unsynced_source_changes(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "blocking-structure-with-unsynced-source", ("alpha", "beta")), unit)
    case.use("modules")
    case.selection = replace(case.selection, family_scopes={"modules": AllCrates(), "values": AllCrates()})
    structure = case.fixture.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
    values = case.fixture.read_rule("values", "values")
    for path in (KEEP, OTHER, BETA_FILE):
        case.fixture.write(path, SOURCE)
    tip = case.start()
    _ = write_decision(case, structure, tip, (FindingInput(BETA_FILE, 1, SOURCE.strip()),))
    for path in (OTHER, BETA_FILE):
        case.fixture.judgment(values, path, tip)
        case.fixture.judgment(structure, path, tip)
    _ = case.main_change(KEEP)
    case.fixture.write(KEEP, "fn changed_in_unit() {}\n")
    _ = case.fixture.commit("Change the same source in the unit")

    reply = select(case, "selected", decision=DecisionRun())
    ticket = reply["outcome"]["ticket"]
    assert (ticket["kind"], ticket["family"], ticket["files"], ticket["cells"]) == (
        "structure", "modules", [KEEP], [[structure, KEEP]],
    ), reply
    assert reply["before"]["findings"] == reply["after"]["findings"], reply
    return [reply]


def reserved_structure_refills_once(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "reserved-structure-replacement"), unit)
    case.use("names", "modules", scope=PilotCrates(frozenset({ALPHA})))
    structure = case.fixture.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
    _ = case.fixture.read_rule()
    for path in (KEEP, OTHER):
        case.fixture.write(path, SOURCE)
    _ = case.start()
    case.selection = replace(case.selection, board=case.board(KEEP))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("1", unit, "structure", "modules", ALPHA, [KEEP], [structure],
                          cells=((structure, KEEP),))
    first = select(case, "selected", check_resume=True)
    ticket = first["outcome"]["ticket"]
    assert (ticket["kind"], ticket["family"], ticket["files"]) == ("structure", "modules", [OTHER]), first
    assert first["after"]["tickets"]["1"]["state"] == "dropped", first
    assert first["after"]["tickets"][ticket["id"]]["state"] == "assigned", first

    resumed = Case(fixture(root, "reserved-structure-resume"), unit)
    resumed.use("names", "modules", scope=PilotCrates(frozenset({ALPHA})))
    resumed.selection = replace(resumed.selection, board=resumed.board(KEEP))
    _ = shutil.copytree(case.repo, resumed.repo, dirs_exist_ok=True)
    reference = case.fixture.root / "reference"
    with (closing(sqlite3.connect(reference / "state/repo/ledger.sqlite")) as source,
          closing(sqlite3.connect(resumed.fixture.database)) as destination):
        source.backup(destination)
    second = select(resumed, "resume")
    assert second["outcome"]["ticket"] == ticket["id"], second
    assert second["before"] == second["after"], second
    assert effect_kinds(second) == ["clear_sync_wait"], second
    return [first, second]


def queue_file_move(case: Case, identity: str, rule: str, tip: str, family: str) -> str:
    probe = source_path(ALPHA, "probe")
    info = FindingInput(probe, 1, SOURCE.strip(), "rename", "module", "Rename probe.rs to frame_log.rs.")
    issue, (finding,) = write_decision(case, rule, tip, (info,))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add(identity, case.unit, "proposal", family, ALPHA, [probe], [rule],
                          proposal=str(issue), finding_ids=(finding.finding_id,))
    return finding.finding_id


def queued_proposal_waits_for_unreadable_main(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "queued-proposal-unreadable-main", source="mod probe;\n")
    case.fixture.write(source_path(ALPHA, "probe"), SOURCE)
    case.fixture.write(OTHER, "fn unchanged_before_main() {}\n")
    tip = case.start()
    _ = queue_file_move(case, "7", rule, tip, "names")
    main = case.main_change(OTHER)
    blob = git(case.repo, "rev-parse", f"{main}:{OTHER}")
    (case.repo / ".git/objects" / blob[:2] / blob[2:]).unlink()
    state_value(case)
    return [{
        "name": case.fixture.root.name, "unit": unit, "expectation": "sync_wait",
        "reason_prefix": f"proposal {ALPHA}: touched set unknown: cannot read selected footprint at main: ",
    }]


def uncertain_queued_proposal_allows_structure(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "structure-with-uncertain-queued-proposal", ("alpha", "beta")), unit)
    case.use("modules")
    case.limit = 2
    rule = case.fixture.read_rule("build", "modules")
    structure = case.fixture.regex_rule("structure", "D", "modules", "structure_marker")
    probe = source_path(ALPHA, "probe")
    checkpoint_path = source_path(BETA, "checkpoint")
    case.fixture.write(KEEP, "mod probe;\n")
    case.fixture.write(probe, SOURCE)
    case.fixture.write(checkpoint_path, "fn checkpointed() {}\n")
    case.fixture.write(BETA_FILE, "fn structure_marker() {}\n")
    tip = case.start()
    for path in (KEEP, probe):
        case.fixture.judgment(structure, path, tip)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("1", unit, "structure", "modules", BETA, [checkpoint_path], [structure],
                          cells=((structure, checkpoint_path),))
        ledger.ticket_assign("1", BRANCH)
        _ = ledger.ticket_base("1")
        pin = ledger.ticket_get("1")["rule_blobs"][structure]
        ledger.record(structure, checkpoint_path, tip, pin, "clean", ticket="1", worker="fixture",
                      input_scope=style_ledger.DeclaredInputScope.RULE)
        ledger.ticket_checkpoint("1", tip)
    finding_id = queue_file_move(case, "2", rule, tip, "modules")
    _ = git(case.repo, "switch", "-q", "main")
    case.fixture.write(KEEP, '#[path = r"probe.rs"] mod probe;\n')
    main = case.fixture.commit("Change the module path attribute on main")
    _ = git(case.repo, "switch", "-q", BRANCH)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        finding, = ledger.named_held((finding_id,))
        unit_edits = style_plan.EditedFiles(case.repo, ledger, style_plan.UnitBranchTip(tip))
        main_edits = style_plan.EditedFiles(case.repo, ledger, style_plan.UnitBranchTip(main), style_plan.FootprintRole.MAIN)
        assert unit_edits.uncertain(finding) == ()
        assert main_edits.uncertain(finding) == (KEEP,)
    reply = select(case, "selected", decision=DecisionRun())
    ticket = reply["outcome"]["ticket"]
    assert (ticket["kind"], ticket["files"]) == ("structure", [BETA_FILE]), reply
    assert reply["after"]["tickets"]["2"] == reply["before"]["tickets"]["2"], reply
    assert reply["after"]["findings"][finding_id] == reply["before"]["findings"][finding_id], reply
    assert "start" not in effect_kinds(reply), reply
    assert reply["after"]["tickets"]["1"] == reply["before"]["tickets"]["1"], reply
    return [reply]


def queued_proposal_main_reference_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "queued-proposal-main-reference",
                               source="pub enum Outcome {\n    Old,\n}\n")
    case.fixture.write(OTHER, SOURCE)
    synced = case.start()
    queue_rename(case, "7", rule, KEEP, "Outcome", "Old", "New")
    _ = git(case.repo, "switch", "-q", "main")
    case.fixture.write(OTHER, "use crate::Outcome::Old;\n")
    main = case.fixture.commit("Add the only reference to the renamed variant")
    _ = git(case.repo, "switch", "-q", BRANCH)
    _ = git(case.repo, "remote", "add", "origin", str(case.repo))
    _ = git(case.repo, "update-ref", "refs/remotes/origin/main", main)
    assert git(case.repo, "diff", "--name-only", synced, main) == OTHER
    assert git(case.repo, "rev-parse", BRANCH) == synced
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ticket = ledger.ticket_get("7")
        assert ledger.pipeline_footprint(ticket, frozenset({synced})) == {KEEP}
        assert ledger.pipeline_footprint(ticket, frozenset({main})) == {KEEP, OTHER}
    reply = select(case, "sync_wait", reason=f"proposal {ALPHA}: main touched {OTHER}", decision=DecisionRun())
    assert reply["after"]["tickets"]["7"]["state"] == "queued", reply
    assert_effects(reply, "wait_for_sync")
    return [reply]


def refused_queued_rename_cases(root: Path, unit: str) -> list[dict[str, object]]:
    replies = []
    probe = source_path(ALPHA, "probe")
    for wait in ("checkpoint", "sync"):
        case, rule = decision_case(root, unit, f"refused-rename-before-{wait}", source="mod other;\nmod probe;\n")
        case.fixture.write(probe, SOURCE)
        case.fixture.write(OTHER, SOURCE)
        synced = case.start()
        site = FindingInput(probe, 1, SOURCE.strip(), "rename", "module",
                            "Rename probe.rs to frame_log.rs and rename its tests too.")
        issue, (finding,) = write_decision(case, rule, synced, (site,))
        base = case.checkpoint("1", probe, rule) if wait == "checkpoint" else synced
        if wait == "sync":
            _ = case.main_change(probe)
        with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
            ledger.ticket_add("2", unit, "proposal", "names", ALPHA, [probe], [rule],
                              proposal=str(issue), finding_ids=(finding.finding_id,))
        case.queue("3", OTHER, rule)
        reply = select(case, "selected", decision=DecisionRun())
        reason = f"{finding.finding_id}: cannot parse all file renames in {probe}"
        assert reply["effects"] == [
            {"kind": "ticket_drop", "ticket": "2", "reason": reason},
            {"kind": "ticket_assign", "ticket": "3", "branch": f"refs/heads/{BRANCH}"},
            {"kind": "clear_sync_wait", "unit": unit},
        ], reply
        selected = reply["outcome"]["ticket"]
        assert (selected["id"], selected["base"], selected["files"]) == ("3", base, [OTHER]), reply
        after = reply["after"]
        assert after["tickets"]["2"]["state"] == "dropped" and after["tickets"]["3"]["state"] == "assigned", reply
        assert after["sync_waits"] == [], reply
        if wait == "checkpoint":
            assert after["tickets"]["1"] == reply["before"]["tickets"]["1"], reply
        parked = after["findings"][finding.finding_id]
        assert (parked["state"], parked["build_ticket"]) == ("filed", ""), reply
        replies.append(reply)
    return replies


def new_proposal_skips_unparsed_rename_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "new-proposal-skips-unparsed-rename", source="mod gauge;\nmod probe;\n")
    gauge, probe = source_path(ALPHA, "gauge"), source_path(ALPHA, "probe")
    case.fixture.write(gauge, SOURCE)
    case.fixture.write(probe, SOURCE)
    tip = case.start()
    malformed = FindingInput(probe, 1, SOURCE.strip(), "rename", "module",
                             "Rename probe.rs to frame_log.rs and rename its tests too.")
    parsed = FindingInput(gauge, 1, SOURCE.strip(), "rename", "module", "Rename gauge.rs to meter.rs.")
    _, findings = write_decision(case, rule, tip, (parsed, malformed))
    built, skipped = (next(finding for finding in findings if finding.path == path) for path in (gauge, probe))

    reply = select(case, "selected", decision=DecisionRun())
    reason = f"{skipped.finding_id}: cannot parse all file renames in {probe}"
    assert any((note["kind"], note.get("path"), note.get("count"), note.get("reason"))
               == ("finding_wait", probe, 1, reason) for note in reply["notes"]), reply
    ticket = reply["outcome"]["ticket"]
    assert (ticket["origin"], ticket["files"], ticket["finding_ids"]) == ("new", [gauge], [built.finding_id]), ticket
    assert effect_kinds(reply) == list(NEW_PROPOSAL), reply
    parked = reply["after"]["findings"][skipped.finding_id]
    assert (parked["state"], parked["build_ticket"]) == ("filed", ""), reply
    return [reply]


REUSED_FILE_RENAME = "Rename old.rs to fresh.rs and fresh.rs to helper.rs."


def queued_rename_reused_path_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "queued-rename-reused-path", source="mod old;\nmod other;\n")
    old = source_path(ALPHA, "old")
    case.fixture.write(old, SOURCE)
    case.fixture.write(OTHER, SOURCE)
    tip = case.start()
    site = FindingInput(old, 1, SOURCE.strip(), "rename", "module", REUSED_FILE_RENAME)
    issue, (finding,) = write_decision(case, rule, tip, (site,))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("1", unit, "proposal", "names", ALPHA, [old], [rule],
                          proposal=str(issue), finding_ids=(finding.finding_id,))
    case.queue("2", OTHER, rule)

    reply = select(case, "selected", decision=DecisionRun())
    reason = f"paths used in more than one file rename: {source_path(ALPHA, 'fresh')}"
    assert reply["effects"] == [
        {"kind": "ticket_drop", "ticket": "1", "reason": reason},
        {"kind": "ticket_assign", "ticket": "2", "branch": f"refs/heads/{BRANCH}"},
        {"kind": "clear_sync_wait", "unit": unit},
    ], reply
    assert reply["outcome"]["ticket"]["id"] == "2", reply
    assert reply["after"]["tickets"]["1"]["state"] == "dropped", reply
    assert reply["after"]["findings"][finding.finding_id]["build_ticket"] == "", reply
    return [reply]


def queued_rename_cleanup_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "queued-rename-cleanup", source="mod old;\nmod other;\nmod probe;\n")
    old = source_path(ALPHA, "old")
    probe = source_path(ALPHA, "probe")
    for path in (old, probe, OTHER):
        case.fixture.write(path, SOURCE)
    tip = case.start()
    malformed = FindingInput(probe, 1, SOURCE.strip(), "rename", "module",
                             "Rename probe.rs to frame_log.rs and rename its tests too.")
    reused = FindingInput(old, 1, SOURCE.strip(), "rename", "module", REUSED_FILE_RENAME)
    bad_issue, (bad_finding,) = write_decision(case, rule, tip, (malformed,), name="malformed")
    reused_issue, (reused_finding,) = write_decision(case, rule, tip, (reused,), name="reused")
    peer = fixture_unit_location(production_owner(unit), "peer", case.fixture.root / "peer-checkout")
    save_open_ticket(case.fixture, str(peer.id), "8", rule, ALPHA, probe)
    case.queue("1", OTHER, rule)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("2", unit, "proposal", "names", ALPHA, [probe], [rule],
                          proposal=str(bad_issue), finding_ids=(bad_finding.finding_id,))
        ledger.ticket_add("3", unit, "proposal", "names", ALPHA, [old], [rule],
                          proposal=str(reused_issue), finding_ids=(reused_finding.finding_id,))

    reply = select(case, "selected", decision=DecisionRun())
    bad_reason = f"{bad_finding.finding_id}: cannot parse all file renames in {probe}"
    reused_reason = f"paths used in more than one file rename: {source_path(ALPHA, 'fresh')}"
    assert reply["effects"] == [
        {"kind": "ticket_assign", "ticket": "1", "branch": f"refs/heads/{BRANCH}"},
        {"kind": "ticket_drop", "ticket": "2", "reason": bad_reason},
        {"kind": "ticket_drop", "ticket": "3", "reason": reused_reason},
        {"kind": "clear_sync_wait", "unit": unit},
    ], reply
    assert reply["outcome"]["ticket"]["id"] == "1", reply
    assert not any(note["kind"] == "assignment_wait" for note in reply["notes"]), reply
    assert reply["after"]["tickets"]["8"] == reply["before"]["tickets"]["8"], reply
    for identity, finding in (("2", bad_finding), ("3", reused_finding)):
        assert reply["after"]["tickets"][identity]["state"] == "dropped", reply
        parked = reply["after"]["findings"][finding.finding_id]
        assert (parked["state"], parked["build_ticket"]) == ("filed", ""), reply
    return [reply]


def queued_proposal_blocked_need_case(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "queued-proposal-blocked-need"), unit)
    keep = source_path(ALPHA, "keep")
    rule = case.fixture.read_rule()
    case.fixture.write(KEEP, "mod keep;\nmod other;\n")
    case.fixture.write(keep, DECLARATION)
    case.fixture.write(OTHER, SOURCE)
    tip = case.start()
    case.fixture.judgment(rule, KEEP, tip)
    issue, (finding,) = write_decision(case, rule, tip, (FindingInput(keep, 2, "old: u32,"),),
                                       anchored=True, judge_clean=True)
    case.set_rule_link_origin()
    peer = fixture_unit_location(production_owner(unit), "peer", case.fixture.root / "peer-checkout")
    save_open_ticket(case.fixture, str(peer.id), "8", rule, ALPHA, OTHER)
    identity = finding.finding_id
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [keep], [rule],
                          proposal=str(issue), finding_ids=(identity,))
        ledger.finding_need(identity, OTHER)
        assert ledger.finding_needs(identity) == (OTHER,)
        assert ledger.finding_needs(identity, acquired_only=True) == ()
    reply = select(case, "sync_wait", decision=DecisionRun())
    note = {"kind": "assignment_wait", "ticket": "7", "reason": f"overlap: {OTHER} held by ticket 8"}
    assert reply["notes"] == [note, note], reply
    assert reply["effects"] == [{"kind": "wait_for_sync", "unit": unit}], reply
    before, after = (reply[state]["tickets"]["7"] for state in ("before", "after"))
    assert after == before and after["state"] == "queued" and after["files"] == [keep], reply
    assert reply["before"]["findings"][identity]["build_ticket"] == "7", reply
    assert reply["after"]["findings"][identity] == reply["before"]["findings"][identity], reply
    return [reply]


def waiver_releases_rank_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "waiver-releases-rank", source="moved_away!(1);\nstays_here!(2);\n")
    types = case.fixture.read_rule("types", "types")
    case.use("types", "names")
    case.fixture.write(OTHER, SOURCE)
    base = case.start()
    _, (finding,) = write_decision(case, types, base, (FindingInput(KEEP, 1, "moved_away!(1);"),), anchored=True)
    tip = advance_tip(case, {KEEP: "stays_here!(2);\n", OTHER: "moved_away!(1);\n"})
    for rule, path in ((types, KEEP), (types, OTHER), (names, OTHER)):
        case.fixture.judgment(rule, path, tip)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        cells = tuple(ledger.cells())
        waits = style_proposals.ranked_work(ledger, cells, case.selection.family_scopes).waits("names")
        assert set(waits) == {KEEP}, waits
        assert all(cell.state == "current" for cell in cells if cell.family == "types"), cells
    reply = select(case, "selected", decision=DecisionRun())
    ticket = reply["outcome"]["ticket"]
    assert (ticket["kind"], ticket["family"], ticket["files"], ticket["rules"]) == ("read", "names", [KEEP], [names]), reply
    assert_note(reply, f"site moved to {OTHER}")
    assert_effects(reply, "waive", "close", "renumber", "advance_ticket_counter", "ticket_add", "ticket_assign")
    assert reply["after"]["findings"][finding.finding_id]["state"] == "waived", reply
    return [reply]


def reserved_split_destination_case(root: Path, unit: str) -> list[dict[str, object]]:
    source = "fn helper() {}"
    case, rule = decision_case(root, unit, "reserved-split-destination", source=source + "\n")
    destination = source_path(ALPHA, "helpers")
    case.fixture.write(OTHER, SOURCE)
    tip = case.start()
    site = FindingInput(KEEP, 1, source, "restructure", source, "Move helper into helpers.rs.")
    _, (finding,) = write_decision(case, rule, tip, (site,))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        assert ledger.split_destinations(finding, tip).new == (destination,)
        assert style_plan.EditedFiles(case.repo, ledger, style_plan.NoUnitBranch()).of(finding) == (KEEP, destination)
    case.selection = replace(case.selection, board=case.board(destination))
    reply = select(case, "selected", decision=DecisionRun())
    assert_note(reply, f"edits {destination}, busy")
    assert reply["after"]["findings"][finding.finding_id]["state"] == "filed", reply
    return [reply]


def split_destinations_wait_for_structure(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "split-destinations-structure", members=("alpha", "cargo-port"))
    crate = "crates/cargo-port/src"
    origin = f"{crate}/project/info.rs"
    stats = "scan/language_stats/mod.rs"
    counts = "scan/test_counts.rs"
    case.fixture.write(origin, "struct LanguageStats;\nstruct TestCounts;\n")
    for destination in (stats, counts):
        case.fixture.write(f"{crate}/{destination}", "fn structure_probe() {}\n")
    structure = case.fixture.regex_rule("structure", "D", "modules", "structure_probe")
    tip = case.start()
    case.fixture.judgment(structure, origin, tip)
    _, findings = write_decision(case, rule, tip, (
        FindingInput(origin, 1, "struct LanguageStats;", "restructure", "LanguageStats",
                     f"Move LanguageStats and its direct LangEntry payload to {stats} alongside its API."),
        FindingInput(origin, 2, "struct TestCounts;", "restructure", "TestCounts",
                     f"Move TestCounts and its merged impl to {counts} alongside its constructor."),
    ))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        blocked = style_plan.structure_blocked_files(ledger, tuple(ledger.cells()))
        assert origin not in blocked and {f"{crate}/{stats}", f"{crate}/{counts}"} <= blocked, blocked
    reply = select(case, "selected", decision=DecisionRun())
    assert reply["outcome"]["ticket"]["kind"] == "read", reply
    for finding, destination in zip(findings, (stats, counts), strict=True):
        assert_note(reply, f"edits {crate}/{destination}, waiting for structure")
        assert reply["after"]["findings"][finding.finding_id]["build_ticket"] == "", reply
    return [reply]


def drop_keeps_followed_finding_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "drop-keeps-followed-finding", members=("alpha", "beta"), source=DECLARATION)
    types = case.fixture.read_rule("types", "types", "alpha")
    case.selection = replace(case.selection, family_scopes={"names": AllCrates(), "types": AllCrates()})
    case.fixture.write(BETA_FILE, SOURCE)
    base = case.start()
    issue, (finding,) = write_decision(case, names, base, (FindingInput(KEEP, 2, "old: u32,"),),
                                       anchored=True, judge_clean=True)
    identity = finding.finding_id
    follow_tip = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION})
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        reading = ledger.follow_declarations((identity,), follow_tip, lambda _: True)
        (outcome,) = reading.outcomes
        assert isinstance(outcome, style_ledger.DeclarationMoved), outcome
        (moved,) = ledger.named_held((identity,))
        assert moved.path == OTHER and isinstance(moved.follow, style_ledger.FollowedDeclaration), moved
    tip = advance_tip(case, {OTHER: DECLARATION.replace("old: u32", "old: u16")})
    case.fixture.judgment(types, OTHER, tip)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [OTHER], [names],
                          proposal=str(issue), finding_ids=(identity,))
        ledger.record(names, OTHER, tip, finding.rule_blob, "clean", worker="newer",
                      input_scope=style_ledger.DeclaredInputScope.RULE)
        (queued,) = ledger.named_held((identity,))
        assert queued.build_ticket == style_ledger.BuildTicket("7"), queued
        definition = next(rule for rule in rules.load_rules(case.repo) if rule.rule_id == names)
        newer = ledger.judged_again_without(queued, definition)
        assert isinstance(newer, style_ledger.SupersedingJudgment), newer
        assert not style_proposals.judged_at_current_file(ledger, queued, tip), queued
    case.selection = replace(case.selection, board=case.board(OTHER))
    case.set_rule_link_origin()
    reply = select(case, "selected", decision=DecisionRun())
    assert_note(reply, f"{OTHER} busy")
    drops = [effect for effect in reply["effects"] if effect["kind"] == "ticket_drop"]
    assert len(drops) == 1 and drops[0]["ticket"] == "7", reply
    assert not any(effect["kind"] == "waive" for effect in reply["effects"]), reply
    row = reply["after"]["findings"][identity]
    assert (row["state"], row["build_ticket"], row["followed_at"]) == ("filed", "", follow_tip), reply
    before = reply["before"]["findings"][identity]
    judgment_time = reply["before"]["judgments"][newer.judgment_id]["recorded_at"]
    assert before["updated_at"] < judgment_time < row["updated_at"], reply
    return [reply]


def follow_after_queue_drop_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "follow-after-queue-drop", source=DECLARATION)
    base = case.start()
    issue, (finding,) = write_decision(case, rule, base, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
    identity = finding.finding_id
    tip = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION})
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [KEEP], [rule],
                          proposal=str(issue), finding_ids=(identity,))
        (outcome,) = ledger.declaration_reading((identity,), lambda _: True).outcomes
        assert isinstance(outcome, style_ledger.KeptForOpenBuild), outcome
    case.selection = replace(case.selection, board=case.board(KEEP, OTHER))
    case.second_board = case.selection.board
    case.set_rule_link_origin()
    reply = select(case, "sync_wait", decision=DecisionRun())
    assert reply["board_reads"] == 2, reply
    assert_effects(reply, "ticket_drop", "wait_for_sync", "follow_declarations", "refresh")
    assert not any(effect["kind"] in ("ticket_add", "ticket_assign") for effect in reply["effects"]), reply
    before, after = (reply[state]["findings"][identity] for state in ("before", "after"))
    assert (before["path"], before["build_ticket"]) == (KEEP, "7"), before
    assert (after["path"], after["line"], after["build_ticket"], after["followed_at"]) == (OTHER, 2, "", tip), after
    assert reply["after"]["decision_files"][str(issue)] != reply["before"]["decision_files"][str(issue)], reply
    return [reply]


def site_after_queue_drop_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "site-after-queue-drop", source=DECLARATION)
    values = case.fixture.read_rule("values", "values")
    scopes = {"names": AllCrates(), "values": PilotCrates(frozenset({ALPHA}))}
    case.selection = replace(case.selection, family_scopes=scopes, board=case.board())
    base = case.start()
    issue, (finding,) = write_decision(case, names, base, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
    identity = finding.finding_id
    tip = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION})
    for path in (KEEP, OTHER):
        case.fixture.judgment(values, path, tip)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [KEEP], [names],
                          proposal=str(issue), finding_ids=(identity,))
        cells = tuple(ledger.cells())
        assert {(cell.path, cell.state) for cell in cells if cell.rule == values} == {
            (KEEP, "current"), (OTHER, "current"),
        }, cells
        assert style_proposals.ranked_below_unit("names", ALPHA, case.selection.family_scopes)
        assert not style_proposals.ranked_work(ledger, cells, case.selection.family_scopes).waits("names")
        (outcome,) = ledger.declaration_reading((identity,), lambda _: True).outcomes
        assert isinstance(outcome, style_ledger.KeptForOpenBuild), outcome
    case.set_rule_link_origin()
    reply = select(case, "selected", decision=DecisionRun())
    assert reply["board_reads"] == 1, reply
    assert reply["effects"][0] == {"kind": "ticket_drop", "ticket": "7",
                                   "reason": f"{identity} {KEEP} changed since it was judged"}, reply
    assert effect_kinds(reply) == ["ticket_drop", *NEW_PROPOSAL], reply
    assert [(note["kind"], note["outcome"]["declaration"]["status"]) for note in reply["notes"]] == [
        ("follow", "kept_for_open_build"),
    ], reply
    before, after = (reply[state]["findings"][identity] for state in ("before", "after"))
    assert (before["path"], before["build_ticket"]) == (KEEP, "7"), before
    assert (after["path"], after["state"], after["build_ticket"]) == (KEEP, "filed", "8"), after
    return [reply]


def record_site_removal(case: Case, finding: style_ledger.HeldFinding, path: str, commit: str) -> None:
    with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
        _ = connection.execute(
            'INSERT INTO judgments (rule,rule_blob,input_scope,input_fingerprint,path,"commit",verdict,'
            "verdict_detail,ticket,worker,recorded_at) VALUES (?,?,'file','',?,?,'removed','','removal','fixture',?)",
            (finding.rule, finding.rule_blob, path, commit, STAMP),
        )


def queued_rank_after_follow_cases(root: Path, unit: str) -> list[dict[str, object]]:
    replies = []
    for name in ("queued-rank-sibling-checkpoint", "queued-rank-ancestor-checkpoint"):
        sibling = name == "queued-rank-sibling-checkpoint"
        case, names = decision_case(root, unit, name, source=DECLARATION)
        values = case.fixture.read_rule("values", "values")
        scopes = {"names": AllCrates(), "values": PilotCrates(frozenset({ALPHA}))}
        case.selection = replace(case.selection, family_scopes=scopes, board=case.board())
        base = case.start()
        field = FindingInput(KEEP, 2, "old: u32,")
        issue, (finding,) = write_decision(case, names, base, (field,), anchored=True)
        identity = finding.finding_id
        prefix = "// The declaration starts one line later.\n"
        _ = git(case.repo, "switch", "-q", "-c", "judging-checkpoint")
        case.fixture.write(KEEP, prefix + DECLARATION)
        checkpoint = case.fixture.commit("Record the judging checkpoint")
        _ = git(case.repo, "switch", "-q", BRANCH)
        if not sibling:
            _ = git(case.repo, "branch", "-f", "main", checkpoint)
        tip = advance_tip(case, {KEEP: prefix + DECLARATION, OTHER: SOURCE})
        assert git(case.repo, "merge-base", checkpoint, tip) == (base if sibling else checkpoint)
        assert git(case.repo, "show", f"{base}:{KEEP}").splitlines()[field.line - 1].strip() == field.text
        assert git(case.repo, "show", f"{checkpoint}:{KEEP}").splitlines()[field.line - 1].strip() != field.text
        with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
            _ = connection.execute("UPDATE tickets SET checkpoint=? WHERE id=?", (checkpoint, finding.ticket))
            _ = connection.execute("UPDATE held_findings SET anchor_commit='' WHERE finding_id=?", (identity,))
        for path in (KEEP, OTHER):
            case.fixture.judgment(values, path, tip)
        with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
            ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [KEEP], [names],
                              proposal=str(issue), finding_ids=(identity,))
            assert ledger.ticket_get(finding.ticket)["base"] == base
            (queued,) = ledger.named_held((identity,))
            assert ledger.finding_anchor(queued) == style_ledger.FindingAnchor(base, KEEP, field.line)
            assert style_proposals.judged_at_current_file(ledger, queued, tip)
            assert style_proposals.ranked_below_unit("names", ALPHA, scopes)
            assert not style_proposals.ranked_work(ledger, ledger.cells(), scopes).waits("names")
        case.set_rule_link_origin()
        run = DecisionRun()
        reply = select(case, "selected", decision=run)
        assert run.declarations[identity]["status"] == "finding_site", run.declarations
        before, after = (reply[state]["findings"][identity] for state in ("before", "after"))
        assert (before["path"], before["line"], before["followed_at"], before["build_ticket"]) == (KEEP, field.line, "", "7")
        assert (after["path"], after["line"], after["followed_at"]) == (KEEP, field.line + 1, tip)
        proof = reference_site(case, identity, tip)
        if sibling:
            assert proof == style_ledger.NeedsJudgment("judgment crossed ancestry or removal boundary"), proof
            assert after["build_ticket"] == "", after
            ticket = reply["outcome"]["ticket"]
            assert (ticket["kind"], ticket["family"], ticket["files"]) == ("read", "names", [KEEP, OTHER]), reply
            assert_effects(reply, "follow_declarations", "refresh", "ticket_drop")
            assert reply["effects"][2] == {"kind": "ticket_drop", "ticket": "7",
                                           "reason": f"{identity} {KEEP} changed since it was judged"}, reply
            assert {"kind": "finding_wait", "issue": str(issue), "path": KEEP, "count": 1,
                    "reason": "changed since it was judged"} in reply["notes"], reply
        else:
            assert isinstance(proof, style_ledger.UnchangedSite), proof
            assert after["build_ticket"] == "7", after
            assert reply["after"]["tickets"]["7"]["state"] == "assigned", reply
            assert effect_kinds(reply) == ["follow_declarations", "refresh", *RETAINED_PROPOSAL], reply
        replies.append(reply)
    return replies


def rank_notes_after_follow_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "rank-notes-use-followed-path", members=("alpha", "beta"), source=DECLARATION)
    values = case.fixture.read_rule("values", "values", "alpha")
    scopes = {"names": AllCrates(), "values": AllCrates()}
    case.selection = replace(case.selection, family_scopes=scopes, board=case.board(KEEP))
    case.fixture.write(BETA_FILE, SOURCE)
    base = case.start()
    _, (finding,) = write_decision(case, names, base, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
    tip = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION})
    case.fixture.judgment(values, KEEP, tip)
    for path in (KEEP, OTHER):
        case.fixture.judgment(names, path, tip)
    case.queue("7", KEEP, names)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        waits = style_proposals.ranked_work(ledger, ledger.cells(), scopes).waits("names")
        assert waits[OTHER].higher == "values" and KEEP not in waits, waits
    case.set_rule_link_origin()
    reply = select(case, "selected", decision=DecisionRun())
    assert reply["outcome"]["ticket"]["files"] == [BETA_FILE], reply
    assert reply["after"]["findings"][finding.finding_id]["path"] == OTHER, reply
    assert [note for note in reply["notes"] if note["kind"] == "rank_wait"] == [
        {"kind": "rank_wait", "path": OTHER, "higher_family": "values"},
    ], reply
    assert_effects(reply, "follow_declarations", "refresh", "ticket_drop")
    assert reply["effects"][2] == {"kind": "ticket_drop", "ticket": "7", "reason": "files busy"}, reply
    return [reply]


def coverage_after_follow_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "coverage-releases-old-path", source=DECLARATION)
    types = case.fixture.read_rule("types", "types")
    case.use("types", "names")
    case.selection = replace(case.selection, board=case.board(OTHER))
    base = case.start()
    _, (finding,) = write_decision(case, types, base, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
    tip = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION})
    for path in (KEEP, OTHER):
        case.fixture.judgment(types, path, tip)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        cells = tuple(ledger.cells())
        waits = style_proposals.ranked_work(ledger, cells, case.selection.family_scopes).waits("names")
        assert waits[KEEP].higher == "types" and OTHER not in waits, waits
        assert {(cell.path, cell.state) for cell in cells if cell.rule == names} == {
            (KEEP, "open"), (OTHER, "open"),
        }, cells
    case.set_rule_link_origin()
    reply = select(case, "selected", decision=DecisionRun())
    ticket = reply["outcome"]["ticket"]
    assert (ticket["kind"], ticket["family"], ticket["files"]) == ("read", "names", [KEEP]), reply
    assert reply["after"]["findings"][finding.finding_id]["path"] == OTHER, reply
    assert_effects(reply, "follow_declarations", "refresh", "advance_ticket_counter", "ticket_add", "ticket_assign")
    return [reply]


def candidates_after_follow_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "candidate-uses-free-destination", source=DECLARATION)
    case.selection = replace(case.selection, board=case.board(KEEP))
    base = case.start()
    _, (finding,) = write_decision(case, names, base, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
    tip = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION})
    case.set_rule_link_origin()
    reply = select(case, "selected", decision=DecisionRun())
    after = reply["after"]["findings"][finding.finding_id]
    assert (after["path"], after["line"], after["followed_at"]) == (OTHER, 2, tip), after
    assert effect_kinds(reply) == ["follow_declarations", "refresh", *NEW_PROPOSAL], reply
    assert [note["kind"] for note in reply["notes"]] == ["follow"], reply
    return [reply]


def stale_structure_after_follow_case(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "follow-holds-stale-structure-cell"), unit)
    keep = source_path(ALPHA, "keep")
    case.use("modules")
    case.selection = replace(case.selection, board=case.board(keep))
    structure = case.fixture.regex_rule("structure", "D", "modules", "struct Parent")
    case.fixture.write(keep, SOURCE)
    case.fixture.write(OTHER, DECLARATION)
    original = case.start()
    pin = git(case.repo, "rev-parse", f"{original}:{structure.removeprefix('local:')}")
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        old = ledger.hold(structure, OTHER, 2, "old: u32,", "type", "u32", "u64", pin, "outside")
        ledger.record(structure, OTHER, original, pin, "held", worker="fixture",
                      input_scope=style_ledger.DeclaredInputScope.RULE, reads=(keep,))
        cells = {cell.path: cell.state for cell in ledger.cells(structure)}
        assert cells.get(OTHER) == "current", cells

    moved = advance_tip(case, {keep: DECLARATION, OTHER: SOURCE})
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        declined = ledger.decline_findings((old.finding_id,), "The inputs changed.", style_ledger.WaiveByLedger())
        assert declined == {old.finding_id: style_ledger.InputChangedSinceJudged()}, declined
    _, (finding,) = write_decision(case, structure, moved, (FindingInput(keep, 2, "old: u32,"),), anchored=True)
    tip = advance_tip(case, {keep: "fn changed_input() {}\n", OTHER: DECLARATION})
    assert git(case.repo, "rev-parse", f"{original}:{OTHER}") == git(case.repo, "rev-parse", f"{tip}:{OTHER}")
    assert git(case.repo, "rev-parse", f"{original}:{keep}") != git(case.repo, "rev-parse", f"{tip}:{keep}")
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        held = ledger.newest_held_judgment(structure, OTHER)
        assert isinstance(held, style_ledger.NewestHeldJudgment), held
        assert (held.inputs.commit, held.inputs.reads) == (original, style_ledger.ReadFiles((keep,))), held
        cells = tuple(ledger.cells(structure))
        assert {cell.path: cell.state for cell in cells}.get(OTHER) == "stale", cells
        definitions = {rule.rule_id: rule for rule in rules.load_rules(case.repo)}
        eligible = style_plan.RefillContext(ledger).eligible_cells(cells, definitions)
        assert OTHER in style_plan.structure_blocked_files(ledger, eligible), eligible

    case.set_rule_link_origin()
    reply = select(case, "selected", decision=DecisionRun())
    before, after = (reply[state]["findings"][finding.finding_id] for state in ("before", "after"))
    assert (before["path"], after["path"], after["line"], after["followed_at"]) == (keep, OTHER, 2, tip), (before, after)
    assert reply["after"]["findings"][old.finding_id]["state"] == "waived", reply
    assert reply["after"]["judgments"] == reply["before"]["judgments"], reply
    assert reply["board_reads"] == 1, reply
    assert effect_kinds(reply) == ["follow_declarations", "refresh", *NEW_PROPOSAL], reply
    assert [note["kind"] for note in reply["notes"]] == ["follow"], reply
    reference = case.fixture.root / "reference"
    with style_ledger.Ledger(reference / "repo", reference / "state/repo/ledger.sqlite",
                             access=style_ledger.LedgerAccess.READ_ONLY) as ledger:
        eligible = style_plan.RefillContext(ledger).eligible_cells(cells, definitions)
        assert OTHER not in style_plan.structure_blocked_files(ledger, eligible), eligible
    return [reply]


def reference_site(case: Case, identity: str, tip: str) -> style_ledger.SiteEvidence:
    reference = case.fixture.root / "reference"
    with style_ledger.Ledger(reference / "repo", reference / "state/repo/ledger.sqlite",
                             access=style_ledger.LedgerAccess.READ_ONLY) as ledger:
        (stored,) = ledger.named_held((identity,))
        return ledger.finding_site(stored, tip)


def assert_changed_site_wait(reply: dict[str, object], issue: Path) -> None:
    assert {"kind": "finding_wait", "issue": str(issue), "path": OTHER, "count": 1,
            "reason": "changed since it was judged"} in reply["notes"], reply


def followed_site_removal_cases(root: Path, unit: str) -> list[dict[str, object]]:
    replies = []
    for name in ("destination-removal-in-tip", "destination-removal-outside-tip"):
        case, names = decision_case(root, unit, name, source=DECLARATION)
        values = case.fixture.read_rule("values", "values")
        scopes = {"names": AllCrates(), "values": PilotCrates(frozenset({ALPHA}))}
        case.selection = replace(case.selection, family_scopes=scopes)
        case.fixture.write(OTHER, SOURCE)
        base = case.start()
        issue, (finding,) = write_decision(case, names, base, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
        _ = git(case.repo, "switch", "-qc", "remove-destination", base)
        _ = git(case.repo, "rm", "-q", OTHER)
        removal = case.fixture.commit("Remove the destination")
        if name == "destination-removal-in-tip":
            _ = git(case.repo, "branch", "-f", "main", removal)
        record_site_removal(case, finding, OTHER, removal)
        tip = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION})
        for path in (KEEP, OTHER):
            case.fixture.judgment(values, path, tip)
        with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
            cells = tuple(ledger.cells())
            assert style_proposals.ranked_below_unit("names", ALPHA, scopes)
            assert not style_proposals.ranked_work(ledger, cells, scopes).waits("names")
            (outcome,) = ledger.declaration_reading((finding.finding_id,), lambda _: True).outcomes
            assert isinstance(outcome, style_ledger.DeclarationMoved) and outcome.path == OTHER, outcome
        case.set_rule_link_origin()
        reply = select(case, "selected", decision=DecisionRun())
        assert_effects(reply, "follow_declarations", "refresh")
        moved = reply["after"]["findings"][finding.finding_id]
        assert (moved["path"], moved["line"], moved["followed_at"]) == (OTHER, 2, tip), moved
        proof = reference_site(case, finding.finding_id, tip)
        if name == "destination-removal-in-tip":
            assert proof == style_ledger.NeedsJudgment("judgment crossed ancestry or removal boundary"), proof
            assert_changed_site_wait(reply, issue)
        else:
            assert isinstance(proof, style_ledger.UnchangedSite) and proof.path == OTHER, proof
            assert [note["kind"] for note in reply["notes"]] == ["follow"], reply
            assert effect_kinds(reply) == ["follow_declarations", "refresh", *NEW_PROPOSAL], reply
        replies.append(reply)
    return replies


SITE_CONTEXT = "docs/site-input.md"


@dataclass(frozen=True)
class StoredDecisionSite:
    case: Case
    issue: Path
    finding: style_ledger.HeldFinding
    original: str
    followed: str
    values: str

    def select_at(self, tip: str, *, refusal: str = "") -> dict[str, object]:
        for path in (KEEP, OTHER):
            self.case.fixture.judgment(self.values, path, tip)
        self.case.set_rule_link_origin()
        reply = select(self.case, "selected", decision=DecisionRun())
        proof = reference_site(self.case, self.finding.finding_id, tip)
        if refusal:
            assert proof == style_ledger.NeedsJudgment(refusal), proof
            assert_changed_site_wait(reply, self.issue)
        else:
            assert isinstance(proof, style_ledger.UnchangedSite) and proof.path == OTHER, proof
            assert not any(note["kind"] == "finding_wait" for note in reply["notes"]), reply
        row = reply["after"]["findings"][self.finding.finding_id]
        assert (row["state"], row["path"], row["followed_at"]) == ("filed", OTHER, self.followed), row
        assert_effects(reply, "refresh")
        return reply


def stored_decision_site(root: Path, unit: str, name: str) -> StoredDecisionSite:
    case, names = decision_case(root, unit, name, source=DECLARATION)
    values = case.fixture.read_rule("values", "values")
    scopes = {"names": AllCrates(), "values": PilotCrates(frozenset({ALPHA}))}
    case.selection = replace(case.selection, family_scopes=scopes)
    case.fixture.write(SITE_CONTEXT, "Inputs to the judgment.\n")
    original = case.start()
    issue, (finding,) = write_decision(case, names, original, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
    followed = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION})
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        (outcome,) = ledger.follow_declarations((finding.finding_id,), followed, lambda _: True).outcomes
        assert isinstance(outcome, style_ledger.DeclarationMoved) and outcome.path == OTHER, outcome
        (stored,) = ledger.named_held((finding.finding_id,))
    return StoredDecisionSite(case, issue, stored, original, followed, values)


def stored_site_divergent_history_cases(root: Path, unit: str) -> list[dict[str, object]]:
    refusal = "judgment crossed ancestry or removal boundary"
    missing_original = stored_decision_site(root, unit, "original-judgment-outside-follow")
    repo = missing_original.case.repo
    tree = git(repo, "rev-parse", f"{missing_original.original}^{{tree}}")
    unrelated = git(repo, "commit-tree", tree, "-m", "Keep an independent original judgment")
    with closing(sqlite3.connect(missing_original.case.fixture.database)) as connection, connection:
        _ = connection.execute("UPDATE held_findings SET anchor_commit=? WHERE finding_id=?",
                               (unrelated, missing_original.finding.finding_id))

    follow_outside = stored_decision_site(root, unit, "follow-outside-synced-tip")
    _ = git(follow_outside.case.repo, "branch", "-f", "main", follow_outside.original)
    sibling = advance_tip(follow_outside.case, {KEEP: SOURCE, OTHER: DECLARATION, SITE_CONTEXT: "Sibling tip.\n"})
    return [missing_original.select_at(missing_original.followed, refusal=refusal),
            follow_outside.select_at(sibling, refusal=refusal)]


def stored_site_removal_and_legacy_cases(root: Path, unit: str) -> list[dict[str, object]]:
    refusal = "judgment crossed ancestry or removal boundary"
    removed = stored_decision_site(root, unit, "removal-after-stored-follow")
    removal = advance_tip(removed.case, {}, (OTHER,))
    record_site_removal(removed.case, removed.finding, OTHER, removal)
    restored = advance_tip(removed.case, {OTHER: DECLARATION})

    legacy = stored_decision_site(root, unit, "legacy-follow-uses-judging-ticket")
    with closing(sqlite3.connect(legacy.case.fixture.database)) as connection, connection:
        _ = connection.execute("UPDATE held_findings SET anchor_commit='' WHERE finding_id=?",
                               (legacy.finding.finding_id,))
    return [removed.select_at(restored, refusal=refusal),
            legacy.select_at(legacy.followed)]


@dataclass(frozen=True)
class HoldingJudgment:
    commit: str
    path: str = OTHER
    scope: style_ledger.CellInputScope = style_ledger.CellInputScope.MANIFEST
    declared: style_ledger.DeclaredInputScope = style_ledger.DeclaredInputScope.RULE
    reads: tuple[str, ...] = ()
    pin: str = ""
    fingerprint: str = ""

    def record(self, site: StoredDecisionSite) -> None:
        repo = site.case.repo
        tip = style_ledger._tip(repo, self.commit, reader_source=style_config.ReaderSource.PYTHON)
        fingerprint = self.fingerprint or (
            style_ledger._read_fingerprint(tip, self.path, style_ledger.ReadFiles(self.reads)) if self.reads
            else style_ledger._fingerprint(repo, tip, self.scope, self.path)
        )
        with closing(sqlite3.connect(site.case.fixture.database)) as connection, connection:
            _ = connection.execute(
                'INSERT INTO judgments (rule,rule_blob,input_scope,input_fingerprint,path,"commit",verdict,'
                "verdict_detail,ticket,worker,recorded_at,declared_scope,read_files) "
                "VALUES (?,?,?,?,?,?,'held','',?,'fixture',?,?,?)",
                (site.finding.rule, self.pin or site.finding.rule_blob, self.scope, fingerprint, self.path,
                 self.commit, site.finding.ticket, STAMP, self.declared, json.dumps(self.reads or None)),
            )


def stored_site_context_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    refusal = "original context inputs changed or missing"
    replies = []
    for name in names:
        site = stored_decision_site(root, unit, name)
        case = site.case
        judgment = HoldingJudgment(site.followed)
        tip = site.followed
        expected = refusal
        match name:
            case "holder-pin-changed":
                compared = git(case.repo, "rev-parse", f"{tip}:{site.values.removeprefix('local:')}")
                judgment = replace(judgment, pin=compared)
            case "holder-outside-tip":
                tree = git(case.repo, "rev-parse", f"{tip}^{{tree}}")
                outside = git(case.repo, "commit-tree", tree, "-p", site.original, "-m", "Judge on a sibling branch")
                judgment = replace(judgment, commit=outside)
            case "holder-before-removal":
                judgment = replace(judgment, path=ALPHA)
                manifest = f"{ALPHA}/Cargo.toml"
                manifest_text = (case.repo / manifest).read_text()
                _ = advance_tip(case, {ALPHA: "An older file at the holding path.\n"}, (KEEP, OTHER, manifest))
                removal = advance_tip(case, {}, (ALPHA,))
                record_site_removal(case, site.finding, ALPHA, removal)
                tip = advance_tip(case, {KEEP: SOURCE, OTHER: DECLARATION, manifest: manifest_text})
            case "holder-fingerprint-invalid":
                judgment = replace(judgment, fingerprint="0" * 64)
            case "holder-after-follow":
                tip = advance_tip(case, {SITE_CONTEXT: "Change a file outside the manifest inputs.\n"})
                judgment = replace(judgment, commit=tip)
            case "manifest-inputs-changed":
                manifest = f"{ALPHA}/Cargo.toml"
                tip = advance_tip(case, {manifest: (case.repo / manifest).read_text() + "\n# New metadata.\n"})
            case "manifest-inputs-unchanged":
                tip = advance_tip(case, {SITE_CONTEXT: "Change a file outside the manifest inputs.\n"})
                expected = ""
            case "unchanged-explicit-input" | "missing-explicit-input":
                judgment = replace(judgment, reads=(SITE_CONTEXT,))
                if name == "missing-explicit-input":
                    tip = advance_tip(case, {}, (SITE_CONTEXT,))
                    expected = "source or input proof unreadable"
                else:
                    expected = ""
            case "holder-declares-file-scope":
                judgment = replace(judgment, declared=style_ledger.DeclaredInputScope.FILE)
                manifest = f"{ALPHA}/Cargo.toml"
                tip = advance_tip(case, {manifest: (case.repo / manifest).read_text() + "\n# New metadata.\n"})
                expected = ""
        judgment.record(site)
        replies.append(site.select_at(tip, refusal=expected))
    return replies


def stored_site_pin_cases(root: Path, unit: str) -> list[dict[str, object]]:
    without_pin = stored_decision_site(root, unit, "stored-site-uses-current-family")
    with closing(sqlite3.connect(without_pin.case.fixture.database)) as connection, connection:
        _ = connection.execute("DELETE FROM rule_texts WHERE blob=?", (without_pin.finding.rule_blob,))

    inactive = stored_decision_site(root, unit, "inactive-holder-with-active-noncovering-row")
    HoldingJudgment(inactive.followed).record(inactive)
    with closing(sqlite3.connect(inactive.case.fixture.database)) as connection, connection:
        _ = connection.execute("UPDATE judgments SET generation=-1 WHERE rule=? AND ticket=? AND path=?",
                               (inactive.finding.rule, inactive.finding.ticket, OTHER))
    HoldingJudgment(inactive.followed, path=KEEP, scope=style_ledger.CellInputScope.FILE).record(inactive)
    return [without_pin.select_at(without_pin.followed),
            inactive.select_at(inactive.followed, refusal="original context inputs changed or missing")]


def rank_after_queue_drop_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "rank-after-queue-drop")
    values = case.fixture.read_rule("values", "values")
    case.selection = replace(case.selection, family_scopes={"names": AllCrates(), "values": AllCrates()})
    tip = case.start()
    issue, (finding,) = write_decision(case, names, tip, (FindingInput(KEEP, 1, SOURCE.strip()),))
    case.fixture.judgment(names, KEEP, tip)
    identity = finding.finding_id
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [KEEP], [names],
                          proposal=str(issue), finding_ids=(identity,))
        cells = {(cell.rule, cell.path): cell.state for cell in ledger.cells()}
        assert cells[(values, KEEP)] == "open", cells
        assert cells[(names, KEEP)] == "current", cells
    reply = select(case, "sync_wait", decision=DecisionRun())
    assert_effects(reply, "ticket_drop", "wait_for_sync")
    assert reply["effects"][0] == {"kind": "ticket_drop", "ticket": "7", "reason": f"{KEEP} has open values work"}, reply
    rank_note = {"kind": "rank_wait", "path": KEEP, "higher_family": "values"}
    assert reply["board_reads"] == 2 and reply["notes"].count(rank_note) == 2, reply
    row = reply["after"]["findings"][identity]
    assert (row["state"], row["build_ticket"]) == ("filed", ""), row
    return [reply]


def spaced_test_attribute_case(root: Path, unit: str) -> list[dict[str, object]]:
    source = "pub struct Parent {\n    old: u32,\n}\n#[cfg (test)]\nmod tests {\n    const SAMPLE: u32 = 42;\n}\n"
    case = Case(fixture(root, "spaced-test-attribute"), unit)
    case.fixture.write(KEEP, source)
    types = case.fixture.read_rule("types", "types")
    values = case.fixture.read_rule("no-magic-values", "values")
    case.use("values")
    case.selection = replace(case.selection, family_scopes={"values": AllCrates(), "types": AllCrates()})
    tip = case.start()
    site = FindingInput(KEEP, 6, "const SAMPLE: u32 = 42;", "type", "42", "SAMPLE_VALUE")
    _, (finding,) = write_decision(case, values, tip, (site,))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        pin = git(case.repo, "rev-parse", f"{tip}:{types.removeprefix('local:')}")
        _ = ledger.hold(types, KEEP, 2, "old: u32,", "type", "u32", "u64", pin, "outside")
        waits = style_proposals.ranked_work(ledger, ledger.cells(), case.selection.family_scopes).waits("values")
        assert waits[KEEP].higher == "types", waits
        assert style_proposals.RankExemptions(ledger, tip).allows(finding, "values")
    reply = select(case, "selected", decision=DecisionRun())
    assert {"kind": "rank_wait", "path": KEEP, "higher_family": "types"} in reply["notes"], reply
    assert reply["after"]["findings"][finding.finding_id]["state"] == "filed", reply
    return [reply]


def decision_rank_order_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "decision-rank-order", members=("alpha", "beta"))
    _ = case.fixture.read_rule("values", "values", "alpha")
    case.use("names", "types")
    case.selection = replace(case.selection, family_scopes={**case.selection.family_scopes, "values": AllCrates()})
    case.fixture.write(BETA_FILE, SOURCE)
    tip = case.start()
    _, (finding,) = write_decision(case, names, tip, (FindingInput(KEEP, 1, SOURCE.strip()),))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ranked = style_proposals.ranked_work(ledger, ledger.cells(), case.selection.family_scopes)
        assert ranked.waits("names")[KEEP].higher == "values"
        assert KEEP not in ranked.waits("types")
    reply = select(case, "selected", decision=DecisionRun())
    assert not any(note["kind"] == "rank_wait" for note in reply["notes"]), reply
    assert reply["outcome"]["ticket"]["files"] == [BETA_FILE], reply
    assert reply["after"]["findings"][finding.finding_id]["state"] == "filed", reply
    return [reply]


def rank_before_unqueued_follow_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, names = decision_case(root, unit, "rank-before-unqueued-follow", members=("alpha", "beta"), source=DECLARATION)
    values = case.fixture.read_rule("values", "values", "alpha")
    case.selection = replace(case.selection, family_scopes={"names": AllCrates(), "values": AllCrates()})
    case.fixture.write(BETA_FILE, SOURCE)
    base = case.start()
    _, (finding,) = write_decision(case, names, base, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True)
    tip = advance_tip(case, {DESTINATION: DECLARATION}, (KEEP,))
    case.fixture.judgment(names, DESTINATION, tip)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        assert not ledger.queued_tickets(unit)
        cells = tuple(ledger.cells())
        states = {(cell.rule, cell.path): cell.state for cell in cells}
        assert (states[(values, DESTINATION)], states[(names, DESTINATION)]) == ("open", "current"), states
        waits = style_proposals.ranked_work(ledger, cells, case.selection.family_scopes).waits("names")
        assert waits[DESTINATION].higher == "values" and KEEP not in waits, waits
    case.set_rule_link_origin()
    reply = select(case, "selected", decision=DecisionRun())
    assert_effects(reply, "follow_declarations", "refresh")
    assert reply["board_reads"] == 1, reply
    assert not any(note["kind"] == "rank_wait" for note in reply["notes"]), reply
    assert reply["outcome"]["ticket"]["files"] == [BETA_FILE], reply
    assert reply["after"]["findings"][finding.finding_id]["path"] == DESTINATION, reply
    return [reply]


def decision_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    replies = []
    for name in names:
        case, rule = decision_case(root, unit, name, source=DECLARATION)
        case.fixture.write(OTHER, SOURCE)
        structure = case.fixture.regex_rule("structure", "D", "modules", "sample") if name == "build-turn" else ""
        tip = case.start()
        if name == "legacy-proposal":
            case.queue("7", KEEP, rule)
            with closing(sqlite3.connect(case.fixture.database)) as connection, connection:
                _ = connection.execute("UPDATE tickets SET kind='proposal' WHERE id='7'")
        else:
            moved_issue, _ = write_decision(case, rule, tip, (FindingInput(KEEP, 2, "old: u32,"),), anchored=True, name="moved")
            if name == "approved-decision":
                assert approved_store_paths(case, root / "production.md") == [moved_issue]
            moved_to = OTHER if name == "queued-read-waits" else DESTINATION
            _ = advance_tip(case, {KEEP: SOURCE, moved_to: DECLARATION})
            if name == "queued-proposal":
                issue, (finding,) = write_decision(case, rule, tip, (FindingInput(OTHER, 1, SOURCE.strip()),), name="queued")
                with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
                    ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [OTHER], [rule],
                                      proposal=str(issue), finding_ids=(finding.finding_id,))
            elif name == "queued-read-waits":
                case.queue("7", OTHER, rule)
            elif name == "build-turn":
                with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
                    ledger.ticket_add("7", unit, "structure", "modules", ALPHA, [OTHER], [structure],
                                      cells=((structure, OTHER),))
                    ledger.ticket_assign("7", BRANCH)
                    ledger.ticket_drop("7")
            case.set_rule_link_origin()
        # The build turn finds the moved declaration's file under open structure work, so the refill waits.
        reply = select(case, "structure_wait" if name == "build-turn" else "selected", decision=DecisionRun())
        if name == "legacy-proposal":
            assert {"kind": "made_before_decisions", "ticket": "7"} in reply["notes"]
            assert reply["after"]["tickets"]["7"]["state"] == "queued"
        else:
            assert_effects(reply, "follow_declarations", "refresh")
            if name == "queued-read-waits":
                assert reply["effects"][2] == {"kind": "ticket_drop", "ticket": "7", "reason": "approved findings await build"}
        replies.append(reply)
    return replies


def padded(lines: int) -> str:
    """Return SOURCE grown to the given line count, so batch line limits apply."""
    return SOURCE + "// padding\n" * (lines - 1)


def decision_batch_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    replies = []
    for name in names:
        case, rule = decision_case(root, unit, name)
        restructure = name == "structure-file-cap"
        files = {
            "structure-file-cap": {source_path(ALPHA, f"part{index}"): SOURCE for index in range(7)},
            "read-line-cap": {source_path(ALPHA, f"part{index}"): padded(2000) for index in range(3)},
            "oversized-first-file": {source_path(ALPHA, "big"): padded(6000), source_path(ALPHA, "small"): SOURCE},
        }[name]
        for path, source in files.items():
            case.fixture.write(path, source)
        tip = case.start()
        kind: style_ledger.FindingKind = "restructure" if restructure else "type"
        _, findings = write_decision(case, rule, tip, tuple(
            FindingInput(path, 1, SOURCE.strip(), kind) for path in files))
        reply = select(case, "selected", decision=DecisionRun())
        ticket = reply["outcome"]["ticket"]
        expected = {"structure-file-cap": sorted(files)[:6], "read-line-cap": sorted(files)[:2],
                    "oversized-first-file": [source_path(ALPHA, "big")]}[name]
        assert (ticket["kind"], ticket["files"]) == ("proposal", expected), ticket
        assert len(ticket["finding_ids"]) == len(expected) < len(findings), ticket
        assert effect_kinds(reply) == list(NEW_PROPOSAL), reply
        replies.append(reply)
    return replies


def fills_one_rule_across_decisions(root: Path, unit: str) -> list[dict[str, object]]:
    case = Case(fixture(root, "same-rule-batch-with-exclusions"), unit)
    rule = case.fixture.read_rule()
    _ = case.fixture.regex_rule("types", "B", "types", "Ranked")
    case.selection = replace(case.selection, family_scopes={"names": AllCrates(), "types": AllCrates()})
    sources = {
        "first": "First", "ready": "Ready", "judged": "Judged", "unsynced": "Unsynced",
        "ranked": "Ranked", "busy": "Busy", "gone": "Gone",
    }
    paths = {name: source_path(ALPHA, name) for name in sources}
    for name, declaration in sources.items():
        case.fixture.write(paths[name], DECLARATION.replace("Parent", declaration))
    tip = case.start()
    findings = {}
    issues = {}
    for name in sources:
        issue, (finding,) = write_decision(case, rule, tip, (FindingInput(paths[name], 2, "old: u32,"),),
                                           name="00-first" if name == "first" else name)
        findings[name] = finding.finding_id
        issues[name] = issue
    judged = paths["judged"]
    synced = advance_tip(case, {judged: "// The declaration was read again.\n" + DECLARATION.replace("Parent", "Judged")},
                         (paths["gone"],))
    case.fixture.judgment(rule, judged, synced)
    case.fixture.write(paths["unsynced"], DECLARATION.replace("Parent", "ChangedInUnit"))
    _ = case.fixture.commit("Change a decision file in the unit only")
    case.selection = replace(case.selection, board=case.board(paths["busy"]))
    case.set_rule_link_origin()

    reply = select(case, "selected", decision=DecisionRun())
    ticket = reply["outcome"]["ticket"]
    kept = ("first", "ready", "judged")
    assert (ticket["kind"], ticket["proposal"], ticket["files"], ticket["finding_ids"]) == (
        "proposal", str(issues["first"]), sorted(paths[name] for name in kept),
        sorted(findings[name] for name in kept),
    ), reply
    assert_effects(reply, "waive", "close")
    assert_note(reply, f"{paths['busy']} busy")
    assert_note(reply, "not in the synced tip")
    assert {"kind": "rank_wait", "path": paths["ranked"], "higher_family": "types"} in reply["notes"], reply
    for name in ("busy", "ranked", "unsynced"):
        row = reply["after"]["findings"][findings[name]]
        assert (row["state"], row["build_ticket"]) == ("filed", ""), reply
    assert reply["after"]["findings"][findings["gone"]]["state"] == "waived", reply
    assert effect_kinds(reply).count("ticket_assign") == 1, reply
    assert effect_kinds(reply).count("start") == len(kept), reply
    return [reply]


def secondary_rule_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, primary = decision_case(root, unit, "secondary-rule-on-primary-file")
    case.fixture.write(OTHER, SOURCE)
    secondary = case.fixture.read_rule("names_two")
    tip = case.start()
    first, (kept,) = write_decision(case, primary, tip, (FindingInput(KEEP, 1, SOURCE.strip()),))
    second, secondary_findings = write_decision(
        case, secondary, tip, (FindingInput(KEEP, 1, SOURCE.strip()), FindingInput(OTHER, 1, SOURCE.strip())),
        name="second")
    (shared,) = (finding for finding in secondary_findings if finding.path == KEEP)
    (outside,) = (finding for finding in secondary_findings if finding.path == OTHER)
    reply = select(case, "selected", decision=DecisionRun())
    ticket = reply["outcome"]["ticket"]
    assert (ticket["files"], ticket["proposal"], ticket["proposals"]) == ([KEEP], str(first), [str(first), str(second)]), ticket
    assert ticket["finding_ids"] == sorted((kept.finding_id, shared.finding_id)), ticket
    assert reply["after"]["findings"][outside.finding_id]["build_ticket"] == "", reply
    assert effect_kinds(reply) == [*NEW_PROPOSAL[:3], "start", "start", "clear_sync_wait"], reply
    return [reply]


def queued_proposal_extras_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "queued-proposal-drops-extras")
    case.fixture.write(OTHER, SOURCE)
    tip = case.start()
    issue, (finding,) = write_decision(case, rule, tip, (FindingInput(OTHER, 1, SOURCE.strip()),))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [OTHER], [rule],
                          proposal=str(issue), finding_ids=(finding.finding_id,))
    case.queue("8", KEEP, rule)
    reply = select(case, "selected", decision=DecisionRun())
    selected = reply["outcome"]["ticket"]["id"]
    dropped = "8" if selected == "7" else "7"
    assert {"kind": "ticket_drop", "ticket": dropped, "reason": "files busy"} in reply["effects"], reply
    assert reply["after"]["tickets"][dropped]["state"] == "dropped", reply
    return [reply]


def build_turn_cases(root: Path, unit: str, names: tuple[str, ...]) -> list[dict[str, object]]:
    replies = []
    third = source_path(ALPHA, "third")
    for name in names:
        case, rule = decision_case(root, unit, name)
        queued_structure = name == "build-turn-queued-structure"
        if queued_structure:
            case.use("names", "modules")
        case.fixture.write(OTHER, SOURCE)
        case.fixture.write(third, SOURCE)
        structure = case.fixture.regex_rule("structure", "D", "modules", "sample")
        tip = case.start()
        for path in (KEEP, third) if queued_structure else (KEEP, OTHER, third):
            case.fixture.judgment(structure, path, tip)
        _ = write_decision(case, rule, tip, (FindingInput(KEEP, 1, SOURCE.strip()),))
        with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
            ledger.ticket_add("7", unit, "structure", "modules", ALPHA, [KEEP], [structure], cells=((structure, KEEP),))
            ledger.ticket_assign("7", BRANCH)
            ledger.ticket_drop("7")
            assert ledger.last_issued_ticket_kind(unit) == "structure"
            if queued_structure:
                ledger.ticket_add("9", unit, "structure", "modules", ALPHA, [OTHER], [structure],
                                  cells=((structure, OTHER),))
        # The board holds the decision's file, so the decision waits and the turn reaches the other work.
        case.selection = replace(case.selection, board=case.board(KEEP))
        if queued_structure:
            reply = select(case, "selected", decision=DecisionRun())
            ticket = reply["outcome"]["ticket"]
            assert (ticket["id"], ticket["kind"], ticket["origin"]) == ("9", "structure", "retained"), ticket
        else:
            case.fixture.judgment(rule, OTHER, tip)
            case.queue("8", OTHER, rule)
            _ = case.main_change(OTHER)
            reply = select(case, "selected", decision=DecisionRun())
            ticket = reply["outcome"]["ticket"]
            # A coverage turn returns the queued read's sync wait; the build turn saves it and reads the free file.
            assert (ticket["kind"], ticket["files"], ticket["origin"]) == ("read", [third], "new"), ticket
            assert reply["after"]["tickets"]["8"]["state"] == "queued", reply
        replies.append(reply)
    return replies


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
            file_store_finding(case, issue, rule, tip)
            cases.append(store_decision(case, folder))
        else:
            assert approved == [], approved
            cases.append(select(case, "selected"))
    return cases


def linked_decision_archive_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "linked-decision-archive")
    case.fixture.write(OTHER, SOURCE)
    tip = case.start()
    folder = case.fixture.proposals / "archive" / "previous"
    folder.mkdir(parents=True)
    owner = production_owner(unit)
    issue = write_approved_store_issue(case, folder, rule, tip, f"production_id: {owner.id}")
    file_store_finding(case, issue, rule, tip)
    assert approved_store_paths(case, root / "production.md") == [issue]

    target = case.fixture.root / "archived-decisions"
    folder.rename(target)
    folder.symlink_to(target, target_is_directory=True)
    extra = target / "unfiled.md"
    _ = shutil.copyfile(issue, extra)
    visible = case.fixture.proposals / "z-description.md"
    _ = visible.write_bytes(b"# Unapproved proposal\r\n")
    link = case.fixture.proposals / "a-description.md"
    link.symlink_to(visible.name)
    scanned = set(record_store.stored_paths((case.fixture.proposals,), strict=True))
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        assert scanned == {link, visible}
        assert scanned.union(ledger.proposal_paths()) == {issue, link, visible}
    assert approved_store_paths(case, root / "production.md") == []
    expected = select(case, "selected", decision=DecisionRun())
    assert expected["outcome"]["ticket"]["kind"] == "read"
    expected["decisions_read"] = decision_reads(
        (path, case.fixture.proposals, root / "production.md") for path in (link, visible)
    )
    return [expected]


def decision_reads(reads: Iterable[tuple[Path, Path | None, Path | None]], *,
                   source: Literal["scan", "direct"] = "scan") -> list[dict[str, str | None]]:
    return [{"path": str(path), "sha256": sha256(path.read_bytes()).hexdigest(),
             "store": str(store) if store is not None else None,
             "production": str(production) if production is not None else None, "source": source}
            for path, store, production in sorted(reads, key=lambda read: str(read[0]))]


def relative_decision_store_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "relative-decision-store")
    tip = case.start()
    checkout = case.fixture.root / "production-checkout"
    doc = checkout / "docs" / "demo-production.md"
    doc.parent.mkdir(parents=True)
    _ = git(checkout, "init", "-q", "--initial-branch=main")
    _ = doc.write_text("# Demo production\n- **Proposals:** saved-decisions\n", encoding="utf-8")
    owner = production_owner(unit)
    folder = checkout / "saved-decisions"
    register_proposal_folder(case, owner.id, folder)
    issue = write_approved_store_issue(case, folder, rule, tip, f"production_id: {owner.id}")
    file_store_finding(case, issue, rule, tip)
    expected = store_decision(case, folder)
    (case.fixture.root / "showrunners" / "review-folders" / owner.id / "proposal.json").unlink()

    wrong_folder = case.fixture.root / "saved-decisions"
    wrong_folder.mkdir()
    _ = write_approved_store_issue(case, wrong_folder, rule, tip, f"production_id: {owner.id}")
    _ = staff.set_doc(owner.id, staff.LiveDoc(remote.local_machine(), doc), expected=owner.doc)
    assert record_store.issues_folder(doc) == folder
    assert approved_store_paths(case, doc) == [issue]
    with patch.dict(os.environ, {"GIT_WORK_TREE": str(case.repo)}):
        assert record_store.issues_folder(doc) == folder
    assert Path(expected["outcome"]["ticket"]["proposal"]) == issue
    expected["decisions_read"] = decision_reads(((issue, folder, doc),))
    return [expected]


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
    file_store_finding(case, issue, rule, tip)
    return case, issue


def file_store_finding(case: Case, issue: Path, rule: str, tip: str) -> None:
    pin = git(case.repo, "rev-parse", f"{tip}:{rule.removeprefix('local:')}")
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        finding = ledger.hold(rule, KEEP, 1, SOURCE.strip(), "type", "u32", "u64", pin, "outside")
        ledger.file_held(finding.finding_id, issue)


def legacy_decision_store_cases(root: Path, unit: str) -> list[dict[str, object]]:
    former, moved = moved_proposer(root, unit)
    doc = root / "production.md"
    case, issue = legacy_decision_fixture(root, unit, "legacy-decision-for-moved-unit", former, moved)
    current = case.fixture.proposals / "description.md"
    _ = current.write_bytes(b"# Current store\r\n")
    archive = issue.parent / "archive" / "previous"
    archive.mkdir(parents=True)
    archived = archive / "description.md"
    _ = archived.write_bytes(b"# Former store\r\n")
    assert approved_store_paths(case, doc) == [issue]
    selected, _ = legacy_decision_fixture(
        root, unit, "legacy-decision-for-foreign-proposer", production_owner(unit).id, former)
    assert approved_store_paths(selected, doc) == []
    expected = store_decision(case, issue.parent)
    expected["decisions_read"] = decision_reads((
        (current, case.fixture.proposals, doc),
        (issue, issue.parent, root / "former-production.md"),
        (archived, issue.parent, root / "former-production.md"),
    ))
    return [expected, select(selected, "selected")]


def former_decision_store_without_document_case(root: Path, unit: str) -> list[dict[str, object]]:
    former = fixture_member("showrunner", name="former-style")
    assert record_store.local_document(former) is None
    moved = fixture_unit_location(former, "moved-names", root / "moved-checkout")
    _ = staff.move(moved.id, staff.ReportsTo(production_owner(unit).id))
    case, issue = legacy_decision_fixture(root, unit, "former-store-without-document", former.id, moved.id)
    assert approved_store_paths(case, root / "production.md") == [issue]
    expected = store_decision(case, issue.parent)
    expected["decisions_read"] = decision_reads(((issue, issue.parent, None),))
    return [expected]


def queued_decision_outside_stores_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "queued-decision-outside-stores", source=DECLARATION)
    tip = case.start()
    # Keep the path outside the case so both selectors read the same file.
    folder = root / "unregistered-decisions"
    folder.mkdir()
    issue, (finding,) = write_decision(case, rule, tip, (FindingInput(KEEP, 2, "old: u32,"),),
                                       anchored=True, judge_clean=True, former=(folder,))
    case.set_rule_link_origin()
    assert approved_store_paths(case, root / "production.md") == []
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [KEEP], [rule],
                          proposal=str(issue), finding_ids=(finding.finding_id,))
    expected = select(case, "selected", decision=DecisionRun())
    ticket = expected["outcome"]["ticket"]
    assert (ticket["id"], ticket["kind"], ticket["proposal"]) == ("7", "proposal", str(issue)), ticket
    expected["decisions_read"] = decision_reads(((issue, None, None),), source="direct")
    return [expected]


def queued_decision_named_dot_md_case(root: Path, unit: str) -> list[dict[str, object]]:
    case, rule = decision_case(root, unit, "queued-decision-named-dot-md", source=DECLARATION)
    other_source = DECLARATION.replace("Parent", "Other")
    case.fixture.write(OTHER, other_source)
    tip = case.start()
    sites = (FindingInput(KEEP, 2, "old: u32,"), FindingInput(OTHER, 2, "old: u32,"))
    issue, findings = write_decision(case, rule, tip, sites, name="", anchored=True, judge_clean=True)
    finding_ids = {finding.path: finding.finding_id for finding in findings}
    case.set_rule_link_origin()
    doc = root / "production.md"
    assert approved_store_paths(case, doc) == [issue]
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [KEEP], [rule],
                          proposal=str(issue), finding_ids=(finding_ids[KEEP],))
    case.selection = replace(case.selection, board=case.board(KEEP))
    expected = select(case, "selected", decision=DecisionRun())
    ticket = expected["outcome"]["ticket"]
    assert (ticket["kind"], ticket["proposal"], ticket["finding_ids"]) == (
        "proposal", str(issue), [finding_ids[OTHER]],
    ), ticket
    expected["decisions_read"] = decision_reads(((issue, case.fixture.proposals, doc),))
    return [expected]


def store_decision(case: Case, folder: Path, staff_source: str | dict[str, str] = "local") -> dict[str, object]:
    """Build the store's approved decision; the staff source only changes where native next reads staff."""
    reply = select(case, "selected", decision=DecisionRun((folder,)))
    assert reply["outcome"]["ticket"]["kind"] == "proposal", reply
    reply["staff_source"] = staff_source
    return reply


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
        return [store_decision(case, issue.parent, "case_file")]


def remote_staff_cases(root: Path, unit: str) -> list[dict[str, object]]:
    former, moved = moved_proposer(root, unit)
    cases = []
    approved: list[tuple[Case, Path, str | dict[str, str]]] = []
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
            _ = staff_config.write_text("# range: 0.001..\nremote_seconds=20\n", encoding="utf-8")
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
                           '[ -f "$snapshot" ] || exit 255\n'
                           'case " $* " in *" --gzip "*) gzip -n -c "$snapshot" | base64 | tr -d "\\n"; exit ;; esac\n'
                           'exec cat "$snapshot"\n', encoding="utf-8")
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
                approved.append((case, issue.parent, staff_source))
    # The local staff file holds the rows the remote snapshot sends, so Python builds each decision locally.
    cases.extend(store_decision(case, folder, staff_source) for case, folder, staff_source in approved)
    return cases


def missing_remote_staff_config(case: Case, path: Path) -> dict[str, object]:
    assert not path.exists()
    result = subprocess.run([sys.executable, "-m", "scripts.production.staff", "show", "--snapshot", "--json"],
                            capture_output=True, text=True, check=False)
    assert result.returncode == 1 and not result.stdout, result
    detail = result.stderr.splitlines()[-1]
    assert detail.startswith("scripts.lib.conf.Unusable: ") and "remote_seconds" in detail, detail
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


# A file longer than one read window, with a top-level test module at its end.
LONG_SOURCE = "".join(f"fn item_{index}() {{}}\n" for index in range(640)) + "#[cfg(test)]\nmod tests {\n    fn check() {}\n}\n"
TEST_DECLARATION = "#[cfg(test)]\nmod tests {\n    pub struct Parent {\n        old: u32,\n    }\n}\n"


class PhaseWindow(TypedDict):
    start: int
    end: int


class PhaseFindingValue(TypedDict):
    finding_id: str


class PhaseCell(TypedDict):
    rule: str
    path: str


class PhaseWidened(TypedDict):
    path: str


class PhaseValue(TypedDict):
    """The phase inputs of a selected ticket, as PhaseInputs records them."""

    crate_targets: str
    read_windows: dict[str, list[PhaseWindow]]
    held_findings: list[PhaseFindingValue]
    waived_findings: list[PhaseFindingValue]
    proposal_cells: list[PhaseCell]
    review_scope: str
    finding_needs: dict[str, list[str]]
    widened: list[PhaseWidened]


def phase_phase(reply: dict[str, object]) -> PhaseValue:
    outcome = cast(dict[str, object], reply["outcome"])
    ticket = cast(dict[str, object], outcome["ticket"])
    return cast(PhaseValue, ticket["phase"])


def phase_read_cases(root: Path, unit: str) -> list[dict[str, object]]:
    """A read ticket on a long file with a test module, a binary-only crate and a workspace root."""
    cases: list[dict[str, object]] = []
    long = Case(fixture(root, "phase-long-file"), unit)
    _ = long.fixture.read_rule()
    long.fixture.write(KEEP, LONG_SOURCE)
    _ = long.start()
    reply = select(long, "selected")
    assert len(phase_phase(reply)["read_windows"][KEEP]) > 1, reply
    cases.append(reply)
    binary = Case(fixture(root, "phase-binary-only"), unit)
    _ = binary.fixture.read_rule()
    binary.fixture.write(source_path(ALPHA, "main"), SOURCE)
    _ = binary.start()
    reply = select(binary, "selected")
    assert phase_phase(reply)["crate_targets"] == "binary-only", reply
    cases.append(reply)
    workspace = Case(fixture(root, "phase-workspace-root"), unit)
    _ = workspace.fixture.read_rule()
    workspace.fixture.write("Cargo.toml", '[workspace]\nmembers = ["."]\n')
    workspace.fixture.write("src/lib.rs", SOURCE)
    _ = workspace.start()
    reply = select(workspace, "selected")
    assert phase_phase(reply)["crate_targets"] == "no-package", reply
    cases.append(reply)
    return cases


def phase_structure_case(root: Path, unit: str) -> list[dict[str, object]]:
    """A structure ticket with a held finding, a waived finding and a manifest rule."""
    case = Case(fixture(root, "phase-structure-held-waived"), unit)
    case.use("modules")
    rule = case.fixture.regex_rule("structure", "D", "modules", "sample")
    manifest = case.fixture.rule("manifest", "tier: D\nfamily: modules\ninput_scope: manifest")
    case.fixture.write(KEEP, "// sample\n" + SOURCE)
    case.fixture.write(OTHER, SOURCE)
    tip = case.start()
    manifest_path = f"{ALPHA}/Cargo.toml"
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "structure", "modules", ALPHA, [KEEP], [rule, manifest],
                          cells=((rule, KEEP), (manifest, ALPHA)))
        pins = {item.rule_id: item.blob for item in rules.load_rules(case.repo)}
        held = ledger.hold(rule, KEEP, 1, "// sample", "restructure", "// sample", "// moved", pins[rule], "7")
        waived = ledger.hold(manifest, manifest_path, 1, "[package]", "restructure", "[package]", "[package]\n",
                             pins[manifest], "7")
        ledger.waive_held(waived.finding_id, style_ledger.WaiveByPerson("fixture"))
        outside = ledger.hold(rule, OTHER, 1, "fn sample() {}", "restructure", "fn", "pub fn", pins[rule], "7")
        ledger.waive_held(outside.finding_id, style_ledger.WaiveByPerson("fixture"))
    del tip
    reply = select(case, "selected")
    phase = phase_phase(reply)
    assert [item["finding_id"] for item in phase["held_findings"]] == [held.finding_id], reply
    assert [item["finding_id"] for item in phase["waived_findings"]] == [waived.finding_id], reply
    return [reply]


def queued_phase_proposal(case: Case, unit: str, files: list[str], ticket_rules: list[str],
                          sites: tuple[FindingInput, ...]) -> tuple[str, ...]:
    """Queue proposal ticket 7 for the findings of an approved decision, and return their ids."""
    rule = ticket_rules[0]
    tip = case.start()
    issue, findings = write_decision(case, rule, tip, sites, anchored=True, judge_clean=True)
    case.set_rule_link_origin()
    identities = tuple(finding.finding_id for finding in findings)
    with style_ledger.Ledger(case.repo, case.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, files, ticket_rules,
                          proposal=str(issue), finding_ids=identities)
    return identities


def phase_proposal_cases(root: Path, unit: str) -> list[dict[str, object]]:
    """Proposal tickets: cells with a yielded file and a tier B rule without a site, a test-only review, a blocked
    need and a widened path."""
    cases: list[dict[str, object]] = []
    keep = source_path(ALPHA, "keep")

    cells = Case(fixture(root, "phase-proposal-cells"), unit)
    rule = cells.fixture.read_rule()
    listed = cells.fixture.regex_rule("listed", "B", "names", "old")
    third = source_path(ALPHA, "third")
    cells.fixture.write(KEEP, "mod keep;\nmod other;\nmod third;\n")
    cells.fixture.write(keep, DECLARATION)
    cells.fixture.write(OTHER, "pub struct Other {\n    value: u32,\n}\n")
    cells.fixture.write(third, "pub struct Third {\n    count: u32,\n}\n")
    tip = cells.start()
    issue, read = write_decision(cells, rule, tip, (FindingInput(keep, 2, "old: u32,"),
                                                    FindingInput(OTHER, 2, "value: u32,"),
                                                    FindingInput(third, 2, "count: u32,")), anchored=True)
    second, held = write_decision(cells, listed, tip, (FindingInput(keep, 2, "old: u32,"),), name="listed",
                                  anchored=True)
    cells.set_rule_link_origin()
    with style_ledger.Ledger(cells.repo, cells.fixture.database) as ledger:
        ledger.ticket_add("7", unit, "proposal", "names", ALPHA, [keep, OTHER, third], [rule, listed],
                          proposal=str(issue), proposals=(second,),
                          finding_ids=tuple(finding.finding_id for finding in (*read, *held)))
    with closing(sqlite3.connect(cells.fixture.database)) as connection, connection:
        _ = connection.execute("INSERT INTO ticket_yields VALUES ('7', ?, ?)", (third, STAMP))
    reply = select(cells, "selected", decision=DecisionRun())
    assert {(cell["rule"], cell["path"]) for cell in phase_phase(reply)["proposal_cells"]} == {
        (rule, keep), (rule, OTHER), (listed, keep)}, reply
    cases.append(reply)

    test_only = Case(fixture(root, "phase-test-only"), unit)
    rule = test_only.fixture.read_rule()
    test_only.fixture.write(KEEP, "mod keep;\n")
    test_only.fixture.write(keep, TEST_DECLARATION)
    _ = queued_phase_proposal(test_only, unit, [keep], [rule], (FindingInput(keep, 4, "old: u32,"),))
    reply = select(test_only, "selected", decision=DecisionRun())
    assert phase_phase(reply)["review_scope"] == "test-only", reply
    cases.append(reply)

    blocked = Case(fixture(root, "phase-blocked-need"), unit)
    rule = blocked.fixture.read_rule()
    blocked.fixture.write(KEEP, "mod keep;\nmod other;\n")
    blocked.fixture.write(keep, DECLARATION)
    blocked.fixture.write(OTHER, SOURCE)
    (identity,) = queued_phase_proposal(blocked, unit, [keep], [rule], (FindingInput(keep, 2, "old: u32,"),))
    with closing(sqlite3.connect(blocked.fixture.database)) as connection, connection:
        _ = connection.execute("INSERT INTO blocked_finding_needs VALUES (?, ?)", (identity, OTHER))
    reply = select(blocked, "selected", decision=DecisionRun())
    assert phase_phase(reply)["finding_needs"] == {identity: [OTHER]}, reply
    cases.append(reply)

    widened = Case(fixture(root, "phase-widened"), unit)
    rule = widened.fixture.read_rule()
    widened.fixture.write(KEEP, "mod keep;\nmod other;\n")
    widened.fixture.write(keep, DECLARATION)
    widened.fixture.write(OTHER, SOURCE)
    _ = queued_phase_proposal(widened, unit, [keep], [rule], (FindingInput(keep, 2, "old: u32,"),))
    with style_ledger.Ledger(widened.repo, widened.fixture.database) as ledger:
        _ = ledger.ticket_widen("7", (OTHER,), "the caller moves too", "fixture", frozenset)
    reply = select(widened, "selected", decision=DecisionRun())
    phase = phase_phase(reply)
    assert [item["path"] for item in phase["widened"]] == [OTHER] and phase["review_scope"] == "production", reply
    cases.append(reply)
    return cases


SPLIT_ORACLE_GROUPS = {
    "resume-capacity": partial(resume_cases, names=("at-limit",)),
    "resume-pending-sync": partial(resume_cases, names=("pending-merged", "pending-unmerged")),
    "sync-tip-state": partial(sync_cases, names=("no-tip", "unknown-main")),
    "sync-main-changes": partial(sync_cases, names=("main-moved", "ticket-file-changed")),
    "sync-unit-file": partial(sync_cases, names=("unsynced-unit-file",)),
    "sync-second-board": partial(sync_cases, names=("second-board",)),
    "modules-style-merge": modules_style_merge,
    "names-style-merge-then-sync": names_style_merge_then_sync,
    "names-wait-for-style-and-unit-sync": names_wait_for_style_and_unit_sync,
    "names-synced-tip-with-diverged-branches": names_require_synced_tip_when_branches_diverge,
    "names-reissue-after-unit-crate-inputs-change": names_reissue_after_crate_inputs_change_at_the_unit_tip,
    "names-reissue-judgment-outside-unit": names_reissue_judgment_outside_unit_tip,
    "names-reissue-judgment-outside-style": names_reissue_judgment_outside_style_tip,
    "unreadable-candidate-checkpoint": unreadable_candidate_keeps_checkpoint_wait,
    "build-turn-read-after-sync": build_turn_reads_after_a_sync_wait,
    "blocking-structure-unsynced": structure_ignores_unsynced_source_changes,
    "reserved-structure-refill-once": reserved_structure_refills_once,
    "queued-proposal-unreadable-main": queued_proposal_waits_for_unreadable_main,
    "structure-after-uncertain-queued-proposal": uncertain_queued_proposal_allows_structure,
    "same-rule-batch-exclusions": fills_one_rule_across_decisions,
    "names-sync-without-style-branch": names_sync_without_style_branch,
    "idle-structure": partial(idle_cases, names=("structure-wait",)),
    "idle-style-branch": partial(idle_cases, names=("merge-style", "unit-needs-tip")),
    "idle-family-and-board": partial(idle_cases, names=("board-unavailable", "family-idle")),
    "approved-decision-build": partial(decision_cases, names=("approved-decision",)),
    "queued-proposal-build": partial(decision_cases, names=("queued-proposal",)),
    "build-turn-structure-wait": partial(decision_cases, names=("build-turn",)),
    "decision-batch-files": partial(decision_batch_cases, names=("structure-file-cap",)),
    "decision-batch-lines": partial(decision_batch_cases, names=("read-line-cap", "oversized-first-file")),
    "decision-batch-secondary-rule": secondary_rule_case,
    "queued-proposal-drops-extras": queued_proposal_extras_case,
    "build-turn-saved-waits": partial(build_turn_cases, names=("build-turn-sync-wait",)),
    "build-turn-queued-structure": partial(build_turn_cases, names=("build-turn-queued-structure",)),
    "queued-reads-with-decisions": partial(decision_cases, names=("queued-read-waits", "legacy-proposal")),
    "decision-owner-and-family": partial(eligibility_cases, names=("owned-decision", "other-family")),
    "decision-former-store": partial(eligibility_cases, names=("former-store",)),
    "decision-approval-and-pin": partial(eligibility_cases, names=("unapproved-decision", "stale-finding")),
    "follow-moved-declaration": partial(follow_cases, names=("moved-declaration",)),
    "follow-withdrawals": partial(follow_cases, names=("withdrawal-closes", "withdrawal-refreshes")),
    "follow-missing-body": partial(follow_cases, names=("missing-generated-body",)),
    "left-several-files": partial(left_cases, names=("several-files",)),
    "left-another-crate": partial(left_cases, names=("another-crate",)),
    "left-missing-declaration": partial(left_cases, names=("kept-file",)),
    "decision-waive-absent-sites": partial(waiver_cases, names=("file-removed", "site-moved")),
    "decision-waive-later-judgment": partial(waiver_cases, names=("judged-again", "not-judged-again")),
    "decision-waive-held-judgment": waiver_updates_newest_held_judgment,
    "decision-scope-and-rank": partial(blocked_decision_cases, names=("outside-scope", "lower-rank")),
    "decision-rank-exemption": partial(blocked_decision_cases, names=("rank-exempt-binding", "rank-glob-binding",
                                                                                 "rank-moved-binding")),
    "decision-structure-and-busy": partial(blocked_decision_cases, names=("pending-structure", "busy-file")),
    "decision-unsynced-and-footprint": partial(blocked_decision_cases, names=("unsynced-file", "busy-footprint")),
    "decision-peer-reservation-paths": decision_peer_reservation_paths,
    "stored-site-holder-pin-and-fingerprint": partial(
        stored_site_context_cases, names=("holder-pin-changed", "holder-fingerprint-invalid"),
    ),
    "stored-site-holder-ancestry": partial(
        stored_site_context_cases, names=("holder-outside-tip", "holder-after-follow"),
    ),
    "stored-site-holder-removal": partial(stored_site_context_cases, names=("holder-before-removal",)),
    "stored-site-manifest-inputs": partial(
        stored_site_context_cases, names=("manifest-inputs-changed", "manifest-inputs-unchanged"),
    ),
    "stored-site-explicit-inputs": partial(
        stored_site_context_cases, names=("unchanged-explicit-input", "missing-explicit-input"),
    ),
    "stored-site-file-scope": partial(stored_site_context_cases, names=("holder-declares-file-scope",)),
    "follow-unapproved-rename": awaiting_rename_case,
    "stored-site-divergent-history": stored_site_divergent_history_cases,
    "stored-site-removal-and-legacy-history": stored_site_removal_and_legacy_cases,
    "followed-rename-new-build-time": partial(followed_rename_build_fields_case, name="rename-sets-build-time", built_at=""),
    "followed-rename-saved-build-time": partial(followed_rename_build_fields_case, name="rename-keeps-build-time", built_at=STAMP),
}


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
        build = {"selected": selected_cases, "queued": queued_cases, "merge": merge_cases,
                 "decision-wait": decision_wait_cases,
                 "queued-structure-decision": queued_structure_decision_case,
                 "queued-proposal-main-reference": queued_proposal_main_reference_case,
                 "refused-queued-renames": refused_queued_rename_cases,
                 "queued-rename-reused-path": queued_rename_reused_path_case,
                 "queued-rename-cleanup": queued_rename_cleanup_case,
                 "new-proposal-skips-unparsed-rename": new_proposal_skips_unparsed_rename_case,
                 "queued-proposal-blocked-need": queued_proposal_blocked_need_case,
                 "waiver-releases-rank": waiver_releases_rank_case,
                 "reserved-split-destination": reserved_split_destination_case,
                 "split-destinations-structure": split_destinations_wait_for_structure,
                 "drop-keeps-followed-finding": drop_keeps_followed_finding_case,
                 "follow-after-queue-drop": follow_after_queue_drop_case,
                 "site-after-queue-drop": site_after_queue_drop_case,
                 "queued-rank-after-follow": queued_rank_after_follow_cases,
                 "rank-notes-after-follow": rank_notes_after_follow_case,
                 "coverage-after-follow": coverage_after_follow_case,
                 "candidates-after-follow": candidates_after_follow_case,
                 "stale-structure-after-follow": stale_structure_after_follow_case,
                 "followed-site-removals": followed_site_removal_cases,
                 "stored-site-pins": stored_site_pin_cases,
                 "rank-after-queue-drop": rank_after_queue_drop_case,
                 "spaced-test-attribute": spaced_test_attribute_case,
                 "decision-rank-order": decision_rank_order_case,
                 "refresh-without-origin": refresh_without_origin_case,
                 "rank-before-unqueued-follow": rank_before_unqueued_follow_case,
                 "missing-branch": missing_branch_case, "retained-listed": retained_listed_case,
                 "crate-reservation": crate_reservation_case, "ticket-counter": ticket_counter_cases,
                 "merged-predecessor": merged_predecessor_case, "decision-stores": decision_store_cases,
                 "linked-decision-archive": linked_decision_archive_case,
                 "relative-decision-store": relative_decision_store_case,
                 "legacy-decision-stores": legacy_decision_store_cases,
                 "former-decision-store-without-document": former_decision_store_without_document_case,
                 "queued-decision-outside-stores": queued_decision_outside_stores_case,
                 "queued-decision-named-dot-md": queued_decision_named_dot_md_case,
                 "visitor-staff": visitor_staff_case, "remote-staff": remote_staff_cases,
                 "unsupported-staff-schema": unsupported_staff_schema_case,
                 "merged-predecessor-reference": merged_predecessor_reference_case,
                 "phase-read": phase_read_cases, "phase-structure": phase_structure_case,
                 "phase-proposal": phase_proposal_cases,
                 **SPLIT_ORACLE_GROUPS}
        print(json.dumps(build[group](root, str(holder.id)), ensure_ascii=False, sort_keys=True))


if __name__ == "__main__":
    if sys.argv[2] == "replay-effect":
        replay_effect(Path(sys.argv[1]), sys.argv[3])
    else:
        main(Path(sys.argv[1]), sys.argv[2])
