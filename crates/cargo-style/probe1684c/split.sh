#!/usr/bin/env bash
set -euo pipefail
umask 077
cd "$(dirname "$0")"
commit=$(git rev-parse HEAD)
log=$(mktemp)
trap 'rm -f -- "$log"' EXIT
systemd-run --user --scope --slice-inherit --collect --quiet -p MemoryMax=2G -p MemorySwapMax=0 -- \
    ~/.claude/scripts/lib/py ~/.claude/scripts/copies/copies.py run --repo "$HOME/rust/cargo-liner" \
    --commit "$commit" --item L1684 --publish target/release/cargo-style -- \
    cargo build --locked --release -j1 -p cargo-style | tee "$log"
binary=$(awk -v commit="$commit" '$1 == "published:" && $3 == commit {print $2}' "$log")
test -x "$binary"
bash run.sh split "$binary"
