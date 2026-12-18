"""Restore a recorded Python fixture under the private directory of one Rust test."""

from contextlib import closing
import base64
import gzip
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys


def relocate_manifest(root):
    """Git hashes the absolute workspace member. Rebuild the commit under this test directory."""
    repo = root / "repo"
    env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
               GIT_AUTHOR_NAME="Fixture", GIT_COMMITTER_NAME="Fixture",
               GIT_AUTHOR_EMAIL="fixture@example.invalid", GIT_COMMITTER_EMAIL="fixture@example.invalid")

    def git(*args, data=None):
        return subprocess.check_output(["git", "-C", repo, *args], env=env, input=data).strip()

    ledger = root / "absolute member in the request repository.sqlite"
    with closing(sqlite3.connect(ledger)) as db, db:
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


def restore(root, name):
    snapshot = Path(__file__).resolve().parents[1] / "fixed" / (name + ".json.gz")
    with gzip.open(snapshot, "rt", encoding="utf-8") as source:
        data = json.loads(source.read().replace("@FIXTURE@", json.dumps(str(root))[1:-1]))
    if not data["reply"] and name != "ledger_read/oracle":
        raise ValueError(f"No reply in {name}")
    links = []
    for relative, (kind, value) in data["files"].items():
        path = root / relative
        if not path.resolve().is_relative_to(root.resolve()) or ".." in Path(relative).parts:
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
                with closing(sqlite3.connect(path)) as db:
                    db.executescript(value)
            case "link":
                links.append((path, value))
            case _:
                raise ValueError(kind)
    for path, target in links:
        path.symlink_to(target)
    if name == "sites/structure_oracle":
        relocate_manifest(root)
    print(json.dumps(data["reply"]))


if __name__ == "__main__":
    restore(Path(sys.argv[1]), sys.argv[2])
