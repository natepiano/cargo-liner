#!/usr/bin/env bash
set -euo pipefail

source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
include_dir=${1:?Pass the directory that contains sqlite3ext.h}
artifact_dir=${2:?Pass the output directory}
mkdir -p -- "$artifact_dir"
artifact_dir=$(cd -- "$artifact_dir" && pwd)

case $(uname -s) in
    Linux) suffix=so ;;
    Darwin) suffix=dylib ;;
    *) printf 'The prototype supports Linux and macOS.\n' >&2; exit 1 ;;
esac

# Compile against headers only. The Python interpreter supplies SQLite.
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -fPIC -fvisibility=hidden \
    -I "$include_dir" -c "$source_dir/host_sqlite.c" -o "$artifact_dir/host_sqlite.o"
rustc --edition 2024 --crate-type cdylib --crate-name ticket_extension_prototype \
    -D warnings -C panic=abort -C opt-level=2 -C "link-arg=$artifact_dir/host_sqlite.o" \
    "$source_dir/extension.rs" -o "$artifact_dir/ticket_extension_prototype.$suffix"
printf '%s\n' "$artifact_dir/ticket_extension_prototype.$suffix"
