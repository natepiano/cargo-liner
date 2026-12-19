"""Check the private ledger against independent row reads and revision changes."""
import json
from pathlib import Path
import re
import statistics
import subprocess
import sys
import time

sys.path.insert(0, "/session/style-warm1684/warm1684-recall")
import pilot as p

root = Path(sys.argv[1])
unit = sys.argv[2]
assert p.LEDGER.samefile(root / "copy" / p.LEDGER.name)
assert int((p.GROUP / "memory.max").read_text()) == 2**31
_, _, config, module, _, _, _, _ = p.adapter_imports()
from scripts.style import style_next_adapter as adapter


def inventory(db):
    tables = {t for t, in db.execute("SELECT name FROM sqlite_master WHERE type='table'")
              if not t.startswith("sqlite_")}
    assert db.execute("SELECT version FROM schema_version").fetchall() == [(54,)]
    required = set(module.LEDGER_REVISION_TABLES) | {"ledger_revision", "schema_version"}
    optional = {"ticket_berth_claims", "ticket_berth_claim_work", "ticket_berth_worktrees", "ticket_berth_releases"}
    sources = {t for t in tables if not t.startswith("refill_")}
    print("additional tables", sorted(sources - required))
    assert required <= sources <= required | optional, (required - sources, sources - required - optional)
    keys = {}
    # The selector excludes private refill caches. Include the input cache to test its writer.
    for table in sorted(tables):
        if table.startswith("refill_") and table != "refill_inputs":
            continue
        assert re.fullmatch(r"\w+", table)
        info = db.execute(f'PRAGMA table_info("{table}")').fetchall()
        names = [c[1] for c in info if c[5] or re.search(
            "rule|path|proposal|unit|finding|ticket|file|cell|crate|site|branch|generation|revision|^value$|^plan$", c[1])]
        if not any(c[5] for c in info):
            names.append("rowid")
        keys[table] = names
        print("keys", table, *names)
    return keys


def triggers(keys):
    result = {}
    for table, names in keys.items():
        def fields(side):
            parts = ",".join(f"""'{n}',{side}."{n}" """ for n in names)
            return f"json_object({parts})"
        for op in ("INSERT", "UPDATE", "DELETE"):
            name = f"probe_{table}_{op}"
            old = fields("OLD") if op != "INSERT" else "NULL"
            new = fields("NEW") if op != "DELETE" else "NULL"
            result[name] = f"""CREATE TRIGGER {name} AFTER {op} ON "{table}" BEGIN
                INSERT INTO probe_log(entity,op,former,current) VALUES ('{table}','{op}',{old},{new}); END"""
    return result


def benchmark(db, definitions):
    # Measure the same batch with both schemas. Undo each batch after timing.
    db.execute("CREATE TABLE probe_log(seq INTEGER PRIMARY KEY AUTOINCREMENT,entity,op,former,current)")
    samples = {False: [], True: []}
    for iteration in range(21):
        for enabled in (False, True) if iteration % 2 == 0 else (True, False):
            db.execute("SAVEPOINT batch")
            if enabled:
                for sql in definitions.values():
                    db.execute(sql)
            start = time.perf_counter_ns()
            db.executemany("UPDATE ticket_counter SET value=value+1 WHERE id=1", [()] * 500)
            elapsed = (time.perf_counter_ns() - start) / 500000
            assert db.execute("SELECT count(*) FROM probe_log").fetchone()[0] == 1000 * enabled
            db.execute("ROLLBACK TO batch")
            db.execute("RELEASE batch")
            if iteration:
                samples[enabled].append(elapsed)
    for label, values in [*samples.items(), ("added", [b-a for a,b in zip(samples[False], samples[True])])]:
        print("us/write median p95 max", label, statistics.median(values), sorted(values)[18], max(values))
    for sql in definitions.values():
        db.execute(sql)
    db.commit()


def verify(ledger):
    db = ledger._connection
    ledger._ticket_source = config.ReaderSource.PYTHON
    db.execute("DELETE FROM sync_waits WHERE unit=?", (unit,))
    db.commit()
    keys = inventory(db)
    definitions = triggers(keys)
    benchmark(db, definitions)
    cookie = db.execute("PRAGMA schema_version").fetchone()

    def intact():
        actual = dict(db.execute("SELECT name,sql FROM sqlite_master WHERE type='trigger' AND name GLOB 'probe_*'"))
        return actual == definitions and cookie == db.execute("PRAGMA schema_version").fetchone()

    assert intact()
    print("coverage", len(keys), len(definitions))
    identity, = db.execute("SELECT finding_id FROM held_findings WHERE build_ticket='' AND state='filed' LIMIT 1").fetchone()
    path = "src/probe1684.rs"
    context = adapter.EffectContext(ledger, p.REPO)

    def rust(action, data, fail=False):
        result = subprocess.run([root / "cargo-style", "ticket", action, "--repo", p.REPO, "--ledger", p.LEDGER],
                                input=json.dumps(data), text=True, capture_output=True, timeout=40)
        if fail:
            assert result.returncode == 2 and "probe abort" in result.stderr, result
        else:
            assert result.returncode == 0, result.stderr
            return json.loads(result.stdout)

    def need(blocked, fail=False):
        return rust("finding-need", dict(identity=identity, path=path, revision=ledger.selection_revision(),
                                         recorded_at="probe", blocked=blocked), fail)

    def effect(kind, **fields):
        with ledger.selection_write():
            adapter.apply_effects(context, [dict(kind=kind, **fields)])

    counter = ("ticket_counter", "id=1", ())
    sync = ("sync_waits", "unit=?", (unit,))
    acquired, blocked = [(t, "finding_id=? AND path=?", (identity, path))
                         for t in ("finding_needs", "blocked_finding_needs")]
    def row(target):
        table, where, args = target
        cols = ",".join(f'"{n}"' for n in keys[table])
        result = db.execute(f'SELECT {cols} FROM "{table}" WHERE {where}', args).fetchone()
        return None if result is None else dict(zip(keys[table], result))

    def check(label, operation, *targets, rollback=False):
        seq = db.execute("SELECT coalesce(max(seq),0) FROM probe_log").fetchone()[0]
        before = [row(t) for t in targets]
        revision = ledger.selection_revision()
        operation()
        after = [row(t) for t in targets]
        expected = []
        for target, a, b in zip(targets, before, after):
            if rollback:
                assert a == b
                continue
            op = "INSERT" if a is None else "DELETE" if b is None else "UPDATE"
            assert a != b, (label, target)
            expected.append((target[0], op, a, b))
        records = db.execute("SELECT * FROM probe_log WHERE seq>? ORDER BY seq", (seq,)).fetchall()
        assert [r[0] for r in records] == list(range(seq+1, seq+1+len(records)))
        observed = [(t, op, a and json.loads(a), b and json.loads(b))
                    for _, t, op, a, b in records]
        changes = [r for r in observed if r[0] != "ledger_revision"]
        revisions = [r for r in observed if r[0] == "ledger_revision"]
        print(label, [(r[0], r[1]) for r in changes], "revision writes", len(revisions))
        assert changes == expected, (label, expected, changes)
        assert len(revisions) == sum(t in module.LEDGER_REVISION_TABLES for t, *_ in expected)
        for _, op, old, new in revisions:
            assert op == "UPDATE" and old == dict(id=1, revision=revision) and new["id"] == 1
            revision = new["revision"]
        assert revision == ledger.selection_revision() and intact()

    assert row(acquired) is row(blocked) is None
    value = row(counter)["value"] + 1
    check("Python reserve", lambda: effect("advance_ticket_counter", value=value), counter)
    check("Python wait", lambda: effect("wait_for_sync", unit=unit), sync)
    check("Python clear", lambda: effect("clear_sync_wait", unit=unit), sync)
    def refuse():
        try:
            effect("advance_ticket_counter", value=-1)
        except adapter.StaleSelection:
            return
        raise AssertionError("Expected a stale counter")
    check("Python failed savepoint", refuse, counter, rollback=True)
    facts = ledger._judgment_facts()
    check("Python refill", lambda: facts.publish_input("probe1684", [path], 1, "stored"),
          ("refill_inputs", "object_store=? AND input_kind=?", (facts.object_store, "probe1684")))
    check("Python need", lambda: ledger.finding_need(identity, path), acquired)
    check("Rust reserve", lambda: rust("reserve-id", {}), counter)
    check("Rust block", lambda: need(True), acquired, blocked)
    check("Rust acquire", lambda: need(False), blocked, acquired)
    rule, generation = db.execute("SELECT rule,generation FROM rule_generations LIMIT 1").fetchone()
    def advance():
        rust("withdraw-superseded", dict(revision=ledger.selection_revision(), recorded_at="probe",
             cancelled=[], withdrawn=[], generations=[dict(rule=rule, generation=generation,
             current_blob="a"*40, fresh_judgments=[])]))
    check("Rust generation", advance, ("rule_generations", "rule=?", (rule,)))

    def fail_block():
        db.execute("""CREATE TRIGGER abort_probe BEFORE INSERT ON blocked_finding_needs
                      BEGIN SELECT RAISE(ABORT,'probe abort'); END""")
        need(True, True)
        db.execute("DROP TRIGGER abort_probe")
    # The extra trigger changes the schema cookie twice.
    cookie = (cookie[0]+2,)
    check("Rust failed block", fail_block, acquired, blocked, rollback=True)

    def move():
        with db:
            db.execute("UPDATE finding_needs SET path=? WHERE finding_id=? AND path=?", (path+"2", identity, path))
    check("SQL move", move, ("finding_needs", "finding_id=? AND path IN (?,?)", (identity,path,path+"2")))
    def change():
        with db:
            db.execute("UPDATE held_findings SET path=?,proposal=?,rule=? WHERE finding_id=?",
                       (path, "probe.md", "probe-rule", identity))
    check("SQL dependency change", change, ("held_findings", "finding_id=?", (identity,)))
    print("verified rows", db.execute("SELECT count(*) FROM probe_log").fetchone()[0])
    # Detect implicit replacement deletes even when SQLite omits delete triggers.
    db.execute("SAVEPOINT replacement")
    db.execute("DELETE FROM fold_withdrawals WHERE finding_id=?", (identity,))
    db.execute("INSERT INTO fold_withdrawals VALUES (?,?)", (identity,"first"))
    db.execute("""CREATE TRIGGER probe_replace BEFORE INSERT ON fold_withdrawals
                  WHEN EXISTS(SELECT 1 FROM fold_withdrawals WHERE finding_id=NEW.finding_id)
                  BEGIN SELECT RAISE(ABORT,'untracked replacement'); END""")
    try:
        db.execute("INSERT OR REPLACE INTO fold_withdrawals VALUES (?,?)", (identity,"second"))
    except Exception as error:
        assert "untracked replacement" in str(error)
    else:
        raise AssertionError("Missed a replacement")
    db.execute("ROLLBACK TO replacement")
    db.execute("RELEASE replacement")
    assert intact()
    print("Replacement guard refused a conflicting fold write")
    db.execute("DROP TRIGGER probe_ticket_counter_UPDATE")
    seq = db.execute("SELECT max(seq) FROM probe_log").fetchone()[0]
    old = row(counter)
    rust("reserve-id", {})
    missed = db.execute("SELECT entity FROM probe_log WHERE seq>?", (seq,)).fetchall()
    assert old != row(counter) and missed == [("ledger_revision",)] and not intact()
    print("PASS: detected missing counter update from Rust", missed)


with module.Ledger(p.REPO, p.LEDGER) as ledger:
    verify(ledger)
