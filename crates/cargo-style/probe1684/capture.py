"""Capture the inputs in a private directory. Use the December 18 adapter and mount helpers."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
from contextlib import closing

sys.path.insert(0, "/session/style-warm1684/warm1684-recall")
import pilot as p

script = Path(__file__).resolve()
root = Path(sys.argv[1])
store = root / "copy"
binary = root / "cargo-style"
assert int((p.GROUP / "memory.max").read_text()) == 2**31
assert (p.GROUP / "memory.swap.max").read_text().strip() == "0"


def snapshot():
    # Never open a live file with SQLite. Reject a concurrent write to either database.
    before = p.input_stamps()
    for source in (p.FACTS, p.LEDGER):
        for suffix in p.SIDECARS:
            assert before[source.name][source.name + suffix] is None, before
        with p.readonly_file(source) as src, (store / source.name).open("xb") as dst:
            shutil.copyfileobj(src, dst, 2**20)
            assert dst.tell() == before[source.name][source.name][0]
            print(source.name, dst.tell())
    assert before == p.input_stamps(), "Discard this capture. The inputs changed."
    print("stable snapshot", before)


def prepare(plan, unit):
    assert p.LEDGER.samefile(store / p.LEDGER.name)
    assert p.FACTS.samefile(store / p.FACTS.name)
    assert (p.REPO / ".git/cargo-berth").samefile(root / "board")
    _, staff, configmod, ledgermod, planner, _, rows, _ = p.adapter_imports()
    record = staff.snapshot()
    config = configmod.config_for_unit(p.UNIT, record)
    doc = config.route.doc
    row = next(r for r in rows(doc) if r.unit == p.UNIT)
    assert str(row.staff_id) == unit
    settings = planner.unit_plan_settings(plan.read_text(), p.REPO)
    with closing(sqlite3.connect(p.LEDGER)) as db, db:
        print("private new work", db.execute(
            "UPDATE tickets SET state='dropped' WHERE unit=? AND state IN ('assigned','checkpointed')",
            (unit,)).rowcount)
        for table in ("tickets", "judgments", "held_findings"):
            print(table, db.execute(f"SELECT count(*) FROM {table}").fetchone()[0])
    with ledgermod.open_ledger(p.REPO, access=ledgermod.LedgerAccess.READ_ONLY) as ledger:
        state = planner._selection_state(
            ledger, row, config, doc, p.REPO, settings.first_files, config.assignment(p.UNIT).open_tickets,
            lambda: planner.berth_board.read_board(p.REPO), record).value()
    assert state["board"]["status"] == "available", state["board"]
    (root / "state.json").write_text(json.dumps(state, sort_keys=True))


def capture():
    store.mkdir()
    shutil.copyfile(os.environ.get("PROBE_BINARY", Path.home() / ".cargo/bin/cargo-style"), binary)
    binary.chmod(0o700)
    print("binary", hashlib.sha256(binary.read_bytes()).hexdigest())
    p.archive(root)
    os.environ.update(WARM1684_CHECKOUT=str(root / "claude"), STYLE_READER_BINARY=str(binary),
                      STYLE_LEDGER_STATE_DIR=str(p.LIVE.parent), XDG_CACHE_HOME=str(root / "cache"))
    worktree, plan, unit, mounts = p.layout(root)
    os.chdir(script.parent)
    git = p.REPO / ".git"
    board = git / "cargo-berth"
    mark = p.stamp(board / "journal.ndjson")
    shutil.copytree(board, root / "board", symlinks=True)
    assert mark == p.stamp(board / "journal.ndjson")
    # Pin the refs. The sandbox shares the read-only object store with the source.
    tips = [p.git(p.REPO, "rev-parse", "main"), p.git(worktree, "rev-parse", "HEAD")]
    shutil.copytree(git / "refs", root / "refs")
    shutil.copyfile(git / "packed-refs", root / "packed-refs")
    snapshot()
    assert tips == [p.git(p.REPO, "rev-parse", "main"), p.git(worktree, "rev-parse", "HEAD")]
    print("main, unit", tips, unit)
    mounts.extend(["--bind", store, p.LIVE, "--bind", root / "board", board, "--unshare-pid",
                   "--ro-bind", root / "refs", git / "refs", "--ro-bind", root / "packed-refs",
                   git / "packed-refs", "--"])
    p.run(*mounts, sys.executable, "-I", "-B", "-u", script, root, plan, unit, timeout=240)
    (root / "sandbox.json").write_text(json.dumps(list(map(str, mounts))))
    for command in ("queue", "next"):
        target = root / (command + ".json")
        tracing = command == "next" and "PROBE_BINARY" in os.environ
        if tracing:
            # The next call must compute all follow proofs, including those from a previous build.
            with closing(sqlite3.connect(store / "selection.sqlite")) as db, db:
                db.execute("DROP TABLE IF EXISTS follow_memos")
        with target.open("wb") as out, (root / (command + ".trace")).open("wb") as trace:
            launch = [sys.executable, "-I", "-B", "-c",
                      "import subprocess,sys,resource; r=subprocess.run(sys.argv[1:]); "
                      "print('selector RSS KiB',resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,file=sys.stderr); "
                      "sys.exit(r.returncode)"] if tracing else []
            p.run(*mounts, *launch, binary, command, "--repo", p.REPO, "--ledger", p.LEDGER, "--unit", unit,
                  "--state", root / "state.json", stdout=out, stderr=trace if tracing else None, timeout=1800)
        result = json.loads(target.read_bytes())
        print(command, target.stat().st_size, result["status"], result["observed"]["unit_tip"],
              {k: len(v) for k, v in result.items() if isinstance(v, list)})
    print("capture peak", (p.GROUP / "memory.peak").read_text().strip())
    return result


if len(sys.argv) == 4:
    prepare(Path(sys.argv[2]), sys.argv[3])
else:
    result = capture()
    from scripts.style.style_proposals import Issue, frontmatter, is_decision

    assert result["status"] == "selected"
    decisions = {}
    for item in result["decisions_read"]:
        file = Path(item["path"])
        issue = Issue(file, frontmatter(file))
        assert hashlib.sha256(file.read_bytes()).hexdigest() == item["sha256"]
        if is_decision(issue):
            decisions[str(file)] = {k: issue.value(k) for k in
                                    ("status", "style_rule", "style_answer", "unit", "date_created")}
    (root / "decisions.json").write_text(json.dumps(decisions))
