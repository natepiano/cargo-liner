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
from typing import cast
from unittest.mock import Mock, patch

TICKET_PROTOCOL = 4


def install(repo: Path, root: Path, binary: Path, library: Path) -> Path:
    home = root / "cargo"
    directory = home / "bin"
    directory.mkdir(parents=True)
    tools = root / "tools"
    tools.mkdir()
    # Use the test builds instead of compiling the workspace a second time.
    cargo = tools / "cargo"
    _ = cargo.write_text("""#!/bin/bash
set -eu
mkdir -p "$CARGO_TARGET_DIR/release"
stage_artifact() {
    ln "$1" "$CARGO_TARGET_DIR/release/$2" 2>/dev/null || cp "$1" "$CARGO_TARGET_DIR/release/$2"
}
case "$*" in
    *src/ticket/extension/Cargo.toml*)
        if [[ $FAIL == staged ]]; then
            printf '%s' "$BUILD_ID" > "$CARGO_TARGET_DIR/release/${LIBRARY##*/}"
        else
            stage_artifact "$LIBRARY" "${LIBRARY##*/}"
        fi ;;
    *"-p cargo-style"*) stage_artifact "$BINARY" cargo-style ;;
    *) exit 2 ;;
esac
""")
    cargo.chmod(0o755)
    move = tools / "mv"
    _ = move.write_text("""#!/bin/bash
if [[ $FAIL == staged ]]; then
    echo 'Unexpected publication' >&2
    exit 1
fi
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
    _ = other_library.write_bytes(library.read_bytes().replace(build, b"0" * 64))
    original_move = shutil.which("mv")
    assert original_move is not None
    env = dict(os.environ, CARGO_HOME=str(home), PATH=f"{tools}:{directory}:{os.environ['PATH']}",
               BINARY=str(binary), LIBRARY=str(library), OTHER_LIBRARY=str(other_library),
               MOVE=original_move, BUILD_ID=build.decode())
    command = ["bash", repo / "scripts/install-cargo-style.sh", repo]
    program = directory / "cargo-style"
    extension = directory / library.name
    for previous in (False, True):
        if previous:
            _ = program.write_bytes(b"previous binary")
            _ = extension.write_bytes(b"previous extension")
        for fault, cause in (
            ("staged", b"sqlite3.OperationalError"),
            ("yes", b"Injected publication failure"),
            ("missing", f"Missing ticket library {extension}".encode()),
            ("mismatch", f"{extension} does not contain the build ID of {program}".encode()),
        ):
            failed = subprocess.run(command, env=dict(env, FAIL=fault), capture_output=True)
            assert failed.returncode and cause in failed.stderr, failed
            assert b"Unexpected publication" not in failed.stderr, failed
            if previous:
                assert program.read_bytes() == b"previous binary"
                assert extension.read_bytes() == b"previous extension"
            else:
                assert not list(directory.iterdir())
    _ = subprocess.run(command, env=dict(env, FAIL="no"), check=True)
    assert subprocess.check_output([program, "ticket", "--protocol"]).strip() == str(TICKET_PROTOCOL).encode()
    return extension


def compare(database: Path, extension: Path, request: dict[str, object]) -> None:
    checkout = Path(os.environ.get("STYLE_PARITY_CHECKOUT", Path.home() / ".claude"))
    sys.path.insert(0, str(checkout))
    from scripts.style import rules, style_config, style_ledger, style_reader

    pin = database.parent / "rule"
    _ = pin.write_bytes(b"")
    pins = cast(list[dict[str, str]], request["pins"])
    catalog = rules.Catalog([{
        "rule_id": pins[0]["rule"], "name": "rule", "path": str(pin), "blob": pins[0]["blob"],
        "origin": "local", "member": None, "tier": "D", "family": "names", "input_scope": "file",
        "classified": True, "uncovered": None, "approval": False, "mode_propose": False,
        "metadata": {"fields": {}, "pre_filter": ""}, "body_identity": "", "judgment_identity": "",
    }])
    request.update(kind="read", proposal="", finding_ids="[]", decisions=[])
    tables = ("ticket_counter", "tickets", "ticket_batch_owners", "ticket_proposals",
              "rule_texts", "held_findings", "ledger_revision")
    snapshots: list[list[list[tuple[object, ...]]]] = []
    for source in ("python", "rust"):
        with closing(sqlite3.connect(database)) as db, patch.dict(
            os.environ, STYLE_TEST_TICKET_SOURCE=source,
            STYLE_READER_BINARY=str(extension.with_name("cargo-style")),
        ):
            ledger = object.__new__(style_ledger.Ledger)
            source_kind = style_config.ReaderSource(source)

            def unit_row(unit: str) -> SimpleNamespace:
                return SimpleNamespace(kind="unit", id=unit)

            vars(ledger).update(_connection=db, _publishing_selection=True, _ticket_source=source_kind,
                                _ticket_writer=None, _lock_before_reads=False,
                                git_operation=Mock(return_value=nullcontext()), unit_row=unit_row,
                                _load_rules=Mock(return_value=catalog))
            adapter = hasattr(style_config, "ticket_source")
            if adapter:
                assert style_config.ticket_source() == source_kind
            if source == "rust" and adapter:
                current = int(style_reader.TICKET_PROTOCOL)
                older = min(current, TICKET_PROTOCOL - 1)
                # An older adapter must refuse the library before it tries a migration.
                with (patch.object(style_reader, "TICKET_PROTOCOL", older),
                      patch.object(style_reader.TicketWriter, "_execute", side_effect=AssertionError("unexpected write"))):
                    try:
                        _ = style_reader.TicketWriter(db, migrate=True)
                    except style_reader.ReaderError as error:
                        assert str(error).endswith(f"does not support ticket protocol {older}"), error
                        print(error)
                    else:
                        raise AssertionError(f"protocol {older} accepted protocol {TICKET_PROTOCOL}")
                assert db.total_changes == 0
                # The checkout can still use the older number until its own commit is on main.
                adapter = current == TICKET_PROTOCOL
            if source == "rust" and not adapter:
                db.enable_load_extension(True)
                try:
                    db.load_extension(str(extension), entrypoint="sqlite3_styleticket_init")
                finally:
                    db.enable_load_extension(False)

            def write(action: str, payload: dict[str, object]) -> dict[str, str]:
                row = cast(tuple[str], db.execute("SELECT style_ticket_write(?,?)", (action, json.dumps(payload))).fetchone())
                return cast(dict[str, str], json.loads(row[0]))

            _ = db.execute("BEGIN IMMEDIATE")
            with patch.object(style_ledger, "_now", return_value="stamp"):
                start = perf_counter_ns()
                if source == "python" or adapter:
                    identity = ledger.next_ticket_id()
                    ledger.ticket_add(identity, "names", "read", "names", ".", ["src/lib.rs"],
                                      ["rule"], batch_owner=style_ledger.BatchOwner("batch"))
                    if source == "rust":
                        assert vars(ledger)["_ticket_writer"] is not None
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
    compare(database, installed, cast(dict[str, object], json.loads(sys.argv[5])))
    print(installed)
