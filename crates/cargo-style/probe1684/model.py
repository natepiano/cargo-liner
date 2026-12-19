"""Size the projection and run the two model-read cases. This does not implement selection."""
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import statistics
import subprocess
import sys
import time

root = Path(sys.argv[1])
ledger = root / "copy/ledger.sqlite"
model = root / "indexed.sqlite"
group = Path("/sys/fs/cgroup") / Path("/proc/self/cgroup").read_text().split("::")[1].strip().lstrip("/")
assert int((group / "memory.max").read_text()) == 2**31
assert root.parent == Path("/session/style-warm1684") and root.name.startswith("probe.")


def load(name):
    return json.loads((root / (name + ".json")).read_bytes())


def pack(value):
    return json.dumps(value, separators=(",", ":")).encode()


def fill(db):
    state, queue, reply, decisions = map(load, ("state", "queue", "next", "decisions"))
    unit = state["unit"]["staff_id"]
    assert queue["observed"] == reply["observed"]
    print("identity", {k: v for k, v in reply["observed"].items() if k != "rule_pins"})
    db.execute("ATTACH ? AS src", (str(ledger),))
    db.execute("ATTACH ? AS facts", (str(root / "copy/selection.sqlite"),))
    db.executescript("""
        CREATE TABLE identity(unit TEXT PRIMARY KEY, position INTEGER, observed BLOB, inputs BLOB);
        CREATE TABLE candidate(unit TEXT, rank INTEGER, kind TEXT, payload BLOB,
                               PRIMARY KEY(unit, rank)) WITHOUT ROWID;
        CREATE INDEX by_kind ON candidate(unit, kind, rank);
        CREATE TABLE footprint(path TEXT, rank INTEGER, PRIMARY KEY(path, rank)) WITHOUT ROWID;
        CREATE TABLE decision(path TEXT PRIMARY KEY, active INTEGER, created TEXT, fields BLOB);
        CREATE INDEX by_date ON decision(active, created, path);
        CREATE TABLE evidence(unit TEXT, kind TEXT, ordinal INTEGER, payload BLOB,
                              PRIMARY KEY(unit,kind,ordinal)) WITHOUT ROWID;
        CREATE TABLE excluded AS SELECT rule,path,'' AS reason FROM src.judgments WHERE 0;
        CREATE INDEX excluded_cell ON excluded(path,rule);
        CREATE TABLE finding AS SELECT finding_id,rule,path,line,text,state,proposal,kind,
            rule_blob,build_ticket,ticket,created_at,followed_at FROM src.held_findings;
        CREATE UNIQUE INDEX finding_key ON finding(finding_id);
        CREATE INDEX in_cell ON finding(path,rule,state);
        CREATE TABLE member AS SELECT proposal,created_at,finding_id,path,rule FROM finding
            WHERE state='filed' AND build_ticket='' AND proposal<>'';
        CREATE INDEX in_decision ON member(proposal,created_at,finding_id);
        CREATE TABLE counts AS SELECT proposal,count(*) total,sum(state='filed') filed,
            sum(state='built') built,sum(state='withdrawn') withdrawn FROM finding GROUP BY proposal;
        CREATE UNIQUE INDEX count_key ON counts(proposal);
        CREATE TABLE cell AS SELECT rule,path,count(*) judgments,max(id) last_id
            FROM src.judgments GROUP BY rule,path;
        CREATE UNIQUE INDEX cell_key ON cell(path,rule);
        CREATE TABLE names AS SELECT m.finding_id,m.tip,m.unit,
            json_extract(x.value,'$.name') name,json_extract(x.value,'$.files') scope
            FROM facts.follow_memos m CROSS JOIN json_each(m.reads,'$.tip') x
            WHERE json_extract(x.value,'$.read')='name';
        CREATE INDEX by_name ON names(name,scope,tip,finding_id);
        CREATE INDEX by_finding ON names(finding_id);
        CREATE TABLE queued AS SELECT * FROM src.tickets WHERE state IN ('queued','assigned','checkpointed');
        CREATE INDEX by_unit ON queued(unit,state,created_at,id);
        CREATE TABLE src.delta(seq INTEGER PRIMARY KEY, id TEXT, path TEXT, rule TEXT, proposal TEXT,
                               old_state TEXT, new_state TEXT);
        CREATE TRIGGER src.record_change AFTER UPDATE ON held_findings BEGIN
            INSERT INTO delta VALUES(NULL,old.finding_id,old.path,old.rule,old.proposal,old.state,new.state);
        END;
    """)
    db.execute("INSERT INTO identity VALUES(?,0,?,?)", (unit, pack(reply["observed"]), pack(state)))
    ticket = reply["ticket"]
    # The real selector gives the end of the ordered range for this read-only replay.
    # Do not use this boundary to assign tickets or to skip reads after a change.
    end = next((rank for rank, item in enumerate(queue["tickets"])
                if all(item[k] == ticket[k] for k in ("kind", "family", "files", "rules"))), None)
    print("ordered range", ticket["kind"], ticket["origin"], end)
    assert end is not None and end + 1 < len(queue["tickets"])
    (root / "end").write_text(str(end))
    for rank, ticket in enumerate(queue["tickets"]):
        db.execute("INSERT INTO candidate VALUES(?,?,?,?)", (unit, rank, ticket["kind"], pack(ticket)))
        db.executemany("INSERT INTO footprint VALUES(?,?)", ((path, rank) for path in set(ticket["files"])))
    db.executemany("INSERT INTO excluded VALUES(?,?,?)",
                   ((e["rule"], e["path"], pack(e["reason"])) for e in queue["exclusions"]))
    for path, fields in decisions.items():
        active = bool(fields["unit"]) and fields["style_answer"] != "declined" and fields["status"] == "open"
        db.execute("INSERT INTO decision VALUES(?,?,?,?)", (path, active, fields["date_created"], pack(fields)))
    # Include evidence for unselected work. Split the follow batch into individual outcomes.
    for kind in ("decisions_read", "notes", "effects"):
        for index, item in enumerate(reply[kind]):
            if kind == "effects" and item["kind"] == "follow_declarations":
                outcomes = item.pop("outcomes")
                db.executemany("INSERT INTO evidence VALUES(?,?,?,?)",
                               ((unit, f"proof{index}", n, pack(row)) for n, row in enumerate(outcomes)))
            db.execute("INSERT INTO evidence VALUES(?,?,?,?)", (unit, kind, index, pack(item)))
    db.commit()
    tables = db.execute("SELECT name FROM main.sqlite_schema WHERE type='table'").fetchall()
    sizes = {t: db.execute(f"SELECT count(*) FROM main.{t}").fetchone()[0] for t, in tables}
    print("population", sizes, "active", db.execute("SELECT count(*) FROM decision WHERE active").fetchone()[0])
    print("store", model.stat().st_size, "pages", db.execute("PRAGMA page_count").fetchone()[0],
          "page bytes", db.execute("PRAGMA page_size").fetchone()[0])
    assert sizes["candidate"] and sizes["member"] and sizes["decision"] and sizes["names"]
    # Use the median nonempty approved proposal. Prefer a path that touches the ordered queue.
    choices = db.execute("""
        SELECT m.proposal,count(*),min(m.finding_id),
               min(CASE WHEN EXISTS(SELECT 1 FROM footprint f WHERE f.path=m.path) THEN m.finding_id END)
        FROM member m JOIN decision d ON d.path=m.proposal WHERE d.active
        GROUP BY m.proposal ORDER BY count(*),m.proposal""").fetchall()
    linked = [row for row in choices if row[3]]
    group = linked or choices
    _, size, first, overlap = group[len(group)//2]
    print("eligible proposals", len(choices), "with queue overlap", len(linked), "chosen size", size)
    return unit, overlap or first


def trials(unit, changed):
    samples = []
    for i in range(20):
        start = time.perf_counter()
        output = subprocess.check_output([sys.executable, "-I", "-B", Path(__file__).with_name("read.py"),
                                          root, unit, str(changed), str(i), (root / "end").read_text()])
        wall = time.perf_counter() - start
        data = json.loads(output)
        if not i:
            print("case", changed, data)
        assert not data["scans"] and not data["sorts"]
        assert not samples or data["rows"] == samples[0]["rows"]
        samples.append(dict(data, wall=wall))
    for key in ("seconds", "wall", "misses", "bytes", "rss_kib", "steps"):
        values = sorted(x[key] for x in samples)
        print(changed, key, "median p95 max", statistics.median(values), values[18], values[-1])
    assert max(x["seconds"] for x in samples) <= (0.25 if changed else 0.10), "model read budget"


try:
    with closing(sqlite3.connect(model)) as db:
        unit, key = fill(db)
    trials(unit, 0)
    with closing(sqlite3.connect(ledger)) as src, src:
        assert src.execute("UPDATE held_findings SET state='waived' WHERE finding_id=? AND state='filed'",
                           (key,)).rowcount == 1
        print("delta", src.execute("SELECT seq,id,old_state,new_state FROM delta").fetchall())
    trials(unit, 1)
    # Verify the range against an independent Rust selection on the changed private ledger.
    # No output from this request enters the measured model.
    env = dict(os.environ, WARM1684_CHECKOUT=str(root / "claude"), STYLE_READER_BINARY=str(root / "cargo-style"),
               STYLE_LEDGER_STATE_DIR=str(Path.home() / ".local/state/style"), XDG_CACHE_HOME=str(root / "cache"))
    original = load("next")
    modified = json.loads(subprocess.check_output([
        *load("sandbox"), root / "cargo-style", "next", "--repo", Path.home() / "rust/cargo-liner",
        "--ledger", Path.home() / ".local/state/style/cargo-liner/ledger.sqlite",
        "--unit", unit, "--state", root / "state.json"], env=env, timeout=1800))
    assert original["observed"]["ledger_revision"] != modified["observed"]["ledger_revision"]
    print("changed validation", modified["status"], "same ticket", modified["ticket"] == original["ticket"],
          "output counts", {k: len(modified[k]) for k in ("notes", "effects", "decisions_read")})
    assert modified["ticket"] == original["ticket"] and modified["decisions_read"] == original["decisions_read"]
finally:
    print("charged peak", (group / "memory.peak").read_text().strip())
