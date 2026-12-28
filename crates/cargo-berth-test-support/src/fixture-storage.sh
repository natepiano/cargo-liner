FIXTURE_OWNER_CHECK_SECONDS=1

# Python starts a separate session on Linux and macOS. Only the launcher
# inherits the script descriptors. The monitor gets three null streams.
fixture_watch_disk_cache() {
    python3 -c '
import subprocess, sys
subprocess.Popen(
    [sys.executable, "-c", *sys.argv[1:]],
    start_new_session=True, close_fds=True, stdin=subprocess.DEVNULL,
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)' '
import os, subprocess, sys, time

owner, interval, root = sys.argv[1:]
pid = int(owner)
delay = float(interval)
while True:
    try:
        os.kill(pid, 0)
    except PermissionError:
        pass
    except ProcessLookupError:
        break
    time.sleep(delay)
if root:
    subprocess.run(["chmod", "-R", "u+rwX", root], check=False)
    subprocess.run(["rm", "-rf", "--", root], check=False)
    ' "$1" "$FIXTURE_OWNER_CHECK_SECONDS" "$2"
}

fixture_select_storage() {
    if [ -n "${CARGO_BERTH_FIXTURE_ROOT:-}" ]; then
        return 0
    fi
    owner=$$
    if [ "$1" = setup ]; then
        owner=$PPID
    fi
    temporary=$(CDPATH= cd -P -- "${TMPDIR:-/tmp}" && pwd -P) || exit 1
    if ! created=$(mktemp -d "${temporary%/}/cargo-berth-templates-XXXXXXXXXX") || [ -z "$created" ]; then
        printf 'cannot create a cargo-berth fixture cache in %s\n' "$temporary" >&2
        exit 1
    fi
    if ! fixture_watch_disk_cache "$owner" "$created"; then
        rmdir "$created"
        printf 'cannot start cleanup for %s\n' "$created" >&2
        exit 1
    fi
    CARGO_BERTH_FIXTURE_ROOT=$created
}
