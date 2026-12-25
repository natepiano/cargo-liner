#!/usr/bin/env -S python3 -I -B
"""Time one seed and twenty unchanged selections with a writable fact store for the seed."""

from contextlib import contextmanager
import ctypes
from dataclasses import dataclass
from datetime import datetime, timezone
import fcntl
from functools import lru_cache
import hashlib
from importlib.machinery import PathFinder
import json
import os
from pathlib import Path
import selectors
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
HOME = Path.home()
CLAUDE = HOME / ".claude"
CLAUDE_COMMIT = os.environ.get("WARM1684_ADAPTER_COMMIT")
REPO = HOME / "rust/cargo-liner"
LIVE = HOME / ".local/state/style/cargo-liner"
LEDGER = LIVE / "ledger.sqlite"
FACTS = LIVE / "selection.sqlite"
UNIT = "cargo-liner-style"


@dataclass(frozen=True)
class Binary:
    revision: str
    path: Path
    sha: str
    program_version: str



BINARY = Binary(
    "f41e7fd65811efa1a5b2a015f85c624c114b98d0",
    Path("/home/natepiano/.cargo/bin/cargo-style"),
    "bebfbe4dfd18f1ed5a85ed2f3c66ead80468df07858d8790b8433085cb470808",
    "34741e9b041a55e9f98f59c6675e3269feeaf622fd5ee9a5b55abe10af3272d3",
)
SIDECARS = ("-wal", "-shm", "-journal")
LEDGER_DEVICE = "nvme0n1"
DEVICES = {Path("/sys/class/block", name, "dev").read_text().strip(): name
           for name in ("nvme0n1", "nvme1n1", "zram0")}
WRITE_LIMIT = 1_000_000_000
SEED_NOTE = 10_000_000
SEED_LIMIT = 100_000_000
STOP_WRITES = 700_000_000
MAX_SECONDS = 25 * 60
MAX_PREFLIGHT_SECONDS = 60 * 60
GROUP = Path("/sys/fs/cgroup") / Path("/proc/self/cgroup").read_text().strip().split(":", 2)[2].lstrip("/")


def emit(kind, **values):
    print(kind, json.dumps(values, sort_keys=True), flush=True)


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def git(repo, *args):
    return run("git", "--no-optional-locks", "-C", repo, *args,
               stdout=subprocess.PIPE, text=True).stdout.strip()


def io_counts():
    counts = {name: [0, 0] for name in DEVICES.values()}
    for line in (GROUP / "io.stat").read_text().splitlines():
        key, *fields = line.split()
        if key in DEVICES:
            values = dict(field.split("=") for field in fields)
            counts[DEVICES[key]] = [int(values.get(field, 0)) for field in ("rbytes", "wbytes")]
    return counts


def report_io(stage, before):
    after = io_counts()
    emit("io", stage=stage, devices=io_difference(after, before))
    return after


def io_difference(after, before):
    return {name: [r - before[name][0], w - before[name][1]] for name, (r, w) in after.items()}


def total_writes(counts):
    return sum(w for _, w in counts.values())


def phase(root, stage, counts):
    pending = root / "phase.pending"
    pending.write_text(json.dumps([stage, counts]))
    pending.replace(root / "phase.json")


def stamp(path):
    try:
        info = path.stat()
    except FileNotFoundError:
        return None
    return [info.st_size, info.st_mtime_ns, info.st_ctime_ns, info.st_ino]


def file_stamps(database):
    return {database.name + suffix: stamp(database.with_name(database.name + suffix))
            for suffix in ("", *SIDECARS)}


def size_and_mtime(files):
    return {name: version[:2] if version is not None else None for name, version in files.items()}


def input_stamps():
    return {database.name: file_stamps(database) for database in (LEDGER, FACTS)}


def sidecars(files, stage, previous=None):
    for database, versions in files.items():
        for suffix in SIDECARS:
            name = database + suffix
            version = versions[name]
            if version is not None and (previous is None or version != previous[database][name]):
                emit("live_sidecar", stage=stage, path=str(LIVE / name), size=version[0],
                     time=datetime.now(timezone.utc).isoformat())


def data_stamps(snapshot, database):
    files = snapshot[database.name]
    return tuple(files[database.name + suffix] for suffix in ("", "-wal", "-journal"))


def readonly_file(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOATIME)
    return os.fdopen(fd, "rb")


def read_stamp():
    expected = input_stamps()
    sidecars(expected, "trial_start")
    with readonly_file(LEDGER) as source:
        header = source.read(20)
    if header[18:20] != b"\x01\x01":
        raise RuntimeError("The live ledger does not use a rollback journal")
    return expected


@lru_cache(maxsize=None)
def checkout_at(directory):
    for parent in (directory, *directory.parents):
        if (parent / "scripts/lib/py").is_file():
            return parent
    return None


class CheckoutImports:
    """Check a module's origin before Python runs its code."""

    def __init__(self, checkout):
        self.checkout = checkout

    def check_path(self, name, location):
        if not location or location in ("built-in", "frozen"):
            return
        path = Path(location).resolve()
        if path.is_relative_to(self.checkout):
            return
        if name == "scripts" or name.startswith("scripts.") or checkout_at(path.parent):
            raise ImportError(f"{name} resolves outside {self.checkout}: {path}")

    def check_spec(self, name, spec):
        if spec is not None:
            self.check_path(name, spec.origin)
            for path in spec.submodule_search_locations or ():
                self.check_path(name, path)

    def find_spec(self, fullname, path=None, target=None):
        spec = PathFinder.find_spec(fullname, path, target)
        self.check_spec(fullname, spec)
        return spec


@lru_cache(maxsize=1)
def adapter_imports():
    if not sys.flags.isolated:
        raise RuntimeError("Run the adapter with Python -I")
    checkout = Path(os.environ["WARM1684_CHECKOUT"]).resolve(strict=True)
    os.chdir(checkout)
    sys.path[:] = [str(checkout), *(entry for entry in sys.path if entry and not checkout_at(Path(entry).resolve()))]
    guard = CheckoutImports(checkout)
    for name, module in tuple(sys.modules.items()):
        if module is not None:
            guard.check_spec(name, getattr(module, "__spec__", None))
            guard.check_path(name, getattr(module, "__file__", None))
    sys.meta_path[sys.meta_path.index(PathFinder)] = guard
    from scripts.production import record_store, staff
    from scripts.style import style_config, style_ledger, style_plan, style_stage_times
    from scripts.style.unit_files import unit_worktrees
    from scripts.style.unit_plans import unit_plan_path
    return record_store, staff, style_config, style_ledger, style_plan, style_stage_times, unit_worktrees, unit_plan_path


def fixture_state():
    return HOME.parent == Path("/dev/shm") and HOME.name.startswith("warm1684-fixture.")


def sandbox_mounts():
    mounts = ["bwrap", "--die-with-parent", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]
    # The private /dev mount hides the fixture home in /dev/shm.
    if HOME.is_relative_to("/dev/shm"):
        mounts.extend(("--ro-bind", str(HOME), str(HOME)))
    return mounts


def layout(root, *, dry=False):
    record_store, staff, style_config, _, _, _, unit_worktrees, unit_plan_path = adapter_imports()
    staff_file = staff.record_path().resolve()
    record = staff.snapshot()
    config = style_config.config_for_unit(UNIT, record)
    row = next(row for row in unit_worktrees(config.route.doc) if row.unit == UNIT)
    worktree = row.worktree.resolve()
    common = Path(git(worktree, "rev-parse", "--path-format=absolute", "--git-common-dir"))
    objects = common / "objects"
    if (objects / "info/alternates").exists():
        raise RuntimeError(f"The live object store already uses alternates: {objects}")
    plan = unit_plan_path(row.unit, worktree).resolve()
    proposal_root = style_config.proposals_folder(config.route.doc).resolve()
    vault = HOME / "rust/hanadocs"
    state = record_store.state_root().resolve()
    locks = HOME / ".local/state/proposal-issue/locks"
    overlays = {worktree, common, proposal_root, state, locks}
    for owner, member in record_store.store_owners(record_store.RecordKind.PROPOSAL, record).items():
        overlays.update(path.resolve() for path in record_store.known_folders(
            record_store.RecordKind.PROPOSAL, owner, document=record_store.local_document(member)))
    if (vault / "issues").is_dir():
        overlays.add(vault / "issues")
    if dry:
        for path in (REPO, worktree, common, plan, objects, staff_file, proposal_root, state):
            if not os.access(path, os.R_OK):
                raise RuntimeError(f"An adapter input is unreadable: {path}")
        emit("dry_paths", worktree=str(worktree), plan=str(plan), objects=str(objects))
        return
    (root / "staff.json").write_bytes(staff_file.read_bytes())
    snapshot = root / "claude"
    mounts = [*sandbox_mounts(),
              "--unshare-net", "--bind", str(root), str(root),
              "--ro-bind", str(snapshot), str(snapshot),
              "--ro-bind", str(snapshot / "scripts"), str(CLAUDE / "scripts"),
              "--ro-bind", str(root / "python-shim"), str(snapshot / "scripts/lib/py"),
              "--ro-bind", str(root / "python-shim"), str(CLAUDE / "scripts/lib/py"),
              "--ro-bind", str(root / "staff.json"), str(staff_file)]
    for path in sorted(overlays, key=lambda path: (len(path.parts), path)):
        if path.is_dir():
            mounts.extend(("--overlay-src", str(path), "--tmp-overlay", str(path)))
    if not locks.is_dir():
        mounts.extend(("--tmpfs", str(locks)))
    mounts.extend(("--ro-bind", str(objects), str(objects)))
    return worktree, plan, str(row.staff_id), mounts


def state_mounts(seed):
    if not seed:
        return ["--ro-bind", LIVE, LIVE]
    mounts = ["--bind", LIVE, LIVE]
    writable = {FACTS.name + suffix for suffix in ("", *SIDECARS)}
    for path in LIVE.iterdir():
        if path.name not in writable and not path.is_symlink():
            mounts.extend(("--ro-bind", path, path))
    return mounts


def wal_header(data):
    if len(data) < 32:
        return None
    magic, version, size, seq, a, b = struct.unpack_from(">6I", data)
    return dict(magic=hex(magic), version=version, page_size=size, sequence=seq, salts=[a, b])


def seed_writes(root):
    # Use the seed's writes to distinguish its frames from concurrent appends.
    import ast
    import re
    from collections import Counter
    pattern = re.compile(r'pwrite64\(\d+<.*/(selection\.sqlite(?:-wal|-shm)?)>, (".*?")(?:\.\.\.)?, (\d+), (\d+)\) = (\d+)$')
    sizes = Counter()
    frames = []
    headers = []
    with readonly_file(FACTS) as source:
        size = int.from_bytes(source.read(18)[16:], "big")
        if size == 1:
            size = 65536
    for trace in root.glob("opens.*"):
        with trace.open(errors="replace") as lines:
            for line in lines:
                match = pattern.fullmatch(line.rstrip())
                if not match:
                    continue
                name, data, length, offset, written = match.groups()
                sizes[name] += int(written)
                if name != "selection.sqlite-wal" or written != length:
                    continue
                if int(offset) == 0 and int(length) >= 32:
                    headers.append(wal_header(ast.literal_eval("b" + data)))
                if int(offset) >= 32 and (int(offset)-32) % (size+24) == 0 and int(length) >= 24:
                    page, end, a, b = struct.unpack_from(">4I", ast.literal_eval("b" + data))
                    frames.append([int(offset), page, end, a, b])
    return dict(bytes=dict(sizes), headers=headers, frames=frames)


def frame_report(target, roots, writes):
    from collections import Counter
    frames = writes["frames"]
    counts = Counter(frame[1] for frame in frames)
    owners = {int(page): name for page, name in roots}
    owners[1] = "sqlite_schema"
    # Read the committed prefix of the private WAL and use its latest page versions.
    wal = target.with_name(target.name + "-wal")
    versions = {}
    matches = 0
    with readonly_file(FACTS) as main, wal.open("rb") as log:
        header = main.read(100)
        size = int.from_bytes(header[16:18], "big")
        if size == 1:
            size = 65536
        usable = size - header[20]
        wh = wal_header(log.read(32))
        pending = {}
        traced = set(map(tuple, frames))
        if wh and wh["page_size"] == size:
            for offset in range(32, wal.stat().st_size - size - 23, size + 24):
                log.seek(offset)
                page, end, a, b = struct.unpack(">4I", log.read(16))
                if not page or [a,b] != wh["salts"]:
                    break
                matches += (offset, page, end, a, b) in traced
                pending[page] = offset + 24
                if end:
                    versions.update(pending)
                    pending.clear()

        def read(page):
            if page in versions:
                return os.pread(log.fileno(), size, versions[page])
            return os.pread(main.fileno(), size, (page-1)*size)

        def varint(data, pos):
            value = 0
            for i in range(9):
                byte = data[pos]
                pos += 1
                if i == 8:
                    return value*256 + byte, pos
                value = value*128 + (byte & 127)
                if byte < 128:
                    return value, pos

        # Follow interior links. Read leaf pages only when the seed wrote them.
        todo = [(p,0) for p in owners]
        leaf_depth = {}
        seen = set()
        while todo and len(seen) < 50000:
            page, depth = todo.pop()
            if depth == leaf_depth.get(owners[page]) and page not in counts:
                continue
            if page in seen:
                continue
            seen.add(page)
            data = read(page)
            base = 100 if page == 1 else 0
            if len(data) != size or data[base] not in (2, 5, 10, 13):
                continue
            kind = data[base]
            interior = kind in (2, 5)
            if not interior:
                leaf_depth[owners[page]] = depth
            if not interior and page not in counts:
                continue
            def number(pos, width=4):
                return int.from_bytes(data[pos:pos+width], "big")
            def child(p):
                if p and p not in owners:
                    owners[p] = owners[page]
                    todo.append((p, depth+1))
            if interior:
                child(number(base+8))
            for i in range(number(base+3, 2)):
                pos = number(base + (12 if interior else 8) + 2*i, 2)
                if interior:
                    child(number(pos))
                    pos += 4
                if kind == 5 or page not in counts:
                    continue
                payload, pos = varint(data, pos)
                if kind == 13:
                    _, pos = varint(data, pos)
                maximum = usable-35 if kind == 13 else (usable-12)*64//255-23
                if payload <= maximum:
                    continue
                minimum = (usable-12)*32//255-23
                local = minimum + (payload-minimum) % (usable-4)
                overflow = number(pos + (minimum if local > maximum else local))
                while overflow in counts and overflow not in owners:
                    owners[overflow] = owners[page]
                    overflow = int.from_bytes(read(overflow)[:4], "big")
    return dict(frames=len(frames), distinct=len(counts), matching_private_headers=matches,
                commits=sum(bool(f[2]) for f in frames), salts=sorted(set(tuple(f[3:]) for f in frames)),
                by_object=dict(Counter(owners.get(f[1], "unknown") for f in frames)),
                distinct_by_object=dict(Counter(owners.get(p, "unknown") for p in counts)))


def count_facts(root, stage):
    # SQLite builds its WAL index in RAM. It cannot access the live index through this path.
    before = io_counts()
    with tempfile.TemporaryDirectory(dir=root) as folder:
        target = Path(folder) / FACTS.name
        target.touch()
        main_bytes = FACTS.stat().st_size
        private_wal = target.with_name(target.name + "-wal")
        try:
            source = readonly_file(FACTS.with_name(FACTS.name + "-wal"))
        except FileNotFoundError:
            wal_bytes = 0
        else:
            with source, target.with_name(target.name + "-wal").open("wb") as output:
                wal_bytes = os.fstat(source.fileno()).st_size
                if wal_bytes > 128_000_000:
                    raise RuntimeError("The WAL exceeds the RAM budget for the count")
                remaining = wal_bytes
                while remaining:
                    block = source.read(min(remaining, 1024 * 1024))
                    if not block:
                        raise RuntimeError("The WAL shrank during the count")
                    output.write(block)
                    remaining -= len(block)
        header = None
        if wal_bytes:
            with private_wal.open("rb") as source:
                header = wal_header(source.read(32))
        result = run(*sandbox_mounts(), "--bind", folder, folder, "--ro-bind", FACTS, target,
                     "--", sys.executable, "-I", "-B", __file__, "count", target,
                     stdout=subprocess.PIPE, text=True)
        rows, roots = json.loads(result.stdout)
        if stage == "after_seed":
            writes = json.loads((root / "writes.json").read_text())
            private_wal.touch(exist_ok=True)
            emit("seed_frames", **frame_report(target, roots, writes))
    emit("store", stage=stage, main_bytes=main_bytes, wal_bytes=wal_bytes, header=header)
    after = report_io(stage, before)
    emit("fact_rows", stage=stage, rows=rows, total=sum(rows.values()), wal_bytes=wal_bytes, io=after)
    if total_writes(io_difference(after, before)):
        raise RuntimeError("The fact count wrote to a device")
    return rows


def count_tables(path):
    import sqlite3
    from contextlib import closing
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        db.execute("PRAGMA query_only=ON")
        db.execute("BEGIN")
        names = db.execute("SELECT name FROM sqlite_master WHERE type='table' "
                           "AND name NOT LIKE 'sqlite_%' AND name != 'fixture_activity'")
        rows = {}
        for name, in names:
            quoted = name.replace('"', '""')
            rows[name] = db.execute(f'SELECT count(*) FROM "{quoted}"').fetchone()[0]
        roots = list(db.execute("SELECT rootpage, name FROM sqlite_master WHERE rootpage>0"))
        print(json.dumps([rows, roots]))


@contextmanager
def measure_step(scenario, step):
    before = io_counts()
    start = time.monotonic_ns()
    emit("step_start", scenario=scenario, step=step, start_ns=start)
    try:
        yield
    finally:
        elapsed = time.monotonic_ns() - start
        emit("step_end", scenario=scenario, step=step, seconds=elapsed/1e9,
             devices=io_difference(io_counts(), before))


def seed_state(plan, staff_id, staff, config_module, ledger_module, planner, rows):
    def read_board():
        with measure_step("seed", "board"):
            return planner.berth_board.read_board(REPO)

    record = staff.snapshot()
    config = config_module.config_for_unit(UNIT, record)
    doc = config.route.doc
    row = next(row for row in rows(doc) if row.unit == UNIT)
    if str(row.staff_id) != staff_id:
        raise RuntimeError("The unit identity changed")
    settings = planner.unit_plan_settings(plan.read_text(), REPO)
    with ledger_module.open_ledger(REPO, access=ledger_module.LedgerAccess.READ_ONLY) as ledger:
        if ledger.database != LEDGER:
            raise RuntimeError("Unexpected ledger path")
        state = planner._selection_state(
            ledger, row, config, doc, REPO, settings.first_files, config.assignment(UNIT).open_tickets,
            read_board, record)
    return state.value()


def select(root, plan, staff_id, scenario):
    seed = scenario == "seed"
    if bool(os.statvfs(LIVE).f_flag & os.ST_RDONLY) == seed:
        raise RuntimeError("The fact store mount has the wrong access mode")
    if not os.statvfs(LEDGER).f_flag & os.ST_RDONLY:
        raise RuntimeError("The ledger mount permits writes")
    with measure_step(scenario, "verify"):
        verify_binary(BINARY)
    with measure_step(scenario, "imports"):
        _, staff, config_module, ledger_module, planner, _, rows, _ = adapter_imports()
    # Keep the request identical. Each binary still opens both live databases.
    path = root / "state.json"
    if seed:
        with measure_step(scenario, "build_state"):
            value = seed_state(plan, staff_id, staff, config_module, ledger_module, planner, rows)
            path.write_text(json.dumps(value, sort_keys=True), encoding="utf-8")
    else:
        with measure_step(scenario, "reuse_state"):
            value = json.loads(path.read_bytes())
    digest = hashlib.sha256(path.read_bytes()).hexdigest()
    arguments = [str(BINARY.path), "next", "--repo", str(REPO), "--ledger", str(LEDGER),
                 "--unit", staff_id, "--state", str(path)]
    command = arguments
    if seed:
        command = ["strace", "-ff", "-qq", "-yy", "-x", "-s", "128", "-e", "trace=open,openat,openat2,creat,pwrite64",
                   "-o", str(root / "opens"), *arguments]
    before = input_stamps()
    binary_io = io_counts()
    emit("step_start", scenario=scenario, step="binary", start_ns=time.monotonic_ns())
    start = time.monotonic_ns()
    result = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, text=True)
    end = time.monotonic_ns()
    after = input_stamps()
    emit("step_end", scenario=scenario, step="binary", seconds=(end-start)/1e9,
         devices=io_difference(io_counts(), binary_io))
    errors = result.stderr
    count = errors.count("fact cache unavailable")
    row_data = dict(arguments=arguments, start_ns=start, end_ns=end, seconds=(end-start)/1e9,
                    code=result.returncode, cache_available=count == 0, warnings=count,
                    stderr=errors[-2000:], ledger_changed=data_stamps(before, LEDGER) != data_stamps(after, LEDGER),
                    board=value["board"], state_sha256=digest)
    wal = FACTS.name + "-wal"
    row_data["wal_sizes"] = [(x[FACTS.name][wal] or [0])[0] for x in (before, after)]
    if seed:
        writes = seed_writes(root)
        (root / "writes.json").write_text(json.dumps(writes))
        row_data["pwrite_bytes"] = writes["bytes"]
        row_data["wal_headers"] = writes["headers"]
        row_data["ledger_opens"] = [line for trace in root.glob("opens.*")
                                    for line in trace.open(errors="replace")
                                    if '"ledger.sqlite"' in line or '/ledger.sqlite"' in line]
    (root / "call.json").write_text(json.dumps(row_data))
    reply = planner.style_next_adapter._selection_reply("next", result)
    if result.returncode:
        raise RuntimeError(f"Selection failed: {reply.get('status')}")


@contextmanager
def setup_step(root, name):
    _, before = json.loads((root / "phase.json").read_text())
    phase(root, name, before)
    yield
    after = report_io(name, before)
    phase(root, "setup_remaining", after)
    if total_writes(after):
        raise RuntimeError(f"The scope wrote to a physical device during {name}")


def run_case(root, views, scenario):
    _, plan, staff_id, mounts = views
    expected = read_stamp()
    if os.environ.get("WARM1684_SETUP_ONLY"):
        return
    with tempfile.TemporaryDirectory(dir=root, prefix=scenario + ".") as folder:
        private = Path(folder)
        env = {**os.environ, "STYLE_READER_BINARY": str(BINARY.path),
               "STYLE_LEDGER_STATE_DIR": str(LIVE.parent), "TMPDIR": folder,
               "XDG_CACHE_HOME": str(private / "cache"), "GIT_OPTIONAL_LOCKS": "0",
               "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "maintenance.auto",
               "GIT_CONFIG_VALUE_0": "false", "PYTHONDONTWRITEBYTECODE": "1"}
        for key in ("STYLE_TEST_SELECTION_SOURCE", "STAFF_FILE", "PYTHONPATH", "CONF_READ_LOG", "CONF_SHIFT_READ_LOG"):
            env.pop(key, None)
        saved = root / "seed-state.json"
        request = [] if scenario == "seed" else ["--ro-bind", saved, private / "state.json"]
        command = [*mounts, *state_mounts(scenario == "seed"), *request, "--unshare-pid", "--", sys.executable, "-I", "-B", __file__,
                   "select", folder, plan, staff_id, scenario]
        with measure_step(scenario, "sandbox"):
            process = subprocess.run(command, env=env, stderr=subprocess.PIPE, text=True)
        sidecars(input_stamps(), scenario, expected)
        diagnostics = private / "call.json"
        call = json.loads(diagnostics.read_text()) if diagnostics.exists() else None
        if call:
            emit("call", scenario=scenario, **call)
        if process.returncode or not call:
            emit("selection_error", scenario=scenario, code=process.returncode,
                 stderr=process.stderr[-3600:])
            raise RuntimeError(f"Selection failed in {scenario}")
        if scenario == "seed":
            (private / "state.json").replace(saved)
            (private / "writes.json").replace(root / "writes.json")
            opens = call["ledger_opens"]
            if not opens or any("O_RDONLY" not in line or "O_RDWR" in line or "O_WRONLY" in line
                                for line in opens):
                raise RuntimeError("The trace did not confirm read-only ledger opens")
        if call["state_sha256"] != hashlib.sha256(saved.read_bytes()).hexdigest():
            raise RuntimeError("The selection request changed")
        if (scenario != "seed" or fixture_state()) and not call["cache_available"]:
            raise RuntimeError("fact cache unavailable")
        return call["seconds"]


def archive(root):
    before = io_counts()
    git_archive = (*sandbox_mounts(), "--", "git", "--no-optional-locks", "-C", CLAUDE)
    tree = run(*git_archive, "ls-tree", "-lrtz", "--full-tree", CLAUDE_COMMIT,
               stdout=subprocess.PIPE, timeout=5).stdout
    entries = [entry.split(b"\t", 1)[0].split() for entry in tree.split(b"\0") if entry]
    maximum = sum(8192 + (int(fields[3]) if fields[3].isdigit() else 0) for fields in entries)
    if maximum >= STOP_WRITES:
        raise RuntimeError(f"The snapshot may exceed the pilot write limit: {maximum} bytes")
    snapshot = root / "claude"
    snapshot.mkdir()
    command = [*git_archive, "archive", "--format=tar", CLAUDE_COMMIT]
    with subprocess.Popen(command, stdout=subprocess.PIPE) as source:
        run("tar", "--extract", "--no-same-owner", "--exclude=docs", "--exclude=test_*.py",
            "--directory", snapshot, stdin=source.stdout, timeout=20)
        if source.wait(timeout=3):
            raise RuntimeError("git archive failed")
    shim = root / "python-shim"
    python_lib = snapshot / "scripts/lib"
    (python_lib / "pilot-py").hardlink_to(python_lib / "py")
    shim.write_text('#!/bin/sh\nexec "$WARM1684_CHECKOUT/scripts/lib/pilot-py" -I -B "$@"\n')
    shim.chmod(0o700)
    archive_bytes = int(run("du", "-s", "-B1", snapshot, stdout=subprocess.PIPE,
                            text=True, timeout=5).stdout.split()[0])
    if archive_bytes >= STOP_WRITES:
        raise RuntimeError(f"The archive exceeds the pilot budget: {archive_bytes} bytes")
    report_io("archive", before)
    emit("adapter_snapshot", path=str(snapshot), commit=CLAUDE_COMMIT, bytes=archive_bytes)
    return archive_bytes


def verify_binary(binary):
    with readonly_file(binary.path) as source:
        data = source.read()
    if hashlib.sha256(data).hexdigest() != binary.sha:
        raise RuntimeError(f"The binary checksum differs for {binary.revision}")
    if not data.startswith(b"\x7fELF") or binary.program_version.encode() not in data:
        raise RuntimeError(f"The Linux binary does not match {binary.revision}")


def check_database():
    sidecars(input_stamps(), "preflight")
    for database, modes in ((LEDGER, (b"\x01\x01",)), (FACTS, (b"\x01\x01", b"\x02\x02"))):
        with readonly_file(database) as source:
            header = source.read(20)
            mode = fcntl.fcntl(source.fileno(), fcntl.F_GETFL) & os.O_ACCMODE
        if mode != os.O_RDONLY or not header.startswith(b"SQLite format 3\0") or header[18:20] not in modes:
            raise RuntimeError(f"The read-only SQLite header was invalid: {database}")
        emit("dry_database", path=str(database), read_only=True, wal=header[18:20] == b"\x02\x02")


def dry(root):
    snapshot = root / "claude"
    os.environ["WARM1684_CHECKOUT"] = str(snapshot)
    checks = {
        "imports and paths": lambda: layout(root, dry=True),
        "binary checksum": lambda: verify_binary(BINARY),
        "read-only ledger and selection": check_database,
        "fact rows": lambda: count_facts(root, "preflight_count"),
    }
    failed = []
    for name, check in checks.items():
        try:
            check()
        except Exception as error:
            failed.append(name)
            emit("dry_check", name=name, passed=False, error=str(error))
        else:
            emit("dry_check", name=name, passed=True)
    needed = ("bwrap", "git", "ls", "strace")
    missing = [name for name in needed if shutil.which(name) is None]
    if missing:
        emit("dry_check", name="executables", passed=False, missing=missing)
    else:
        emit("dry_check", name="executables", passed=True)
    return bool(failed or missing)


def live_writers():
    sources = {str(LIVE / (database.name + suffix)) for database in (LEDGER, FACTS)
               for suffix in ("", *SIDECARS)}
    writers = []
    for process in Path("/proc").iterdir():
        if not process.name.isdecimal():
            continue
        try:
            name = (process / "comm").read_text().strip()
            if not name.startswith(("cargo-style", "python")):
                continue
            for fd in (process / "fd").iterdir():
                try:
                    target = str(fd.readlink())
                    if target not in sources:
                        continue
                    info = (process / "fdinfo" / fd.name).read_text()
                    flags = next(line.split()[1] for line in info.splitlines() if line.startswith("flags:"))
                    if int(flags, 8) & os.O_ACCMODE:
                        writers.append(dict(pid=int(process.name), process=name, path=target))
                except OSError:
                    continue
        except OSError:
            continue
    return writers


@contextmanager
def writer_events():
    library = ctypes.CDLL(None, use_errno=True)
    fd = library.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
    if fd < 0:
        raise OSError(ctypes.get_errno(), "Cannot watch the selection database")
    try:
        modify = 0x00000002
        close_write = 0x00000008
        moved_to = 0x00000080
        create = 0x00000100
        if library.inotify_add_watch(fd, os.fsencode(LIVE), modify | close_write | moved_to | create) < 0:
            raise OSError(ctypes.get_errno(), "Cannot watch the live state directory")
        with selectors.DefaultSelector() as events:
            events.register(fd, selectors.EVENT_READ)
            yield events, fd
    finally:
        os.close(fd)


def observed_events(fd):
    files = {database.name + suffix for database in (LEDGER, FACTS) for suffix in ("", *SIDECARS)}
    header = struct.Struct("iIII")
    names = set()
    try:
        data = os.read(fd, 65536)
    except BlockingIOError:
        return names
    offset = 0
    while offset < len(data):
        _, _, _, length = header.unpack_from(data, offset)
        offset += header.size
        name = os.fsdecode(data[offset:offset + length].split(b"\0", 1)[0])
        offset += length
        if name in files:
            names.add(name)
    return names


def preflight(root):
    deadline = time.monotonic() + MAX_PREFLIGHT_SECONDS
    streak = 0
    attempt = 0
    triggering_events = set()
    with writer_events() as (events, fd):
        while streak < 2:
            attempt += 1
            before_io = io_counts()
            before = input_stamps()
            writers = live_writers()
            failed = dry(root)
            writers.extend(writer for writer in live_writers() if writer not in writers)
            after = input_stamps()
            sidecars(after, "preflight_end", before)
            seen = observed_events(fd)
            ledger_changed = before[LEDGER.name][LEDGER.name] != after[LEDGER.name][LEDGER.name]
            qualifying = bool(writers or ledger_changed or seen)
            written = total_writes(io_difference(report_io(f"preflight_{attempt}", before_io), before_io))
            passed = not failed and written == 0
            streak = streak + 1 if passed and qualifying else 0
            emit("preflight", attempt=attempt, passed=passed, qualifying=qualifying, consecutive=streak,
                 writers=writers, write_events=sorted(seen), trigger=sorted(triggering_events),
                 ledger_mtime_changed=ledger_changed,
                 written_bytes=written, time=datetime.now(timezone.utc).isoformat())
            if not passed:
                return False
            if streak == 2:
                return True
            if live_writers():
                triggering_events = set()
                continue
            triggering_events = set()
            while not triggering_events:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not events.select(timeout=remaining):
                    emit("preflight_stop", reason="Two preflights did not overlap live SQLite writes")
                    return False
                triggering_events = observed_events(fd)
    return False


def prepare_layout(root):
    with setup_step(root, "layout"):
        views = layout(root)
        (root / "views.json").write_text(json.dumps(views, default=str))


def worker(root):
    if os.environ.get("WARM1684_SEED_ONLY") and not fixture_state():
        raise RuntimeError("Only a fixture can use the seed check")
    with setup_step(root, "adapter_checkout"):
        emit("adapter_checkout", path=os.environ["WARM1684_CHECKOUT"], commit=CLAUDE_COMMIT)
    with setup_step(root, "binary_check"):
        verify_binary(BINARY)
        emit("binary", revision=BINARY.revision, path=str(BINARY.path))
    trace = os.environ.get("WARM1684_TRACE")
    if trace:
        run("strace", "-f", "-ttt", "-yy", "-s", "0",
            "-e", "trace=%file,write,writev,pwrite64,pwritev,pwritev2", "-o", trace,
            sys.executable, "-I", "-B", __file__, "layout", root)
        emit("trace_stopped", path=trace)
    else:
        prepare_layout(root)
    views = json.loads((root / "views.json").read_text())
    _, before = json.loads((root / "phase.json").read_text())
    if os.environ.get("WARM1684_SETUP_ONLY"):
        phase(root, "cleanup", before)
        return 0
    initial = count_facts(root, "before_seed")
    before = io_counts()
    if total_writes(before):
        raise RuntimeError("The scope wrote before the seed")
    phase(root, "seed", before)
    try:
        run_case(root, views, "seed")
    finally:
        after = report_io("seed", before)
        emit("seed_io", before=before, after=after)
    written = total_writes(io_difference(after, before))
    if written > SEED_NOTE:
        emit("large_seed", physical_bytes=written, threshold=SEED_NOTE)
    if written > SEED_LIMIT:
        raise RuntimeError("The seed exceeded 100 MB")
    (root / "seed.bytes").write_text(str(written))
    phase(root, "after_seed", after)
    final = count_facts(root, "after_seed")
    if fixture_state() and final.get("next_answers", 0) <= initial.get("next_answers", 0):
        raise RuntimeError("The fixture seed did not store an answer")
    before = io_counts()
    if os.environ.get("WARM1684_SEED_ONLY"):
        phase(root, "cleanup", before)
        return 0
    times = []
    for index in range(1, 21):
        stage = f"no_change_{index:02d}"
        phase(root, stage, before)
        times.append(run_case(root, views, stage))
        before = report_io(stage, before)
        if total_writes(before) != written:
            raise RuntimeError("The scope wrote after the seed")
    phase(root, "cleanup", before)
    p95 = sorted(times)[18]
    emit("summary", p95_seconds=p95, under_one_second=p95 < 1)
    return 0


def check_scope(*, fixture=False):
    if not (GROUP / "io.max").is_file() or not GROUP.name.endswith(".scope"):
        raise RuntimeError("The pilot requires a dedicated I/O scope")
    limit = int((GROUP / "memory.max").read_text())
    emit("scope", path=str(GROUP), memory_max=limit)
    if limit >= 1_000_000_000:
        raise RuntimeError("The scope memory limit must stay below 1 GB")
    limits = (GROUP / "io.max").read_text()
    build = next(key for key, name in DEVICES.items() if name == "nvme1n1")
    if not any(line.startswith(build + " ") and "wbps=12000000" in line.split()
               for line in limits.splitlines()):
        raise RuntimeError("The 12 MB/s build write cap is absent")
    if (GROUP / "memory.swap.max").read_text().strip() != "0":
        raise RuntimeError("The scope permits swap")
    if fixture:
        ram = Path("/dev/shm").resolve()
        home = HOME.resolve()
        inputs = (CLAUDE, REPO, LIVE, LEDGER, FACTS)
        if home == ram or not home.is_relative_to(ram):
            raise RuntimeError("The fixture home must be under /dev/shm")
        if any(not path.resolve().is_relative_to(home) or path.stat().st_dev != ram.stat().st_dev
               for path in inputs):
            raise RuntimeError("A fixture input is outside the RAM fixture")
    elif LEDGER.stat().st_dev != Path("/dev/mapper/cryptroot").stat().st_rdev:
        raise RuntimeError("The live ledger uses a different device")


def cleanup(root):
    shutil.rmtree(root)
    listing = subprocess.run(["ls", "-ld", "--", root], capture_output=True, text=True, check=False)
    absent = not root.exists() and not root.is_symlink()
    emit("cleanup_check", status=listing.returncode, message=listing.stderr.strip(),
         absent=absent, clones_created=0)
    return absent and listing.returncode == 2


def watch(root, start, archive_bytes):
    if archive_bytes + total_writes(io_difference(io_counts(), start)) >= STOP_WRITES:
        raise RuntimeError("The setup exceeds the pilot write limit")
    stop = None
    deadline = time.monotonic() + MAX_SECONDS
    phase(root, "setup", io_counts())
    env = {**os.environ, "WARM1684_CHECKOUT": str(root / "claude")}
    child = subprocess.Popen([sys.executable, "-I", "-B", __file__, "worker", root],
                             start_new_session=True, env=env)
    pidfd = os.pidfd_open(child.pid)
    try:
        with selectors.DefaultSelector() as events:
            events.register(pidfd, selectors.EVENT_READ)
            while not events.select(timeout=0.02):
                physical = total_writes(io_difference(io_counts(), start))
                written = archive_bytes + physical
                if physical > SEED_LIMIT:
                    stop = "The scope exceeded the 100 MB seed limit"
                elif written >= STOP_WRITES:
                    stop = f"The scope reached the {STOP_WRITES:,}-byte stop point"
                elif time.monotonic() >= deadline:
                    stop = "The pilot reached 25 minutes"
                if stop:
                    emit("stop", reason=stop, written_bytes=physical, charged_bytes=written)
                    os.killpg(child.pid, signal.SIGKILL)
                    break
        exit_code = child.wait(timeout=3)
    finally:
        os.close(pidfd)
    return 1 if stop else exit_code


def launch(mode):
    check_scope(fixture=mode == "fixture")
    with (HERE / "replay.lock").open("rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return run_session(mode)


def run_session(mode):
    if mode in ("setup-only", "pilot-after-preflight"):
        if not os.environ.get("WARM1684_TRACE"):
            raise RuntimeError("The setup trace path is absent")
        if mode == "setup-only":
            os.environ["WARM1684_SETUP_ONLY"] = "1"
    start = {name: [0, 0] for name in DEVICES.values()}
    live = {database: file_stamps(database) for database in (LEDGER, FACTS)}
    root = Path(tempfile.mkdtemp(prefix="warm1684-pilot10.", dir="/dev/shm"))
    emit("live_before", files=live[LEDGER], path=str(LEDGER))
    emit("private", path=str(root))
    archive_bytes = 0
    try:
        archive_bytes = archive(root)
        exit_code = 1
        archive_writes = total_writes(io_difference(io_counts(), start))
        if archive_writes:
            emit("preflight_stop", reason="Preparing the archive wrote to a physical device", bytes=archive_writes)
        elif mode in ("setup-only", "pilot-after-preflight", "fixture"):
            exit_code = watch(root, start, archive_bytes)
        elif preflight(root):
            exit_code = 0 if mode == "preflight-only" else watch(root, start, archive_bytes)
    finally:
        if (root / "phase.json").exists():
            pending, before = json.loads((root / "phase.json").read_text())
            before_cleanup = before if pending == "cleanup" else report_io(pending, before)
        else:
            before_cleanup = io_counts()
        receipt = root / "seed.bytes"
        allowed = int(receipt.read_text()) if receipt.exists() and mode != "fixture" else 0
        absent = cleanup(root)
        report_io("cleanup", before_cleanup)
        total = report_io("total", start)
        live_after = file_stamps(LEDGER)
        ledger_unchanged = size_and_mtime(live_after) == size_and_mtime(live[LEDGER])
        ledger_writes = total[LEDGER_DEVICE][1] - start[LEDGER_DEVICE][1]
        emit("live_after", files=live_after, ledger_unchanged=ledger_unchanged,
             facts_unchanged=file_stamps(FACTS) == live[FACTS], ledger_device_writes=ledger_writes)
        physical = total_writes(io_difference(total, start))
        charged_bytes = archive_bytes + physical
        peak = int((GROUP / "memory.peak").read_text())
        emit("memory", peak_bytes=peak)
        emit("write_budget", charged_bytes=charged_bytes, limit_bytes=WRITE_LIMIT)
    if peak >= 1_000_000_000 or charged_bytes >= WRITE_LIMIT or physical != allowed or physical > SEED_LIMIT or not absent:
        return 1
    return exit_code


if __name__ == "__main__":
    mode, *args = sys.argv[1:]
    if mode in ("launch", "preflight-only", "setup-only", "pilot-after-preflight", "fixture"):
        raise SystemExit(launch(mode))
    if mode == "layout":
        prepare_layout(Path(args[0]))
        raise SystemExit(0)
    if mode == "worker":
        raise SystemExit(worker(Path(args[0])))
    if mode == "count":
        count_tables(Path(args[0]))
    elif mode == "select":
        select(Path(args[0]), Path(args[1]), args[2], args[3])
    else:
        raise SystemExit("Unknown pilot mode")
