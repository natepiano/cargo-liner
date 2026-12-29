"""Restore a recorded Python fixture under the private directory of one Rust test."""

from contextlib import closing, contextmanager
import base64
import gzip
import json
import os
from pathlib import Path
import pwd
import socket
import sqlite3
import sys


@contextmanager
def fixture_writer(path: Path):
    """Skip disk syncs because each test restores its own database."""
    with closing(sqlite3.connect(path)) as db:
        db.execute("PRAGMA synchronous=OFF").close()
        yield db


def relocate_manifest(root, files):
    """Git hashes the absolute workspace member. Rebuild the commit under this test directory."""
    import subprocess

    repo = root / "repo"
    env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
               GIT_AUTHOR_EMAIL="fixture@example.invalid", GIT_COMMITTER_EMAIL="fixture@example.invalid")

    def git(*args, data=None):
        return subprocess.check_output(["git", "-C", repo, *args], env=env, input=data).strip()

    ledger = root / "absolute member in the request repository.sqlite"
    if ledger.name not in files:
        return
    with fixture_writer(ledger) as db, db:
        tip, = db.execute("SELECT tip FROM sync").fetchone()
        source = git("show", tip + ":Cargo.toml").decode()
        old = json.loads(source.split("=", 1)[1])[0]
        manifest = source.replace(old, str(repo / "crates/a/b")) + "\n"
        blob = git("hash-object", "-w", "--stdin", data=manifest.encode())
        entries = git("ls-tree", tip).splitlines()
        tree = git("mktree", data=b"\n".join(
            b"100644 blob " + blob + b"\tCargo.toml" if item.endswith(b"\tCargo.toml") else item
            for item in entries) + b"\n")
        updated = git("commit-tree", tree, "-p", tip + "^", "-m", ledger.stem)
        db.execute("UPDATE sync SET tip=?", (updated.decode(),))


def relocate_staff(root, name, data):
    """Keep fixture worktrees local and the simulated staff authority remote."""
    local, other = ("darwin", "linux") if sys.platform == "darwin" else ("linux", "darwin")
    machine = "mac" if local == "darwin" else "natedev"
    for relative, entry in data["files"].items():
        path = Path(relative)
        if path.name in {"staff.json", "staff-snapshot.json"}:
            entry[1] = entry[1].replace('"machine": "natedev"', f'"machine": "{machine}"')
        if name == "next/remote-staff" and path.name == "machines.conf":
            platforms = f"natedev.platform={other}\nmac.platform={local}\n"
            if path.parts[0] == "host-override-uses-natedev":
                host = socket.gethostname().partition(".")[0]
                platforms = (f"natedev.platform={local}\nmac.platform={other}\n"
                             f"natedev.platform.{host}={other}\nmac.platform.{host}={local}\n")
            entry[1] = entry[1].split("natedev.platform=", 1)[0] + platforms
    if name == "next/remote-staff":
        for case in data["reply"]:
            if case["name"] == "named-home-remote-staff-config":
                account = pwd.getpwuid(os.getuid())
                config = root / case["name"] / "config"
                relative = os.path.relpath(config.resolve(), Path(account.pw_dir).resolve())
                case["staff_source"]["remote_named_home"] = f"~{account.pw_name}/{relative}"


def restore_decisions(cases):
    shared = json.loads((Path(__file__).resolve().parents[1] / "fixed/decisions.json").read_bytes())
    for case in cases:
        for stage in ("before", "after"):
            files = case.get(stage, {}).get("decision_files", {})
            for path, value in files.items():
                if value is None:
                    continue
                if isinstance(value, dict) and "shared" in value:
                    value = shared[value["shared"]]
                content = value.encode() if isinstance(value, str) else base64.b64decode(value["base64"])
                files[path] = list(content)


def case_entries(cases):
    """The tests always use repo, even when a case has a separate checkout."""
    entries = {"repo"}
    for case in cases:
        for key in ("ledger", "checkout", "rules"):
            if key in case:
                entry = case[key].split("/", 1)[0]
                entries.add(entry)
                if key == "ledger" and entry == case[key]:
                    entries.update((entry + "-wal", entry + "-shm"))
    return entries


def select_cases(data, names):
    """Omit only top-level entries that other cases name and no selected case names."""
    cases = data["reply"]
    requested = set(names)
    selected = [case for case in cases if case["name"] in requested]
    missing = requested.difference(case["name"] for case in selected)
    if missing:
        raise ValueError(f"Unknown cases: {sorted(missing)}")
    omitted = case_entries(cases) - case_entries(selected)
    data["files"] = {path: entry for path, entry in data["files"].items()
                     if path.split("/", 1)[0] not in omitted}
    data["reply"] = selected


def restore(root, name, names=()):
    snapshot = Path(__file__).resolve().parents[1] / "fixed" / (name + ".json.gz")
    with gzip.open(snapshot, "rt", encoding="utf-8") as source:
        data = json.loads(source.read().replace("@FIXTURE@", json.dumps(str(root))[1:-1]))
    if name != "ledger_read/oracle":
        reply = snapshot.with_suffix("").read_text(encoding="utf-8")
        data["reply"] = json.loads(reply.replace("@FIXTURE@", json.dumps(str(root))[1:-1]))
    if not data["reply"] and name != "ledger_read/oracle":
        raise ValueError(f"No reply in {name}")
    if names:
        select_cases(data, names)
    if name.startswith("next/"):
        restore_decisions(data["reply"])
        relocate_staff(root, name, data)
    resolved_root = root.resolve()
    links = []
    for relative, (kind, value) in data["files"].items():
        entry = Path(relative)
        path = root / entry
        if ".." in entry.parts or not path.resolve().is_relative_to(resolved_root):
            raise ValueError(relative)
        match kind:
            case "directory":
                path.mkdir(exist_ok=True)
            case "fifo":
                os.mkfifo(path)
            case "text" | "executable":
                path.write_bytes(value.encode())
                if kind == "executable":
                    path.chmod(0o700)
            case "bytes":
                path.write_bytes(base64.b64decode(value))
            case "sql":
                with fixture_writer(path) as db:
                    db.executescript(value)
            case "link":
                links.append((path, value))
            case _:
                raise ValueError(kind)
    for path, target in links:
        path.symlink_to(target)
    if name == "sites/structure_oracle":
        relocate_manifest(root, data["files"])
    print(json.dumps(data["reply"]))


if __name__ == "__main__":
    restore(Path(sys.argv[1]), sys.argv[2], sys.argv[3:])
