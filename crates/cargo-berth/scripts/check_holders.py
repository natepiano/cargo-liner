"""Read open reservations. Pass the common Git directory as the only argument."""

from __future__ import annotations

from collections import Counter
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
from typing import Callable, TypedDict, cast


class Claim(TypedDict):
    run: str
    holder: str
    checkout: str


class Diagnostic(TypedDict, total=False):
    reason: str
    legacy: str


class Observation(Diagnostic):
    git: str | None
    entry: str | None
    identity_match: bool
    conflict: bool
    result: str


class Row(Claim, Observation):
    reservation: str
    marker: bool


def field(record: object, key: str) -> str:
    if isinstance(record, dict):
        value = cast(dict[str, object], record).get(key)
        if isinstance(value, str) and value:
            return value
    raise ValueError(f"invalid journal field {key}")


def reservations(ledger: Path) -> dict[str, Claim]:
    active: dict[str, Claim] = {}
    with (ledger / "journal.ndjson").open("rb") as journal:
        for line in journal:
            if not line.endswith(b"\n"):
                break
            event = cast(dict[str, object], json.loads(line.decode("utf-8")))
            op = field(event, "op")
            if op == "claim":
                actor = event["actor"]
                active[field(event, "reservation_id")] = Claim(
                    run=field(actor, "run"), holder=field(actor, "worktree"),
                    checkout=field(event, "worktree_root"))
            elif op in ("checkpoint", "release", "integrate_absent_holder"):
                _ = active.pop(field(event, "reservation_id"), None)
            elif op in ("rebind_worktree", "relocate_worktree"):
                claim = active.get(field(event, "reservation_id"))
                if claim is None:
                    continue
                if op == "rebind_worktree":
                    claim["holder"] = field(event, "current_worktree_id")
                    claim["checkout"] = field(event, "current_worktree_root")
                else:
                    claim["checkout"] = field(event, "current_root")
    return active


def optional(path: Path) -> str | None:
    try:
        mode = path.lstat().st_mode
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(mode):
        raise ValueError(f"invalid file {path}")
    return path.read_text(encoding="utf-8").strip()


def git_directory(common: Path, root: str) -> Path:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(LC_ALL="C", GIT_OPTIONAL_LOCKS="0")
    result = subprocess.run(
        ["git", "-C", root, "rev-parse", "--show-toplevel", "--absolute-git-dir",
         "--path-format=absolute", "--git-common-dir"],
        env=env, capture_output=True, text=True, encoding="utf-8")
    if result.returncode:
        raise ValueError(result.stderr.strip() or f"cannot read checkout {root}")
    top, directory, shared = result.stdout.rstrip("\n").split("\n")
    if top != root:
        raise ValueError(f"wrong checkout {root}")
    admin = Path(directory)
    if (Path(shared).resolve(strict=True) != common
            or (admin != common and admin.parent != common / "worktrees")):
        raise ValueError(f"wrong repository {root}")
    return admin


class IdentityMismatch(ValueError):
    """The available records do not identify a unique entry for the holder."""


def matches(entry: Path, holder: str, mark: object) -> bool:
    if not stat.S_ISDIR(entry.lstat().st_mode):
        raise ValueError(f"invalid entry {entry}")
    record = optional(entry / "identity.json")
    if record is None:
        return False
    identity = cast(object, json.loads(record))
    if not isinstance(identity, dict) or "mark" not in identity:
        raise ValueError(f"invalid identity {entry}")
    saved_id = cast(dict[str, object], identity).get("id")
    if not isinstance(saved_id, str) or not saved_id:
        raise ValueError(f"invalid identity {entry}")
    return identity == {"id": holder, "mark": mark}


def linked_entry(ledger: Path, admin: Path, holder: str,
                 legacy: Path | None) -> tuple[Path | None, bool, Exception | None]:
    reg = admin / "commondir"
    meta = reg.lstat()
    if not stat.S_ISREG(meta.st_mode):
        raise ValueError(f"invalid registration {reg}")
    seconds, ns = divmod(meta.st_mtime_ns, 10**9)
    mark = ({"Linked": {"seconds": seconds, "nanoseconds": ns}} if ns else
            {"LinkedWholeSecond": {"seconds": seconds, "inode": meta.st_ino}})
    suffix = f"-{meta.st_ino}"
    try:
        entries = [p for p in (ledger / "checkouts").iterdir() if p.name.endswith(suffix)]
    except FileNotFoundError:
        entries = []
    candidates: list[Path] = []
    damage: Exception | None = None
    for entry in entries:
        try:
            if matches(entry, holder, mark):
                candidates.append(entry)
        except FileNotFoundError:
            continue
        except (OSError, ValueError, RuntimeError, OverflowError) as error:
            damage = error
    if not candidates and damage is not None:
        raise damage
    if (not candidates and legacy is not None and ns
            and all(optional(p / "identity.json") is None for p in entries)
            and matches(legacy, holder, mark)):
        return None, False, None
    if len(candidates) != 1:
        raise IdentityMismatch(f"{len(candidates)} matching entries for {reg}")
    return candidates[0], ns == 0, damage


class Checkout(TypedDict):
    admin: Path | None
    error: str
    absent: bool


def discover(common: Path, root: str) -> Checkout:
    try:
        try:
            _ = Path(root).stat()
        except FileNotFoundError as error:
            return Checkout(admin=None, error=str(error), absent=True)
        return Checkout(admin=git_directory(common, root), error="", absent=False)
    except (OSError, ValueError, RuntimeError, OverflowError) as error:
        return Checkout(admin=None, error=str(error), absent=False)


def inspect_entry(common: Path, admin: Path, holder: str, row: Observation, faults: list[str],
                  read_marker: Callable[[Path], str | None], use_legacy: bool) -> bool | None:
    ledger = common / "cargo-berth"
    if "/" in holder:
        raise IdentityMismatch("invalid holder ID")
    marker = "run-" + holder
    whole = False
    if admin == common:
        entry = ledger / "main-worktree"
        if not matches(entry, holder, "Main"):
            raise IdentityMismatch(f"wrong identity {entry}")
    else:
        link = ledger / "worktrees" / admin.name
        try:
            mode = link.lstat().st_mode
        except FileNotFoundError:
            mode = 0
        if stat.S_ISDIR(mode):
            faults.append("layout of install 27")
            old = read_marker(link / marker)
            if old is not None:
                row["legacy"] = old
                row["entry"] = old
        legacy = link if use_legacy and stat.S_ISDIR(mode) else None
        entry, whole, damage = linked_entry(ledger, admin, holder, legacy)
        if entry is None:
            return None
        try:
            confirmed = (stat.S_ISLNK(mode) and os.readlink(link) == "../checkouts/" + entry.name
                         and link.resolve(strict=True) == entry)
        except FileNotFoundError:
            if damage is not None:
                raise damage
            raise
        if not confirmed:
            if damage is not None:
                raise damage
            if not stat.S_ISDIR(mode):
                faults.append(f"wrong link {link}")
    saved = read_marker(entry / marker)
    if saved is not None:
        row["entry"] = saved
    return whole


def checkout_identity(common: Path, admin: Path, holder: str, row: Observation, faults: list[str],
                      read_marker: Callable[[Path], str | None]) -> tuple[str | None, bool]:
    readable = True
    try:
        git_id = optional(admin / "cargo-berth-worktree-id")
        if git_id == "":
            raise ValueError("empty Git identity")
    except FileNotFoundError:
        git_id = None
    except (OSError, ValueError) as error:
        faults.append(str(error))
        git_id = ""
        readable = False
    try:
        whole = inspect_entry(common, admin, holder, row, faults, read_marker, git_id is None)
        if whole is None:
            # Only the old folder identifies this holder.
            return holder, readable
        if git_id not in (None, holder) or (whole and git_id is None):
            faults.append("wrong or missing Git identity")
        else:
            row["identity_match"] = True
        return (holder if git_id is None else git_id), readable
    except (FileNotFoundError, IdentityMismatch) as error:
        faults.append(str(error))
        return git_id, readable
    except (OSError, ValueError, RuntimeError, OverflowError) as error:
        faults.append(str(error))
        return git_id, False


def observe(common: Path, checkout: Checkout, holder: str,
            runs: set[str]) -> tuple[Observation, set[str], bool]:
    row = Observation(git=None, entry=None, identity_match=False, conflict=False, result="STOP")
    faults: list[str] = []
    admin = checkout["admin"]
    if admin is None:
        row["reason"] = checkout["error"]
        return row, set(), False
    readable = True

    def read_marker(path: Path) -> str | None:
        nonlocal readable
        try:
            return optional(path)
        except FileNotFoundError:
            return None
        except (OSError, ValueError) as error:
            faults.append(str(error))
            try:
                _ = path.lstat()
            except FileNotFoundError:
                return None
            except (OSError, ValueError):
                pass
            readable = False
            return None

    git_path = admin / "cargo-berth-run-id"
    row["git"] = read_marker(git_path)
    owner, identity_readable = checkout_identity(common, admin, holder, row, faults, read_marker)
    if row["git"] is None and row["entry"] is None:
        row["git"] = read_marker(git_path)
    git, saved = row["git"], row["entry"]
    sources = (git if owner == holder else None, saved, row.get("legacy"))
    marked = {run for run in runs if run in sources}
    if faults:
        row["reason"] = ", ".join(faults)
    elif git != saved and git in runs and saved in runs:
        row["conflict"] = True
        row["reason"] = "conflicting active markers"
    elif git is not None:
        row["reason"] = "Git marker remains"
    elif saved not in runs:
        row["reason"] = "no marker for an open run"
    else:
        row["result"] = "OK"
    return row, marked, readable and identity_readable


def main(common: Path) -> int:
    try:
        common = common.resolve(strict=True)
        active = reservations(common / "cargo-berth")
    except (OSError, ValueError, KeyError, RuntimeError, OverflowError) as error:
        print(f"STOP cannot read journal: {error}", file=sys.stderr)
        return 3
    groups: dict[tuple[str, str], set[str]] = {}
    for claim in active.values():
        groups.setdefault((claim["checkout"], claim["holder"]), set()).add(claim["run"])
    status = 0
    checkouts: dict[str, Checkout] = {}
    observations: dict[tuple[str, str], tuple[Observation, set[str]]] = {}
    counts: Counter[str] = Counter()
    total = 0
    for key, runs in groups.items():
        root, holder = key
        if root not in checkouts:
            checkouts[root] = discover(common, root)
        checkout = checkouts[root]
        info, marked, readable = observe(common, checkout, holder, runs)
        observations[key] = info, marked
        if info["result"] == "STOP":
            status = max(status, 2 if info["conflict"] else 3)
        total += len(runs)
        missing = len(runs) - len(marked)
        if checkout["absent"]:
            counts["absent"] += missing
        elif not readable:
            counts["unreadable"] += missing
        elif marked:
            counts["another"] += missing
        else:
            counts["none"] += missing

    for reservation, claim in sorted(active.items()):
        info, marked = observations[claim["checkout"], claim["holder"]]
        row = Row(**claim, **info, reservation=reservation, marker=claim["run"] in marked)
        if row["result"] == "OK" and not row["marker"]:
            row["reason"] = "another open run of this checkout has the marker"
        print(json.dumps(row))
    print(f"open runs {total}, without a marker {sum(counts.values())}: "
          + f"no marker {counts['none']}, another run has the marker {counts['another']}, "
          + f"absent checkout {counts['absent']}, not readable {counts['unreadable']}",
          file=sys.stderr)
    return status


if __name__ == "__main__":
    sys.exit(main(Path(sys.argv[1])))
