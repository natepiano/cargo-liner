#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")"
base=/build/cargo-liner/style/captures
mountpoint -q /build
exec 9>"$base/.probeC.lock"
flock -n 9
root=$(mktemp -d "$base/probeE.XXXXXXXX")
trap 'rm -rf -- "$root"; test ! -e "$root"; echo "Removed $root"' EXIT
trap 'exit 128' HUP INT TERM
export TMPDIR="$root" TMP="$root" TEMP="$root" GIT_OPTIONAL_LOCKS=0
git rev-parse HEAD
systemd-run --user --scope --slice-inherit --collect --quiet -p MemoryMax=2G -p MemorySwapMax=0 -- bash -euc '
    set -o pipefail
    root=$1
    export TMPDIR="$root"
    cp /build/cargo-liner/style/p1684probe/release/cargo-berth pair.py "$root/"
    grep -aq "D 6 render" "$root/cargo-berth"
    python3 -I -B board.py pack | tar -xzf - -C "$root"
    git -C "$HOME/.claude" show cf342273dc:scripts/lib/berth_board.py | cmp - "$root/berth_board.py"
    cd "$root"
    sha256sum cargo-berth berth_board.py
    env -i HOME="$root" PATH="$root:$PATH" TMPDIR="$root" bwrap --die-with-parent --unshare-net --ro-bind / / --dev /dev --proc /proc --tmpfs /home --tmpfs /tmp --tmpfs /build --bind "$root" "$root" --chdir "$root" -- python3 -I -B -u pair.py
' probe "$root"
