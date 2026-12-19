"""Read the indexed range for one request in a fresh interpreter and SQLite connection."""
from collections import Counter
import json
from pathlib import Path
import resource
import sqlite3
import sys
import time

folder, unit, changed, trial, last = sys.argv[1:]
root = Path(folder)
plans = {}
counts = Counter()
volume = 0


def query(label, sql, *params):
    global volume
    plans[label] = (sql, params)
    rows = db.execute(sql, params).fetchall()
    counts[label] += len(rows)
    for row in rows:
        for field in row:
            if isinstance(field, bytes):
                volume += len(field)
                json.loads(field)
            elif isinstance(field, str):
                volume += len(field.encode())
            elif field is not None:
                volume += 8
    return rows


start = time.perf_counter()
db = sqlite3.connect((root / "indexed.sqlite").as_uri() + "?mode=ro", uri=True)
db.enable_load_extension(True)
db.load_extension(str(root / "counters.so"))
db.enable_load_extension(False)
db.execute("ATTACH ? AS src", ((root / "copy/ledger.sqlite").as_uri() + "?mode=ro",))
db.execute("PRAGMA mmap_size=0")
db.execute("BEGIN")
position, _, _ = query("identity", "SELECT * FROM identity WHERE unit=?", unit)[0][1:]
delta = query("journal", "SELECT * FROM src.delta WHERE seq>? ORDER BY seq", position)
assert len(delta) == int(changed)
for _, key, path, rule, proposal, old, new in delta:
    current, = query("updated", "SELECT * FROM src.held_findings WHERE finding_id=?", key)
    previous, = query("previous", "SELECT * FROM finding WHERE finding_id=?", key)
    assert previous[5] == old and current[10] == new
    query("cell", "SELECT * FROM cell WHERE path=? AND rule=?", path, rule)
    query("holds", "SELECT * FROM finding WHERE path=? AND rule=? AND state IN ('filed','unfiled')", path, rule)
    query("exclusions", "SELECT * FROM excluded WHERE path=?", path)
    query("members", "SELECT * FROM member WHERE proposal=? ORDER BY created_at,finding_id", proposal)
    query("names", """SELECT n.* FROM member m CROSS JOIN names n ON n.finding_id=m.finding_id
                       WHERE m.proposal=?""", proposal)
    query("affected", """SELECT c.* FROM footprint f CROSS JOIN candidate c
                         ON c.unit=? AND c.rank=f.rank WHERE f.path=? ORDER BY f.rank""", unit, path)
query("tickets", "SELECT * FROM queued WHERE unit=? ORDER BY state,created_at,id", unit)
query("decisions", """SELECT d.*,c.* FROM decision d LEFT JOIN counts c ON c.proposal=d.path
                      WHERE d.active=1 ORDER BY d.created,d.path""")
query("ordered", "SELECT * FROM candidate WHERE unit=? AND rank<=? ORDER BY rank", unit, int(last))
query("evidence", "SELECT * FROM evidence WHERE unit=? ORDER BY kind,ordinal", unit)
misses, scans, sorts, steps = json.loads(db.execute("SELECT probe_counts()").fetchone()[0])
elapsed = time.perf_counter() - start
details = {}
if trial == "0":
    for name, (sql, args) in plans.items():
        details[name] = [row[3] for row in db.execute("EXPLAIN QUERY PLAN " + sql, args)]
        assert all("SEARCH " in plan for plan in details[name]), details
db.close()
print(json.dumps(dict(rows=counts, total=sum(counts.values()), bytes=volume, misses=misses, scans=scans,
                      sorts=sorts, steps=steps, seconds=elapsed, plans=details,
                      rss_kib=resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)))
