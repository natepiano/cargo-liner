#!/usr/bin/env bash
set -euo pipefail

# Full runs publish this link while listing recorded_templates. A selected
# target may never list that binary, so build and locate it when necessary.
template_directory="${CARGO_BERTH_TEMPLATE_CACHE:-${CARGO_TARGET_DIR:-target}/tmp/cargo-berth-templates}"
listed_builder="$template_directory/builder"
listed_run="$template_directory/builder-run-id"
if [[ -n "${CARGO_BERTH_TEMPLATE_BUILDER:-}" ]]; then
    builder="$CARGO_BERTH_TEMPLATE_BUILDER"
    source='explicit builder'
elif [[ -n "${NEXTEST_RUN_ID:-}" && -x "$listed_builder" && -f "$listed_run" &&
        "$(< "$listed_run")" == "$NEXTEST_RUN_ID" ]]; then
    builder="$listed_builder"
    source='listed link'
else
    source='cargo fallback'
    builder=$(cargo build -p cargo-berth --test recorded_templates --message-format=json |
        python3 -c 'import json, sys
for line in sys.stdin:
    value = json.loads(line)
    if value.get("reason") == "compiler-artifact" and value.get("target", {}).get("name") == "recorded_templates" and value.get("executable"):
        print(value["executable"])')
    if [[ -z "$builder" || ! -x "$builder" ]]; then
        echo 'cargo-berth template builder was not produced' >&2
        exit 1
    fi
fi
echo "cargo-berth template builder source: $source" >&2
. "${BASH_SOURCE[0]%/*}/../../cargo-berth-test-support/src/fixture-storage.sh"
builder_path=$(command -v -- "$builder")
[[ $builder_path = /* ]] || builder_path=$PWD/$builder_path
if [[ -L $builder_path ]]; then
    destination=$(readlink "$builder_path")
    case $destination in
        /*) builder_path=$destination ;;
        *) builder_path=${builder_path%/*}/$destination ;;
    esac
fi
fixture_select_storage "$builder_path" setup
if [[ $storage_place = memory ]]; then
    printf 'cargo-berth fixtures use memory at %s\n' "$CARGO_BERTH_FIXTURE_ROOT" >&2
else
    printf 'cargo-berth fixtures use disk at %s (%s)\n' "$CARGO_BERTH_FIXTURE_ROOT" "$storage_reason" >&2
fi
mkdir -p -- "$CARGO_BERTH_FIXTURE_ROOT/private"
TMPDIR=$(cd -P -- "$CARGO_BERTH_FIXTURE_ROOT/private" && pwd -P)
TMP=$TMPDIR TEMP=$TMPDIR
export CARGO_BERTH_FIXTURE_ROOT TMPDIR TMP TEMP
fixture_home=$(mktemp -d "$TMPDIR/home-XXXXXXXXXX")
cleanup_home() {
    local builder_status=$1
    if ! rmdir "$fixture_home" && [ "$builder_status" -eq 0 ]; then
        builder_status=1
    fi
    exit "$builder_status"
}
trap 'cleanup_home "$?"' EXIT
HOME=$fixture_home XDG_CONFIG_HOME=$fixture_home
GIT_CONFIG_SYSTEM=/dev/null
export HOME XDG_CONFIG_HOME GIT_CONFIG_SYSTEM
unset GIT_CONFIG GIT_CONFIG_GLOBAL GIT_CONFIG_NOSYSTEM GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT
"$builder"
