#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")"
export WARM1684_ADAPTER_COMMIT=09c9e5e14bf54c6b663547813d16ac097dbffdea
export GIT_OPTIONAL_LOCKS=0 MALLOC_ARENA_MAX=2 RAYON_NUM_THREADS=2
unset STYLE_TEST_SELECTION_SOURCE STAFF_FILE PYTHONPATH CONF_READ_LOG CONF_SHIFT_READ_LOG STYLE_STAGE_TIMES
git rev-parse HEAD
root=$(mktemp -d /session/style-warm1684/probe.XXXXXXXX)
trap 'rm -rf -- "$root"; test ! -e "$root"; echo "Removed $root"' EXIT
trap 'exit 128' HUP INT TERM
systemd-run --user --scope --slice-inherit --collect --quiet -p MemoryMax=2G -p MemorySwapMax=0 -p IOAccounting=yes -- \
    bash -ec '
    export TMPDIR="$1"
    export PROBE_BINARY="$PWD/../../../target/release/cargo-style"
    python3 -I -B -u capture.py "$1"
    python3 -I -B -u names.py "$1"
    ' probe "$root"
