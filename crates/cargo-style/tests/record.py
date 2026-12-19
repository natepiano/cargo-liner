"""Run python3 record.py CLAUDE_CHECKOUT [suite/group ...] to replace fixed test data."""

import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import gzip
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import sys
import tarfile
import tempfile

TESTS = Path(__file__).resolve().parent
SELECTOR = "3c81173c8a63a57faf0e3593edd46024028a9c4b"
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
    result = json.dumps(dict(files=files, reply=reply), sort_keys=True)
    assert MARKER not in result
    return gzip.compress(result.replace(str(root), MARKER).encode(), mtime=0)


def run(checkout, selector, name):
    suite, group = name.split("/")
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder).resolve()
        (root / "home").mkdir()
        source = selector if suite in {"next", "queue"} else checkout
        helpers = TESTS / ("queue" if suite == "next" else suite)
        rules = {"sites": "style", "oracle": "rules" if group == "footprint" else "global-rules"}
        env = dict(PATH=os.environ["PATH"], HOME=str(root / "home"), TMPDIR=str(root.parent),
                   PYTHONPATH=os.pathsep.join(map(str, [source, helpers, TESTS / "oracle"])),
                   XDG_CONFIG_HOME=str(root / "xdg-config"), XDG_CACHE_HOME=str(root / "python-cache"),
                   CONF_DIR=str(root / "config"), STYLE_HISTORY_NATE_STYLE_DIR=str(root / rules.get(suite, "global-rules")),
                   STYLE_LEDGER_STATE_DIR=str(root / "python-state"), STYLE_TEST_READER_SOURCE="python",
                   STYLE_TEST_SELECTION_SOURCE="python", STYLE_TEST_MEMBERSHIP_SOURCE="python",
                   GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull, PYTHONDONTWRITEBYTECODE="1",
                   PYTHONHASHSEED="0", PYTHONUTF8="1", LC_ALL="C")
        if suite in {"oracle", "sites"} and group != "finding_withdrawal":
            subprocess.run(["git", "init", "-q", "--initial-branch=main", "--object-format=sha1", root / "repo"],
                           check=True, env=env)
        script = TESTS / suite / (group + ".py" if suite in {"oracle", "sites"} else "oracle.py")
        if suite == "sites" and group.endswith("_cases"):
            script = helpers / "prefilter_oracle.py"
        args = [root]
        if script.name == "prefilter_oracle.py":
            args.append(group)
        if suite in {"queue", "next"}:
            args.append(group)
        elif suite == "coverage":
            args.extend([group, script.with_name(group + ".json.gz")])
        elif suite == "ledger_read":
            script = helpers / "record.py"
            args = [root / "ledger.sqlite"]
        output = subprocess.run([source / "scripts/lib/py", "-B", "-s", "-P", script, *args], cwd=source,
                                env=env, capture_output=True, timeout=120)
        if output.returncode:
            raise RuntimeError(output.stderr.decode()[-1000:])
        if group == "--list":
            return json.loads(output.stdout)
        data = capture(root, output.stdout)
        target = TESTS / "fixed" / (name + ".json.gz")
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        print(name, len(data), flush=True)


def main():
    checkout = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory() as folder:
        selector = Path(folder)
        archive = selector / "source.tar"
        subprocess.run(["git", "archive", "-o", archive, SELECTOR, "scripts", "config"], cwd=checkout, check=True)
        with tarfile.open(archive) as files:
            files.extractall(selector, filter="data")
        names = sys.argv[2:]
        if not names:
            names = ["next/" + group for group in run(checkout, selector, "next/--list")]
            queue = (TESTS / "queue/oracle.py").read_text().split("def main(")[-1]
            names.extend("queue/" + group for group in re.findall(r'case "([^"]+)"', queue))
            for suite in ("oracle", "sites"):
                names.extend(suite + "/" + path.stem for path in sorted((TESTS / suite).glob("*.py"))
                             if path.stem != "prefilter_oracle")
            names.extend("sites/" + group for group in ("listed_sites_cases", "malformed_manifest_cases",
                                                        "invalid_pattern_cases", "invalid_generator_cases"))
            names.extend(["ledger_read/oracle", "coverage/judgments", "coverage/membership", "coverage/refresh"])

        def record(name):
            try:
                run(checkout, selector, name)
            except Exception as error:
                print(name, error, file=sys.stderr, flush=True)
                return name

        with ThreadPoolExecutor(max_workers=4) as pool:
            failed = list(filter(None, pool.map(record, names)))
        if failed:
            sys.exit("Failed: " + " ".join(failed))


if __name__ == "__main__":
    main()
