"""Build a private ledger and read both proposal withdrawal plans."""

from __future__ import annotations

import json
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

from finding_withdrawal import write_ledger
from scripts.style import style_ledger, style_proposals

DECISION = ("---\nstatus: open\ntags:\n  - proposal\n  - style\n"
            "style_rule: names\nstyle_crate: fixture\nstyle_rule_blob: pin\n---\n\n# Decision\n")
CURRENT_PIN = "0123456789abcdef"


def read_plan(repo: Path, database: Path,
              pending: dict[str, tuple[Path, style_ledger.WithdrawnBy]]) -> dict[str, list[object]]:
    with style_ledger.Ledger(repo, database) as ledger:
        plan = style_proposals.plan_withdrawal(ledger, pending)
    return {
        "closes": [{"issue": str(close.issue), "reason": close.reason} for close in plan.closes],
        "refreshes": [str(path) for path in plan.refreshes],
    }


def main(root: Path) -> None:
    repo = root / "repo"
    repo.mkdir(exist_ok=True)
    (root / "global-rules/rust").mkdir(parents=True)
    pending_db = root / "pending.sqlite"
    stored_db = root / "stored.sqlite"
    write_ledger(repo, pending_db)
    close, refresh = root / "close.md", root / "refresh.md"
    _ = close.write_text(DECISION)
    _ = refresh.write_text(DECISION)
    with closing(sqlite3.connect(pending_db)) as connection, connection:
        _ = connection.execute("UPDATE held_findings SET proposal=? WHERE finding_id='body-withdrawn'", (str(close),))
        _ = connection.execute("UPDATE held_findings SET proposal=? WHERE finding_id='body-kept'", (str(refresh),))
        _ = connection.execute(
            "UPDATE held_findings SET state='withdrawn',proposal=?,withdrawn_by=41 WHERE finding_id='judgment-filed'",
            (str(refresh),),
        )
    pending: dict[str, tuple[Path, style_ledger.WithdrawnBy]] = {
        "body-withdrawn": (close, style_ledger.RuleBodyChanged(CURRENT_PIN)),
    }
    before = read_plan(repo, pending_db, pending)
    with closing(sqlite3.connect(pending_db)) as source, closing(sqlite3.connect(stored_db)) as target:
        source.backup(target)
        with target:
            _ = target.execute("UPDATE held_findings SET state='withdrawn' WHERE finding_id='body-withdrawn'")
            _ = target.execute("INSERT INTO rule_body_withdrawals VALUES ('body-withdrawn',?)", (CURRENT_PIN,))
    after = read_plan(repo, stored_db, {})
    if before != after or len(before["closes"]) != 1 or len(before["refreshes"]) != 1:
        raise AssertionError("the fixture must close one decision and refresh another")
    print(json.dumps({
        "request": {"body-withdrawn": {"issue": str(close), "reason": {"kind": "rule_body_changed", "value": CURRENT_PIN}}},
        "pending": before,
        "stored": after,
    }))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
