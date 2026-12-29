#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/../../.."
target=${CARGO_TARGET_DIR:-}
if [[ -z $target ]]; then
    target=$("${CARGO:-cargo}" metadata --no-deps --format-version 1 |
        python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
fi
[[ $target = /* ]] || target=$PWD/$target
extension=$target/tmp/ticket-extension
library=libcargo_style_ticket.so
if [[ $(uname -s) == Darwin ]]; then
    library=libcargo_style_ticket.dylib
fi
published=$extension/checked/$library
mkdir -p "$extension/checked"
export TMPDIR="$extension"

cd crates/cargo-style
args=(--manifest-path src/ticket/extension/Cargo.toml --target-dir "$extension")
"${CARGO:-cargo}" clippy --locked --message-format=short "${args[@]}" -- -D warnings >&2
"${CARGO:-cargo}" build --locked "${args[@]}" >&2

staged=$(mktemp "$extension/checked/$library.XXXXXXXX")
trap 'rm -f "$staged"' EXIT
cp -p "$extension/debug/$library" "$staged"
mv -f "$staged" "$published"
# Only this nextest run uses the path. It is not a user setting.
printf 'CARGO_STYLE_TICKET_LIBRARY=%s\n' "$published" >> "$NEXTEST_ENV"
