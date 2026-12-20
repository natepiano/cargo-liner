"""Read the lint records that Python writes for the fixture commit."""

import json
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

from scripts.style import style_ledger, style_sync

root = Path(sys.argv[1])
database = root / "lint.sqlite"
repo = root / "repo"
records = style_sync.lint_records(sys.stdin.read(), root / "lint-checkout")
with style_ledger.Ledger(repo, database) as ledger:
    for record in records:
        ledger.lint_record("HEAD", record.tool, False, dict(record.diagnostics))

with closing(sqlite3.connect(database)) as connection:
    rows = connection.execute(
        "SELECT tip,tree,scope,tool,passed,diagnostics_json,config_hash,rule_blobs_json "
        "FROM lint_runs ORDER BY tool"
    ).fetchall()

tip, tree, scope = rows[0][:3]
reply = {
    "status": 1,
    "notice": "style_sync: lint rewrote the checked tree; no successful coverage recorded",
    "target": {"tip": tip, "tree": tree, "scope": scope},
    "records": [
        {"tool": tool, "passed": bool(passed), "diagnostics": json.loads(diagnostics),
         "inputs": {"config_hash": config, "rule_blobs": json.loads(pins)}}
        for _, _, _, tool, passed, diagnostics, config, pins in rows
    ],
}
print(json.dumps(reply))
