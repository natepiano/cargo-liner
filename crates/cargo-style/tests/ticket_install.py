"""Exercise the installer with the artifacts from the enclosing Rust test."""

from enum import Enum
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys


class InstallPart(Enum):
    EMPTY = "empty"
    PREVIOUS = "previous"
    SUCCESS = "success"


def fault_tools(tools: Path, protocol: bytes, build: bytes) -> Path:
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
        mismatch) ln -f "$OTHER_LIBRARY" "$library" ;;
    esac
fi
""")
    move.chmod(0o755)
    fault_program = tools / "fault-program"
    _ = fault_program.write_text(f"""#!/bin/sh
[ "$#" = 3 ] && [ "$1" = ticket ] && [ "$2" = --protocol ] && [ "$3" = --version ] || exit 2
printf '%s %s\\n' {shlex.quote(protocol.decode())} {shlex.quote(build.decode())}
""")
    fault_program.chmod(0o755)
    return fault_program


def install(repo: Path, root: Path, binary: Path, library: Path, part: InstallPart) -> None:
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
    *"-p cargo-style"*)
        stage_artifact "$BINARY" cargo-style ;;
    *) exit 2 ;;
esac
""")
    cargo.chmod(0o755)
    identity = subprocess.check_output([binary, "ticket", "--protocol", "--version"])
    protocol, build = identity.split()
    assert identity == protocol + b" " + build + b"\n", identity
    env = dict(os.environ, CARGO_HOME=str(home), PATH=f"{tools}:{directory}:{os.environ['PATH']}",
               BINARY=str(binary), LIBRARY=str(library))
    command = ["bash", repo / "scripts/install-cargo-style.sh", repo]
    program = directory / "cargo-style"
    extension = directory / library.name
    if part is not InstallPart.EMPTY:
        _ = program.write_bytes(b"previous binary")
        _ = extension.write_bytes(b"previous extension")
    if part is InstallPart.SUCCESS:
        _ = subprocess.run(command, env=dict(env, FAIL="no"), check=True)
        assert subprocess.check_output([program, "ticket", "--protocol"]).strip() == protocol
        print(extension)
        return

    fault_program = fault_tools(tools, protocol, build)
    original_move = shutil.which("mv")
    assert original_move is not None
    env.update(BINARY=str(fault_program), MOVE=original_move, BUILD_ID=build.decode())
    for fault, cause in (
        ("staged", b"sqlite3.OperationalError"),
        ("yes", b"Injected publication failure"),
        ("missing", f"Missing ticket library {extension}".encode()),
        ("mismatch", f"{extension} does not contain the build ID of {program}".encode()),
    ):
        fault_env = dict(env, FAIL=fault)
        if fault == "mismatch":
            # Simulate another build only for this fault.
            other_library = tools / library.name
            _ = other_library.write_bytes(library.read_bytes().replace(build, b"0" * len(build)))
            fault_env["OTHER_LIBRARY"] = str(other_library)
        failed = subprocess.run(command, env=fault_env, capture_output=True)
        assert failed.returncode and cause in failed.stderr, failed
        assert b"Unexpected publication" not in failed.stderr, failed
        if part is InstallPart.PREVIOUS:
            assert program.read_bytes() == b"previous binary"
            assert extension.read_bytes() == b"previous extension"
        else:
            assert not list(directory.iterdir())


if __name__ == "__main__":
    repo, binary, library, root = map(Path, sys.argv[1:-1])
    part = InstallPart(sys.argv[-1])
    install(repo, root, binary, library, part)
