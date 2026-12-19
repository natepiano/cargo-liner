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
assert root.parent == Path("/build/cargo-liner/style/captures") and root.name.startswith("probeC.")
assert root == Path(os.environ["TMPDIR"]) and root.stat().st_dev == Path("/build").stat().st_dev
split = sys.argv[2:3] == ["split"]
journal_only = sys.argv[2:] == ["journal"]
store = root / "copy"
binary = root / "cargo-style"
assert int((p.GROUP / "memory.max").read_text()) == 2**31
assert (p.GROUP / "memory.swap.max").read_text().strip() == "0"


def snapshot():
    # Never open a live file with SQLite. Reject a concurrent write to either database.
    # The disposable cache and the authoritative ledger have independent revisions.
    # On a race, read every byte again. Reuse only identical blocks in the private file.
    for source in ((p.LEDGER,) if journal_only else (p.FACTS, p.LEDGER)):
        hashes = {}
        with (store / source.name).open("xb") as dst:
            for attempt in range(4):
                before = p.file_stamps(source)
                assert all(before[source.name + suffix] is None for suffix in p.SIDECARS), before
                written = size = 0
                with p.readonly_file(source) as src:
                    while data := src.read(2**20):
                        digest = hashlib.sha256(data).digest()
                        if hashes.get(size) != digest:
                            dst.seek(size)
                            assert dst.write(data) == len(data)
                            hashes[size] = digest
                            written += len(data)
                        size += len(data)
                print(source.name, attempt, size, "written", written)
                if before == p.file_stamps(source) and size == before[source.name][0]:
                    dst.truncate(size)
                    print("stable copy", before)
                    break
            else:
                raise RuntimeError(f"{source.name} changed in every copy")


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
    if split:
        # The first run lost 487 decision inputs during the trial. Pin the earlier vault tree.
        vault = Path.home() / "rust/hanadocs"
        revision = "d3f2af68b4409ac0fb48bd380b9a9932ac5e49d8"
        folder = root / "vault"
        folder.mkdir()
        archive = root / "inputs.tar"
        with archive.open("wb") as out:
            p.run("git", "--no-optional-locks", "-C", vault, "archive", revision, "issues", "archive", stdout=out)
        p.run("tar", "-xf", archive, "-C", folder)
        for name in ("issues", "archive"):
            mounts[-1:-1] = ["--ro-bind", folder / name, vault / name]
        print("fixed vault", revision)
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


def compact(raw, reply, adapter, stages, number):
    import ctypes as c
    from time import perf_counter
    lib = c.CDLL("/nix/store/cwrzplb333jy04vyv5k3x80jkmc42sy8-zstd-1.5.7/lib/libzstd.so.1")
    lib.ZSTD_compress.argtypes = [c.c_void_p, c.c_size_t, c.c_void_p, c.c_size_t, c.c_int]
    lib.ZSTD_decompress.argtypes = [c.c_void_p, c.c_size_t, c.c_void_p, c.c_size_t]
    lib.ZSTD_compress.restype = lib.ZSTD_decompress.restype = c.c_size_t

    def encode(data, level):
        buf = c.create_string_buffer(lib.ZSTD_compressBound(len(data)))
        n = lib.ZSTD_compress(buf, len(buf), data, len(data), level)
        assert n <= len(buf)
        return buf[:n]

    scores = {}
    for level in (3, 5, 9, 15):
        start = perf_counter()
        wire = encode(raw, level)
        middle = perf_counter()
        decoded = c.create_string_buffer(len(raw))
        n = lib.ZSTD_decompress(decoded, len(raw), wire, len(wire))
        assert n == len(raw)
        recovered = decoded.raw
        parsed = adapter._selection_reply("next", subprocess.CompletedProcess([], 0, recovered.decode(), ""))
        end = perf_counter()
        assert recovered == raw and parsed == reply
        scores[f"size{level}"] = len(wire)
        scores[f"serialize{level}"] = stages["encode"] + middle - start
        scores[f"parse{level}"] = end - middle
        scores[f"total{level}"] = stages["encode"] + end - start
        scores[f"with_write{level}"] = scores[f"total{level}"] + stages["write_reply"]
    if number == "1":
        def dump(obj):
            return json.dumps(obj, ensure_ascii=False, separators=(",", ":")).encode()
        assert dump(reply) + b"\n" == raw
        groups = ("notes", "effects", "decisions_read")
        for key in (*groups, "other"):
            data = dump(reply[key] if key in groups else {k:v for k,v in reply.items() if k not in groups})
            print("part", key, len(data), *(len(encode(data, level)) for level in (3, 5, 9, 15)))
        print("fields", {k: len(dump(v)) for k,v in reply.items()})
    return scores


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
        sample.update(compact(result.stdout, reply, adapter, stages, number))
        sample["output_counts"] = sample["combined"] + stages["evidence"]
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
