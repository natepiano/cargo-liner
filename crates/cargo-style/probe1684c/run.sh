#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")"
base=/build/cargo-liner/style/captures
mountpoint -q /build
mkdir -p "$base"
test "$(stat -c %d "$base")" = "$(stat -c %d /build)"
exec 9>"$base/.probeC.lock"
flock -n 9
for old in "$base"/probeC.????????; do
    if [[ -d "$old" && -O "$old" && ! -L "$old" ]]; then rm -rf -- "$old"; fi
done
root=$(mktemp -d /build/cargo-liner/style/captures/probeC.XXXXXXXX)
export TMPDIR="$root" SQLITE_TMPDIR="$root" TMP="$root" TEMP="$root"
trap 'rm -rf -- "$root"; test ! -e "$root"; echo "Removed $root"' EXIT
trap 'exit 128' HUP INT TERM
export WARM1684_ADAPTER_COMMIT=ac71f23c4164a4fa1cd6c236e7bbd9d8b88b474a
export GIT_OPTIONAL_LOCKS=0 MALLOC_ARENA_MAX=2 RAYON_NUM_THREADS=2
unset STYLE_TEST_SELECTION_SOURCE STAFF_FILE PYTHONPATH CONF_READ_LOG CONF_SHIFT_READ_LOG STYLE_STAGE_TIMES
git rev-parse HEAD
if [[ ${1:-} == build-split ]]; then
    commit=$(git rev-parse HEAD)
    systemd-run --user --scope --slice-inherit --collect --quiet -p MemoryMax=2G -p MemorySwapMax=0 -- \
        ~/.claude/scripts/lib/py ~/.claude/scripts/copies/copies.py run --repo "$HOME/rust/cargo-liner" \
        --commit "$commit" --item L1684 --publish target/release/cargo-style -- \
        cargo build --locked --release -j1 -p cargo-style | tee "$root/build.log"
    binary=$(awk -v commit="$commit" '$1 == "published:" && $3 == commit {print $2}' "$root/build.log")
    test -x "$binary"
    set -- split "$binary"
fi
systemd-run --user --scope --slice-inherit --collect --quiet -p MemoryMax=2G -p MemorySwapMax=0 -p IOAccounting=yes -- \
    bash -ec '
    export TMPDIR="$1"
    python3 -I -B -u capture.py "$@"
    ' probe "$root" "$@"
