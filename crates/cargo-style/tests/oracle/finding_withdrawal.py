"""Build a ledger and read Python's supersession proof."""

from __future__ import annotations

import json
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

from same_declaration import commit, git
from scripts.style import rules, style_ledger, style_rules

OLD_TIME = "2026-01-01T00:00:00+00:00"
NEW_TIME = "2026-01-02T00:00:00+00:00"
RULE_TEXT = "---\ntier: C\nfamily: names\ninput_scope: file\n---\n"
BODY_PATH = "docs/style/body.md"
STABLE_PATH = "docs/style/stable.md"
BODY_RULE = f"local:{BODY_PATH}"
STABLE_RULE = f"local:{STABLE_PATH}"
CHECKPOINT = "1"
ASSIGNED = "2"


def source_history(repo: Path) -> tuple[str, str, str]:
    """Commit the held files, the newer judgment files and a later edit."""
    git(repo, "init", "-q", "--object-format=sha1")
    git(repo, "config", "user.name", "Withdrawal fixture")
    git(repo, "config", "user.email", "fixture@example.invalid")
    (repo / "docs/style").mkdir(parents=True)
    (repo / "src").mkdir()
    (repo / "Cargo.toml").write_text('[package]\nname = "fixture"\nversion = "0.1.0"\n', encoding="utf-8")
    (repo / "src/lib.rs").write_text("mod withdrawn;\nmod kept;\nmod stale;\nmod filed;\n", encoding="utf-8")
    (repo / BODY_PATH).write_text(RULE_TEXT + "Use the old name.\n", encoding="utf-8")
    (repo / STABLE_PATH).write_text(RULE_TEXT + "Use the current name.\n", encoding="utf-8")
    for name in ("withdrawn", "kept", "stale", "filed"):
        (repo / f"src/{name}.rs").write_text("fn old_name() {}\n", encoding="utf-8")
    old = commit(repo, "Hold the old names")
    (repo / BODY_PATH).write_text(RULE_TEXT + "Use the new name.\n", encoding="utf-8")
    (repo / STABLE_PATH).write_text(RULE_TEXT.replace("tier:", "approval: always\ntier:")
                                   + "Use the current name.\n", encoding="utf-8")
    for name in ("withdrawn", "kept", "stale", "filed"):
        (repo / f"src/{name}.rs").write_text("fn new_name() {}\n", encoding="utf-8")
    judged = commit(repo, "Judge the new names and update the rules")
    (repo / "src/stale.rs").write_text("fn changed_again() {}\n", encoding="utf-8")
    return old, judged, commit(repo, "Change one file after its judgment")


def write_ledger(repo: Path, database: Path) -> None:
    old, judged, tip = source_history(repo)
    changed_pin = git(repo, "rev-parse", f"{old}:{BODY_PATH}")
    held_pin = git(repo, "rev-parse", f"{old}:{STABLE_PATH}")
    current_pin = git(repo, "rev-parse", f"{tip}:{STABLE_PATH}")
    with style_ledger.Ledger(repo, database):
        pass
    with closing(sqlite3.connect(database)) as db, db:
        db.execute("INSERT INTO sync (id,tip,synced_at) VALUES (1,?,?)", (tip, NEW_TIME))
        for ticket, state in ((CHECKPOINT, "checkpointed"), (ASSIGNED, "assigned")):
            db.execute(
                "INSERT INTO tickets (id,unit,kind,family,rule,crate,files,sites,rules,rule_blobs,"
                "state,branch,checkpoint,base,created_at,updated_at)"
                " VALUES (?,?,'proposal','names','','.','[]','[]','[]','{}',?,'main',?,?,?,?)",
                (ticket, ticket, state, judged, old, OLD_TIME, OLD_TIME),
            )
        add_finding(db, "body-withdrawn", "src/withdrawn.rs", BODY_RULE, changed_pin, old, "filed", ASSIGNED)
        add_finding(db, "body-kept", "src/kept.rs", BODY_RULE, changed_pin, old, "filed", CHECKPOINT)
        for name, state, build in (
            ("withdrawn", "unfiled", ""), ("kept", "unfiled", ASSIGNED),
            ("stale", "unfiled", ""), ("filed", "filed", ""),
        ):
            path = f"src/{name}.rs"
            add_finding(db, f"judgment-{name}", path, STABLE_RULE, held_pin, old, state, build)
            for version, pin, ticket, timestamp, verdict in (
                (old, held_pin, "original", OLD_TIME, "held"),
                (judged, current_pin, "newer", NEW_TIME, "clean"),
            ):
                db.execute(
                    'INSERT INTO judgments (rule, rule_blob, input_scope, input_fingerprint, path, "commit", '
                    "verdict, verdict_detail, ticket, worker, recorded_at, declared_scope) "
                    "VALUES (?,?,'file',?,?,?,?,'',?,'',?,'rule')",
                    (STABLE_RULE, pin, git(repo, "rev-parse", f"{version}:{path}"), path, version,
                     verdict, ticket, timestamp),
                )


def add_finding(db: sqlite3.Connection, identity: str, path: str, rule: str, pin: str,
                anchor: str, state: str, build: str) -> None:
    db.execute(
        "INSERT INTO held_findings (finding_id,rule,path,line,text,kind,before,after,rule_blob,ticket,"
        "state,proposal,created_at,updated_at,anchor_commit,build_ticket)"
        " VALUES (?,?,?,1,'fn old_name() {}','rename','old_name','new_name',?,'original',?,?,?,?,?,?)",
        (identity, rule, path, pin, state, "decision.md" if state == "filed" else "",
         OLD_TIME, OLD_TIME, anchor, build),
    )


def answer(item: style_ledger.WithdrawnFinding | style_ledger.KeptForBuild) -> dict[str, object]:
    reason = item.verdict
    verdict: dict[str, object] = {"rule_blob": reason.rule_blob}
    if isinstance(reason, style_ledger.SupersedingJudgment):
        verdict.update(kind="superseding_judgment", judgment_id=reason.judgment_id, verdict=reason.verdict)
    else:
        verdict["kind"] = "rule_body_changed"
    result: dict[str, object] = {"finding_id": item.finding.finding_id, "reason": verdict}
    if isinstance(item, style_ledger.KeptForBuild):
        result["ticket"] = item.ticket
    return result


def main(root: Path) -> None:
    repo = root / "repo"
    repo.mkdir()
    style_rules.NATE_STYLE_DIR = root / "global-rules"
    (style_rules.NATE_STYLE_DIR / "rust").mkdir(parents=True)
    database = root / "ledger.sqlite"
    write_ledger(repo, database)
    definitions = {rule.rule_id: rule for rule in rules.load_rules(repo)}
    with style_ledger.Ledger(repo, database) as ledger:
        proof = ledger.superseded_findings(definitions)
    print(json.dumps({"withdrawn": [answer(item) for item in proof.withdrawn],
                      "kept": [answer(item) for item in proof.kept]}))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
