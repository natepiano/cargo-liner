"""Index the search trace and replay individual changes from the repository history."""
import json
from pathlib import Path
import re
import resource
import sqlite3
import subprocess
import sys

root = Path(sys.argv[1])
assert root.parent == Path("/session/style-warm1684") and root.name.startswith("probe.")
group = Path("/sys/fs/cgroup") / Path("/proc/self/cgroup").read_text().split("::")[1].strip().lstrip("/")
assert int((group / "memory.max").read_text()) == 2**31
repo = Path.home() / "rust/cargo-liner"
tip = json.loads((root / "next.json").read_bytes())["observed"]["unit_tip"]
store = root / "names.sqlite"
db = sqlite3.connect(store)
db.executescript("""
    CREATE TABLE search(id INTEGER PRIMARY KEY, name TEXT, tree TEXT, files TEXT, negative INTEGER,
                        UNIQUE(name,tree,files));
    CREATE TABLE occurrence(name TEXT, blob TEXT, PRIMARY KEY(name,blob)) WITHOUT ROWID;
    CREATE TABLE positive(id INTEGER, path TEXT, blob TEXT, PRIMARY KEY(id,path)) WITHOUT ROWID;
    CREATE INDEX by_path ON positive(path,id);
    CREATE TABLE dependency(id INTEGER, result TEXT, PRIMARY KEY(id,result)) WITHOUT ROWID;
    CREATE TABLE calls(seq INTEGER PRIMARY KEY, id INTEGER, revision TEXT, result TEXT, reuse INTEGER);
""")
trees = {}


def git(*args):
    return subprocess.check_output(["git", "--no-optional-locks", "-C", repo, *args])


def tree(rev):
    if rev not in trees:
        trees[rev] = git("rev-parse", rev + "^{tree}").decode().strip()
    return trees[rev]


def scalar(sql, *args):
    return db.execute(sql, args).fetchone()[0]


def record():
    owner = None
    pending = []
    seen = set()
    scopes = {}
    for line in (root / "next.trace").open():
        kind, _, data = line.strip().partition(" ")
        if kind == "probe-begin":
            assert owner is None
            owner = data
        elif kind == "probe-end":
            owner = None
        elif kind == "probe-reuse":
            if owner:
                name, files = json.loads(data)
                pending.append((name, files, owner))
        elif kind == "probe-search":
            rev, name, files, paths = json.loads(data)
            assert paths is not None, (name, rev)
            identity = (name, tree(rev), files)
            if identity not in seen:
                seen.add(identity)
                db.execute("INSERT INTO search VALUES(NULL,?,?,?,?)", (*identity, not paths))
                key = scalar("SELECT last_insert_rowid()")
                scopes[identity] = key
                db.executemany("INSERT INTO positive VALUES(?,?,NULL)", ((key, p) for p in paths))
            key = scopes[identity]
            result = owner or "search-" + str(key)
            db.execute("INSERT INTO calls VALUES(NULL,?,?,?,0)", (key, rev, result))
            db.execute("INSERT OR IGNORE INTO dependency VALUES(?,?)", (key, result))
        else:
            print("diagnostic", line[:200].strip())
    assert seen and owner is None
    for name, files, result in pending:
        key = scopes[name, tree(tip), files]
        db.execute("INSERT INTO calls VALUES(NULL,?,?,?,1)", (key, tip, result))
        db.execute("INSERT OR IGNORE INTO dependency VALUES(?,?)", (key, result))
    # Resolve positive paths one tree at a time. Store each immutable occurrence once.
    for value in set(trees.values()):
        entries = {}
        for line in git("ls-tree", "-rz", value).split(b"\0"):
            if line:
                info, path = line.split(b"\t", 1)
                entries[path.decode()] = info.split()[2].decode()
        cursor = db.execute("SELECT p.id,p.path FROM positive p JOIN search s USING(id) WHERE s.tree=?", (value,))
        db.executemany("UPDATE positive SET blob=? WHERE id=? AND path=?",
                       ((entries[path], key, path) for key, path in cursor))
    db.execute("INSERT OR IGNORE INTO occurrence SELECT name,blob FROM search JOIN positive USING(id)")
    db.commit()
    print("rows", {table: scalar(f"SELECT count(*) FROM {table}") for table in
                   ("calls", "search", "dependency", "positive", "occurrence")}, "bytes", store.stat().st_size)
    print("calls, negative calls, distinct names, trees, unscoped calls", db.execute("""
        SELECT count(*),sum(negative),count(distinct name),count(distinct tree),
               sum(result LIKE 'search-%') FROM calls JOIN search USING(id) WHERE reuse=0""").fetchone())
    print("scope, negative, searches", db.execute("SELECT files,negative,count(*) FROM search GROUP BY 1,2").fetchall())
    print("tip searches, negatives, names", db.execute(
        "SELECT count(*),sum(negative),count(DISTINCT name) FROM search WHERE tree=?", (tree(tip),)).fetchone())
    print("results, findings, negative dependencies", db.execute("""
        SELECT count(distinct result),count(distinct CASE WHEN result NOT LIKE 'search-%' THEN result END),
               sum(negative) FROM dependency JOIN search USING(id)""").fetchone())
    print("plan", db.execute("""EXPLAIN QUERY PLAN SELECT result FROM search JOIN dependency USING(id)
                                WHERE name=? AND tree=? AND files=?""", ("x", tree(tip), "rust")).fetchall())


def replay():
    # Use the original grep options on the old and new blobs. Count conservative invalidations.
    base = "crates/cargo-port/src/tui/integration/"
    compose = "crates/tui_pane/src/backdrop/desktop/platform/linux/compose.rs"
    unrelated = "crates/cargo-tile/src/shim_registration/reader_scenario_cases.py"
    changes = [
        ("declaration", "51706fa18", compose, compose),
        ("rename", "757d5cb0f", base+"config_reload.rs", base+"config_reload/mod.rs"),
        ("delete", "0c1e127dc", "crates/cargo-port/src/config/tui_config/git_settings.rs", None),
        ("add", "757d5cb0f", None, base+"app_pane_id.rs"),
        ("unrelated", "44791bd42", unrelated, unrelated),
    ]
    negative = db.execute("""SELECT name FROM search WHERE negative AND tree=? AND name GLOB '[A-Za-z_]*'
                             ORDER BY name""", (tree(tip),)).fetchall()
    test = next((n for n, in negative if re.fullmatch("[a-zA-Z_][a-zA-Z_0-9]*", n)), None)
    if test:
        changes.append(("negative control", None, None, "probe.rs"))
    print("tip dependent results", scalar("""SELECT count(DISTINCT result) FROM dependency
                                           JOIN search USING(id) WHERE tree=?""", tree(tip)))
    sides = root / "changes"
    sides.mkdir()
    for label, rev, old, new in changes:
        paths = []
        for i, path in enumerate((old, new)):
            if path:
                data = git("show", rev + ("^:" if not i else ":") + path) if rev else f"fn {test}() {{}}".encode()
                if label == "declaration":
                    assert (b"enum LayoutUnavailable" in data) == bool(i)
                if path.endswith((".rs", ".md")):
                    file = sides / f"side{i}{Path(path).suffix}"
                    file.write_bytes(data)
                    paths.append(file.name)
        touches = set()
        for name, in db.execute("SELECT DISTINCT name FROM search"):
            if not paths:
                break
            match = subprocess.run(["git", "-c", "grep.threads=1", "grep", "--no-index", "-l", "-w", "-F",
                                    "-e", name, "--", *paths], cwd=sides, capture_output=True)
            assert match.returncode in (0, 1) and not match.stderr, match.stderr
            for file in match.stdout.splitlines():
                scopes = ["rust_and_markdown"]
                if file.endswith(b".rs"):
                    scopes.append("rust")
                for files in scopes:
                    touches.update(db.execute("""SELECT s.id,s.negative,d.result,s.tree FROM search s
                        JOIN dependency d USING(id) WHERE s.name=? AND s.files=?""", (name, files)))
        direct = [r for r in touches if r[3] == tree(tip)]
        print(label, rev, "tip searches, negative searches, dependent results, all-tree results",
              len({r[0] for r in direct}), len({r[0] for r in direct if r[1]}),
              len({r[2] for r in direct}), len({r[2] for r in touches}))
        if not rev:
            assert any(r[1] for r in direct)


try:
    record()
    print("index RSS KiB", resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)
    replay()
finally:
    db.close()
    print("peak RSS KiB", resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)
    print("charged peak", (group / "memory.peak").read_text().strip(), (group / "memory.events").read_text())
