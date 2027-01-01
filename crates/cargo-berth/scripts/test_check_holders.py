"""Run from the repository root.

python3 -B crates/cargo-berth/scripts/test_check_holders.py
"""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from time import perf_counter
from typing import TYPE_CHECKING, TypedDict, cast
import unittest
from unittest.mock import patch

if TYPE_CHECKING:
    from . import check_holders
else:
    import check_holders


class Actor(TypedDict):
    run: str
    worktree: str


class Event(TypedDict, total=False):
    current_root: str
    current_worktree_id: str
    current_worktree_root: str
    op: str
    reservation_id: str
    actor: Actor
    worktree_root: str


def claim(name: str, root: Path, run: str = "one") -> Event:
    return Event(op="claim", reservation_id=name, actor=Actor(run=run, worktree="id"),
                 worktree_root=str(root))


def fixture(base: Path, case: str) -> Path:
    env = {"PATH": os.environ["PATH"], "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_CONFIG_GLOBAL": os.devnull, "HOME": str(base)}
    repo = base / "repo"
    root = base / "linked"
    _ = subprocess.run(["git", "init", "-q", str(repo)], env=env, check=True)
    _ = subprocess.run(["git", "-C", str(repo), "worktree", "add", "-q",
                        "--orphan", str(root)], env=env, check=True)
    common = repo / ".git"
    admin = common / "worktrees" / root.name
    ledger = common / "cargo-berth"
    link = ledger / "worktrees" / root.name
    link.parent.mkdir(parents=True)
    events = [claim("b", repo if case == "main" else root)]
    if case == "moved":
        old = claim("b", base / "old")
        old["actor"] = Actor(run="one", worktree="old")
        events = [old, Event(op="rebind_worktree", reservation_id="b",
                             current_worktree_id="id", current_worktree_root=str(base / "middle")),
                  Event(op="relocate_worktree", reservation_id="b", current_root=str(root))]
    if case == "ended":
        events.extend([claim("a", base / "old"), Event(op="release", reservation_id="a")])
    if case.startswith("reused path"):
        old = claim("a", root)
        old["actor"] = Actor(run="one", worktree="old")
        events.append(old)
        if case == "reused path with Git":
            _ = (admin / "cargo-berth-worktree-id").write_text("id")
            _ = (admin / "cargo-berth-run-id").write_text("one")
    if case == "mixed layouts":
        events.append(claim("c", root, "two"))
    if case == "absent then healthy":
        events.append(claim("a", base / "missing"))
    if case in ("two runs", "two runs with conflict"):
        events.extend([claim("c", root, "two"), claim("d", root, "two")])
    _ = (ledger / "journal.ndjson").write_text(
        "".join(json.dumps(event) + "\n" for event in events), encoding="utf-8")
    if case in ("unfinished release", "partial bytes"):
        with (ledger / "journal.ndjson").open("ab") as journal:
            _ = journal.write(b'{"op":"release","reservation_id":"b"}'
                              if case == "unfinished release" else b'{"op":"\xe2')
    if case == "main":
        entry = ledger / "main-worktree"
        entry.mkdir()
        _ = (entry / "identity.json").write_text(json.dumps({"id": "id", "mark": "Main"}))
        _ = (entry / "run-id").write_text("one")
        return common
    if case in ("install 27 Git", "two runs with conflict"):
        _ = (admin / "cargo-berth-run-id").write_text("two" if case.startswith("two") else "one")
    if case.startswith("install 27"):
        _ = (admin / "cargo-berth-worktree-id").write_text("id")
        if case == "install 27 empty Git identity":
            _ = (admin / "cargo-berth-worktree-id").write_text("")
        if case == "install 27 denied marker":
            link.mkdir()
        if case == "install 27 other entries":
            (ledger / "checkouts").mkdir()
        if case == "install 27 folder":
            link.mkdir()
            _ = (link / "run-id").write_text("one")
        return common

    reg = admin / "commondir"
    stamp = 1700000000000000000 if case == "whole second" else 1700000000123456789
    os.utime(reg, ns=(stamp, stamp))
    meta = reg.stat()
    sec, ns = divmod(meta.st_mtime_ns, 10**9)
    entry = ledger / "checkouts" / f"1-000000002-{meta.st_ino}"
    if case.startswith("old folder identity"):
        if case.endswith("empty entry"):
            entry.mkdir(parents=True)
        link.mkdir()
        identity = {"id": "id", "mark": {"Linked": {"seconds": sec, "nanoseconds": ns}}}
        _ = (link / "identity.json").write_text(json.dumps(identity))
        _ = (admin / "cargo-berth-run-id").write_text("one")
        return common
    if case == "entry is a file":
        entry.parent.mkdir(parents=True)
        entry.touch()
        return common
    entry.mkdir(parents=True)
    target = "wrong" if case == "wrong link" else entry.name
    if case in ("damaged old entry", "damaged current entry"):
        damaged = entry.parent / f"1-000000001-{meta.st_ino}"
        damaged.mkdir()
        if case == "damaged current entry":
            entry, damaged = damaged, entry
        _ = (damaged / "identity.json").write_text("{}")
    if case == "mixed layouts":
        link.mkdir()
        _ = (link / "run-id").write_text("two")
    else:
        link.symlink_to("../checkouts/" + target)
    mark = ({"Linked": {"seconds": sec, "nanoseconds": ns}} if ns else
            {"LinkedWholeSecond": {"seconds": sec, "inode": meta.st_ino}})
    identity = {"id": "id", "mark": mark}
    _ = (entry / "identity.json").write_text(json.dumps(identity))
    if case == "empty identity object":
        _ = (entry / "identity.json").write_text("{}")
    if case == "damaged identity":
        _ = (entry / "identity.json").write_text("{")
    if case == "unreadable identity":
        _ = (entry / "identity.json").write_bytes(b"\xff")
    marker = entry / "run-id"
    if not case.startswith("reused path") and case not in ("missing marker", "whole second", "Git retry"):
        _ = marker.write_text("one")
    if case == "unreadable marker":
        _ = marker.write_bytes(b"\xff")
    if case == "failed discovery":
        _ = (root / ".git").write_text("invalid registration")
    return common


class HolderTests(unittest.TestCase):
    def test_open_runs(self) -> None:
        cases = [
            ("healthy", 0, [True], 1, (0, 0, 0, 0)),
            ("damaged old entry", 0, [True], 1, (0, 0, 0, 0)),
            ("damaged current entry", 3, [False], 1, (0, 0, 0, 1)),
            ("main", 0, [True], 1, (0, 0, 0, 0)),
            ("moved", 0, [True], 1, (0, 0, 0, 0)),
            ("ended", 0, [True], 1, (0, 0, 0, 0)),
            ("unfinished release", 0, [True], 1, (0, 0, 0, 0)),
            ("partial bytes", 0, [True], 1, (0, 0, 0, 0)),
            ("mixed layouts", 3, [True, True], 2, (0, 0, 0, 0)),
            ("whole second", 3, [False], 1, (1, 0, 0, 0)),
            ("install 27 other entries", 3, [False], 1, (1, 0, 0, 0)),
            ("reused path", 3, [False, False], 2, (2, 0, 0, 0)),
            ("reused path with Git", 3, [False, True], 2, (1, 0, 0, 0)),
            ("Git retry", 3, [True], 1, (0, 0, 0, 0)),
            ("old folder identity", 3, [True], 1, (0, 0, 0, 0)),
            ("old folder identity with empty entry", 3, [True], 1, (0, 0, 0, 0)),
            ("failed discovery", 3, [False], 1, (0, 0, 0, 1)),
            ("install 27 Git", 3, [True], 1, (0, 0, 0, 0)),
            ("install 27 folder", 3, [True], 1, (0, 0, 0, 0)),
            ("install 27 denied marker", 3, [False], 1, (0, 0, 0, 1)),
            ("install 27 empty Git identity", 3, [False], 1, (0, 0, 0, 1)),
            ("install 27 removed Git identity", 3, [False], 1, (1, 0, 0, 0)),
            ("empty identity object", 3, [False], 1, (0, 0, 0, 1)),
            ("install 27 missing marker", 3, [False], 1, (1, 0, 0, 0)),
            ("two runs", 0, [True, False, False], 2, (0, 1, 0, 0)),
            ("two runs with conflict", 2, [True, True, True], 2, (0, 0, 0, 0)),
            ("absent then healthy", 3, [False, True], 2, (0, 0, 1, 0)),
            ("wrong link", 3, [True], 1, (0, 0, 0, 0)),
            ("damaged identity", 3, [False], 1, (0, 0, 0, 1)),
            ("unreadable identity", 3, [False], 1, (0, 0, 0, 1)),
            ("entry is a file", 3, [False], 1, (0, 0, 0, 1)),
            ("unreadable marker", 3, [False], 1, (0, 0, 0, 1)),
            ("missing marker", 3, [False], 1, (1, 0, 0, 0)),
        ]
        for case, expected, markers, count, missing in cases:
            with self.subTest(case=case), TemporaryDirectory() as folder:
                start = perf_counter()
                common = fixture(Path(folder).resolve(), case)
                out, err = StringIO(), StringIO()
                optional = check_holders.optional
                lstat = Path.lstat

                def metadata(path: Path) -> os.stat_result:
                    if case == "install 27 denied marker" and path.name == "run-id":
                        raise PermissionError(str(path))
                    result = lstat(path)
                    if case == "install 27 removed Git identity" and path.name == "cargo-berth-worktree-id":
                        path.unlink()
                    return result

                def publish(path: Path) -> str | None:
                    if case == "Git retry" and path.name == "run-id":
                        _ = (common / "worktrees/linked/cargo-berth-run-id").write_text("one")
                    value = optional(path)
                    if case == "two runs" and path.name == "run-id":
                        _ = path.write_text("two")
                    return value

                discover = patch.object(check_holders, "git_directory", wraps=check_holders.git_directory)
                with discover as calls, patch.object(check_holders, "optional", publish), \
                        patch.object(Path, "lstat", metadata):
                    with redirect_stdout(out), redirect_stderr(err):
                        status = check_holders.main(common)
                    self.assertEqual(calls.call_count, 1)
                rows = [cast(check_holders.Row, json.loads(line)) for line in out.getvalue().splitlines()]
                self.assertEqual(status, expected, rows)
                self.assertEqual([r["marker"] for r in rows], markers)
                none, another, absent, unreadable = missing
                self.assertEqual(err.getvalue(),
                                 f"open runs {count}, without a marker {sum(missing)}: "
                                 + f"no marker {none}, another run has the marker {another}, "
                                 + f"absent checkout {absent}, not readable {unreadable}\n")
                for row in rows:
                    git = {"reused path with Git": "one", "install 27 Git": "one", "Git retry": "one",
                           "old folder identity": "one", "old folder identity with empty entry": "one",
                           "two runs with conflict": "two"}.get(case)
                    self.assertEqual(row["git"], git)
                    saved = expected in (0, 2) or case in ("mixed layouts", "install 27 folder", "wrong link")
                    if case == "absent then healthy":
                        saved = row["reservation"] == "b"
                    self.assertEqual(row["entry"], "one" if saved else None)
                    match = (not case.startswith(("install 27", "old folder identity"))
                             and case not in ("whole second", "failed discovery", "damaged identity",
                                              "unreadable identity", "empty identity object",
                                              "damaged current entry", "entry is a file"))
                    if case.startswith("reused path") or case == "absent then healthy":
                        match = row["reservation"] == "b"
                    self.assertEqual(row["identity_match"], match)
                    ok = expected == 0 or (case == "absent then healthy" and row["marker"])
                    self.assertEqual(row["result"], "OK" if ok else "STOP")
                    self.assertEqual(row["conflict"], expected == 2)
                    if not ok or not row["marker"]:
                        self.assertTrue(row.get("reason"))
                results = ", ".join(r["result"] for r in rows)
                print(f"{case} ({perf_counter()-start:.3f}s) {results}, exit {status}, {err.getvalue().strip()}")


if __name__ == "__main__":
    _ = unittest.main()
