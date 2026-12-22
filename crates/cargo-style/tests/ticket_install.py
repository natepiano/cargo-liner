"""Exercise the installer with the artifacts from the enclosing Rust test."""

from contextlib import closing, nullcontext
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
from time import perf_counter_ns
from types import SimpleNamespace
from unittest.mock import patch


def install(repo: Path, root: Path, binary: Path, library: Path) -> Path:
    home = root / "cargo"
    directory = home / "bin"
    directory.mkdir(parents=True)
    tools = root / "tools"
    tools.mkdir()
    # Use the test builds instead of compiling the workspace a second time.
    cargo = tools / "cargo"
    cargo.write_text("""#!/bin/bash
set -eu
mkdir -p "$CARGO_TARGET_DIR/release"
case "$*" in
    *src/ticket/extension/Cargo.toml*) cp "$LIBRARY" "$CARGO_TARGET_DIR/release/" ;;
    *"-p cargo-style"*) cp "$BINARY" "$CARGO_TARGET_DIR/release/cargo-style" ;;
    *) exit 2 ;;
esac
""")
    cargo.chmod(0o755)
    move = tools / "mv"
    move.write_text("""#!/bin/bash
if [[ $FAIL == yes && ${@: -2:1} == */cargo-style ]]; then
    echo 'Injected publication failure' >&2
    exit 1
fi
"$MOVE" "$@" || exit 1
if [[ ${@: -2:1} == */cargo-style ]]; then
    library=$CARGO_HOME/bin/${LIBRARY##*/}
    case "$FAIL" in
        missing) rm "$library" ;;
        mismatch) cp "$OTHER_LIBRARY" "$library" ;;
    esac
fi
""")
    move.chmod(0o755)
    # Simulate another build without compiling a second library.
    build = subprocess.check_output([binary, "ticket", "--protocol", "--version"]).split()[1]
    other_library = tools / library.name
    other_library.write_bytes(library.read_bytes().replace(build, b"0" * 64))
    env = dict(os.environ, CARGO_HOME=str(home), PATH=f"{tools}:{directory}:{os.environ['PATH']}",
               BINARY=str(binary), LIBRARY=str(library), OTHER_LIBRARY=str(other_library),
               MOVE=shutil.which("mv"))
    command = ["bash", repo / "scripts/install-cargo-style.sh", repo]
    program = directory / "cargo-style"
    extension = directory / library.name
    for previous in (False, True):
        if previous:
            program.write_bytes(b"previous binary")
            extension.write_bytes(b"previous extension")
        for fault, cause in (
            ("yes", b"Injected publication failure"),
            ("missing", f"Missing ticket library {extension}".encode()),
            ("mismatch", f"{extension} does not contain the build ID of {program}".encode()),
        ):
            failed = subprocess.run(command, env=dict(env, FAIL=fault), capture_output=True)
            assert failed.returncode and cause in failed.stderr, failed
            if previous:
                assert program.read_bytes() == b"previous binary"
                assert extension.read_bytes() == b"previous extension"
            else:
                assert not list(directory.iterdir())
    subprocess.run(command, env=dict(env, FAIL="no"), check=True)
    assert subprocess.check_output([program, "ticket", "--protocol"]).strip() == b"1"
    return extension


def compare(database: Path, extension: Path, request: dict) -> None:
    checkout = Path(os.environ.get("STYLE_PARITY_CHECKOUT", Path.home() / ".claude"))
    sys.path.insert(0, str(checkout))
    from scripts.style import style_config, style_ledger

    pin = database.parent / "rule"
    pin.write_bytes(b"")
    definition = SimpleNamespace(path=pin, blob=request["pins"][0]["blob"])
    request.update(kind="read", proposal="", finding_ids="[]", decisions=[])
    tables = ("ticket_counter", "tickets", "ticket_batch_owners", "ticket_proposals",
              "rule_texts", "held_findings", "ledger_revision")
    snapshots = []
    for source in ("python", "rust"):
        with closing(sqlite3.connect(database)) as db, patch.dict(
            os.environ, STYLE_TEST_TICKET_SOURCE=source,
            STYLE_READER_BINARY=str(extension.with_name("cargo-style")),
        ):
            ledger = object.__new__(style_ledger.Ledger)
            ledger._connection = db
            ledger._publishing_selection = True
            ledger._ticket_source = style_config.ReaderSource(source)
            ledger._ticket_writer = None
            ledger.git_operation = lambda _: nullcontext()
            ledger.unit_row = lambda unit: SimpleNamespace(kind="unit", id=unit)
            ledger._load_rules = lambda: {}
            ledger._component_rule = lambda _: definition
            # Older Python checkouts supply only the Python reference implementation.
            adapter = hasattr(style_config, "ticket_source")
            if adapter:
                assert style_config.ticket_source() == ledger._ticket_source
            if source == "rust" and not adapter:
                db.enable_load_extension(True)
                try:
                    db.load_extension(str(extension), entrypoint="sqlite3_styleticket_init")
                finally:
                    db.enable_load_extension(False)

            def write(action, payload):
                row = db.execute("SELECT style_ticket_write(?,?)", (action, json.dumps(payload))).fetchone()
                return json.loads(row[0])

            db.execute("BEGIN IMMEDIATE")
            with patch.object(style_ledger, "_now", return_value="stamp"):
                start = perf_counter_ns()
                if source == "python" or adapter:
                    identity = ledger.next_ticket_id()
                    ledger.ticket_add(identity, "names", "read", "names", ".", ["src/lib.rs"],
                                      ["rule"], batch_owner=style_ledger.BatchOwner("batch"))
                    if source == "rust":
                        assert ledger._ticket_writer is not None
                else:
                    identity = write("reserve-id", {})["id"]
                    assert write("add", request)["status"] == "queued"
                elapsed = perf_counter_ns() - start
            assert identity == "1"
            snapshots.append([db.execute(f"SELECT * FROM {table}").fetchall() for table in tables])
            print(f"{source} reserve and add took {elapsed} ns inside the transaction")
            db.rollback()
    assert snapshots[0] == snapshots[1], snapshots


if __name__ == "__main__":
    repo, binary, library, database = map(Path, sys.argv[1:5])
    installed = install(repo, database.parent, binary, library)
    compare(database, installed, json.loads(sys.argv[5]))
    print(installed)
