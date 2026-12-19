#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")"
export GIT_OPTIONAL_LOCKS=0
if [[ $1 == mac-child ]]; then
    base="$HOME/build/cargo-liner/style"
else
    base=/build/cargo-liner/style/captures
    mountpoint -q /build
    exec 9>"$base/.probeC.lock"
    flock -n 9
    git rev-parse HEAD
fi
mkdir -p "$base"
if [[ $1 == mac ]]; then
    export TMPDIR="$base"
    systemd-run --user --scope --slice-inherit --collect --quiet -p MemoryMax=2G -p MemorySwapMax=0 -- python3 -I -B board.py pack |
        ssh mac "bash -c $(python3 -c 'import shlex;print(shlex.quote(open("run.sh").read()))') probe mac-child"
    exit
fi
root=$(mktemp -d "$base/probeD.XXXXXXXX")
export TMPDIR="$root" TMP="$root" TEMP="$root"
trap 'rm -rf -- "$root"; test ! -e "$root"; echo "Removed $root"' EXIT
trap 'exit 128' HUP INT TERM
if [[ $1 == mac-child ]]; then
    cp "$HOME/build/cargo-liner/mac/target/release/cargo-berth" "$root/"
    grep -aq 'D 4 history' "$root/cargo-berth"
    tar -xzf - -C "$root"
    cd "$root"
    execpath=$PATH
    env -i HOME="$root" PATH="$execpath" TMPDIR="$root" python3 -I -B -u board.py
else
    systemd-run --user --scope --slice-inherit --collect --quiet -p MemoryMax=2G -p MemorySwapMax=0 -- bash -euc '
    set -o pipefail
    root=$1
    export TMPDIR="$root"
    if [[ $2 == build ]]; then
        commit=$(git rev-parse HEAD)
        ~/.claude/scripts/lib/py ~/.claude/scripts/copies/copies.py run --repo "$HOME/rust/cargo-liner" \
          --commit "$commit" --item L1684 --publish target/release/cargo-berth -- \
          cargo build --locked --release -j1 -p cargo-berth | tee "$root/build.log"
        binary=$(awk -v commit="$commit" "\$1 == \"published:\" && \$3 == commit {print \$2}" "$root/build.log")
    else
        binary=$2
    fi
    cp "$binary" "$root/"
    grep -aq "D 4 history" "$root/cargo-berth"
    python3 -I -B board.py pack | tar -xzf - -C "$root"
    cd "$root"
    env -i HOME="$root" PATH="$PATH" TMPDIR="$root" bwrap --die-with-parent --unshare-net --ro-bind / / --dev /dev --proc /proc --tmpfs /home --tmpfs /tmp --tmpfs /build --bind "$root" "$root" --chdir "$root" -- python3 -I -B -u board.py
    ' probe "$root" "$1"
fi
