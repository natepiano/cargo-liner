"""Capture the inputs in a private directory. Use the step A adapter and mount helpers."""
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
split = sys.argv[2:3] == ["split"]
journal_only = sys.argv[2:] == ["journal"]
store = root / "copy"
binary = root / "cargo-style"
assert int((p.GROUP / "memory.max").read_text()) == 2**31
assert (p.GROUP / "memory.swap.max").read_text().strip() == "0"


def snapshot():
    # Never open a live file with SQLite. Reject a concurrent write to either database.
    before = p.input_stamps()
    for source in ((p.LEDGER,) if journal_only else (p.FACTS, p.LEDGER)):
        for suffix in p.SIDECARS:
            assert before[source.name][source.name + suffix] is None, before
        with p.readonly_file(source) as src, (store / source.name).open("xb") as dst:
            shutil.copyfileobj(src, dst, 2**20)
            assert dst.tell() == before[source.name][source.name][0]
            print(source.name, dst.tell())
    after = p.input_stamps()
    assert before[p.LEDGER.name] == after[p.LEDGER.name]
    assert journal_only or before == after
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
    shutil.copyfile(Path(sys.argv[3]) if split else Path.home() / ".cargo/bin/cargo-style", binary)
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
    if journal_only:
        p.run(*mounts, sys.executable, "-I", "-B", "-u", script.parent / "journal.py", root, unit, timeout=600)
        return
    p.run(*mounts, sys.executable, "-I", "-B", "-u", script, root, plan, unit, timeout=240)
    # Each request gets a new adapter process and a new Rust process.
    for number in range(1, 21):
        p.run(*mounts, sys.executable, "-I", "-B", "-u", script, root, unit, "reply", str(number), timeout=1800)
    import statistics
    samples = [json.loads(line) for line in (root / "samples").read_text().splitlines()]
    assert len(samples) == 20
    print("distinct replies", len({s["digest"] for s in samples}))
    for key in samples[0].keys() - {"digest", "number"}:
        values = sorted(sample[key] for sample in samples)
        print("median p95 max", key, statistics.median(values), values[18], values[19])
    print("reply p95", "PASS" if sorted(s["combined"] for s in samples)[18] <= .15 else "FAIL")
    if not split:
        p.run(*mounts, sys.executable, "-I", "-B", "-u", script.parent / "journal.py", root, unit, timeout=600)


def reply(unit, number):
    from time import perf_counter
    assert p.LEDGER.samefile(store / p.LEDGER.name)
    p.adapter_imports()
    from scripts.style import style_next_adapter as adapter

    times = root / number
    times.mkdir()
    os.environ["STYLE_STAGE_TIMES"] = str(times)
    start = perf_counter()
    result = p.run(binary, "next", "--repo", p.REPO, "--ledger", p.LEDGER, "--unit", unit,
                   "--state", root / "state.json", capture_output=True, stdin=subprocess.DEVNULL, timeout=1750)
    parse = perf_counter()
    reply = adapter._selection_reply("next", subprocess.CompletedProcess(
        result.args, result.returncode, result.stdout.decode(), result.stderr.decode()))
    end = perf_counter()
    assert reply["status"] == "selected", reply["status"]
    report, = times.glob("cargo-style-*.json")
    stages = {s["name"]: s["seconds"] for s in json.loads(report.read_text())["stages"]}
    parts = {}
    if "encode" in stages:
        parts = {k: stages[k] for k in ("reply", "decision_reads", "drop_projection", "spool_read",
                 "spool_decode", "drop_spool", "evidence", "encode", "drop_reply", "drop_refill", "write_reply")}
    rust = sum(parts.values()) if parts else stages["reply"]
    required = stages["encode"] + stages["write_reply"] if parts else rust
    counts = {k: len(reply[k]) for k in ("notes", "effects", "decisions_read")}
    sample = dict(number=number, bytes=len(result.stdout), **counts, rust=rust, python=end-parse,
                  combined=required+(end-parse), wall=end-start, digest=hashlib.sha256(result.stdout).hexdigest())
    if parts:
        sample.update(parts, refill=rust-parts["write_reply"],
                      cleanup=sum(v for k,v in parts.items() if k.startswith("drop_")),
                      spool=parts["spool_read"]+parts["spool_decode"])
    print("reply", json.dumps(sample))
    with (root / "samples").open("a") as stream:
        print(json.dumps(sample), file=stream)


if len(sys.argv) == 4 and not split:
    prepare(Path(sys.argv[2]), sys.argv[3])
elif len(sys.argv) == 5:
    reply(sys.argv[2], sys.argv[4])
else:
    try:
        capture()
    finally:
        print("charged peak and events", (p.GROUP / "memory.peak").read_text(), (p.GROUP / "memory.events").read_text())
