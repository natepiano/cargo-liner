FIXTURE_MIN_FREE_MIB=500
FIXTURE_OWNER_CHECK_SECONDS=1

# Find the Cargo profile directory from an executable path.
fixture_profile_directory() {
    profile=${1%/*}
    case $profile in
        */deps) profile=${profile%/*} ;;
        */build/*/out) profile=${profile%/build/*/out} ;;
    esac
}

fixture_storage_error() {
    printf '%s' "$1"
    return 1
}

fixture_memory_cache() {
    [ -r /proc/mounts ] && [ ! -L /dev/shm ] && [ -w /dev/shm ] ||
        fixture_storage_error '/dev/shm is unavailable or not writable' || return 1
    while read -r device mount filesystem options rest; do
        [ "$mount" = /dev/shm ] || continue
        [ "$filesystem" = tmpfs ] || break
        case ,$options, in
            *,noexec,*|*,ro,*) break ;;
        esac
        fixture_memory_directory "$1" "$2"
        return $?
    done < /proc/mounts
    fixture_storage_error '/dev/shm is not a writable, executable tmpfs'
}

# Hold the owner directory lock during selection and cleanup.
fixture_memory_directory() (
    uid=$(id -u) || return 1
    profile=$(CDPATH= cd -P -- "$1" && pwd -P) ||
        fixture_storage_error 'the Cargo profile directory is unavailable' || return 1
    target=${profile%/*}
    target_id=$(stat -c '%d-%i' -- "$target") ||
        fixture_storage_error 'the Cargo target directory is unavailable' || return 1
    owner_directory=/dev/shm/cargo-berth-$uid
    [ -d "$owner_directory" ] || mkdir -m 700 -- "$owner_directory" 2>/dev/null || :
    if [ -L "$owner_directory" ] || [ ! -d "$owner_directory" ] ||
        [ "$(stat -c '%u:%a' -- "$owner_directory")" != "$uid:700" ]; then
        fixture_storage_error 'the memory cache owner directory is unsafe'
        return 1
    fi
    command -v flock >/dev/null &&
        { command exec 8< "$owner_directory"; } 2>/dev/null && flock -x 8 ||
        fixture_storage_error 'the memory cache owner lock is unavailable' || return 1
    own_cache=$owner_directory/$target_id
    key=$(fixture_binary_key "$profile") ||
        fixture_storage_error 'the Cargo binaries cannot be inspected' || return 1
    cache=$own_cache/build-$key
    if [ "$2" = setup ]; then
        fixture_prune_memory_caches "$owner_directory" "$own_cache" "$cache"
    fi
    if [ -L "$own_cache" ] || [ -L "$cache" ] || [ -L "$own_cache/target-path" ]; then
        fixture_storage_error 'the memory cache contains a symlink'
        return 1
    fi
    if [ ! -d "$cache" ]; then
        # Leave room for the full cache and private test copies.
        df -Pk /dev/shm |
            awk -v free_kib="$((FIXTURE_MIN_FREE_MIB * 1024))" 'NR == 2 { enough = $4 >= free_kib } END { exit !enough }' ||
            fixture_storage_error "/dev/shm has less than ${FIXTURE_MIN_FREE_MIB} MiB free" || return 1
    fi
    if ! mkdir -m 700 -p -- "$own_cache" "$cache" ||
        [ ! -w "$cache" ] || [ ! -x "$cache" ]; then
        fixture_storage_error 'the memory cache is unavailable or not writable'
        return 1
    fi
    record=$own_cache/target-path
    if [ "$2" = setup ] || [ ! -f "$record" ]; then
        if { [ -e "$record" ] && [ ! -f "$record" ]; } ||
            ! printf '%s' "$target" > "$record"; then
            fixture_storage_error 'the memory cache target path cannot be recorded'
            return 1
        fi
    fi
    printf '%s' "$cache"
)

fixture_binary_key() {
    profile=$1
    if [ -d "$profile/deps" ] && [ ! -L "$profile/deps" ]; then
        set -- "$profile" "$profile/deps"
    fi
    artifacts=$(find -P "$@" -maxdepth 1 -type f -perm /111 -printf '%D:%i:%s:%T@:%C@\n') || return 1
    digest=$(printf '%s\n%s\n' "$profile" "$artifacts" | LC_ALL=C sort | sha256sum) || return 1
    printf '%s' "${digest%% *}"
}

fixture_prune_memory_caches() {
    if [ ! -L "$2" ] && [ -d "$2" ]; then
        fixture_prune_binary_keys "$2" "$3" 8< "$2"
    fi
    for entry in "$1"/[0-9]*-[0-9]*; do
        identity=${entry##*/}
        case ${identity%-*}${identity##*-} in *[!0-9]*) continue ;; esac
        [ "$entry" != "$2" ] && [ ! -L "$entry" ] && [ -d "$entry" ] || continue
        record=$entry/target-path
        [ ! -L "$record" ] && [ -f "$record" ] || continue
        recorded_target=$(cat -- "$record" && printf .) || continue
        if fixture_target_is_gone "${recorded_target%.}" "$identity"; then
            flock -n -x "$entry" rm -rf -- "$entry" || :
        fi
    done
}

fixture_prune_binary_keys() {
    flock -n -x 8 || return 0
    for generation in "$1"/build-*; do
        key=${generation##*/build-}
        [ "${#key}" = 64 ] || continue
        case $key in *[!0-9a-f]*) continue ;; esac
        [ "$generation" != "$2" ] && [ ! -L "$generation" ] && [ -d "$generation" ] || continue
        rm -rf -- "$generation"
    done
}

# Check each target path component before looking below it.
fixture_target_is_gone() {
    case $1 in /*) remaining=${1#/} ;; *) return 1 ;; esac
    checked=
    while [ -n "$remaining" ]; do
        component=${remaining%%/*}
        case $component in ''|.|..) return 1 ;; esac
        checked=$checked/$component
        [ ! -L "$checked" ] || return 1
        [ -d "$checked" ] || return 0
        [ -x "$checked" ] || return 1
        if [ "$component" = "$remaining" ]; then
            actual_id=$(stat -c '%d-%i' -- "$checked") || return 1
            [ "$actual_id" != "$2" ]
            return $?
        fi
        remaining=${remaining#*/}
    done
    return 1
}

fixture_is_memory_cache() {
    case ${1%/*/*} in
        /dev/shm/cargo-berth-*/*) return 1 ;;
        /dev/shm/cargo-berth-[0-9]*) ;;
        *) return 1 ;;
    esac
    case ${1##*/} in build-*) return 0 ;; *) return 1 ;; esac
}

# Keep the selected cache open while setup or a test uses it.
fixture_hold_memory_cache() {
    [ ! -L "${1%/*}" ] && [ ! -L "$1" ] &&
        { command exec 7< "${1%/*}"; } 2>/dev/null && flock -s 7 &&
        [ "${1%/*}" -ef "/proc/$$/fd/7" ] && [ -d "$1" ]
}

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
    fixture_profile_directory "$1"
    storage_reason="the fixture root was supplied"
    if [ -z "${CARGO_BERTH_FIXTURE_ROOT:-}" ]; then
        if selected=$(fixture_memory_cache "$profile" "$2"); then
            CARGO_BERTH_FIXTURE_ROOT=$selected
        else
            storage_reason=${selected:-the memory cache is unavailable}
        fi
    fi
    if fixture_is_memory_cache "${CARGO_BERTH_FIXTURE_ROOT:-}"; then
        if fixture_hold_memory_cache "$CARGO_BERTH_FIXTURE_ROOT"; then
            storage_place=memory
            return 0
        fi
        exec 7<&-
        unset CARGO_BERTH_PREBUILT_TEMPLATES CARGO_BERTH_FIXTURE_ROOT
        storage_reason='the memory cache disappeared during selection'
    fi
    storage_place=disk
    if [ -n "${CARGO_BERTH_FIXTURE_ROOT:-}" ]; then
        return 0
    fi
    owner=$$
    if [ "$2" = setup ]; then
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
