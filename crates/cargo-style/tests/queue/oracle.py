"""Build queue fixtures and read the ticket order from pinned Python."""

from __future__ import annotations

from collections import Counter
from contextlib import chdir, closing, redirect_stdout
from dataclasses import dataclass, field, replace
from io import StringIO
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from typing import Literal, NotRequired, TypedDict
from unittest.mock import patch

from scripts.copies.copies_test_support import copies_environment
from scripts.lib import berth_board
from scripts.production.staff_test_support import fixture_unit_location, isolated_staff_file, recorded_showrunner
from scripts.style import rules, style_ledger, style_plan
from scripts.style.unit_plans import AllCrates, PilotCrates, PilotScope


UNIT = "101"
PEER = "102"
BRANCH = "style-unit"
STAMP = "2026-01-01T00:00:00+00:00"
ALPHA = "crates/alpha"
BETA = "crates/beta"
SOURCE = "fn sample() {}\n"
BOARD_REASON = "fixture board read failed"

type Tickets = tuple[style_plan.TicketSelection, ...]
type Cells = tuple[style_ledger.Cell, ...]


class Exclusion(TypedDict):
    rule: str
    path: str
    reason: dict[str, str]


class QueueCase(TypedDict):
    name: str
    exit_code: int
    reply: NotRequired[dict[str, object]]
    diagnostic: NotRequired[str]


@dataclass(frozen=True)
class Selection:
    families: tuple[rules.Family, ...] = ("names",)
    family_scopes: dict[rules.Family, PilotScope] = field(default_factory=lambda: {"names": AllCrates()})
    first_files: tuple[str, ...] = ()
    board: berth_board.Board | berth_board.BoardUnavailable = berth_board.Board(())
    holders: dict[str, tuple[str, ...]] = field(default_factory=dict)
    branch: str = BRANCH
    branch_point: str = "main"


def selections(*families: rules.Family) -> Selection:
    return Selection(families=families, family_scopes={family: AllCrates() for family in families})


def git(repo: Path, *arguments: str) -> str:
    return subprocess.run(("git", "-C", str(repo), *arguments), capture_output=True,
                          check=True, text=True).stdout.strip()


@dataclass(frozen=True)
class Fixture:
    root: Path

    @property
    def repo(self) -> Path:
        return self.root / "repo"

    @property
    def database(self) -> Path:
        return self.root / "ledger.sqlite"

    @property
    def proposals(self) -> Path:
        return self.root / "proposals"

    def write(self, path: str, source: str) -> None:
        file = self.repo / path
        file.parent.mkdir(parents=True, exist_ok=True)
        _ = file.write_text(source, encoding="utf-8")

    def commit(self, message: str) -> str:
        _ = git(self.repo, "add", "--all")
        _ = git(self.repo, "commit", "-qm", message)
        return git(self.repo, "rev-parse", "HEAD")

    def rule(self, name: str, metadata: str, member: str = "") -> str:
        path = f"docs/{member + '/' if member else ''}style/{name}.md"
        self.write(path, f"---\n{metadata}\n---\n\nUse the fixture rule {name}.\n")
        return f"local:{path}"

    def read_rule(self, name: str = "names", family: rules.Family = "names", member: str = "",
                  scope: str = "file") -> str:
        return self.rule(name, f"tier: C\nfamily: {family}\ninput_scope: {scope}", member)

    def regex_rule(self, name: str, tier: Literal["B", "D"], family: rules.Family, pattern: str) -> str:
        return self.rule(name, f"tier: {tier}\nfamily: {family}\ninput_scope: file\ncandidates:\n"
                               + f"  kind: regex\n  surface: whole\n  pattern: '{pattern}'\n  globs: ['*.rs']")

    def set_tip(self, tip: str) -> None:
        with closing(sqlite3.connect(self.database)) as connection, connection:
            _ = connection.execute("INSERT OR REPLACE INTO sync (id, tip, style_branch, synced_at) VALUES (1, ?, ?, ?)",
                                   (tip, "refs/heads/main", STAMP))

    def start(self) -> str:
        tip = self.commit("Commit the queue inputs")
        _ = git(self.repo, "branch", BRANCH, tip)
        self.set_tip(tip)
        return tip

    def advance(self) -> str:
        tip = self.commit("Change the queue inputs")
        _ = git(self.repo, "branch", "-f", BRANCH, tip)
        self.set_tip(tip)
        return tip

    def judgment(self, rule: str, path: str, commit: str) -> None:
        with style_ledger.Ledger(self.repo, self.database) as ledger:
            pin = next(item.blob for item in rules.load_rules(self.repo) if item.rule_id == rule)
            ledger.record(rule, path, commit, pin, "clean", worker="fixture",
                          input_scope=style_ledger.DeclaredInputScope.RULE)


def fixture(root: Path, name: str, members: tuple[str, ...] = ("alpha",)) -> Fixture:
    result = Fixture(root / name)
    result.repo.mkdir(parents=True)
    result.proposals.mkdir()
    _ = git(result.repo, "init", "-q", "--initial-branch=main", "--object-format=sha1")
    for key, value in (("user.name", "Queue Fixture"), ("user.email", "queue@example.invalid"),
                       ("commit.gpgsign", "false"), ("core.hooksPath", "/dev/null"), ("maintenance.auto", "false")):
        _ = git(result.repo, "config", key, value)
    result.write("Cargo.toml", "[workspace]\nmembers = " + json.dumps([f"crates/{name}" for name in members]) + "\n")
    for member in members:
        result.write(f"crates/{member}/Cargo.toml", f'[package]\nname = "{member}"\nversion = "0.1.0"\n'
                     + '[dependencies]\nfixture_dep = "1"\n')
    with style_ledger.Ledger(result.repo, result.database):
        pass
    return result


def python_queue(fixture: Fixture, selection: Selection) -> tuple[Tickets, Cells]:
    assert isinstance(selection.board, berth_board.Board)
    with style_ledger.Ledger(fixture.repo, fixture.database) as ledger:
        definitions = {rule.rule_id: rule for rule in rules.load_rules(fixture.repo)}
        cells = tuple(ledger.cells())
        paths = {path for paths in selection.holders.values() for path in paths}
        roots: set[str] = set()
        for ticket in ledger.open_tickets():
            if ticket["unit"] != UNIT:
                reservation = ledger.open_ticket_reservation(ticket)
                paths.update(reservation.paths)
                roots.update(reservation.crate_roots)
        busy = style_plan.BusyFiles(selection.board, frozenset(paths), frozenset(roots))
        scope = selection.family_scopes[selection.families[0]] if selection.families else AllCrates()
        tickets = style_plan.ranked_candidates(
            fixture.repo, ledger, busy, selection.families, scope, selection.family_scopes,
            style_plan.unit_base(fixture.repo, selection.branch), frozenset(selection.first_files), definitions, cells,
        )
    return tickets, cells


def excluded(rule: str, path: str, kind: str, **details: str) -> Exclusion:
    return Exclusion(rule=rule, path=path, reason={"kind": kind, **details})


def ticket_cells(tickets: Tickets) -> set[tuple[str, str]]:
    return {cell for ticket in tickets for cell in (ticket.cells if ticket.kind == "structure" else
                                                    tuple((rule, path) for rule in ticket.rules for path in ticket.files))}


def assert_excluded(tickets: Tickets, cells: Cells, exclusions: list[Exclusion]) -> None:
    pending = {(cell.rule, cell.path) for cell in cells if cell.state in {"open", "stale"}}
    for exclusion in exclusions:
        key = exclusion["rule"], exclusion["path"]
        assert key in pending, (key, cells)
        assert key not in ticket_cells(tickets), (key, tickets)


def source_path(crate: str, stem: str = "lib") -> str:
    return f"{crate}/src/{stem}.rs"


def ordering(root: Path) -> QueueCase:
    fixture_data = fixture(root, "ordering", ("alpha", "beta", "delta", "epsilon", "gamma", "theta", "zeta"))
    names = fixture_data.read_rule()
    _ = fixture_data.read_rule("typed", "types", "epsilon")
    _ = fixture_data.read_rule("valued", "values", "theta")
    structure = fixture_data.regex_rule("structure", "D", "modules", "structure_marker")
    for crate in (ALPHA, BETA, "crates/gamma", "crates/zeta"):
        fixture_data.write(source_path(crate), "// structure_marker\n" + SOURCE)
    for crate in ("crates/delta", "crates/epsilon", "crates/theta"):
        fixture_data.write(source_path(crate), SOURCE)
    fixture_data.write(source_path("crates/zeta", "extra"), SOURCE)
    old = fixture_data.start()
    fixture_data.judgment(names, source_path(BETA), old)
    fixture_data.write(source_path(BETA), "// structure_marker\nfn revised() {}\n")
    tip = fixture_data.commit("Make the beta judgment stale")
    _ = git(fixture_data.repo, "branch", "-f", BRANCH, tip)
    fixture_data.set_tip(tip)
    for path in (source_path("crates/delta"), source_path("crates/epsilon"), source_path("crates/theta"),
                 source_path("crates/zeta", "extra")):
        fixture_data.judgment(structure, path, tip)
    selection = selections("names", "modules", "values", "types")
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.kind, ticket.family, ticket.crate) for ticket in tickets] == [
        ("structure", "modules", "crates/zeta"), ("structure", "modules", BETA),
        ("structure", "modules", ALPHA), ("structure", "modules", "crates/gamma"),
        ("read", "types", "crates/epsilon"), ("read", "values", "crates/theta"),
        ("read", "names", "crates/delta"), ("read", "names", "crates/zeta"),
    ], tickets
    exclusions = [excluded(names, source_path(crate), "blocked_by_structure")
                  for crate in (ALPHA, BETA, "crates/gamma", "crates/zeta")]
    exclusions.extend(excluded(names, source_path(crate), "rank_wait", higher_family=family)
                      for crate, family in (("crates/epsilon", "types"), ("crates/theta", "values")))
    return queue_case(fixture_data, selection, tickets, cells, exclusions)


def first_files(root: Path) -> QueueCase:
    fixture_data = fixture(root, "first-files", ("alpha", "beta"))
    _ = fixture_data.read_rule()
    early, plain, priority = source_path(ALPHA), source_path(BETA, "a"), source_path(BETA, "z")
    for path in (early, plain, priority):
        fixture_data.write(path, SOURCE)
    _ = fixture_data.start()
    ordinary, _ = python_queue(fixture_data, Selection())
    assert [ticket.files for ticket in ordinary] == [(early,), (plain, priority)], ordinary
    selection = replace(Selection(), first_files=(priority, "missing.rs"))
    tickets, cells = python_queue(fixture_data, selection)
    assert [ticket.files for ticket in tickets] == [(priority,), (early,), (plain,)], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def listed(root: Path) -> QueueCase:
    fixture_data = fixture(root, "listed")
    rule = fixture_data.regex_rule("listed", "B", "names", "list_marker")
    paths = tuple(source_path(ALPHA, name) for name in ("a", "b", "c", "d"))
    for path, count in zip(paths, (80, 70, 1, 9), strict=True):
        fixture_data.write(path, "".join(f"// list_marker {index}\n" for index in range(count)))
    fixture_data.write(source_path(ALPHA, "not-listed"), SOURCE)
    tip = fixture_data.start()
    fixture_data.judgment(rule, paths[3], tip)
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.kind, ticket.rule, ticket.files, len(ticket.sites)) for ticket in tickets] == [
        ("listed", rule, paths[:2], 150), ("listed", rule, (paths[2],), 1),
    ], tickets
    for ticket in tickets:
        assert {site.path for site in ticket.sites} == set(ticket.files), ticket
    assert (tickets[0].sites[0].line, tickets[0].sites[0].text) == (1, "// list_marker 0"), tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def directory_sources(fixture: Fixture, directory: str, count: int, lines: int) -> tuple[str, ...]:
    paths = tuple(source_path(ALPHA, f"{directory}/file{index:02}") for index in range(count))
    for path in paths:
        fixture.write(path, "// fixture\n" * lines)
    return paths


def assert_partition(tickets: Tickets, paths: tuple[str, ...]) -> None:
    assert Counter(path for ticket in tickets for path in ticket.files) == Counter(paths), tickets


def assert_one_directory(tickets: Tickets, paths: tuple[str, ...]) -> None:
    assert sum(bool(set(paths).intersection(ticket.files)) for ticket in tickets) == 1, tickets


def read_slices(root: Path) -> QueueCase:
    fixture_data = fixture(root, "read-slices")
    _ = fixture_data.read_rule()
    oversized = directory_sources(fixture_data, "large", 26, 205)
    small = directory_sources(fixture_data, "small", 3, 205)
    _ = fixture_data.start()
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert all(ticket.kind == "read" for ticket in tickets), tickets
    assert [len(ticket.files) for ticket in tickets] == [14, 15], tickets
    assert all(10 <= len(ticket.files) <= 25 and len(ticket.files) * 205 <= 5000 for ticket in tickets), tickets
    assert_partition(tickets, oversized + small)
    assert_one_directory(tickets, small)
    assert sum(bool(set(oversized).intersection(ticket.files)) for ticket in tickets) == 2, tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def structure_slices(root: Path) -> QueueCase:
    fixture_data = fixture(root, "structure-slices")
    rule = fixture_data.rule("structure", "tier: D\nfamily: modules")
    groups = (directory_sources(fixture_data, "one", 4, 200), directory_sources(fixture_data, "two", 4, 200),
              directory_sources(fixture_data, "oversized", 8, 600))
    tall = source_path(ALPHA, "tall")
    fixture_data.write(tall, "// fixture\n" * 3001)
    _ = fixture_data.start()
    selection = selections("modules")
    tickets, cells = python_queue(fixture_data, selection)
    paths = tuple(path for group in groups for path in group) + (tall,)
    assert_partition(tickets, paths)
    for group in groups[:2]:
        assert_one_directory(tickets, group)
    assert [len(ticket.files) for ticket in tickets] == [5, 5, 6, 1], tickets
    assert sum(bool(set(groups[2]).intersection(ticket.files)) for ticket in tickets) == 3, tickets
    for ticket in tickets:
        assert ticket.kind == "structure" and ticket.rules == (rule,), ticket
        assert ticket.cells == tuple((rule, path) for path in ticket.files), ticket
        if tall in ticket.files:
            assert ticket.files == (tall,), ticket
        else:
            assert len(ticket.files) <= 6, ticket
            assert sum(600 if path in groups[2] else 200 for path in ticket.files) <= 3000, ticket
    return queue_case(fixture_data, selection, tickets, cells, [])


def name_bindings(root: Path) -> QueueCase:
    fixture_data = fixture(root, "name-bindings")
    bindings = fixture_data.rule("name-bindings-to-match-parameters", "tier: B\nfamily: names\ncandidates:\n"
                                 + "  kind: regex\n  pattern: absent\n  surface: partial\n  uncovered: Read names.")
    names = fixture_data.read_rule()
    path = source_path(ALPHA)
    fixture_data.write(path, SOURCE)
    _ = fixture_data.start()
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.kind, ticket.rules, ticket.files) for ticket in tickets] == [
        ("read", (bindings + "#uncovered",), (path,)), ("read", (names,), (path,)),
    ], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def judged_at_base(root: Path) -> QueueCase:
    fixture_data = fixture(root, "judged-at-base")
    structure = fixture_data.regex_rule("structure", "D", "modules", "structure_marker")
    manifest = fixture_data.rule("manifest", "tier: D\nfamily: modules\ninput_scope: manifest\n"
                                 + "candidates:\n  kind: workspace_deps\n  surface: whole")
    judged = source_path(ALPHA, "judged")
    fixture_data.write(judged, "// structure_marker\n" + SOURCE)
    base = fixture_data.start()
    fixture_data.judgment(structure, judged, base)
    fixture_data.write(judged, "// structure_marker\nfn revised() {}\n")
    tip = fixture_data.commit("Change the file on main only")
    fixture_data.set_tip(tip)
    selection = selections("modules")
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.files, ticket.cells) for ticket in tickets] == [
        ((f"{ALPHA}/Cargo.toml",), ((manifest, ALPHA),)),
    ], tickets
    assert style_ledger.Cell(structure, judged, ALPHA, "D", "modules", "stale") in cells, cells
    without_base, _ = python_queue(fixture_data, replace(selection, branch="main"))
    assert (structure, judged) in ticket_cells(without_base), without_base
    return queue_case(fixture_data, selection, tickets, cells, [excluded(structure, judged, "judged_at_base")])


def absent_at_base(root: Path) -> QueueCase:
    fixture_data = fixture(root, "absent-at-base")
    rule = fixture_data.regex_rule("structure", "D", "modules", "structure_marker")
    absent, remaining = source_path(ALPHA, "deleted"), source_path(ALPHA, "keep")
    for path in (absent, remaining):
        fixture_data.write(path, "// structure_marker\n" + SOURCE)
    _ = fixture_data.start()
    _ = git(fixture_data.repo, "switch", "-q", BRANCH)
    (fixture_data.repo / absent).unlink()
    _ = fixture_data.commit("Delete the file on the unit branch")
    _ = git(fixture_data.repo, "switch", "-q", "main")
    selection = selections("modules")
    tickets, cells = python_queue(fixture_data, selection)
    assert [ticket.files for ticket in tickets] == [(remaining,)], tickets
    assert style_ledger.Cell(rule, absent, ALPHA, "D", "modules", "open") in cells, cells
    without_deletion, _ = python_queue(fixture_data, replace(selection, branch="main"))
    assert ticket_cells(without_deletion) == {(rule, absent), (rule, remaining)}, without_deletion
    return queue_case(fixture_data, selection, tickets, cells, [excluded(rule, absent, "absent_at_base")])


def held_site(fixture_data: Fixture, stored_proposal: Path, *, status: str = "status: open\n") -> QueueCase:
    rule = fixture_data.read_rule(scope="crate")
    held, remaining = source_path(ALPHA, "held"), source_path(ALPHA, "keep")
    fixture_data.write(held, SOURCE)
    fixture_data.write(remaining, "fn later() {}\n")
    old = fixture_data.start()
    proposal = fixture_data.root / stored_proposal
    with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
        pin = next(item.blob for item in rules.load_rules(fixture_data.repo) if item.rule_id == rule)
        finding = ledger.hold(rule, held, 1, SOURCE.strip(), "rename", "sample", "other", pin, "outside")
        ledger.file_held(finding.finding_id, stored_proposal)
        ledger.record(rule, held, old, pin, "held", ticket="outside", worker="fixture",
                      input_scope=style_ledger.DeclaredInputScope.RULE)
    proposal_body = f"style_findings: [{finding.finding_id}]\n---\n"
    open_proposal = "---\n" + status + proposal_body
    _ = proposal.write_text(open_proposal, encoding="utf-8")
    fixture_data.write(remaining, "fn changed() {}\n")
    tip = fixture_data.commit("Change only another file in the crate")
    _ = git(fixture_data.repo, "branch", "-f", BRANCH, tip)
    fixture_data.set_tip(tip)
    selection = Selection()
    with chdir(fixture_data.root):
        tickets, cells = python_queue(fixture_data, selection)
        assert [ticket.files for ticket in tickets] == [(remaining,)], tickets
        assert style_ledger.Cell(rule, held, ALPHA, "C", "names", "stale") in cells, cells
        _ = proposal.write_text("---\nstatus: closed\n" + proposal_body, encoding="utf-8")
        without_proposal, _ = python_queue(fixture_data, selection)
        assert ticket_cells(without_proposal) == {(rule, held), (rule, remaining)}, without_proposal
    _ = proposal.write_text(open_proposal, encoding="utf-8")
    return queue_case(fixture_data, selection, tickets, cells, [excluded(rule, held, "held_unchanged_site")])


def release_branch_point(root: Path) -> QueueCase:
    fixture_data = fixture(root, "release-branch-point")
    rule = fixture_data.read_rule()
    path = source_path(ALPHA)
    fixture_data.write(path, SOURCE)
    main_tip = fixture_data.start()
    _ = git(fixture_data.repo, "remote", "add", "origin", str(fixture_data.repo))
    _ = git(fixture_data.repo, "branch", "release", main_tip)
    _ = git(fixture_data.repo, "update-ref", "refs/remotes/origin/main", main_tip)
    _ = git(fixture_data.repo, "switch", "-q", BRANCH)
    fixture_data.write(path, "fn release_source() {}\n")
    release_tip = fixture_data.commit("Commit the source on the pushed release branch")
    _ = git(fixture_data.repo, "update-ref", "refs/remotes/origin/release", release_tip)
    _ = git(fixture_data.repo, "switch", "-q", "main")
    fixture_data.set_tip(release_tip)
    assert release_tip != main_tip
    selection = replace(Selection(), branch_point="release")
    tickets, cells = python_queue(fixture_data, selection)
    assert ticket_cells(tickets) == {(rule, path)}, tickets
    case = queue_case(fixture_data, selection, tickets, cells, [])
    assert case["reply"]["observed"] == {
        "main_tip": release_tip, "synced_tip": release_tip, "unit_tip": release_tip,
        "rule_pins": {rule: git(fixture_data.repo, "rev-parse", "main:docs/style/names.md")},
        "ledger_revision": "absent",
    }, case
    return case


def missing_pushed_branch(root: Path) -> QueueCase:
    fixture_data = fixture(root, "missing-pushed-branch")
    _ = fixture_data.read_rule()
    fixture_data.write(source_path(ALPHA), SOURCE)
    tip = fixture_data.start()
    _ = git(fixture_data.repo, "remote", "add", "origin", str(fixture_data.repo))
    _ = git(fixture_data.repo, "branch", "release", tip)
    selection = replace(Selection(), branch_point="release")
    write_state(fixture_data, selection)
    expected = "origin exists but pushed branch point refs/remotes/origin/release cannot be resolved; fetch origin first"
    try:
        _ = style_ledger.pushed_branch_point_tip(fixture_data.repo, selection.branch_point)
    except style_ledger.GitReadFailed as error:
        assert str(error) == expected, str(error)
    else:
        raise AssertionError("Python accepted the missing pushed branch")
    return QueueCase(name=fixture_data.root.name, exit_code=1, diagnostic=expected)


def rank_wait(root: Path) -> QueueCase:
    fixture_data = fixture(root, "rank-wait", ("alpha", "beta"))
    rule = fixture_data.read_rule()
    _ = fixture_data.read_rule("type-review", "types", "alpha")
    _ = fixture_data.read_rule("value-review", "values", "alpha")
    waiting, remaining = source_path(ALPHA), source_path(BETA)
    for path in (waiting, remaining):
        fixture_data.write(path, SOURCE)
    _ = fixture_data.start()
    selection = replace(Selection(), family_scopes={family: AllCrates() for family in style_plan.FAMILIES})
    tickets, cells = python_queue(fixture_data, selection)
    assert [ticket.files for ticket in tickets] == [(remaining,)], tickets
    without_higher_family, _ = python_queue(fixture_data, Selection())
    assert ticket_cells(without_higher_family) == {(rule, waiting), (rule, remaining)}, without_higher_family
    return queue_case(fixture_data, selection, tickets, cells,
                      [excluded(rule, waiting, "rank_wait", higher_family="types")])


def blocked_by_structure(root: Path) -> QueueCase:
    fixture_data = fixture(root, "structure-blocker")
    rule = fixture_data.read_rule()
    structure = fixture_data.regex_rule("structure", "D", "modules", "structure_marker")
    blocked, remaining = source_path(ALPHA, "blocked"), source_path(ALPHA, "keep")
    fixture_data.write(blocked, "// structure_marker\n" + SOURCE)
    fixture_data.write(remaining, SOURCE)
    tip = fixture_data.start()
    fixture_data.judgment(structure, remaining, tip)
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert [ticket.files for ticket in tickets] == [(remaining,)], tickets
    fixture_data.judgment(structure, blocked, tip)
    without_blocker, _ = python_queue(fixture_data, selection)
    assert ticket_cells(without_blocker) == {(rule, blocked), (rule, remaining)}, without_blocker
    with closing(sqlite3.connect(fixture_data.database)) as connection, connection:
        _ = connection.execute("DELETE FROM judgments WHERE rule=? AND path=?", (structure, blocked))
    return queue_case(fixture_data, selection, tickets, cells, [excluded(rule, blocked, "blocked_by_structure")])


def out_of_scope(root: Path) -> QueueCase:
    fixture_data = fixture(root, "out-of-scope", ("alpha", "beta"))
    rule = fixture_data.read_rule()
    remaining, outside = source_path(ALPHA), source_path(BETA)
    for path in (remaining, outside):
        fixture_data.write(path, SOURCE)
    _ = fixture_data.start()
    selection = replace(Selection(), family_scopes={"names": PilotCrates(frozenset({ALPHA}))})
    tickets, cells = python_queue(fixture_data, selection)
    assert [ticket.files for ticket in tickets] == [(remaining,)], tickets
    without_pilot, _ = python_queue(fixture_data, Selection())
    assert ticket_cells(without_pilot) == {(rule, outside), (rule, remaining)}, without_pilot
    return queue_case(fixture_data, selection, tickets, cells, [excluded(rule, outside, "crate_out_of_scope")])


def save_open_ticket(fixture: Fixture, unit: str, number: str, rule: str, crate: str, path: str,
                     roots: tuple[str, ...] = (), *, extra_paths: tuple[tuple[str, str], ...] = ()) -> None:
    base = git(fixture.repo, "rev-parse", "HEAD")
    pin = git(fixture.repo, "rev-parse", f"{base}:{rule.removeprefix('local:')}")
    plan = {"base": base, "paths": [(path, "source"), *extra_paths], "moves": [], "names": [], "attributes": False,
            "roots": roots}
    with closing(sqlite3.connect(fixture.database)) as connection, connection:
        _ = connection.execute(
            "INSERT INTO tickets (id, unit, kind, family, rule, crate, files, sites, rules, rule_blobs, state, "
            + "branch, checkpoint, created_at, updated_at, base) "
            + "VALUES (?, ?, 'read', 'names', '', ?, ?, '[]', ?, ?, 'assigned', ?, '', ?, ?, ?)",
            (number, unit, crate, json.dumps([path]), json.dumps([rule]), json.dumps({rule: pin}),
             BRANCH, STAMP, STAMP, base),
        )
        _ = connection.execute("INSERT INTO ticket_reservations VALUES (?, ?)", (number, json.dumps(plan)))


def busy(root: Path) -> QueueCase:
    fixture_data = fixture(root, "busy-holders", ("alpha", "beta"))
    rule = fixture_data.read_rule()
    tree = f"{ALPHA}/src/board"
    board_path, sibling = f"{tree}/blocked.rs", f"{tree}-sibling.rs"
    worktree_path = source_path(ALPHA, "worktree")
    ticket_path = source_path(ALPHA, "ticket")
    ticket_child, ticket_root_path = source_path(BETA, "child"), source_path(BETA, "root")
    for path in (board_path, sibling, worktree_path, ticket_path, ticket_child, ticket_root_path):
        fixture_data.write(path, SOURCE)
    _ = fixture_data.start()
    save_open_ticket(fixture_data, PEER, "1", rule, ALPHA, ticket_path)
    save_open_ticket(fixture_data, PEER, "2", rule, BETA, ticket_root_path, (BETA,))
    save_open_ticket(fixture_data, UNIT, "3", rule, ALPHA, sibling)
    reservation = berth_board.Reservation("fixture-board", "refs/heads/main", fixture_data.repo, "peer",
                                         (f"tree:{tree}",), "held", "blocking")
    clear = replace(reservation, reservation_id="fixture-clear", scopes=(f"file:{sibling}",),
                    edit_blocking_status="clear")
    selection = replace(Selection(), board=berth_board.Board((reservation, clear)), holders={PEER: (worktree_path,)})
    tickets, cells = python_queue(fixture_data, selection)
    assert [ticket.files for ticket in tickets] == [(sibling,)], tickets
    exclusions = [excluded(rule, path, "busy", holder=holder) for path, holder in (
        (board_path, "board_reservation"), (worktree_path, "worktree"), (ticket_path, "open_ticket"),
        (ticket_child, "open_ticket"), (ticket_root_path, "open_ticket"),
    )]
    return queue_case(fixture_data, selection, tickets, cells, exclusions)


def empty_cases(root: Path) -> list[QueueCase]:
    unassigned = fixture(root, "no-assignment")
    rule = unassigned.read_rule()
    path = source_path(ALPHA)
    unassigned.write(path, SOURCE)
    _ = unassigned.start()
    selection = selections()
    tickets, cells = python_queue(unassigned, selection)
    assert not tickets and style_ledger.Cell(rule, path, ALPHA, "C", "names", "open") in cells, (tickets, cells)
    assigned_tickets, _ = python_queue(unassigned, Selection())
    assert ticket_cells(assigned_tickets) == {(rule, path)}, assigned_tickets
    no_assignment = queue_case(unassigned, selection, tickets, cells, [])

    judged = fixture(root, "no-pending-cells")
    rule = judged.read_rule()
    judged.write(path, SOURCE)
    tip = judged.start()
    selection = Selection()
    before, _ = python_queue(judged, selection)
    assert ticket_cells(before) == {(rule, path)}, before
    judged.judgment(rule, path, tip)
    tickets, cells = python_queue(judged, selection)
    assert not tickets and style_ledger.Cell(rule, path, ALPHA, "C", "names", "current") in cells, (tickets, cells)
    no_pending = queue_case(judged, selection, tickets, cells, [])
    return [no_assignment, no_pending]


def unavailable(root: Path) -> QueueCase:
    fixture_data = fixture(root, "board-unavailable")
    rule = fixture_data.read_rule()
    path = source_path(ALPHA)
    fixture_data.write(path, SOURCE)
    _ = fixture_data.start()
    tickets, _ = python_queue(fixture_data, Selection())
    assert ticket_cells(tickets) == {(rule, path)}, tickets
    board = berth_board.BoardUnavailable(BOARD_REASON)
    output = StringIO()
    with patch.object(berth_board, "read_board", return_value=board), redirect_stdout(output):
        code = style_plan.main(["queue", "--repo", str(fixture_data.repo), "--unit", UNIT])
    assert (code, output.getvalue()) == (4, f"board unavailable: {BOARD_REASON}\n")
    write_state(fixture_data, replace(Selection(), board=board))
    return QueueCase(name=fixture_data.root.name, exit_code=code, reply={
        "schema": 1, "status": "unavailable", "observed": {
            "main_tip": None, "synced_tip": None, "unit_tip": None, "rule_pins": {}, "ledger_revision": "absent",
        }, "prerequisite": {"kind": "board", "reason": board.reason},
    })


def scope_value(scope: PilotScope) -> dict[str, object]:
    if isinstance(scope, PilotCrates):
        return {"kind": "crates", "crates": sorted(scope.members)}
    return {"kind": "all_crates"}


def board_value(board: berth_board.Board | berth_board.BoardUnavailable) -> dict[str, object]:
    if isinstance(board, berth_board.BoardUnavailable):
        return {"status": "unavailable", "reason": board.reason}
    return {"status": "available", "reservations": [
        {"scopes": reservation.scopes, "edit_blocking_status": reservation.edit_blocking_status}
        for reservation in board.reservations()
    ]}


def write_state(fixture: Fixture, selection: Selection) -> None:
    state = {
        "schema": 1, "unit": {"staff_id": UNIT, "name": "queue-fixture", "branch": selection.branch},
        "branch_point": selection.branch_point,
        "families": selection.families, "first_files": selection.first_files,
        "family_pilot_scopes": {family: scope_value(scope) for family, scope in selection.family_scopes.items()},
        "board": board_value(selection.board), "unit_file_holders": selection.holders,
        "proposals_folder": str(fixture.proposals),
    }
    _ = (fixture.root / "state.json").write_text(json.dumps(state), encoding="utf-8")


def ticket_value(ticket: style_plan.TicketSelection) -> dict[str, object]:
    return {"kind": ticket.kind, "family": ticket.family, "crate": ticket.crate, "files": ticket.files,
            "rules": ticket.rules, "rule": ticket.rule, "cells": ticket.cells,
            "sites": [{"path": site.path, "line": site.line, "text": site.text} for site in ticket.sites]}


def queue_case(fixture: Fixture, selection: Selection, tickets: Tickets, cells: Cells,
               exclusions: list[Exclusion]) -> QueueCase:
    assert_excluded(tickets, cells, exclusions)
    write_state(fixture, selection)
    with style_ledger.Ledger(fixture.repo, fixture.database, access=style_ledger.LedgerAccess.READ_ONLY) as ledger:
        synced = ledger.synced_commit()
    base = style_plan.unit_base(fixture.repo, selection.branch)
    pins = {rule.rule_id: rule.blob for rule in rules.load_rules(fixture.repo)}
    return QueueCase(name=fixture.root.name, exit_code=0, reply={
        "schema": 1, "status": "queue", "tickets": [ticket_value(ticket) for ticket in tickets], "exclusions": exclusions,
        "observed": {"main_tip": style_ledger.pushed_branch_point_tip(fixture.repo, selection.branch_point),
                     "synced_tip": synced,
                     "unit_tip": base.commit if isinstance(base, style_plan.UnitBranchTip) else None,
                     "rule_pins": pins, "ledger_revision": "absent"},
    })


def first_files_before_stale(root: Path) -> QueueCase:
    fixture_data = fixture(root, "first-files-before-stale", ("alpha", "beta"))
    rule = fixture_data.read_rule()
    stale = (source_path(ALPHA), source_path(ALPHA, "other"))
    priority = source_path(BETA)
    for path in (*stale, priority):
        fixture_data.write(path, SOURCE)
    old = fixture_data.start()
    for path in stale:
        fixture_data.judgment(rule, path, old)
        fixture_data.write(path, "fn changed() {}\n")
    _ = fixture_data.advance()
    ordinary, _ = python_queue(fixture_data, Selection())
    assert ordinary[0].files == stale, ordinary
    selection = replace(Selection(), first_files=(priority,))
    tickets, cells = python_queue(fixture_data, selection)
    assert [ticket.files for ticket in tickets] == [(priority,), stale], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def first_files_without_pending(root: Path) -> QueueCase:
    fixture_data = fixture(root, "first-files-without-pending", ("alpha", "beta"))
    rule = fixture_data.read_rule()
    current = source_path(BETA, "current")
    for path in (source_path(ALPHA), source_path(BETA), current):
        fixture_data.write(path, SOURCE)
    fixture_data.judgment(rule, current, fixture_data.start())
    ordinary, _ = python_queue(fixture_data, Selection())
    assert [ticket.files for ticket in ordinary] == [(source_path(ALPHA),), (source_path(BETA),)], ordinary
    selection = replace(Selection(), first_files=(current, "missing.rs"))
    tickets, cells = python_queue(fixture_data, selection)
    assert tickets == ordinary, tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def same_stem_rules(root: Path) -> QueueCase:
    fixture_data = fixture(root, "same-stem-rules", ("alpha", "beta"))
    global_rule = fixture_data.read_rule("same")
    member_rule = fixture_data.read_rule("same", member="alpha")
    for crate in (ALPHA, BETA):
        fixture_data.write(source_path(crate), SOURCE)
    _ = fixture_data.start()
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert {ticket.crate: set(ticket.rules) for ticket in tickets} == {
        ALPHA: {global_rule, member_rule},
        BETA: {global_rule},
    }, tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def shell_sites(root: Path) -> QueueCase:
    fixture_data = fixture(root, "shell-sites")
    path = "scripts/test.sh"
    fixture_data.write(path, "#!/bin/sh\ncargo test -p sample # forbidden_marker\n")
    word = fixture_data.rule("words", "tier: B\nfamily: names\npre_filter: forbidden_marker")
    shell = fixture_data.rule("shell", "tier: B\nfamily: names\ncandidates:\n"
                              + "  kind: regex\n  pattern: cargo test\n  globs: [scripts/*.sh]\n  surface: whole")
    _ = fixture_data.start()
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert {(ticket.kind, ticket.rule, ticket.files) for ticket in tickets} == {
        ("listed", word, (path,)), ("listed", shell, (path,)),
    }, tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def whole_listed_files(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for judged in range(4):
        fixture_data = fixture(root, f"whole-listed-files-{judged}", ("alpha", "beta"))
        rule = fixture_data.rule("listed", "tier: B\nfamily: names\npre_filter: hit")
        paths = (source_path(ALPHA), source_path(ALPHA, "other"), source_path(BETA))
        lines = (100, 100, 151)
        for path, count in zip(paths, lines, strict=True):
            fixture_data.write(path, "pub fn hit() {}\n" * count)
        fixture_data.write(source_path(BETA, "other"), SOURCE)
        tip = fixture_data.start()
        for path in paths[:judged]:
            fixture_data.judgment(rule, path, tip)
        selection = Selection()
        tickets, cells = python_queue(fixture_data, selection)
        assert [(ticket.files, len(ticket.sites)) for ticket in tickets] == [
            ((path,), count) for path, count in zip(paths[judged:], lines[judged:], strict=True)
        ], tickets
        cases.append(queue_case(fixture_data, selection, tickets, cells, []))
    return cases


def ordinary_name_bindings(root: Path) -> QueueCase:
    fixture_data = fixture(root, "ordinary-name-bindings", ("alpha", "beta"))
    bindings = fixture_data.read_rule("name-bindings-to-match-parameters")
    names = fixture_data.read_rule("other-names")
    alpha = (source_path(ALPHA), source_path(ALPHA, "other"))
    beta = (source_path(BETA), source_path(BETA, "other"))
    for path in (*alpha, *beta):
        fixture_data.write(path, SOURCE)
    tip = fixture_data.start()
    fixture_data.judgment(bindings, beta[0], tip)
    fixture_data.judgment(names, beta[1], tip)
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.files, ticket.rules) for ticket in tickets] == [
        (alpha, (bindings,)), (alpha, (names,)), (beta[1:], (bindings,)), (beta[:1], (names,)),
    ], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def grouped_read_rules(root: Path) -> QueueCase:
    fixture_data = fixture(root, "grouped-read-rules", ("alpha", "beta"))
    first = fixture_data.read_rule("first-types", "types")
    second = fixture_data.read_rule("second-types", "types")
    alpha = (source_path(ALPHA), source_path(ALPHA, "other"))
    beta = (source_path(BETA), source_path(BETA, "other"))
    for path in (*alpha, *beta):
        fixture_data.write(path, SOURCE)
    fixture_data.judgment(second, alpha[0], fixture_data.start())
    selection = selections("types")
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.files, ticket.rules) for ticket in tickets] == [
        (alpha[:1], (first,)), (alpha[1:], (first, second)), (beta, (first, second)),
    ], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def stale_read_order(root: Path) -> QueueCase:
    fixture_data = fixture(root, "stale-read-order", ("alpha", "beta"))
    first = fixture_data.read_rule("first")
    second = fixture_data.read_rule("second")
    current = source_path(ALPHA)
    stale = source_path(BETA)
    for path in (current, stale, source_path(ALPHA, "other"), source_path(BETA, "other")):
        fixture_data.write(path, SOURCE)
    tip = fixture_data.start()
    fixture_data.judgment(first, stale, tip)
    fixture_data.judgment(second, current, tip)
    fixture_data.write(stale, "fn changed() {}\n")
    _ = fixture_data.advance()
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert tickets[0].crate == BETA, tickets
    assert ticket_cells(tickets) == {(cell.rule, cell.path) for cell in cells if cell.state in ("open", "stale")}, tickets
    assert (second, current) not in ticket_cells(tickets)
    return queue_case(fixture_data, selection, tickets, cells, [])


def non_open_proposals(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for status in ("open", "closed", "approved", "declined"):
        fixture_data = fixture(root, f"non-open-proposals-{status}")
        proposal = fixture_data.proposals / "held.md"
        original = held_site(fixture_data, proposal)
        if status == "open":
            cases.append(original)
            continue
        _ = proposal.write_text(f"---\nstatus: {status}\n---\n", encoding="utf-8")
        selection = Selection()
        tickets, cells = python_queue(fixture_data, selection)
        assert [ticket.files for ticket in tickets] == [
            (source_path(ALPHA, "held"), source_path(ALPHA, "keep")),
        ], tickets
        cases.append(queue_case(fixture_data, selection, tickets, cells, []))
    return cases


def never_held_stale_cell(root: Path) -> QueueCase:
    fixture_data = fixture(root, "never-held-stale-cell")
    rule = fixture_data.read_rule(scope="crate")
    stale, sibling = source_path(ALPHA), source_path(ALPHA, "other")
    for path in (stale, sibling):
        fixture_data.write(path, SOURCE)
    fixture_data.judgment(rule, stale, fixture_data.start())
    fixture_data.write(sibling, "fn changed() {}\n")
    fixture_data.judgment(rule, sibling, fixture_data.advance())
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert style_ledger.Cell(rule, stale, ALPHA, "C", "names", "stale") in cells, cells
    assert [(ticket.files, ticket.rules) for ticket in tickets] == [((stale,), (rule,))], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def current_other_family(root: Path) -> QueueCase:
    fixture_data = fixture(root, "current-other-family", ("alpha", "beta"))
    names = fixture_data.read_rule()
    _ = fixture_data.regex_rule("structure", "D", "modules", "structure_marker")
    for crate in (ALPHA, BETA):
        for stem in ("lib", "other"):
            fixture_data.write(source_path(crate, stem), "// structure_marker\n" + SOURCE)
    tip = fixture_data.start()
    for stem in ("lib", "other"):
        fixture_data.judgment(names, source_path(ALPHA, stem), tip)
    selection = replace(selections("modules", "names"), families=("modules",))
    tickets, cells = python_queue(fixture_data, selection)
    assert [ticket.crate for ticket in tickets] == [BETA, ALPHA], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def rank_after_judgment(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for filed in (False, True):
        fixture_data = fixture(root, f"rank-after-judgment-{filed}")
        names = fixture_data.read_rule()
        types = fixture_data.read_rule("types", "types")
        waiting, other = source_path(ALPHA), source_path(ALPHA, "other")
        for path in (waiting, other):
            fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        for path in (waiting, other):
            fixture_data.judgment(types, path, tip)
        if filed:
            _ = file_finding(fixture_data, types, waiting, "types-work")
        scopes = selections("names", "types").family_scopes
        selection = replace(Selection(), family_scopes=scopes)
        tickets, cells = python_queue(fixture_data, selection)
        assert [ticket.files for ticket in tickets] == [((other,) if filed else (waiting, other))], tickets
        exclusions = [excluded(names, waiting, "rank_wait", higher_family="types")] if filed else []
        cases.append(queue_case(fixture_data, selection, tickets, cells, exclusions))
    return cases


def stale_structure_at_base(root: Path) -> QueueCase:
    fixture_data = fixture(root, "stale-structure-at-base")
    structure = fixture_data.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
    names = fixture_data.read_rule()
    path = source_path(ALPHA)
    fixture_data.write(path, SOURCE)
    fixture_data.judgment(structure, path, fixture_data.start())
    fixture_data.write(path, "fn changed() {}\n")
    fixture_data.set_tip(fixture_data.commit("Make the structure cell stale on main"))
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert not tickets, tickets
    assert style_ledger.Cell(structure, path, ALPHA, "D", "modules", "stale") in cells, cells
    return queue_case(fixture_data, selection, tickets, cells, [excluded(names, path, "blocked_by_structure")])


def pending_structure_pairs(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    manifest_path = f"{ALPHA}/Cargo.toml"
    for stage in ("manifest", "busy-manifest", "changed-source"):
        fixture_data = fixture(root, f"pending-structure-pairs-{stage}")
        source = fixture_data.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
        manifest = fixture_data.rule("manifest", "tier: D\nfamily: modules\ninput_scope: manifest")
        one, two, judged = (source_path(ALPHA, stem) for stem in ("lib", "other", "nested/inner"))
        for path in (one, two, judged):
            fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        for path in (one, two, judged):
            fixture_data.judgment(source, path, tip)
        selection = selections("modules")
        exclusions: list[Exclusion] = []
        match stage:
            case "manifest":
                expected = [((manifest_path,), (manifest,), ((manifest, ALPHA),))]
            case "busy-manifest":
                selection = replace(selection, holders={PEER: (manifest_path,)})
                expected = []
                exclusions = [excluded(manifest, ALPHA, "busy", holder="worktree")]
            case "changed-source":
                fixture_data.judgment(manifest, ALPHA, tip)
                for path in (one, two):
                    fixture_data.write(path, "fn changed() {}\n")
                _ = fixture_data.advance()
                expected = [((one, two), (source,), ((source, one), (source, two)))]
        tickets, cells = python_queue(fixture_data, selection)
        assert [(ticket.files, ticket.rules, ticket.cells) for ticket in tickets] == expected, tickets
        cases.append(queue_case(fixture_data, selection, tickets, cells, exclusions))
    return cases


def file_finding(fixture_data: Fixture, rule: str, path: str, name: str, *,
                 held_commit: str = "", status: str = "open", line: int = 1) -> Path:
    proposal = fixture_data.proposals / f"{name}.md"
    with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
        pin = next(item.blob for item in rules.load_rules(fixture_data.repo) if item.rule_id == rule)
        finding = ledger.hold(rule, path, line, SOURCE.strip(), "type", "before", name, pin, "outside")
        ledger.file_held(finding.finding_id, proposal)
        if held_commit:
            ledger.record(rule, path, held_commit, pin, "held", ticket="outside", worker="fixture",
                          input_scope=style_ledger.DeclaredInputScope.RULE)
    _ = proposal.write_text(f"---\nstatus: {status}\nstyle_findings: [{finding.finding_id}]\n---\n", encoding="utf-8")
    return proposal


def restored_rule_body(root: Path) -> QueueCase:
    fixture_data = fixture(root, "restored-rule-body")
    names = fixture_data.read_rule()
    path = source_path(ALPHA)
    fixture_data.write(path, SOURCE)
    tip = fixture_data.start()
    _ = file_finding(fixture_data, names, path, "held", held_commit=tip)
    rule_file = fixture_data.repo / names.removeprefix("local:")
    original = rule_file.read_text(encoding="utf-8")
    _ = rule_file.write_text(original + "\nChange the rule body.\n", encoding="utf-8")
    _ = fixture_data.advance()
    with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
        _ = ledger.withdraw_superseded({item.rule_id: item for item in rules.load_rules(fixture_data.repo)})
    _ = rule_file.write_text(original, encoding="utf-8")
    _ = fixture_data.advance()
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.files, ticket.rules) for ticket in tickets] == [((path,), (names,))], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def held_structure(root: Path) -> QueueCase:
    fixture_data = fixture(root, "held-structure")
    structure = fixture_data.rule("structure", "tier: D\nfamily: modules\ninput_scope: crate")
    names = fixture_data.read_rule()
    held, other = source_path(ALPHA), source_path(ALPHA, "other")
    for path in (held, other):
        fixture_data.write(path, SOURCE)
    tip = fixture_data.start()
    _ = file_finding(fixture_data, structure, held, "held-structure", held_commit=tip)
    fixture_data.write(other, "fn changed() {}\n")
    tip = fixture_data.advance()
    for rule in (structure, names):
        fixture_data.judgment(rule, other, tip)
    selection = selections("modules", "names")
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.kind, ticket.files, ticket.rules) for ticket in tickets] == [
        ("read", (held,), (names,)),
    ], tickets
    return queue_case(fixture_data, selection, tickets, cells, [excluded(structure, held, "held_unchanged_site")])


def edited_held_file(root: Path) -> QueueCase:
    fixture_data = fixture(root, "edited-held-file")
    names = fixture_data.read_rule(scope="crate")
    held, other = source_path(ALPHA), source_path(ALPHA, "other")
    for path in (held, other):
        fixture_data.write(path, SOURCE)
    tip = fixture_data.start()
    _ = file_finding(fixture_data, names, held, "held-file", held_commit=tip)
    fixture_data.write(held, "fn changed() {}\n")
    fixture_data.judgment(names, other, fixture_data.advance())
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.files, ticket.rules) for ticket in tickets] == [((held,), (names,))], tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def all_findings_filed(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for status in ("initial", "unfiled", "open", "closed"):
        fixture_data = fixture(root, f"all-findings-filed-{status}")
        names = fixture_data.read_rule(scope="crate")
        held, other = source_path(ALPHA), source_path(ALPHA, "other")
        for path in (held, other):
            fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        _ = file_finding(fixture_data, names, held, "first", held_commit=tip)
        fixture_data.write(other, "fn changed() {}\n")
        fixture_data.judgment(names, other, fixture_data.advance())
        match status:
            case "unfiled":
                with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
                    pin = next(item.blob for item in rules.load_rules(fixture_data.repo) if item.rule_id == names)
                    _ = ledger.hold(names, held, 1, SOURCE.strip(), "type", "before", "second", pin, "outside")
            case "open" | "closed":
                _ = file_finding(fixture_data, names, held, "second", status=status)
        selection = Selection()
        tickets, cells = python_queue(fixture_data, selection)
        suppressed = status in ("initial", "open")
        assert [ticket.files for ticket in tickets] == ([] if suppressed else [(held,)]), tickets
        exclusions = [excluded(names, held, "held_unchanged_site")] if suppressed else []
        cases.append(queue_case(fixture_data, selection, tickets, cells, exclusions))
    return cases


def partial_structure(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for judged in (False, True):
        fixture_data = fixture(root, f"partial-structure-{judged}")
        structure = fixture_data.rule("structure", "tier: D\nfamily: modules\ncandidates:\n"
                                      + "  kind: regex\n  pattern: sample\n  surface: partial\n  uncovered: Read modules.")
        names = fixture_data.read_rule()
        path = source_path(ALPHA)
        fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        if judged:
            fixture_data.judgment(structure, path, tip)
        selection = selections("modules", "names")
        tickets, cells = python_queue(fixture_data, selection)
        assert all(cell.rule != structure + "#uncovered" for cell in cells), cells
        assert [(ticket.kind, ticket.rules, ticket.files) for ticket in tickets] == [
            ("read", (names,), (path,)) if judged else ("structure", (structure,), (path,)),
        ], tickets
        if not judged:
            assert [(site.path, site.line, site.text) for site in tickets[0].sites] == [
                (path, 1, SOURCE.strip()),
            ], tickets
        exclusions = [] if judged else [excluded(names, path, "blocked_by_structure")]
        cases.append(queue_case(fixture_data, selection, tickets, cells, exclusions))
    return cases


def names_assigned(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for assigned in (False, True):
        fixture_data = fixture(root, f"names-assigned-{assigned}", ("alpha", "beta"))
        structure = fixture_data.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
        names = fixture_data.read_rule()
        pending, other, unrelated = source_path(ALPHA), source_path(ALPHA, "other"), source_path(BETA)
        for path in (pending, other, unrelated):
            fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        for path in (other, unrelated):
            fixture_data.judgment(structure, path, tip)
        if assigned:
            save_open_ticket(fixture_data, PEER, "2001", names, BETA, unrelated)
        selection = replace(selections("modules", "names"), families=("modules",))
        tickets, cells = python_queue(fixture_data, selection)
        assert [(ticket.files, ticket.cells) for ticket in tickets] == [
            ((pending,), ((structure, pending),)),
        ], tickets
        cases.append(queue_case(fixture_data, selection, tickets, cells, []))
    return cases


def structure_pilot(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for pilot in (False, True):
        fixture_data = fixture(root, f"structure-pilot-{pilot}", ("alpha", "beta"))
        _ = fixture_data.read_rule()
        _ = fixture_data.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
        paths = (source_path(ALPHA), source_path(BETA), source_path(BETA, "other"), source_path(BETA, "extra"))
        for path in paths:
            fixture_data.write(path, SOURCE)
        _ = fixture_data.start()
        scope = PilotCrates(frozenset({ALPHA})) if pilot else AllCrates()
        selection = replace(selections("modules"), family_scopes={"modules": AllCrates(), "names": scope})
        tickets, cells = python_queue(fixture_data, selection)
        assert [ticket.crate for ticket in tickets] == ([ALPHA, BETA] if pilot else [BETA, ALPHA]), tickets
        assert {path for ticket in tickets for path in ticket.files} == set(paths), tickets
        cases.append(queue_case(fixture_data, selection, tickets, cells, []))
    return cases


def missing_family(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for types_assigned in (False, True):
        fixture_data = fixture(root, f"missing-family-{types_assigned}", ("alpha", "beta"))
        names = fixture_data.read_rule()
        types = (fixture_data.read_rule("first-types", "types"), fixture_data.read_rule("second-types", "types"))
        _ = fixture_data.rule("structure", "tier: D\nfamily: modules\ninput_scope: file")
        alpha, beta = source_path(ALPHA), source_path(BETA)
        for path in (alpha, beta):
            fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        for rule in types:
            fixture_data.judgment(rule, alpha, tip)
        fixture_data.judgment(names, beta, tip)
        scopes = selections("modules", "names", "types").family_scopes if types_assigned else (
            selections("modules", "names").family_scopes)
        selection = replace(selections("modules"), family_scopes=scopes)
        tickets, cells = python_queue(fixture_data, selection)
        assert [ticket.crate for ticket in tickets] == ([BETA, ALPHA] if types_assigned else [ALPHA, BETA]), tickets
        cases.append(queue_case(fixture_data, selection, tickets, cells, []))
    return cases


def ordinary_order_after_structure(root: Path) -> QueueCase:
    gamma = "crates/gamma"
    fixture_data = fixture(root, "ordinary-order-after-structure", ("alpha", "beta", "gamma"))
    names = fixture_data.read_rule()
    _ = fixture_data.rule("structure", "tier: D\nfamily: modules\ninput_scope: file", "alpha")
    _ = fixture_data.read_rule("types", "types")
    for crate in (ALPHA, BETA, gamma):
        fixture_data.write(source_path(crate), SOURCE)
    fixture_data.judgment(names, source_path(gamma), fixture_data.start())
    fixture_data.write(source_path(gamma), "fn changed() {}\n")
    _ = fixture_data.advance()
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert [(ticket.kind, ticket.crate, ticket.rules) for ticket in tickets] == [
        ("read", gamma, (names,)), ("read", BETA, (names,)),
    ], tickets
    return queue_case(fixture_data, selection, tickets, cells,
                      [excluded(names, source_path(ALPHA), "blocked_by_structure")])


def checkpoint_owned_edits(root: Path) -> QueueCase:
    return checkpoint_selection(root, "checkpoint-owned-edits", outside_change=False)


def checkpoint_outside_edit(root: Path) -> QueueCase:
    return checkpoint_selection(root, "checkpoint-outside-edit", outside_change=True)


def checkpoint_selection(root: Path, name: str, *, outside_change: bool) -> QueueCase:
    fixture_data = fixture(root, name)
    names = fixture_data.read_rule()
    path = source_path(ALPHA)
    fixture_data.write(path, SOURCE)
    start = fixture_data.start()
    pin = next(rule.blob for rule in rules.load_rules(fixture_data.repo) if rule.rule_id == names)
    if outside_change:
        fixture_data.write(path, "fn outside_edit() {}\n")
        base = fixture_data.advance()
    else:
        base = start
    doc = fixture_data.root / "production.md"
    _ = doc.write_text("# Queue checkpoint fixture\n", encoding="utf-8")
    with isolated_staff_file(root / "staff.json", {}):
        owner = recorded_showrunner("queue-fixture", doc)
        holder = fixture_unit_location(owner, "names", fixture_data.repo)
        with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
            if outside_change:
                ledger.record(names, path, start, pin, "clean", ticket="1", worker="fixture",
                              input_scope=style_ledger.DeclaredInputScope.RULE)
            ledger.ticket_add("1", str(holder.id), "read", "names", ALPHA, [path], [names])
            ledger.ticket_assign("1", "main")
            assert ledger.ticket_base("1") == base
            if not outside_change:
                ledger.record(names, path, start, pin, "fixed", ticket="1", worker="fixture",
                              input_scope=style_ledger.DeclaredInputScope.RULE)
                ledger.record(names, path, start, pin, "clean", ticket="other", worker="fixture",
                              input_scope=style_ledger.DeclaredInputScope.RULE)
            fixture_data.write(path, "fn ticket_edit() {}\n")
            checkpoint = fixture_data.commit("Checkpoint the ticket")
            ledger.ticket_checkpoint("1", checkpoint)
            _ = ledger.ticket_merge("1")
    _ = git(fixture_data.repo, "branch", "-f", BRANCH, checkpoint)
    fixture_data.set_tip(checkpoint)
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    expected_state = "stale" if outside_change else "current"
    assert style_ledger.Cell(names, path, ALPHA, "C", "names", expected_state) in cells, cells
    assert ticket_cells(tickets) == ({(names, path)} if outside_change else set()), tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def held_judgment_rule_change(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for status in ("old-open", "old-closed", "new-open"):
        fixture_data = fixture(root, f"held-judgment-rule-change-{status}")
        names = fixture_data.read_rule(scope="crate")
        held, other = source_path(ALPHA), source_path(ALPHA, "other")
        for path in (held, other):
            fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        old_status = "closed" if status == "old-closed" else "open"
        _ = file_finding(fixture_data, names, held, "old", held_commit=tip, status=old_status)
        fixture_data.write(other, "fn changed() {}\n")
        if status == "new-open":
            rule_file = fixture_data.repo / names.removeprefix("local:")
            body = rule_file.read_text(encoding="utf-8")
            _ = rule_file.write_text(body + "\nChange the rule body.\n", encoding="utf-8")
        tip = fixture_data.advance()
        if status == "new-open":
            with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
                _ = ledger.withdraw_superseded({item.rule_id: item for item in rules.load_rules(fixture_data.repo)})
            _ = file_finding(fixture_data, names, held, "new", line=2)
        fixture_data.judgment(names, other, tip)
        selection = Selection()
        tickets, cells = python_queue(fixture_data, selection)
        suppressed = status == "old-open"
        assert [ticket.files for ticket in tickets] == ([] if suppressed else [(held,)]), tickets
        exclusions = [excluded(names, held, "held_unchanged_site")] if suppressed else []
        cases.append(queue_case(fixture_data, selection, tickets, cells, exclusions))
    return cases


def waived_inputs(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for changed in ("unrelated", "file", "rule"):
        fixture_data = fixture(root, f"waived-inputs-{changed}")
        names = fixture_data.read_rule(scope="crate")
        path = source_path(ALPHA)
        fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        pin = git(fixture_data.repo, "rev-parse", f"{tip}:{names.removeprefix('local:')}")
        with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
            finding = ledger.hold(names, path, 1, SOURCE.strip(), "type", "before", "after", pin, "outside")
            ledger.waive_held(finding.finding_id, style_ledger.WaiveByPerson("fixture"))
            ledger.record(names, path, tip, pin, "waived", ticket="outside", worker="fixture")
        match changed:
            case "unrelated":
                fixture_data.write("README.md", "Change an unrelated file.\n")
            case "file":
                fixture_data.write(path, "fn changed() {}\n")
            case "rule":
                rule_path = names.removeprefix("local:")
                body = (fixture_data.repo / rule_path).read_text(encoding="utf-8")
                fixture_data.write(rule_path, body + "\nChange the rule body.\n")
        _ = fixture_data.advance()
        selection = Selection()
        tickets, cells = python_queue(fixture_data, selection)
        assert ticket_cells(tickets) == (set() if changed == "unrelated" else {(names, path)}), tickets
        cases.append(queue_case(fixture_data, selection, tickets, cells, []))
    return cases


def named_reads(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for changed in ("none", "unrelated", "named"):
        fixture_data = fixture(root, f"named-reads-{changed}")
        names = fixture_data.read_rule(scope="crate")
        legacy = fixture_data.read_rule("legacy", scope="crate")
        path, named, unrelated = (source_path(ALPHA, stem) for stem in ("lib", "named", "unrelated"))
        for source in (path, named, unrelated):
            fixture_data.write(source, SOURCE)
        tip = fixture_data.start()
        pin = git(fixture_data.repo, "rev-parse", f"{tip}:{names.removeprefix('local:')}")
        with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
            ledger.record(names, path, tip, pin, "clean", worker="fixture",
                          input_scope=style_ledger.DeclaredInputScope.RULE, reads=(named,))
        fixture_data.judgment(legacy, path, tip)
        if changed != "none":
            fixture_data.write(named if changed == "named" else unrelated, "fn changed() {}\n")
            tip = fixture_data.advance()
        for rule in (names, legacy):
            for source in (named, unrelated):
                fixture_data.judgment(rule, source, tip)
        selection = Selection()
        tickets, cells = python_queue(fixture_data, selection)
        expected = {"none": set(), "unrelated": {(legacy, path)}, "named": {(names, path), (legacy, path)}}
        assert ticket_cells(tickets) == expected[changed], tickets
        cases.append(queue_case(fixture_data, selection, tickets, cells, []))
    return cases


def latest_clean(root: Path) -> QueueCase:
    fixture_data = fixture(root, "latest-clean")
    names = fixture_data.read_rule(scope="crate")
    held, sibling = source_path(ALPHA), source_path(ALPHA, "sibling")
    for path in (held, sibling):
        fixture_data.write(path, SOURCE)
    tip = fixture_data.start()
    proposal = file_finding(fixture_data, names, held, "open", held_commit=tip)
    fixture_data.write(sibling, "fn first_change() {}\n")
    fixture_data.judgment(names, held, fixture_data.advance())
    fixture_data.write(sibling, "fn second_change() {}\n")
    fixture_data.judgment(names, sibling, fixture_data.advance())
    assert "status: open" in proposal.read_text(encoding="utf-8")
    selection = Selection()
    tickets, cells = python_queue(fixture_data, selection)
    assert ticket_cells(tickets) == {(names, held)}, tickets
    return queue_case(fixture_data, selection, tickets, cells, [])


def final_findings(root: Path, *, only_final: bool) -> list[QueueCase]:
    cases: list[QueueCase] = []
    stages = ("all-final",) if only_final else ("waived", "unfiled")
    for stage in stages:
        fixture_data = fixture(root, f"final-findings-{stage}")
        names = fixture_data.read_rule(scope="crate")
        held, sibling = source_path(ALPHA), source_path(ALPHA, "sibling")
        for path in (held, sibling):
            fixture_data.write(path, SOURCE)
        tip = fixture_data.start()
        _ = file_finding(fixture_data, names, held, "open", held_commit=tip)
        pin = git(fixture_data.repo, "rev-parse", f"{tip}:{names.removeprefix('local:')}")
        with style_ledger.Ledger(fixture_data.repo, fixture_data.database) as ledger:
            waived = ledger.hold(names, held, 2, SOURCE.strip(), "type", "before", "waived", pin, "outside")
            ledger.waive_held(waived.finding_id, style_ledger.WaiveByPerson("fixture"))
            if stage != "waived":
                _ = ledger.hold(names, held, 3, SOURCE.strip(), "type", "before", "other", pin, "outside")
        if stage == "all-final":
            with closing(sqlite3.connect(fixture_data.database)) as connection, connection:
                _ = connection.execute("UPDATE held_findings SET state='built' WHERE state='filed'")
                _ = connection.execute("UPDATE held_findings SET state='withdrawn' WHERE state='unfiled'")
        fixture_data.write(sibling, "fn changed() {}\n")
        fixture_data.judgment(names, sibling, fixture_data.advance())
        selection = Selection()
        tickets, cells = python_queue(fixture_data, selection)
        assert ticket_cells(tickets) == (set() if stage == "waived" else {(names, held)}), tickets
        exclusions = [excluded(names, held, "held_unchanged_site")] if stage == "waived" else []
        cases.append(queue_case(fixture_data, selection, tickets, cells, exclusions))
    return cases


def widened_and_reference_paths(root: Path) -> list[QueueCase]:
    cases: list[QueueCase] = []
    for owner in (PEER, UNIT):
        fixture_data = fixture(root, f"widened-and-reference-paths-{owner}")
        names = fixture_data.read_rule()
        source, widened, reference, free = (source_path(ALPHA, stem) for stem in ("lib", "widened", "reference", "free"))
        for path in (source, widened, reference, free):
            fixture_data.write(path, SOURCE)
        _ = fixture_data.start()
        save_open_ticket(fixture_data, owner, "1", names, ALPHA, source,
                         extra_paths=((widened, "widened path"), (reference, "reference update")))
        selection = Selection()
        tickets, cells = python_queue(fixture_data, selection)
        blocked = (source, widened, reference) if owner == PEER else ()
        expected = {(names, path) for path in (source, widened, reference, free) if path not in blocked}
        assert ticket_cells(tickets) == expected, tickets
        exclusions = [excluded(names, path, "busy", holder="open_ticket") for path in blocked]
        cases.append(queue_case(fixture_data, selection, tickets, cells, exclusions))
    return cases


def main(root: Path, group: str) -> None:
    if group in {"checkpoint-owned-edits", "checkpoint-outside-edit", "restored-rule-body", "held-judgment-rule-change"}:
        os.environ.update(copies_environment(root))
    match group:
        case "ordering":
            cases = [ordering(root), first_files(root), listed(root), name_bindings(root)]
        case "slices":
            cases = [read_slices(root), structure_slices(root), judged_at_base(root), absent_at_base(root)]
        case "exclusions":
            held = fixture(root, "held-unchanged-site")
            cases = [held_site(held, held.proposals / "held.md"), rank_wait(root),
                     blocked_by_structure(root), out_of_scope(root)]
        case "busy-and-empty":
            cases = [busy(root), unavailable(root), *empty_cases(root)]
        case "relative-proposal":
            cases = [held_site(fixture(root, "relative-proposal"), Path("proposals/held.md"))]
        case "compact-status-list":
            held = fixture(root, "held-compact-status-list")
            cases = [held_site(held, held.proposals / "held.md", status="status:\n  -open\n")]
        case "branch-point":
            cases = [release_branch_point(root)]
        case "missing-pushed-branch":
            cases = [missing_pushed_branch(root)]
        case "first-files-before-stale":
            cases = [first_files_before_stale(root)]
        case "first-files-without-pending":
            cases = [first_files_without_pending(root)]
        case "same-stem-rules":
            cases = [same_stem_rules(root)]
        case "shell-sites":
            cases = [shell_sites(root)]
        case "whole-listed-files":
            cases = whole_listed_files(root)
        case "ordinary-name-bindings":
            cases = [ordinary_name_bindings(root)]
        case "grouped-read-rules":
            cases = [grouped_read_rules(root)]
        case "stale-read-order":
            cases = [stale_read_order(root)]
        case "non-open-proposals":
            cases = non_open_proposals(root)
        case "never-held-stale-cell":
            cases = [never_held_stale_cell(root)]
        case "current-other-family":
            cases = [current_other_family(root)]
        case "rank-after-judgment":
            cases = rank_after_judgment(root)
        case "stale-structure-at-base":
            cases = [stale_structure_at_base(root)]
        case "pending-structure-pairs":
            cases = pending_structure_pairs(root)
        case "restored-rule-body":
            cases = [restored_rule_body(root)]
        case "held-structure":
            cases = [held_structure(root)]
        case "edited-held-file":
            cases = [edited_held_file(root)]
        case "all-findings-filed":
            cases = all_findings_filed(root)
        case "partial-structure":
            cases = partial_structure(root)
        case "names-assigned":
            cases = names_assigned(root)
        case "structure-pilot":
            cases = structure_pilot(root)
        case "missing-family":
            cases = missing_family(root)
        case "ordinary-order-after-structure":
            cases = [ordinary_order_after_structure(root)]
        case "checkpoint-owned-edits":
            cases = [checkpoint_owned_edits(root)]
        case "checkpoint-outside-edit":
            cases = [checkpoint_outside_edit(root)]
        case "held-judgment-rule-change":
            cases = held_judgment_rule_change(root)
        case "waived-inputs":
            cases = waived_inputs(root)
        case "named-reads":
            cases = named_reads(root)
        case "latest-clean":
            cases = [latest_clean(root)]
        case "waived-and-filed":
            cases = final_findings(root, only_final=False)
        case "only-final-findings":
            cases = final_findings(root, only_final=True)
        case "widened-and-reference-paths":
            cases = widened_and_reference_paths(root)
        case _:
            raise ValueError(f"unknown queue case group {group}")
    print(json.dumps(cases, ensure_ascii=False, sort_keys=True))


if __name__ == "__main__":
    main(Path(sys.argv[1]), sys.argv[2])
