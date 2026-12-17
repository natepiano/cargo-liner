#!/usr/bin/env bash
set -euo pipefail

source_directory=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
artifact_directory=${1:?Pass a private artifact directory}

printf 'Host %s, architecture %s\n' "$(uname -s)" "$(uname -m)"
rustc -vV
if [[ $(uname -s) == Darwin ]]; then
    sqlite_headers="$(xcrun --sdk macosx --show-sdk-path)/usr/include"
    if [[ ! -r "$sqlite_headers/sqlite3ext.h" ]]; then
        sqlite_headers="$(brew --prefix sqlite)/include"
    fi
else
    sqlite_headers=$(pkg-config --variable=includedir sqlite3)
fi
if [[ ! -r "$sqlite_headers/sqlite3ext.h" ]]; then
    printf 'Cannot read the host SQLite header at %s/sqlite3ext.h.\n' "$sqlite_headers" >&2
    exit 1
fi

extension=$(bash "$source_directory/build.sh" "$sqlite_headers" "$artifact_directory")
file "$extension"
if [[ $(uname -s) == Darwin ]]; then
    otool -L "$extension"
fi
python_checkout=${STYLE_PARITY_CHECKOUT:-}
if [[ -z "$python_checkout" ]]; then
    # The Python fixture requires a checkout outside the installed scripts directory.
    python_checkout="$artifact_directory/python"
    git clone --quiet --shared --config core.hooksPath=/dev/null -- "$HOME/.claude" "$python_checkout"
    printf 'Python checkout %s\n' "$(git -C "$python_checkout" rev-parse HEAD)"
fi
cd -- "$python_checkout"
export PYTHONPATH="$PWD"
export TMPDIR="$artifact_directory"
export PYTHONDONTWRITEBYTECODE=1
exec ./scripts/lib/py "$source_directory/verify.py" "$extension" -v
