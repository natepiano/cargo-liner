#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")"
export WARM1684_ADAPTER_COMMIT=ac71f23c4164a4fa1cd6c236e7bbd9d8b88b474a
export GIT_OPTIONAL_LOCKS=0 MALLOC_ARENA_MAX=2 RAYON_NUM_THREADS=2
unset STYLE_TEST_SELECTION_SOURCE STAFF_FILE PYTHONPATH CONF_READ_LOG CONF_SHIFT_READ_LOG STYLE_STAGE_TIMES
git rev-parse HEAD
root=$(mktemp -d /session/style-warm1684/probeC.XXXXXXXX)
trap 'rm -rf -- "$root"; test ! -e "$root"; echo "Removed $root"' EXIT
trap 'exit 128' HUP INT TERM
systemd-run --user --scope --slice-inherit --collect --quiet -p MemoryMax=2G -p MemorySwapMax=0 -p IOAccounting=yes -- \
    bash -ec '
    export TMPDIR="$1"
    python3 -I -B -u capture.py "$@"
    ' probe "$root" "$@"
