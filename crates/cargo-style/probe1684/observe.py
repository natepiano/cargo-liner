"""Time metadata checks on private copies of the same input layout on both hosts."""
from collections import Counter
import json
import os
from pathlib import Path
import resource
import statistics
import subprocess
import sys
import tempfile
import time


def inventory():
    home = Path.home()
    sys.path.insert(0, str(home / ".claude"))
    from scripts.production import record_store as records, staff
    from scripts.style import style_config, unit_files
    snapshot = staff.snapshot()
    doc = style_config.config_for_unit("cargo-liner-style", snapshot).route.doc
    repo = home / "rust/cargo-liner"
    inputs = {}

    def add(path, kind):
        path = Path(path)
        if path in inputs:
            return
        if path.is_dir():
            inputs[path] = ("directory", -1)
        elif path.is_file():
            inputs[path] = (kind, path.stat().st_size)
        else:
            inputs[path] = ("missing", -2)

    def walk(base, kind, select=lambda path: True):
        add(base, kind)
        if inputs[base][1] == -2:
            return
        for parent, dirs, files in os.walk(base, onerror=fail):
            dirs[:] = sorted(set(dirs) - {".git", "target", "node_modules", "__pycache__"})
            add(parent, kind)
            for file in files:
                path = Path(parent) / file
                if select(path):
                    add(path, kind(path) if callable(kind) else kind)

    add(doc, "production")
    add(staff.record_path(), "staff")
    walk(home / ".local/state/staff/units", "staff", lambda p: p.suffix == ".toml")
    walk(home / ".claude/config", "config")
    walk(records.state_root() / "review-folders", "registry", lambda p: p.name == "proposal.json")
    roots = {style_config.proposals_folder(doc)}
    k = records.RecordKind.PROPOSAL
    for owner, row in records.store_owners(k, snapshot).items():
        document = records.local_document(row)
        if document:
            add(document, "production")
        roots.update(records.known_folders(k, owner, document=document, strict=True))
    for base in roots:
        for folder in (base, base.parent / "archive", base / "archive"):
            walk(folder, "proposal", lambda p: p.suffix == ".md")
    for base in (home / "rust/nate_style", home / "rust/hanadocs", repo):
        for file in ("HEAD", "packed-refs", "config", "info/exclude"):
            add(base / ".git" / file, "git")
        walk(base / ".git/refs", "refs")
    walk(home / "rust/nate_style", "rules")
    walk(repo / ".git/worktrees", "worktree_git",
         lambda p: p.name in ("HEAD", "gitdir", "commondir", "index", "config.worktree"))
    resolver = unit_files.session_staff.RowResolver(snapshot)
    trees = {repo, *(home / "worktrees/cargo-liner").glob("*/worktree")}
    trees.update(x.worktree for x in unit_files._unit_file_sources(
        unit_files.unit_lookup.doc_owner(doc, snapshot), resolver) if hasattr(x, "worktree"))

    def category(path):
        if path.name == "Cargo.toml":
            return "manifest"
        if "ignore" in path.name or path.name in ("rustfmt.toml", ".rustfmt.toml", "berth.toml"):
            return "ignore"
        if path.suffix == ".md":
            return "unit_markdown"
        return "unit_config"

    for tree in trees:
        walk(tree, category, lambda p: p.suffix in (".md", ".toml", ".conf") or
             "ignore" in p.name or p.name in ("Cargo.lock", ".git", "pending-sync"))
    print("folders", sorted(map(str, roots)), "trees", sorted(map(str, trees)), file=sys.stderr)
    # Preserve path depth and file sizes. Do not transfer file contents or names.
    ids = {}
    rows = []
    for path, (kind, size) in inputs.items():
        parts = []
        for part in path.parts[1:]:
            token = str(ids.setdefault(part, len(ids)))
            parts.append(token.zfill(max(len(token), len(os.fsencode(part)))))
        rows.append(("/".join(parts), kind, size))
    print(json.dumps(rows))


def fail(error):
    raise error


def stamp(path):
    try:
        s = os.stat(path)
    except (FileNotFoundError, NotADirectoryError):
        return None
    return (s.st_mode, s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns)


def mutations(base):
    archive = base / "archive/nested"
    archive.mkdir(parents=True)
    file = archive / "ignored.md"
    registry = base / "proposal.json"
    registry.touch()
    file.write_text("ignored")
    known = [base, archive.parent, archive, file, registry]
    def test(label, fn):
        before = list(map(stamp, known))
        fn()
        assert before != list(map(stamp, known)), label
        print("detected", label)
    test("make decision in place", lambda: file.write_text("decided"))
    test("edit registry", lambda: registry.write_text("[]"))
    other = archive / "other.md"
    test("create", other.touch)
    test("replace", lambda: other.replace(file))
    test("rename", lambda: file.rename(other))
    test("delete", other.unlink)
    test("replace directory", lambda: (archive.rmdir(), archive.mkdir()))
    test("permission", lambda: registry.chmod(0))
    try:
        registry.read_bytes()
    except PermissionError:
        print("unreadable refused")
    else:
        raise AssertionError("expected permission error")
    registry.chmod(0o600)
    before = stamp(registry)
    with registry.open("rb") as src:
        src.read()
        registry.write_text("[1]")
        assert before != stamp(registry)
    print("unstable read refused")


def measure(rows):
    print(sys.platform, Counter(kind for _, kind, _ in rows), "total", len(rows))
    with tempfile.TemporaryDirectory() as name:
        root = Path(name)
        paths = []
        for key, _, size in rows:
            path = root / key
            paths.append(str(path))
            if size == -1:
                path.mkdir(parents=True, exist_ok=True)
            elif size >= 0:
                path.parent.mkdir(parents=True, exist_ok=True)
                with path.open("xb") as dst:
                    dst.truncate(size)
        baseline = list(map(stamp, paths))
        assert sum(v is None for v in baseline) == sum(size == -2 for _, _, size in rows)
        values = []
        for _ in range(20):
            start = time.perf_counter()
            current = list(map(stamp, paths))
            same = current == baseline
            values.append(time.perf_counter() - start)
            assert same
        print("warm seconds median p95 max", statistics.median(values), sorted(values)[18], max(values))
        print("RSS bytes", resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * (1 if sys.platform == "darwin" else 1024))
        mutations(root / "checks")
    assert not root.exists()
    print("metadata copy removed")


if __name__ == "__main__":
    if sys.argv[1] == "inventory":
        inventory()
    elif sys.argv[1] == "measure":
        measure(json.load(sys.stdin))
    else:
        data = subprocess.check_output(["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
            "--", sys.executable, "-I", "-B", __file__, "inventory"])
        measure(json.loads(data))
        import shlex
        remote = "python3 -I -B -c " + shlex.quote(Path(__file__).read_text()) + " measure"
        subprocess.run(["ssh", "mac", remote], input=data, check=True, timeout=240)
