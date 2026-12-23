#!/usr/bin/env bash

# Install cargo-style with a staged build and recoverable backups of both files.

set -eu

repository_path=${1-}
if [[ -z $repository_path || ! -f $repository_path/Cargo.toml ]]; then
    printf 'cargo-style install failed: pass the cargo-liner repository path\n' >&2
    exit 1
fi

binary_directory=${CARGO_HOME:-$HOME/.cargo}/bin
binary_path=$binary_directory/cargo-style

case :$PATH: in
    *:$binary_directory:*) ;;
    *)
        printf 'cargo-style install failed: %s is not on PATH\n' "$binary_directory" >&2
        exit 1
        ;;
esac
mkdir -p -- "$binary_directory" || {
    printf 'cargo-style install failed: cannot create %s\n' "$binary_directory" >&2
    exit 1
}

staging_directory=$(mktemp -d "${TMPDIR:-/tmp}/cargo-style-install.XXXXXX") || {
    printf 'cargo-style install failed: cannot create the staging folder\n' >&2
    exit 1
}

extension=libcargo_style_ticket.so
if [[ $(uname -s) == Darwin ]]; then
    extension=libcargo_style_ticket.dylib
fi

# Rename files on the destination volume. Existing processes can keep the old library open.
publication_directory=
publication=NotStarted
rollback_installation() {
    local file failed=0
    if [[ $publication == Started ]]; then
        for file in cargo-style "$extension"; do
            if [[ -e $publication_directory/previous-$file || -L $publication_directory/previous-$file ]]; then
                mv -f -- "$publication_directory/previous-$file" "$binary_directory/$file" || failed=1
            else
                rm -f -- "$binary_directory/$file" || failed=1
            fi
        done
    fi
    rm -rf -- "$staging_directory"
    if [[ $failed == 1 ]]; then
        printf 'cargo-style rollback failed. Recover the backups in %s\n' "$publication_directory" >&2
    elif [[ -n $publication_directory ]]; then
        rm -rf -- "$publication_directory"
    fi
}
trap rollback_installation EXIT
trap 'exit 1' HUP INT TERM

# The rustup shim consumes +stable before Cargo reads its arguments.
# A direct Cargo installation has no shim and rejects +stable as an unknown command.
# Select +stable only when rustup is available.
# Use conditional expansion for Bash 3.2, which rejects empty arrays with set -eu.
if command -v rustup >/dev/null 2>&1; then
    toolchain_argument=+stable
else
    toolchain_argument=
fi

if ! CARGO_TARGET_DIR=$staging_directory/target cargo ${toolchain_argument:+"$toolchain_argument"} build \
    --manifest-path "$repository_path/Cargo.toml" \
    -p cargo-style \
    --release \
    --locked; then
    printf 'cargo-style install failed during the build\n' >&2
    exit 1
fi

if ! CARGO_TARGET_DIR=$staging_directory/extension cargo ${toolchain_argument:+"$toolchain_argument"} build \
    --manifest-path "$repository_path/crates/cargo-style/src/ticket/extension/Cargo.toml" \
    --release --locked; then
    printf 'cargo-style ticket extension build failed\n' >&2
    exit 1
fi

publication_directory=$(mktemp -d "$binary_directory/.cargo-style.XXXXXX")
install -m 755 "$staging_directory/target/release/cargo-style" "$publication_directory/cargo-style"
install -m 755 "$staging_directory/extension/release/$extension" "$publication_directory/$extension"
for file in cargo-style "$extension"; do
    if [[ -d $binary_directory/$file ]]; then
        printf 'Cannot replace a directory at %s/%s\n' "$binary_directory" "$file" >&2
        exit 1
    fi
    if [[ -f $binary_directory/$file || -L $binary_directory/$file ]]; then
        cp -pP -- "$binary_directory/$file" "$publication_directory/previous-$file"
    fi
done

check_pair() {
    local program=$1 library=$2 ticket_identity build
    if ! identity=$("$program" ticket --protocol --version); then
        printf 'Cannot read the ticket protocol and build ID from %s\n' "$program" >&2
        exit 1
    fi
    ticket_identity='^([1-9][0-9]*) ([0-9a-fA-F]{64})$'
    if [[ ! $identity =~ $ticket_identity ]]; then
        printf '%s returned an invalid ticket protocol or build ID\n' "$program" >&2
        exit 1
    fi
    build=${BASH_REMATCH[2]}
    if [[ ! -f $library ]]; then
        printf 'Missing ticket library %s\n' "$library" >&2
        exit 1
    fi
    if ! LC_ALL=C grep -aqF -- "$build" "$library"; then
        printf '%s does not contain the build ID of %s\n' "$library" "$program" >&2
        exit 1
    fi
}

check_pair "$publication_directory/cargo-style" "$publication_directory/$extension"
launcher=$HOME/.claude/scripts/lib/py
if [[ ! -x $launcher ]]; then
    launcher=python3
fi
"$launcher" - "$publication_directory/$extension" "$identity" <<'PYTHON'
import sqlite3
import sys

library, expected = sys.argv[1:]
db = sqlite3.connect(":memory:")
db.enable_load_extension(True)
try:
    db.load_extension(library, entrypoint="sqlite3_styleticket_init")
finally:
    db.enable_load_extension(False)
protocol, build = db.execute("SELECT style_ticket_protocol(), style_ticket_protocol('version')").fetchone()
if f"{protocol} {build}" != expected:
    sys.exit(f"{library} returned {protocol} {build}, expected {expected}")
PYTHON

publication=Started
mv -f -- "$publication_directory/$extension" "$binary_directory/$extension"
mv -f -- "$publication_directory/cargo-style" "$binary_path"

check_pair "$binary_path" "$binary_directory/$extension"

publication=Complete
printf 'Installed cargo-style from %s\n' "$repository_path"
