"""Run python3 record.py CLAUDE_CHECKOUT [suite/group ...] with the original Python writer."""

import base64
from contextlib import closing
import gzip
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tarfile
import tempfile

TESTS = Path(__file__).resolve().parent
PYTHON_WRITER = "21e700fb7222c1c4f09cdfae78615a58dbad9bf1"
MARKER = "@FIXTURE@"


def capture(root, stdout):
    files = {}
    for path in sorted(root.rglob("*")):
        name = path.relative_to(root)
        if name.parts[0] in {"config", "python-cache", "xdg-config", "home"} or "reference" in name.parts:
            continue
        if ".git/hooks/" in str(name) or ".git/logs/" in str(name):
            continue
        if path.is_symlink():
            entry = ["link", os.readlink(path)]
        elif path.is_fifo():
            entry = ["fifo", ""]
        elif path.is_dir():
            entry = ["directory", ""]
        else:
            data = path.read_bytes()
            if data.startswith(b"SQLite format 3\0") and str(root).encode() in data and not Path(f"{path}-wal").exists():
                with closing(sqlite3.connect(path)) as db:
                    version = db.execute("PRAGMA user_version").fetchone()[0]
                    entry = ["sql", "\n".join(db.iterdump()) + f"\nPRAGMA user_version={version};"]
            else:
                try:
                    entry = ["executable" if path.stat().st_mode & 0o100 else "text", data.decode()]
                except UnicodeDecodeError:
                    entry = ["bytes", base64.b64encode(data).decode()]
        files[str(name)] = entry
    reply = json.loads(stdout) if stdout.strip() else None
    result = json.dumps(dict(files=files, reply=None), sort_keys=True)
    assert MARKER not in result
    return reply, gzip.compress(result.replace(str(root), MARKER).encode(), mtime=0)


def run(checkout, name):
    suite, group = name.split("/")
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder).resolve()
        (root / "home").mkdir()
        config = root / "config"
        config.mkdir()
        (config / "style_ledger.conf").write_bytes((checkout / "config/style_ledger.conf").read_bytes())
        # The archived reader must handle Git paths that contain invalid UTF-8.
        reader = (checkout / "config/style_reader.conf").read_text()
        (config / "style_reader.conf").write_text(reader.replace("reader=rust", "reader=python"))
        helpers = TESTS / suite
        rules = {"oracle": "rules" if group == "footprint" else "global-rules"}
        env = dict(PATH=os.environ["PATH"], HOME=str(root / "home"), TMPDIR=str(root.parent),
                   PYTHONPATH=os.pathsep.join(map(str, [checkout, helpers])),
                   XDG_CONFIG_HOME=str(root / "xdg-config"), XDG_CACHE_HOME=str(root / "python-cache"),
                   CONF_DIR=str(root / "config"), STYLE_HISTORY_NATE_STYLE_DIR=str(root / rules.get(suite, "global-rules")),
                   STYLE_LEDGER_STATE_DIR=str(root / "python-state"),
                   GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, PYTHONDONTWRITEBYTECODE="1",
                   PYTHONHASHSEED="0", PYTHONUTF8="1", LC_ALL="C")
        if binary := os.environ.get("STYLE_READER_BINARY"):
            env["STYLE_READER_BINARY"] = str(Path(binary).resolve())
        if suite == "oracle":
            subprocess.run(["git", "init", "-q", "--initial-branch=main", "--object-format=sha1", root / "repo"],
                           check=True, env=env)
        script = helpers / (group + ".py" if suite == "oracle" else "record.py")
        args = [root if suite == "oracle" else root / "ledger.sqlite"]
        output = subprocess.run([checkout / "scripts/lib/py", "-B", "-s", "-P", script, *args], cwd=checkout,
                                env=env, capture_output=True, timeout=120)
        if output.returncode:
            raise RuntimeError(output.stderr.decode()[-1000:])
        reply, data = capture(root, output.stdout)
        target = TESTS / "fixed" / (name + ".json.gz")
        if suite == "oracle":
            text = json.dumps(reply, sort_keys=True, indent=2)
            target.with_suffix("").write_text(text.replace(str(root), MARKER) + "\n")
        target.write_bytes(data)


if __name__ == "__main__":
    checkout = Path(sys.argv[1]).resolve()
    # Later clients ask Rust for the same answers that these fixtures must check.
    groups = ["oracle/finding_anchor", "oracle/footprint", "oracle/rename_applied", "ledger_read/oracle"]
    with tempfile.TemporaryDirectory() as folder:
        source = Path(folder)
        archive = source / "writer.tar"
        subprocess.run(["git", "archive", "-o", archive, PYTHON_WRITER, "scripts", "config"],
                       cwd=checkout, check=True)
        with tarfile.open(archive) as files:
            files.extractall(source, filter="data")
        for name in sys.argv[2:] or groups:
            if name not in groups:
                sys.exit(f"{name} has a fixed answer from the retired Python writer")
            run(source, name)
