from __future__ import annotations

import os
import socket
import sys

def register_owned_group() -> None:
    """Register a future group while its process remains in a protected group."""
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.connect(os.environ['CARGO_TILE_SCENARIO_OWNER'])
        connection.sendall(str(os.getpid()).encode() + b'\n')
        if connection.recv(1) != b'R':
            raise RuntimeError('The scenario owner ended before group registration')

# The launcher replaces this process before it needs the scenario imports.
if sys.argv[1:2] == ['--owned-exec']:
    register_owned_group()
    os.setsid()
    os.execvpe(sys.argv[2], sys.argv[2:], os.environ)

import json
import select
import signal
import subprocess

GROUP_REGISTRATION_TIMEOUT_SECONDS = 0.1

class ChildEvents:
    """Wake the parent when a child changes state."""

    read_descriptor: int
    write_descriptor: int
    previous_descriptor: int
    previous_handler: Callable[[int, FrameType | None], object] | int | signal.Handlers | None

    def __init__(self) -> None:
        self.read_descriptor, self.write_descriptor = os.pipe()
        os.set_blocking(self.write_descriptor, False)
        self.previous_descriptor = signal.set_wakeup_fd(self.write_descriptor)
        self.previous_handler = signal.signal(signal.SIGCHLD, lambda _signal, _frame: None)

    def wait(self, timeout: float | None = None, terminal_fd: int | None = None) -> bool:
        descriptors = [self.read_descriptor]
        if terminal_fd is not None:
            descriptors.append(terminal_fd)
        readable, _, _ = select.select(descriptors, [], [], timeout)
        if self.read_descriptor in readable:
            _ = os.read(self.read_descriptor, 4096)
        return terminal_fd is not None and terminal_fd in readable

    def close(self) -> None:
        _ = signal.set_wakeup_fd(self.previous_descriptor)
        _ = signal.signal(signal.SIGCHLD, self.previous_handler)
        os.close(self.read_descriptor)
        os.close(self.write_descriptor)

def start_owned_group(arguments: list[str], *, stdin: int, stdout: int | IO[bytes],
                      stderr: int | IO[bytes], env: dict[str, str] | None = None,
                      cwd: str | None = None) -> subprocess.Popen[bytes]:
    return subprocess.Popen([sys.executable, '-S', sys.argv[0], '--owned-exec', *arguments],
                            stdin=stdin, stdout=stdout, stderr=stderr, env=env, cwd=cwd)

def fork_owned_terminal() -> tuple[int, int]:
    """Register the reader before it creates its terminal session."""
    import pty
    master, slave = pty.openpty()
    try:
        pid = os.fork()
    except BaseException:
        os.close(master)
        os.close(slave)
        raise
    if pid == 0:
        os.close(master)
        register_owned_group()
        os.login_tty(slave)
    else:
        os.close(slave)
    return pid, master

def darwin_listed_pids(selection: int, value: int) -> list[int]:
    """List the PIDs that libproc.h's `proc_listpids` selects, without a utility process."""
    # The owner and guardian run before the module's own imports.
    import ctypes
    from typing import cast
    function = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True).proc_listpids
    function.argtypes = (ctypes.c_uint32, ctypes.c_uint32, ctypes.c_void_p, ctypes.c_int)
    function.restype = ctypes.c_int
    list_pids = cast('Callable[..., int]', function)
    size = list_pids(selection, value, None, 0)
    if size < 0:
        raise OSError(ctypes.get_errno(), 'size the process list', selection, value)
    if size == 0:
        return []
    pids = (ctypes.c_uint32 * (size // ctypes.sizeof(ctypes.c_uint32)))()
    written = list_pids(selection, value, pids, ctypes.sizeof(pids))
    if written < 0:
        raise OSError(ctypes.get_errno(), 'read the process list', selection, value)
    listed: list[int] = pids[:written // ctypes.sizeof(ctypes.c_uint32)]
    return [pid for pid in listed if pid]

def darwin_process_is_live(pid: int) -> bool:
    """Whether the process exists and is not a zombie."""
    import ctypes
    from typing import cast
    function = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True).proc_pidinfo
    function.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_uint64, ctypes.c_void_p, ctypes.c_int)
    function.restype = ctypes.c_int
    read_info = cast('Callable[..., int]', function)
    # sys/proc_info.h::proc_bsdshortinfo, selected by PROC_PIDT_SHORTBSDINFO (13).
    # Its fourth 32-bit field is the status; sys/proc.h::SZOMB is 5.
    info = ctypes.create_string_buffer(64)
    if read_info(pid, 13, 0, info, len(info)) == len(info):
        return int.from_bytes(info.raw[12:16], sys.byteorder) != 5
    # The kernel gives no short information for a zombie or an ended process.
    import errno
    if ctypes.get_errno() == errno.ESRCH:
        return False
    raise OSError(ctypes.get_errno(), 'read process status', pid)

def darwin_group_members(group: int) -> list[int]:
    """List the live members of one process group; libproc.h::PROC_PGRP_ONLY is 2."""
    return [pid for pid in darwin_listed_pids(2, group) if darwin_process_is_live(pid)]

def live_group_members(groups: set[int]) -> list[tuple[int, int]]:
    """List each process, with its group, that is in one of the groups and is not a zombie.

    Linux reads each process's stat file in this process. macOS asks libproc for each group;
    a `ps` process costs 25-70 ms there.
    """
    if sys.platform == 'darwin':
        return [(pid, group) for group in groups for pid in darwin_group_members(group)]
    if sys.platform != 'linux':
        result = subprocess.run(['ps', '-axo', 'pid=,pgid=,stat='],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if result.returncode not in (0, 1):
            raise RuntimeError('Cannot read the process table: ' + result.stderr)
        rows = (line.split() for line in result.stdout.splitlines())
        return [(int(pid), int(group)) for pid, group, state in rows
                if int(group) in groups and not state.startswith('Z')]
    members: list[tuple[int, int]] = []
    for name in os.listdir('/proc'):
        if not name.isdigit():
            continue
        try:
            with open(f'/proc/{name}/stat', 'rb') as stat_file:
                fields = stat_file.read()
        except (FileNotFoundError, ProcessLookupError):
            continue
        # The command name can hold spaces and parentheses; the fields after its last ')' cannot.
        state, _parent, group = fields[fields.rindex(b')') + 2:].split(maxsplit=3)[:3]
        if int(group) in groups and state != b'Z':
            members.append((int(name), int(group)))
    return members

def end_owned_groups(groups: set[int], events: ChildEvents) -> None:
    """Stop only registered groups, including children of an exited group leader."""
    while True:
        permission_denied_groups: set[int] = set()
        for group in groups:
            try:
                os.killpg(group, signal.SIGKILL)
            except ProcessLookupError:
                pass
            except PermissionError:
                permission_denied_groups.add(group)
        live_groups = {group for _pid, group in live_group_members(groups)}
        for group in permission_denied_groups & live_groups:
            raise RuntimeError(f'Cannot stop the live owned group {group}: permission denied')
        if not live_groups:
            return
        _ = events.wait(0.005)

def run_owned_scenario() -> int:
    """Own the folder and groups independently of the Rust test and scenario."""
    import tempfile
    from pathlib import Path
    events = ChildEvents()
    try:
        with tempfile.TemporaryDirectory(prefix='ct-') as directory:
            root = Path(directory)
            source = root / 'capture-shim.sh'
            _ = source.write_text(os.environ['CARGO_TILE_SCENARIO_SHIM'])
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as listener:
                address = str(root / 'owner')
                listener.bind(address)
                listener.listen()
                environment = dict(os.environ, CARGO_TILE_SCENARIO_OWNER=address)
                inherited = tuple(int(environment[key]) for key in ('SCENARIO_RELEASE_DESCRIPTOR',)
                                  if key in environment)
                arguments = [sys.executable, '-S', sys.argv[0], directory,
                             sys.argv[2], str(source), *sys.argv[3:]]
                child = subprocess.Popen(arguments, env=environment, stdin=subprocess.DEVNULL,
                                         pass_fds=inherited, start_new_session=True)
                groups = {child.pid}
                try:
                    while child.poll() is None:
                        ready, _, _ = select.select(
                            [listener, sys.stdin, events.read_descriptor], [], [])
                        if sys.stdin in ready and not os.read(sys.stdin.fileno(), 1):
                            break
                        if events.read_descriptor in ready:
                            _ = os.read(events.read_descriptor, 4096)
                        if listener in ready:
                            with listener.accept()[0] as connection:
                                connection.settimeout(GROUP_REGISTRATION_TIMEOUT_SECONDS)
                                try:
                                    with connection.makefile('rb') as request_stream:
                                        request = request_stream.readline(64)
                                except TimeoutError:
                                    continue
                                if request:
                                    groups.add(int(request))
                                    try:
                                        connection.sendall(b'R')
                                    except (BrokenPipeError, ConnectionResetError):
                                        pass
                finally:
                    # Refuse late launches before stopping the registered groups.
                    listener.close()
                    end_owned_groups(groups, events)
                    status = child.wait()
            return status
    finally:
        events.close()

if sys.argv[1:2] == ['--scenario-owner']:
    os.setsid()
    scenario_status = run_owned_scenario()
    if scenario_status < 0:
        signal.raise_signal(-scenario_status)
    sys.exit(scenario_status)

if sys.argv[1:2] == ['--ownership-caller']:
    with subprocess.Popen(
        [sys.executable, '-S', sys.argv[0], '--scenario-owner', *sys.argv[2:]],
        stdin=subprocess.PIPE,
        pass_fds=(int(os.environ['SCENARIO_RELEASE_DESCRIPTOR']),)) as caller_owner:
        if caller_owner.stdin is None:
            raise RuntimeError('The scenario caller has no lifetime pipe')
        with caller_owner.stdin:
            signal.pause()
    sys.exit(0)

def guard_writer_group() -> int:
    """Keep the writer group inside the scenario's lifetime."""
    # The guardian starts before `typing` loads, so it cannot call `cast`.
    request: WriterRequest = json.loads(sys.stdin.buffer.readline())  # pyright: ignore[reportAny]
    scenario_descriptor = sys.stdin.fileno()
    child_events = ChildEvents()
    with open(request['output'], 'wb') as output:
        child = start_owned_group(request['arguments'], cwd=request['directory'],
                                 env=request['environment'], stdin=subprocess.DEVNULL,
                                 stdout=output, stderr=output)
    try:
        print(child.pid, flush=True)
        while child.poll() is None:
            readable, _, _ = select.select([scenario_descriptor, child_events.read_descriptor], [], [])
            if child_events.read_descriptor in readable:
                _ = os.read(child_events.read_descriptor, 4096)
            if scenario_descriptor in readable and not os.read(scenario_descriptor, 1):
                break
    finally:
        # A failed startup reply must not leave an unprotected writer.
        try:
            os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        status = child.wait()
        child_events.close()
    return status

if sys.argv[1:] == ['--writer-guardian']:
    register_owned_group()
    os.setsid()
    writer_status = guard_writer_group()
    if writer_status < 0:
        signal.raise_signal(-writer_status)
    sys.exit(writer_status)

from fixture_events import FixtureChanges
from contextlib import contextmanager, nullcontext
from concurrent.futures import ThreadPoolExecutor
import codecs
import ctypes
from decimal import Decimal
from collections.abc import Callable, Generator
import errno
import faulthandler
import fcntl
from dataclasses import dataclass, field
from enum import Enum
import math
from pathlib import Path
import pwd
import re
import shlex
import shutil
import struct
import termios
import threading
import time
from types import FrameType
from typing import IO, TYPE_CHECKING, ClassVar, TypeVar, cast, final
if TYPE_CHECKING:
    from typing import TypedDict

if TYPE_CHECKING:
    # A started writer is (child, observations, registration, fields, log).
    StartedWriter = tuple['ScenarioOwnedWriter', Path, Path, list[bytes], Path]
    RegistrationCarrier = tuple['ParentOwnedChild', Path, Path, list[bytes], Path]
    # A cell foreground holds its SGR color parameters, or None for the default color.
    Foreground = tuple[int, ...] | None
    Snapshot = tuple[str, list[list[Foreground]]]

    class WriterRequest(TypedDict):
        """What `ScenarioOwnedWriter` asks its guardian to start."""
        arguments: list[str]
        directory: str
        environment: dict[str, str]
        output: str

    class OwnershipIdentities(TypedDict):
        """The processes and folder that `ownership_victim` reports."""
        scenario: int
        writer: int
        guardian: int
        server: int
        root: str

root = Path(sys.argv[1]).resolve()
binary, source, scenario, observation_argument, smoothing_argument, *deadline_arguments = sys.argv[2:]
timestamps_requested = os.environ.get('CARGO_TILE_READER_TIMESTAMPS') == '1'
timestamp_origin = time.monotonic()
previous_timestamp = timestamp_origin
timestamp_lock = threading.Lock()

def record_timestamp(name: str) -> None:
    global previous_timestamp
    with timestamp_lock:
        now = time.monotonic()
        if timestamps_requested:
            print(f'reader timestamp {name}: +{now - timestamp_origin:.6f}s '
                  + f'({now - previous_timestamp:.6f}s)', file=sys.stderr, flush=True)
        previous_timestamp = now

record_timestamp('python start')
# How long the CPU scenario reads the table, and how long the reader's
# CensusCadence takes a reading most of the way to a changed share, in seconds.
# Coupled to constants.rs::READER_CPU_OBSERVATION_FILE.
CPU_OBSERVATION_FILE = 'cpu-observation.tsv'
NANOSECONDS_PER_SECOND = 1_000_000_000

def nanoseconds(seconds: str) -> int:
    return int(Decimal(seconds) * NANOSECONDS_PER_SECOND)

observation_window = float(observation_argument)
smoothing_window = float(smoothing_argument)
READER_SCENARIOS = (
    'child-source-switch', 'locale', 'root-headings', 'settings-scroll-burst',
    'cpu-cache-server', 'quiet-json-long', 'excluded',
)
SELF_CHECK_SCENARIOS = (
    '--cpu-duplicate-self-check', '--cpu-kernel-self-check', '--cpu-boundary-self-check',
    '--cpu-changing-load-self-check', '--cpu-delayed-drain-self-check',
    '--cpu-retention-self-check',
    '--blocked-invocation-self-check',
    '--concurrent-deadline-self-check', '--cpu-observation-self-check', '--reader-end-self-check',
    '--scenario-deadline-self-check', '--terminal-frame-self-check',
    '--writer-kill-self-check', '--writer-kill-victim', '--writer-descriptors-self-check',
    '--ownership-pass-self-check', '--ownership-failure-self-check',
    '--ownership-timeout-self-check', '--ownership-sigkill-self-check', '--ownership-victim',
)
assert scenario in READER_SCENARIOS or scenario in SELF_CHECK_SCENARIOS, scenario
assert len(deadline_arguments) <= 1, deadline_arguments
# Ratatui completes every cursorless draw with Crossterm's Hide command.
frame_end = b'\x1b[?25l'
# The reader counts only this script's writers; leave room for every asserted row.
terminal_rows = 40
terminal_columns = 240
# How long wait_for polls before it fails.
wait_seconds = 10
SCENARIO_DEADLINE_SECONDS = wait_seconds * 2
HARD_STOP_GRACE_SECONDS = wait_seconds / 2
READER_EXIT_SECONDS = wait_seconds / 2
READER_KILLED_EXIT_SECONDS = wait_seconds / 10
READER_STOP_SECONDS = wait_seconds / 2
WRITER_KILLED_EXIT_SECONDS = wait_seconds / 10
OWNERSHIP_EXIT_SECONDS = 5
# Leave time to kill the recorded groups before the hard stop.
OWNERSHIP_CLEANUP_SECONDS = HARD_STOP_GRACE_SECONDS / 2
scenario_deadline_seconds = (float(deadline_arguments[0]) if deadline_arguments
                             else SCENARIO_DEADLINE_SECONDS)
home = root / 'home'
work = home / ('repair-group-' + root.name)
capture_parent = root / 'capture'
capture = capture_parent / str(os.getuid())
other_uid = 4294967294
other_capture = capture_parent / str(other_uid)
ended_pid = 2147483647
pids = capture / 'state/pids'
bin_directory = root / 'bin'
foreign_work = home / ('foreign-group-' + root.name)

T = TypeVar('T')

def required(value: T | None, description: str) -> T:
    # Fail with the description instead of a TypeError where None is first used.
    if value is None:
        raise AssertionError(description)
    return value

def copy_named_shell(path: Path) -> None:
    if sys.platform == 'darwin' and 'CARGO_TILE_TEST_NAMED_SHELL' in os.environ:
        # `setup_reader.py` loads this signed inode before the reader scenarios start.
        os.link(os.environ['CARGO_TILE_TEST_NAMED_SHELL'], path)
        record_timestamp('linked prepared shell ' + path.name)
        return
    # Darwin's /bin/sh re-execs another shell, losing the fixture process name.
    shell = '/bin/bash' if sys.platform == 'darwin' else required(shutil.which('sh'), 'sh is not on PATH')
    _ = shutil.copyfile(shell, path)
    path.chmod(0o755)
    if sys.platform == 'darwin':
        # A relocated platform shell is killed before exec completes. Sign only
        # the owned fixture copy so it can run under its cargo/compiler name.
        _ = subprocess.run(['/usr/bin/codesign', '--force', '--sign', '-', str(path)],
                           check=True, capture_output=True, text=True, timeout=wait_seconds)
    record_timestamp('copied shell ' + path.name)

def link_named_shell(path: Path) -> None:
    os.link(bin_directory / 'cargo-tile-real', path)
    record_timestamp('linked shell ' + path.name)

writer_locale = 'POSIX'
environment: dict[str, str] = {}

def prepare_fixture() -> None:
    global environment, writer_locale
    bin_directory.mkdir(parents=True)
    if sys.platform == 'darwin' and scenario in ('excluded', 'quiet-json-long', 'settings-scroll-burst'):
        # The executable spelling preserves cargo discovery through this native shell symlink.
        (bin_directory / 'cargo-tile-real').symlink_to('/bin/bash')
    else:
        copy_named_shell(bin_directory / 'cargo-tile-real')
    for directory in (work, pids, root / 'config/cargo-tile',
                      home / 'Library/Application Support/cargo-tile', root / 'rustup/toolchains'):
        directory.mkdir(parents=True)
    configuration = '[capture]\nauto_install = false\n'
    if scenario == 'root-headings':
        (other_capture / 'state/pids').mkdir(parents=True)
        # Account discovery is automatic; no roots configuration is written.
    configuration += '[tiles]\ninitial_rows = 100\n'
    if scenario == 'excluded':
        configuration += '[commands]\nexcluded = ["clippy"]\n'
    for directory in (root / 'config/cargo-tile', home / 'Library/Application Support/cargo-tile'):
        _ = (directory / 'config.toml').write_text(configuration)
    # The reader owns the writer shell. Reserve descriptors 3 through 9 for the native mirror.
    shim_source = 'exec 3>&- 4>&- 5>&- 6>&- 7>&- 8>&- 9>&-\n' + Path(source).read_text()
    assignment = 'capture_parent=/tmp/cargo-tile'
    assert shim_source.splitlines().count(assignment) == 1
    _ = (bin_directory / 'cargo').write_text(
        shim_source.replace(assignment, 'capture_parent=' + shlex.quote(str(capture_parent))))
    _ = (work / 'build').write_text('''accumulate_own_cpu() {
    if [ -r "/proc/$$/stat" ]; then
        while :; do
            remaining=1000
            while [ "$remaining" -gt 0 ]; do remaining=$((remaining - 1)); done
            read -r pid comm state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt utime stime remainder < "/proc/$$/stat"
            [ "$((utime + stime))" -gt 0 ] && return
        done
    fi
    # macOS records fractional CPU time; one short loop establishes its baseline.
    remaining=1000
    while [ "$remaining" -gt 0 ]; do remaining=$((remaining - 1)); done
}
printf '%s\\0' "$LC_ALL" "$TZ" "$LANG" "$HOME" > "$OBSERVED/environment"
printf '%s' "${CARGOTILE_CAPTURE_FALLBACK-}" > "$OBSERVED/fallback"
printf '%s' "$$" > "$OBSERVED/cargo-pid"
printf '%s' "${CARGOTILE_NESTED-}" > "$OBSERVED/enclosing-pid"
printf '%s\\0' "$@" > "$OBSERVED/arguments"
printf 'process' > "$OBSERVED/source"
printf 'Blocking waiting for file lock on build directory\\n' >&2
if [ -n "${REGISTRATION_CARRIER-}" ]; then
    accumulate_own_cpu
fi
if [ -n "${CPU_WORKLOAD-}" ]; then
    # Establish the invocation's own nonzero counter before its first scan.
    accumulate_own_cpu
    printf 'ready' > "$OBSERVED/cpu-ready"
    sh "$CPU_WORKLOAD"
    exit 37
fi
if [ -n "${NESTED_WORK-}" ]; then
    for command in check test; do
        (
            cd "$NESTED_WORK" || exit 93
            OBSERVED="$OBSERVED/$command" NESTED_WORK= exec sh "$CARGO" "$command" "$NESTED_MARKER-$command"
        ) &
    done
fi
remaining=1000
while [ ! -f "$OBSERVED/release" ] && [ "$remaining" -gt 0 ]; do
    if [ -f "$OBSERVED/spawn-child" ] && [ ! -f "$OBSERVED/child-started" ]; then
        sh "$OBSERVED/spawn-child" &
        printf '%s' "$!" > "$OBSERVED/child-started"
    fi
    if [ -n "${REGISTRATION_CARRIER-}" ] && [ -f "$OBSERVED/retire" ]; then
        rm "$OBSERVED/activate" "$OBSERVED/retire"
        exec sh "$REGISTRATION_CARRIER"
    fi
    if [ -f "$OBSERVED/pulse" ]; then
        printf 'writer remains captured after reader scan\\n' >&2
        rm "$OBSERVED/pulse"
    fi
    if [ -p "$OBSERVED/notification" ]; then
        IFS= read -r notification < "$OBSERVED/notification" || :
    else
        sleep 0.02
    fi
    remaining=$((remaining - 1))
done
[ "$remaining" -gt 0 ] || exit 92
wait
exit 37
''')
    _ = shutil.copyfile(work / 'build', work / 'clippy')
    _ = shutil.copyfile(work / 'build', work / 'check')

    if scenario == 'locale':
        locales = subprocess.run(['locale', '-a'], check=True, capture_output=True,
                                 text=True, timeout=wait_seconds).stdout.split()
        writer_locale = next((name for name in locales if name not in ('C', 'POSIX')
                              and not name.lower().startswith('c.')), 'POSIX')
    environment = dict(os.environ)
    for key in ('CARGOTILE_NESTED', 'CARGO_TILE_FRAME_LOG', 'CARGO_TERM_PROGRESS_WHEN',
                'CARGO_TERM_PROGRESS_WIDTH', 'ITERM_SESSION_ID', 'NESTED_WORK', 'NESTED_MARKER'):
        _ = environment.pop(key, None)
    environment.update(HOME=str(home), XDG_CONFIG_HOME=str(root / 'config'),
                       XDG_CACHE_HOME=str(root / 'cache'), XDG_DATA_HOME=str(root / 'data'),
                       RUSTUP_HOME=str(root / 'rustup'),
                       PYTHONUTF8='1',
                       LC_ALL=writer_locale, LANG=writer_locale,
                       TZ='EST5EDT,M3.2.0,M11.1.0', TERM='xterm-256color')
writers: list[tuple[ScenarioOwnedWriter, Path]] = []
parent_owned_children: list[Path] = []
detached_servers: list[subprocess.Popen[bytes]] = []
# CPU setup assigns these through globals; annotations narrow them at module scope.
cache_server: int | None = None
cache_server_process: subprocess.Popen[bytes] | None = None
reader: int | None = None
child_events = ChildEvents()
terminal: int | None = None
transcript = bytearray()
pending_waits: dict[int, tuple[str, ...]] = {}

@contextmanager
def named_wait(description: str) -> Generator[None]:
    thread = threading.get_ident()
    previous = pending_waits.get(thread, ())
    pending_waits[thread] = (*previous, description)
    try:
        yield
    finally:
        if timestamps_requested:
            record_timestamp("wait complete " + description)
        if previous:
            pending_waits[thread] = previous
        else:
            _ = pending_waits.pop(thread, None)

def pending_wait_description() -> str:
    # Python runs signal handlers with the GIL held, so this snapshot cannot race
    # a worker's context entry or exit.
    waits = tuple(pending_waits.values())
    return next((descriptions[-1] for descriptions in waits if descriptions),
                'scenario execution')

def scenario_deadline_reached(_signal_number: int, _frame: FrameType | None) -> None:
    raise TimeoutError(
        f'{scenario} exceeded {scenario_deadline_seconds:g} seconds while waiting for '
        + pending_wait_description())

def arm_scenario_deadline() -> None:
    _ = signal.signal(signal.SIGALRM, scenario_deadline_reached)
    _ = signal.setitimer(signal.ITIMER_REAL, scenario_deadline_seconds)
    faulthandler.dump_traceback_later(
        scenario_deadline_seconds + HARD_STOP_GRACE_SECONDS, exit=True)

def cancel_scenario_deadline() -> None:
    _ = signal.setitimer(signal.ITIMER_REAL, 0)
    faulthandler.cancel_dump_traceback_later()

def reader_pid() -> int:
    return required(reader, 'reader process is used before pty.fork')

def reader_is_started() -> bool:
    """Tell whether this process started a reader; module code cannot see a function's assignment."""
    return reader is not None and reader != 0

def cache_server_pid() -> int:
    return required(cache_server, 'prepare_cpu_workload does not assign cache_server')

def reader_terminal() -> int:
    return required(terminal, 'reader terminal is used before pty.fork')

def start_reader_process(reader_environment: dict[str, str]) -> None:
    global reader, terminal
    record_timestamp('reader exec')
    reader, terminal = fork_owned_terminal()
    if reader == 0:
        _ = fcntl.ioctl(1, termios.TIOCSWINSZ, struct.pack('HHHH', terminal_rows, terminal_columns, 0, 0))
        os.chdir(root)
        if scenario == 'settings-scroll-burst':
            _ = (root / 'reader-terminal').write_text(os.ttyname(0))
        reader_environment['CARGO_TILE_TEST_READER'] = scenario
        os.execve(binary, [binary, '--exact', 'shim_registration::reader_scenarios::reader_child', '--nocapture'], reader_environment)

def release_cpu_reader() -> None:
    prerequisites = (
        root / ('probe-first-' + root.name) / 'cpu-ready',
        root / ('probe-unrelated-' + root.name) / 'cpu-ready',
        root / 'cpu-server/compiler-pid',
    )
    missing = [str(path) for path in prerequisites if not path.exists()]
    assert not missing, 'reader starts before CPU baselines: ' + ', '.join(missing)
    release_reader()
    record_timestamp('CPU reader released')

def release_reader() -> None:
    with named_wait('reader to accept fixture setup'):
        with (root / 'reader-start').open('wb') as barrier:
            assert barrier.write(b'R') == 1

def wait_for(predicate: Callable[[], object], description: str,
             diagnostics: Callable[[], str] | None = None, *, pause: float = 0.02,
             deadline: float | None = None) -> None:
    # Filesystem and ps predicates pause between checks; a predicate that blocks on a
    # terminal read passes pause=0. A caller that bounds nested waits passes their deadline.
    deadline = time.monotonic() + wait_seconds if deadline is None else deadline
    with named_wait(description):
        while time.monotonic() < deadline:
            if predicate():
                return
            if pause:
                time.sleep(pause)
        details = diagnostics() if diagnostics is not None else ('\n' + screen() if transcript else '')
        raise AssertionError(description + details)


def wait_for_files(predicate: Callable[[], object], description: str, *,
                   deadline: float | None = None) -> None:
    deadline = time.monotonic() + wait_seconds if deadline is None else deadline
    with named_wait(description):
        if predicate():
            return
        changes = FixtureChanges(root)
        try:
            while time.monotonic() < deadline:
                if predicate():
                    return
                changes.wait(max(0.0, deadline - time.monotonic()))
                changes.refresh()
        finally:
            changes.close()
        raise AssertionError(description)

@final
class WriterNotification:
    """Wake a fixture shell without a polling process."""

    def __init__(self, observations: Path) -> None:
        path = observations / 'notification'
        os.mkfifo(path)
        self.read_descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK)
        self.write_descriptor = os.open(path, os.O_WRONLY | os.O_NONBLOCK)

    def send(self) -> None:
        written = os.write(self.write_descriptor, b'\n')
        assert written == 1, written

    def close(self) -> None:
        os.close(self.write_descriptor)
        os.close(self.read_descriptor)

writer_notifications: dict[Path, WriterNotification] = {}

@final
class ScenarioOwnedWriter:
    """Own a writer through a guardian and a scenario-only lifetime pipe."""

    def __init__(self, arguments: list[str], directory: Path,
                 child_environment: dict[str, str], output: Path) -> None:
        self.guardian: subprocess.Popen[bytes] = subprocess.Popen(
            [sys.executable, '-S', sys.argv[0], '--writer-guardian'],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        lifetime = required(self.guardian.stdin, 'writer guardian has no lifetime pipe')
        reply: IO[bytes] = required(self.guardian.stdout, 'writer guardian has no startup reply')
        try:
            request = dict(arguments=arguments, directory=str(directory),
                           environment=child_environment, output=str(output))
            _ = lifetime.write(json.dumps(request).encode() + b'\n')
            lifetime.flush()
            self.pid = int(reply.readline())
        except BaseException:
            lifetime.close()
            _ = self.guardian.wait()
            raise
        finally:
            reply.close()

    def poll(self) -> int | None:
        return self.guardian.poll()

    def wait(self, timeout: float) -> int:
        deadline = time.monotonic() + timeout
        while self.guardian.poll() is None:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise subprocess.TimeoutExpired(self.guardian.args, timeout)
            _ = child_events.wait(remaining)
        status = self.guardian.wait()
        required(self.guardian.stdin, 'writer guardian has no lifetime pipe').close()
        return status

@final
class LaunchedWriter:
    def __init__(self, child: ScenarioOwnedWriter, observations: Path,
                 writer_home: Path, nested_observations: tuple[Path, ...]) -> None:
        self.child = child
        self.observations = observations
        self.writer_home = writer_home
        self.nested_observations = nested_observations

# The nested readiness checks finish before the reader starts its first scan.
writers_awaiting_nested_readiness: list[LaunchedWriter] = []

def launch_writer(name: str, writer_home: Path, command: str = 'build',
                  directory: Path = work, arguments: tuple[str, ...] = (),
                  additional_environment: tuple[tuple[str, str], ...] = (),
                  nested_commands: tuple[str, ...] = ()) -> LaunchedWriter:
    name += '-' + root.name
    observations = root / name
    observations.mkdir()
    writer_notifications[observations] = WriterNotification(observations)
    child_environment = dict(environment, HOME=str(writer_home), OBSERVED=str(observations))
    child_environment.update(additional_environment)
    for nested_command in nested_commands:
        nested = observations / nested_command
        nested.mkdir()
        writer_notifications[nested] = WriterNotification(nested)
    child = ScenarioOwnedWriter(['sh', str(bin_directory / 'cargo'), command, name, *arguments],
                                directory, child_environment, observations / 'output')
    writers.append((child, observations))
    nested_observations = tuple(observations / command for command in nested_commands)
    return LaunchedWriter(child, observations, writer_home, nested_observations)

def finish_writer_start(launch: LaunchedWriter) -> StartedWriter:
    child, observations = launch.child, launch.observations
    writer_home = launch.writer_home
    name = observations.name
    wait_for_files(lambda: (observations / 'output').stat().st_size > 0,
                   'writer produces no output')
    record_timestamp('writer first output ' + name)
    wait_for_files(lambda: (observations / 'cargo-pid').exists(), 'cargo does not start')
    # The shim publishes before it starts Cargo. A fallback cannot publish later.
    registration = next(pids.glob(f'{child.pid}.*'), None)
    if registration is None:
        fallback = (observations / 'fallback').read_text()
        raise AssertionError(f'shim does not publish for {name}: {fallback or "no fallback reason"}')
    fields = registration.read_bytes().split(b'\0')
    log = capture / os.fsdecode(fields[4])
    wait_for_files(lambda: log.exists() and b'Blocking waiting' in log.read_bytes(),
                   'writer does not capture progress')
    inherited = (observations / 'environment').read_bytes().split(b'\0')
    assert inherited == [writer_locale.encode(), environment['TZ'].encode(),
                         writer_locale.encode(), os.fsencode(writer_home), b'']
    if launch.nested_observations:
        writers_awaiting_nested_readiness.append(launch)
    record_timestamp('writer ' + name)
    return child, observations, registration, fields, log

def start_writer(name: str, writer_home: Path, command: str = 'build',
                 nested_directory: Path | None = None, directory: Path = work,
                 arguments: tuple[str, ...] = (),
                 additional_environment: tuple[tuple[str, str], ...] = ()) -> StartedWriter:
    nested_commands = ()
    if nested_directory is not None:
        nested_directory.mkdir()
        nested_commands = ('check', 'test')
        for nested_command in nested_commands:
            _ = shutil.copyfile(work / 'build', nested_directory / nested_command)
        additional_environment = (*additional_environment,
                                  ('NESTED_WORK', str(nested_directory)),
                                  ('NESTED_MARKER', 'probe-nested-' + root.name))
    return finish_writer_start(launch_writer(
        name, writer_home, command, directory, arguments, additional_environment, nested_commands))

def copy_publication_to_foreign_root(writer: StartedWriter) -> None:
    registration = other_capture / 'state/pids' / writer[2].name
    log = other_capture / writer[4].name
    fields = list(writer[3])
    fields[5] = os.fsencode(foreign_work)
    _ = registration.write_bytes(b'\0'.join(fields))
    _ = shutil.copyfile(writer[4], log)
    assert registration.read_bytes() != writer[2].read_bytes(), \
        'foreign publication must differ from the accepted publication'

def seed_ended_publication(template: StartedWriter) -> tuple[Path, Path]:
    pid = ended_pid
    generation = 'ended-' + root.name
    fields = list(template[3])
    fields[1] = generation.encode()
    fields[3] = b'1'
    fields[4] = f'run-{generation}-{pid}.log'.encode()
    registration = pids / f'{pid}.{generation}'
    log = capture / os.fsdecode(fields[4])
    _ = registration.write_bytes(b'\0'.join(fields))
    _ = log.write_bytes(b'Blocking waiting for file lock on build directory\n')
    return registration, log

class ParentOwnedChild:
    # The enclosing writer owns wait and process-group cleanup for this child.
    def __init__(self, pid: int) -> None:
        self.pid: int = pid

def trigger_writer(observations: Path, trigger: str) -> None:
    (observations / trigger).touch()
    if observations in writer_notifications:
        writer_notifications[observations].send()

def start_registration_carrier(template: StartedWriter) -> RegistrationCarrier:
    # The process keeps one kernel identity while alternating between cargo argv
    # and a non-cargo registration carrier.
    observations = root / ('probe-carrier-' + root.name)
    observations.mkdir()
    writer_notifications[observations] = WriterNotification(observations)
    directory = home / ('registered-directory-' + root.name)
    directory.mkdir(parents=True)
    _ = shutil.copyfile(work / 'build', directory / 'build')
    carrier_script = observations / 'carrier.sh'
    _ = carrier_script.write_text('''printf registration > "$OBSERVED/source"
while [ ! -f "$OBSERVED/release" ]; do
    if [ -f "$OBSERVED/activate" ]; then
        exec "$CARRIER_CARGO" "$CARRIER_COMMAND" "$CARRIER_NAME"
    fi
    if [ -p "$OBSERVED/notification" ]; then
        IFS= read -r notification < "$OBSERVED/notification" || :
    else
        sleep 0.02
    fi
done
''')
    child_environment = dict(environment, HOME=str(home), OBSERVED=str(observations),
                             CARRIER_CARGO=str(bin_directory / 'cargo-tile-real'),
                             CARRIER_COMMAND='build', CARRIER_NAME=observations.name,
                             REGISTRATION_CARRIER=str(carrier_script))
    parent_owned_children.append(observations)
    launch = ['env', *(key + '=' + value for key, value in child_environment.items()
                      if environment.get(key) != value),
              str(bin_directory / 'cargo-tile-real'), 'build', observations.name]
    launch_file = template[1] / 'spawn-child.tmp'
    _ = launch_file.write_text(
        'cd ' + shlex.quote(str(directory)) + '\nexec ' + shlex.join(launch) + '\n')
    _ = launch_file.rename(template[1] / 'spawn-child')
    trigger_writer(template[1], 'spawn-child')
    observed_pid = template[1] / 'child-started'
    wait_for_files(lambda: observed_pid.exists() and observed_pid.read_text().isdigit(),
                   'readable parent does not spawn its only child')
    child = ParentOwnedChild(int(observed_pid.read_text()))
    wait_for_files(lambda: (observations / 'source').exists(),
                   'registration carrier does not start')
    fields = list(template[3])
    if sys.platform == 'linux':
        stat = Path('/proc/' + str(child.pid) + '/stat').read_bytes()
        fields[3] = stat.rsplit(b') ', 1)[1].split()[19]
    else:
        fields[3] = str(MacProcessInfo.read(child.pid).start_seconds).encode()
    fields[1] += b'-carrier'
    fields[4] = b'run-' + fields[1] + b'-' + str(child.pid).encode() + b'.log'
    fields[5:8] = [os.fsencode(directory), os.fsencode(home), b'2']
    fields[8:] = [b'build', observations.name.encode(), b'']
    registration = pids / (str(child.pid) + '.' + fields[1].decode())
    log = capture / os.fsdecode(fields[4])
    _ = log.write_bytes(b'Blocking waiting for file lock on build directory\n')
    _ = registration.write_bytes(b'\0'.join(fields))
    return child, observations, registration, fields, log

def prepare_cpu_workload() -> None:
    global cache_server_process
    workload = root / 'cpu-workload.sh'
    environment['CPU_WORKLOAD'] = str(workload)

    server = root / 'cpu-server'
    server.mkdir()
    os.mkfifo(server / 'request')
    environment['CPU_SERVER'] = str(server)
    environment['CPU_TARGET'] = str(work / 'target')
    (work / 'target/debug/deps').mkdir(parents=True)
    for name in ('sccache', 'rustc'):
        link_named_shell(bin_directory / name)
    environment['RUSTC_WRAPPER'] = str(bin_directory / 'sccache')
    compiler = server / 'compile.sh'
    _ = compiler.write_text('''printf '%s' "$$" > "$CPU_SERVER/compiler-pid"
while [ ! -f "$CPU_SERVER/release" ]; do
    remaining=1000
    while [ "$remaining" -gt 0 ]; do remaining=$((remaining - 1)); done
done
''')
    service = server / 'serve.sh'
    _ = service.write_text('''printf '%s' "$$" > "$CPU_SERVER/server-pid"
IFS= read -r request < "$CPU_SERVER/request"
"$CPU_RUSTC" "$CPU_COMPILE" --crate-name cache_fixture --out-dir "$CPU_TARGET/debug/deps" &
wait
''')
    client = server / 'client.sh'
    _ = client.write_text('''printf '%s' "$$" > "$OBSERVED/client-pid"
printf 'compile\\n' > "$CPU_SERVER/request"
IFS= read -r notification < "$OBSERVED/notification"
''')
    _ = workload.write_text('exec "$RUSTC_WRAPPER" ' + shlex.quote(str(client)) + '\n')
    server_environment = dict(environment, CPU_RUSTC=str(bin_directory / 'rustc'),
                              CPU_COMPILE=str(compiler))
    # A new session keeps the compiler server outside every cargo process tree.
    with (server / 'output').open('wb') as output:
        server_process = start_owned_group(
            [str(bin_directory / 'sccache'), str(service)], env=server_environment,
            stdin=subprocess.DEVNULL, stdout=output, stderr=output)
    cache_server_process = server_process
    detached_servers.append(server_process)
    record_timestamp('cache server launched')

def finish_cpu_workload_start() -> None:
    global cache_server
    server = root / 'cpu-server'
    server_process = required(cache_server_process, 'cache server process is not started')
    wait_for_files(lambda: (server / 'server-pid').exists()
             and (server / 'server-pid').read_text(),
             'cache server does not start')
    cache_server = int((server / 'server-pid').read_text())
    assert cache_server == server_process.pid
    assert os.getsid(cache_server) == cache_server
    record_timestamp('cache server ready')

def process_parent(pid: int) -> int:
    if sys.platform == 'linux':
        stat = Path('/proc/' + str(pid) + '/stat').read_bytes()
        return int(stat.rsplit(b') ', 1)[1].split()[1])
    return MacProcessInfo.read(pid).parent


def process_children(pid: int) -> list[int]:
    if sys.platform == 'linux':
        children = Path(f'/proc/{pid}/task/{pid}/children')
        return [int(child) for child in children.read_text().split()]
    # libproc.h: PROC_PPID_ONLY (6) selects direct children.
    return darwin_listed_pids(6, pid)

def cpu_readings_in_frame(rendered: str, writers: tuple[StartedWriter, ...]
                          ) -> list[tuple[StartedWriter, int]]:
    readings: list[tuple[StartedWriter, int]] = []
    for writer in writers:
        pid = str(writer[0].pid)
        rows = [line for line in rendered.splitlines() if writer[1].name in line
                and re.match(r'^\s*│\s*' + pid + r'\s', line)]
        if not rows:
            continue
        values: list[int] = []
        for row in rows:
            # Header and row redraws can be observed separately; read CPU from this row.
            prefix, command, _ = row.partition('cargo ')
            assert command, 'CPU fixture row has no cargo command\n' + rendered
            cells = prefix.replace('│', ' ').split()
            assert cells[0] == pid, rendered
            percentages = [cell for cell in cells if re.fullmatch(r'\d+%', cell)]
            assert len(percentages) == 1, \
                'CPU row loses its numeric reading in a completed frame\n' + rendered
            values.append(int(percentages[0][:-1]))
        assert len(set(values)) == 1, 'CPU rows disagree in a completed frame\n' + rendered
        readings.append((writer, values[0]))
    return readings

def cpu_rows_are_ready(rendered: str, writers: tuple[StartedWriter, ...]) -> bool:
    for writer in writers:
        pid = str(writer[0].pid)
        rows = [line for line in rendered.splitlines() if writer[1].name in line
                and re.match(r'^\s*│\s*' + pid + r'\s', line)]
        if not rows or any(len(re.findall(r'\d+%', row)) != 1 for row in rows):
            return False
    return True

def wait_for_cpu_rows(writers: tuple[StartedWriter, ...]) -> str:
    rendered = ''
    def rows_are_ready() -> bool:
        nonlocal rendered
        read_terminal(0.1)
        rendered = screen()
        return cpu_rows_are_ready(rendered, writers)
    wait_for(rows_are_ready, 'CPU rows do not finish rendering', pause=0)
    return rendered

def cpu_observation_is_complete(readings: list[tuple[float, int]]) -> bool:
    # Native scan stamps, rather than terminal drain times, must cover a report
    # window within the sustained set used for attribution.
    sustained = [elapsed for elapsed, _ in readings if elapsed >= smoothing_window]
    report_window = (observation_window - smoothing_window) / 3
    return (bool(readings) and readings[-1][0] - readings[0][0] >= observation_window
            and len(sustained) >= 3 and sustained[-1] - sustained[0] >= report_window)

def assert_cpu_observation_waits_for_reporting_windows() -> None:
    readings = [(elapsed, 55) for elapsed in (0.0, 0.0199, 0.0378, 0.0812, 0.1125, 0.1417)]
    assert not cpu_observation_is_complete(readings), 'short-span failure ends observation'
    # Enough sustained readings still cannot replace the required timestamp span.
    readings.append((smoothing_window, 55))
    readings.sort()
    assert not cpu_observation_is_complete(readings), 'sample count ends observation early'
    # Exercise the same wait predicate without a reader or actual sleeps.
    pending = iter((observation_window - 0.001, observation_window))
    def observe_cpu() -> bool:
        readings.append((next(pending), 55))
        return cpu_observation_is_complete(readings)
    wait_for(observe_cpu, 'self-check samples to cover CPU reporting windows', pause=0)
    assert readings[-2][0] < observation_window <= readings[-1][0], readings
    assert not cpu_observation_is_complete([(0.0, 55), (observation_window, 55)]), \
        'timestamp span alone replaces sustained readings'
    drained_at = observation_window + 0.1
    drained = [(0.0, 20)] + [(drained_at + offset, 20) for offset in (0.0, 0.001, 0.002)]
    assert not cpu_observation_is_complete(drained), \
        'buffered frames replace sustained native counter coverage'
    assert cpu_observation_is_complete([(elapsed, 0) for elapsed, _ in readings]), \
        'observation wait depends on CPU values instead of timestamp coverage'

def assert_changing_cpu_load() -> None:
    oracle = NativeCpuOracle()
    shown: list[CpuReading] = []
    for number, (at, counter) in enumerate(((0.0, 0.0), (0.025, 0.025), (0.05, 0.025),
                                           (0.075, 0.05), (0.1, 0.05)), 1):
        scan = CpuScan(number, nanoseconds(str(at)), owners={10: ('Reading(0.0)', 'invocation')},
                       counters={10: {'tree': {'process': counter}}})
        shown.append(oracle.observe(scan)[10])
    smoothed_down = 100 * math.exp(-0.025 / 0.1)
    smoothed_up = smoothed_down + (100 - smoothed_down) * (1 - math.exp(-0.025 / 0.1))
    assert shown[0] is UnavailableCpuReading.UNAVAILABLE and cpu_percent(shown[1]) == 100, shown
    assert abs(cpu_percent(shown[2]) - smoothed_down) < 0.000001, shown
    assert shown[3] == shown[2], 'an intermediate scan replaces the held reading'
    assert abs(cpu_percent(shown[4]) - smoothed_up * math.exp(-0.025 / 0.1)) < 0.000001, shown
    assert cpu_percent(shown[-1]) != 0, 'the oracle compares the final raw zero rate to a smoothed row'
    gap = CpuScan(6, 110_000_000, owners={10: ('Unavailable(ReadFailed)', 'invocation')},
                  counters={10: {'tree': {'process': 0.06}}})
    assert oracle.observe(gap)[10] is UnavailableCpuReading.UNAVAILABLE
    recovered = CpuScan(7, 120_000_000, owners={10: ('Reading(0.0)', 'invocation')},
                        counters={10: {'tree': {'process': 0.07}}})
    assert abs(cpu_percent(oracle.observe(recovered)[10]) - 100) < 0.000001

def assert_cpu_retention() -> None:
    # The product tests' sequences: an orphan departure, each process's positive
    # change, and a reaped child with and without concurrent parent work.
    reaped = {'child': 'parent'}
    for reapers, sequence in (
        ({}, (({'parent': 0.01, 'helper': 0.1}, 0.11), ({'parent': 0.01}, 0.11),
              ({'parent': 0.03}, 0.13), ({'parent': 0.05}, 0.15))),
        ({}, (({'parent': 0.1, 'helper': 0.1}, 0.2),
              ({'parent': 0.12, 'new': 0.09}, 0.31))),
        (reaped, (({'parent': 0.01, 'child': 0.1}, 0.11), ({'parent': 0.11}, 0.11),
                  ({'parent': 0.21}, 0.21))),
        (reaped, (({'parent': 0.01, 'child': 0.1}, 0.11), ({'parent': 0.13}, 0.13),
                  ({'parent': 0.23}, 0.23))),
    ):
        oracle = NativeCpuOracle()
        for number, (counters, expected) in enumerate(sequence, 1):
            scan = CpuScan(number, number * NANOSECONDS_PER_SECOND,
                           cadence=(50_000_000, 50_000_000, 100_000_000,
                                    CounterRetention.REAPED_CHILDREN),
                           owners={10: ('Reading(0.0)', 'invocation')},
                           counters={10: {'tree': counters}},
                           reapers={identity: reapers[identity] for identity in counters if identity in reapers})
            _ = oracle.observe(scan)
            assert abs(oracle.histories['invocation'].accumulated - expected) < 0.0000001, \
                (number, counters, expected, oracle.histories['invocation'])


def assert_delayed_cpu_drain() -> None:
    first = b'\x1b]777;cargo-tile-cpu;1;100000000\x07one\x1b[?25l'
    second = b'\x1b]777;cargo-tile-cpu;2;200000000\x07two\x1b[?25l'
    on_time = CompletedTerminalFrames()
    on_time.resize(2, 20)
    on_time.feed(bytearray(first))
    expected = on_time.take_cpu_completed()
    on_time.feed(bytearray(second))
    expected.extend(on_time.take_cpu_completed())
    delayed = CompletedTerminalFrames()
    delayed.resize(2, 20)
    # The terminal drain occurs once, long after both publications. Split OSC bytes
    # still have the same scan and publication time as complete input.
    delayed.feed(bytearray((first + second)[:12]))
    delayed.feed(bytearray((first + second)[12:]))
    actual = delayed.take_cpu_completed()
    assert actual == expected and [(number, at) for number, at, _ in actual] == [(1, 100_000_000), (2, 200_000_000)], \
        'draining frames together loses their scan and publication time'
    scans = {number: CpuScan(number, nanoseconds(str(at)), owners={10: ('Reading(0.0)', 'invocation')},
                             counters={10: {'tree': {'process': counter}}})
             for number, at, counter in ((1, 0.0, 0.0), (2, 0.05, 0.01))}
    def replay(frames: list[tuple[int, int, str]]) -> list[CpuReading]:
        oracle = NativeCpuOracle()
        return [oracle.observe(scans[number])[10] for number, _, _ in frames]
    assert replay(actual) == replay(expected) == [UnavailableCpuReading.UNAVAILABLE, CpuPercent(20.0)]
    path = root / 'cpu-counter-fragments.tsv'
    _ = path.write_text('scan\t1\t0\nend\t1\nscan\t2\t')
    assert [scan.number for scan in read_cpu_scans(path)] == [1], \
        'an unfinished native scan enters the oracle'
    _ = path.write_text('scan\t1\t0\nend\t1\nscan\t2\t50000000\nend\t2\n')
    assert [scan.number for scan in read_cpu_scans(path)] == [1, 2]
    path.unlink()

def assert_compiler_counter(recorded: float, independent: float) -> None:
    # sysinfo truncates to milliseconds. Linux /proc uses clock ticks.
    # The stopped fixture compiler has no children.
    assert independent - 0.001 <= recorded <= independent + 0.000000001, (
        'recorded compiler CPU differs from its stopped kernel counter', recorded, independent)


@final
class MacProcessUsage(ctypes.Structure):
    # sys/resource.h::rusage_info_v0, selected by RUSAGE_INFO_V0 (0).
    _fields_ = [('uuid', ctypes.c_ubyte * 16),
                *[(name, ctypes.c_uint64) for name in
                  ('user_time', 'system_time', 'package_idle_wakeups', 'interrupt_wakeups',
                   'pageins', 'wired_size', 'resident_size', 'physical_footprint',
                   'process_start', 'process_exit')]]
    if TYPE_CHECKING:
        # ctypes makes these attributes from `_fields_`, which the checker cannot read.
        user_time: int = 0
        system_time: int = 0


@final
class MacProcessInfo(ctypes.Structure):
    """Read parent and stop state without starting a utility process."""

    # sys/proc_info.h::proc_bsdinfo, selected by PROC_PIDTBSDINFO (3).
    _fields_ = [(name, ctypes.c_uint32) for name in
                ('flags', 'status', 'exit_status', 'pid', 'parent', 'uid', 'gid',
                 'real_uid', 'real_gid', 'saved_uid', 'saved_gid', 'reserved')]
    _fields_ += [('command', ctypes.c_char * 16), ('name', ctypes.c_char * 32)]
    _fields_ += [(name, ctypes.c_uint32) for name in
                 ('files', 'group', 'group_members', 'terminal', 'terminal_group')]
    _fields_ += [('priority', ctypes.c_int32), ('start_seconds', ctypes.c_uint64),
                 ('start_microseconds', ctypes.c_uint64)]
    if TYPE_CHECKING:
        # ctypes makes these attributes from `_fields_`, which the checker cannot read.
        status: int = 0
        parent: int = 0
        start_seconds: int = 0
    STOPPED: ClassVar[int] = 4  # sys/proc.h::SSTOP.

    @classmethod
    def read(cls, pid: int) -> MacProcessInfo:
        info = cls()
        library = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)
        read_info = library.proc_pidinfo
        read_info.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_uint64,
                              ctypes.c_void_p, ctypes.c_int)
        read_info.restype = ctypes.c_int
        size = ctypes.sizeof(info)
        if read_info(pid, 3, 0, ctypes.byref(info), size) != size:
            raise OSError(ctypes.get_errno(), 'read fixture process information', pid)
        return info


@final
class MacTimebase(ctypes.Structure):
    _fields_ = [('numerator', ctypes.c_uint32), ('denominator', ctypes.c_uint32)]
    if TYPE_CHECKING:
        # ctypes makes these attributes from `_fields_`, which the checker cannot read.
        numerator: int = 0
        denominator: int = 0


def stopped_compiler_cpu(compiler: int, scan_path: Path, deadline: float) -> None:
    wait_for_files(lambda: scan_path.exists() and bool(read_cpu_scans(scan_path)),
                   'reader does not publish its first native scan', deadline=deadline)
    os.kill(compiler, signal.SIGSTOP)
    try:
        def compiler_is_stopped() -> bool:
            if sys.platform == 'linux':
                state = Path(f'/proc/{compiler}/stat').read_bytes().rsplit(b') ', 1)[1].split()[0]
                return state == b'T'
            return MacProcessInfo.read(compiler).status == MacProcessInfo.STOPPED
        wait_for(compiler_is_stopped, 'compiler does not stop for its kernel counter', pause=0, deadline=deadline)
        last = read_cpu_scans(scan_path)[-1].number
        # One scan can have read its counters before SIGSTOP. The following scan
        # must read the stopped compiler. Completion follows scan sequence events.
        def next_stopped_scan() -> bool:
            scans = read_cpu_scans(scan_path)
            if scans[-1].number < last + 2:
                return False
            counters = [counter for groups in scans[-1].counters.values()
                        for group in groups.values() for identity, counter in group.items()
                        if process_identity_pid(identity) == compiler]
            assert len(counters) == 1, ('stopped compiler contribution count', counters)
            # MacProcessInfo can report SSTOP before the final CPU charge.
            # Read the kernel anchor after the completed stopped scan.
            if sys.platform == 'linux':
                fields = Path(f'/proc/{compiler}/stat').read_bytes().rsplit(b') ', 1)[1].split()
                independent = (int(fields[11]) + int(fields[12])) / os.sysconf('SC_CLK_TCK')
            else:
                usage = MacProcessUsage()
                libproc = ctypes.CDLL('/usr/lib/libproc.dylib', use_errno=True)
                read_usage = libproc.proc_pid_rusage
                read_usage.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.POINTER(MacProcessUsage))
                read_usage.restype = ctypes.c_int
                assert read_usage(compiler, 0, ctypes.byref(usage)) == 0, ('read compiler kernel CPU', ctypes.get_errno())
                timebase = MacTimebase()
                read_timebase = ctypes.CDLL('/usr/lib/libSystem.B.dylib').mach_timebase_info
                read_timebase.argtypes = (ctypes.POINTER(MacTimebase),)
                read_timebase.restype = ctypes.c_int
                assert read_timebase(ctypes.byref(timebase)) == 0, 'read Mach CPU timebase'
                ticks = usage.user_time + usage.system_time
                independent = ticks * timebase.numerator / timebase.denominator / NANOSECONDS_PER_SECOND
            assert_compiler_counter(counters[0], independent)
            record_timestamp(f'compiler kernel counter pid={compiler} seconds={independent}')
            return True
        wait_for_files(next_stopped_scan, 'reader does not scan the stopped compiler', deadline=deadline)
    finally:
        os.kill(compiler, signal.SIGCONT)


@contextmanager
def verify_compiler_cpu() -> Generator[None]:
    compiler = int((root / 'cpu-server/compiler-pid').read_text())
    deadline = time.monotonic() + wait_seconds
    # The kernel check can run before the first completed terminal frame.
    # Its worker restores the compiler before the context ends.
    with ThreadPoolExecutor(max_workers=1) as verification:
        counter = verification.submit(stopped_compiler_cpu, compiler,
                                      root / CPU_OBSERVATION_FILE, deadline)
        yield
        counter.result()


def process_identity_pid(identity: str) -> int:
    match = required(re.match(r'Known \{ pid: (\d+),', identity),
                     'CPU contribution has no native process identity: ' + identity)
    return int(match[1])


@dataclass(frozen=True)
class UniqueProcessContributions:
    counters: dict[str, float]

    @classmethod
    def from_groups(cls, groups: dict[str, dict[str, float]]) -> UniqueProcessContributions:
        counters: dict[str, float] = {}
        for group in groups.values():
            for identity, counter in group.items():
                assert identity not in counters, ('process CPU contributes more than once', identity)
                counters[identity] = counter
        return cls(counters)


@dataclass(frozen=True)
class FixtureCpuOwnership:
    processes: dict[int, frozenset[int]]

    @classmethod
    def observe(cls, requester: int, unrelated: int, compiler: int) -> FixtureCpuOwnership:
        def descendants(owner: int) -> frozenset[int]:
            result = {owner}
            pending = [owner]
            while pending:
                for child in process_children(pending.pop()):
                    if child not in result:
                        result.add(child)
                        pending.append(child)
            return frozenset(result)
        return cls({requester: descendants(requester) | {compiler}, unrelated: descendants(unrelated)})

    def check(self, scan: CpuScan) -> None:
        charged: set[int] = set()
        for owner, expected in self.processes.items():
            unique = UniqueProcessContributions.from_groups(scan.counters.get(owner, {}))
            actual = [process_identity_pid(identity) for identity in unique.counters]
            assert len(actual) == len(set(actual)), ('one live pid has multiple CPU identities', actual)
            assert set(actual) == expected, ('CPU process set differs from fixture ancestry', owner, actual, expected)
            assert charged.isdisjoint(actual), ('process CPU belongs to two invocations', actual)
            charged.update(actual)
            assert not scan.nested.get(owner), ('CPU fixture has no nested invocation', scan)



def assert_rejected(check: Callable[[], object], message: str) -> None:
    try:
        _ = check()
    except AssertionError:
        return
    raise AssertionError(message)


def assert_duplicate_cpu_counter() -> None:
    compiler = 'Known { pid: 30, lifetime: compiler }'
    scan = CpuScan(1, 0, owners={10: ('Reading(0.0)', 'invocation')},
                   counters={10: {'tree': {compiler: 0.2}, 'server': {compiler: 0.2}}})
    assert_rejected(lambda: NativeCpuOracle().observe(scan),
                    'one compiler counter is accepted in two groups')
    requester = 'Known { pid: 10, lifetime: requester }'
    ownership = FixtureCpuOwnership({10: frozenset({10, 30})})
    scan.counters = {10: {'tree': {requester: 0.01}, 'server': {compiler: 0.2}}}
    ownership.check(scan)
    scan.counters[10]['server'] = {'Known { pid: 99, lifetime: foreign }': 0.2}
    assert_rejected(lambda: ownership.check(scan), 'foreign process CPU is accepted')
    scan.counters[10]['server'] = {}
    assert_rejected(lambda: ownership.check(scan), 'missing compiler CPU is accepted')


def assert_independent_compiler_counter() -> None:
    assert_compiler_counter(0.2, 0.2)
    assert_compiler_counter(0.427, 0.4279)
    assert_rejected(lambda: assert_compiler_counter(200.0, 0.2),
                    'a compiler counter in wrong units is accepted')
    assert_rejected(lambda: assert_compiler_counter(0.0, 0.2),
                    'another process counter is accepted')


def assert_exact_cpu_deadlines() -> None:
    oracle = NativeCpuOracle()
    for number, (at, counter) in enumerate(((0.0, 0.0), (0.05, 0.05),
                                           (0.1, 0.05), (0.15, 0.05)), 1):
        scan = CpuScan(number, nanoseconds(str(at)), owners={10: ('Reading(0.0)', 'invocation')},
                       counters={10: {'tree': {'process': counter}}})
        shown = oracle.observe(scan)[10]
        if number == 4:
            assert abs(cpu_percent(shown) - 100 * math.exp(-1)) < 0.000001, shown


class CounterRetention(Enum):
    REAPED_CHILDREN = 'true'
    PROCESS_LIFETIMES = 'false'

@dataclass
class CpuScan:
    number: int
    at: int
    cadence: tuple[int, int, int, CounterRetention] = (50_000_000, 50_000_000, 100_000_000, CounterRetention.PROCESS_LIFETIMES)
    owners: dict[int, tuple[str, str]] = field(default_factory=dict)
    counters: dict[int, dict[str, dict[str, float]]] = field(default_factory=dict)
    nested: dict[int, dict[str, float]] = field(default_factory=dict)
    results: dict[int, tuple[float, CpuReading, CpuReading, CpuReading]] = field(default_factory=dict)
    # A process's reaper receives its counter when it is reaped; an unproven reaper is absent.
    reapers: dict[str, str] = field(default_factory=dict)


class UnavailableCpuReading(Enum):
    UNAVAILABLE = 'unavailable'


@dataclass(frozen=True)
class CpuPercent:
    value: float


CpuReading = CpuPercent | UnavailableCpuReading


class AwaitingCpuBaseline(Enum):
    AWAITING = 'awaiting baseline'


@dataclass(frozen=True)
class CpuCounterBaseline:
    at: int
    counter: float


class CpuScanClock(Enum):
    AWAITING_FIRST_SCAN = 'awaiting first scan'


class CpuPublicationClock(Enum):
    NEVER_PUBLISHED = 'never published'


@dataclass(frozen=True)
class ObservedCpuTime:
    at: int


def observed_measurement(value: str) -> CpuReading:
    reading = re.fullmatch(r'Some\(Reading\(([^)]+)\)\)', value)
    return CpuPercent(float(reading[1])) if reading else UnavailableCpuReading.UNAVAILABLE


def cpu_percent(reading: CpuReading) -> float:
    assert isinstance(reading, CpuPercent), ('CPU reading is unavailable', reading)
    return reading.value


def read_cpu_scans(path: Path) -> list[CpuScan]:
    scans: list[CpuScan] = []
    pending: CpuScan | None = None
    # The scanner can still be writing the next record while the terminal drains.
    for line in path.read_text().split('\n')[:-1]:
        fields = line.split('\t')
        if fields[0] == 'scan':
            pending = CpuScan(int(fields[1]), int(fields[2]))
        elif fields[0] == 'end':
            scan = required(pending, 'scan end has no native inputs')
            assert scan.number == int(fields[1]), fields
            scans.append(scan)
            pending = None
        elif pending is not None:
            if fields[0] == 'cadence':
                pending.cadence = (int(fields[1]), int(fields[2]), int(fields[3]), CounterRetention(fields[4]))
            elif fields[0] == 'owner':
                pending.owners[int(fields[1])] = (fields[2], fields[3])
            elif fields[0] == 'counter':
                group = pending.counters.setdefault(int(fields[1]), {}).setdefault(fields[2], {})
                assert fields[3] not in group, ('duplicate counter record', fields)
                group[fields[3]] = float(fields[4])
                if fields[5]:
                    pending.reapers[fields[3]] = fields[5]
            elif fields[0] == 'nested':
                pending.nested.setdefault(int(fields[1]), {})[fields[2]] = float(fields[3])
            elif fields[0] == 'result':
                first, second, third = (observed_measurement(value) for value in fields[3:])
                pending.results[int(fields[1])] = (float(fields[2]), first, second, third)
    return scans


@dataclass
class NativeCpuHistory:
    processes: dict[str, dict[str, float]] = field(default_factory=dict)
    present: dict[str, set[str]] = field(default_factory=dict)
    reapers: dict[str, str] = field(default_factory=dict)
    unreceived: dict[str, dict[str, float]] = field(default_factory=dict)
    totals: dict[str, float] = field(default_factory=dict)
    nested: dict[str, float] = field(default_factory=dict)
    accumulated: float = 0.0
    baseline: CpuCounterBaseline | AwaitingCpuBaseline = AwaitingCpuBaseline.AWAITING

    def sample(self, scan: CpuScan, pid: int) -> CpuReading:
        _ = UniqueProcessContributions.from_groups(scan.counters.get(pid, {}))
        retention = scan.cadence[3]
        for group, counters in scan.counters.get(pid, {}).items():
            if retention is CounterRetention.REAPED_CHILDREN:
                seen = self.processes.setdefault(group, {})
                unreceived = self.unreceived.setdefault(group, {})
                # A departed process's last counter waits for its reaper's next rise.
                for identity in self.present.get(group, set()) - counters.keys():
                    if identity in self.reapers:
                        reaper = self.reapers[identity]
                        unreceived[reaper] = unreceived.get(reaper, 0.0) + seen[identity]
                total = self.totals.get(group, 0.0)
                for identity, counter in counters.items():
                    gain = max(0.0, counter - seen.get(identity, 0.0))
                    received = min(gain, unreceived.get(identity, 0.0))
                    unreceived[identity] = unreceived.get(identity, 0.0) - received
                    total += gain - received
                    seen[identity] = max(seen.get(identity, 0.0), counter)
                    if identity in scan.reapers:
                        self.reapers[identity] = scan.reapers[identity]
                    else:
                        _ = self.reapers.pop(identity, None)
                self.present[group] = set(counters)
                self.totals[group] = total
            else:
                retained = self.processes.setdefault(group, {})
                for identity, counter in counters.items():
                    retained[identity] = max(retained.get(identity, 0.0), counter)
                self.totals[group] = sum(retained.values())
        for identity, counter in scan.nested.get(pid, {}).items():
            self.nested[identity] = max(self.nested.get(identity, 0.0), counter)
        tree = max(0.0, self.totals.get('tree', 0.0) - sum(self.nested.values()))
        self.accumulated = max(self.accumulated, tree + sum(value for group, value in self.totals.items() if group != 'tree'))
        proof, _ = scan.owners[pid]
        if not proof.startswith('Reading('):
            return UnavailableCpuReading.UNAVAILABLE
        previous = self.baseline
        self.baseline = CpuCounterBaseline(scan.at, self.accumulated)
        if isinstance(previous, AwaitingCpuBaseline):
            return UnavailableCpuReading.UNAVAILABLE
        return CpuPercent(100 * (self.accumulated - previous.counter) * NANOSECONDS_PER_SECOND
                          / (scan.at - previous.at))


class NativeCpuOracle:
    """Apply the public accounting rules independently to supplied native inputs."""
    def __init__(self) -> None:
        self.histories: dict[str, NativeCpuHistory] = {}
        self.settled: dict[str, CpuReading] = {}
        self.reported: dict[str, CpuReading] = {}
        self.previous: ObservedCpuTime | CpuScanClock = CpuScanClock.AWAITING_FIRST_SCAN
        self.published: ObservedCpuTime | CpuPublicationClock = CpuPublicationClock.NEVER_PUBLISHED

    def observe(self, scan: CpuScan) -> dict[int, CpuReading]:
        poll, report, smoothing, _ = scan.cadence
        elapsed = poll if isinstance(self.previous, CpuScanClock) else scan.at - self.previous.at
        self.previous = ObservedCpuTime(scan.at)
        alpha = 1 - math.exp(-elapsed / smoothing)
        present = {identity for _, identity in scan.owners.values()}
        self.histories = {key: value for key, value in self.histories.items() if key in present}
        self.settled = {key: value for key, value in self.settled.items() if key in present}
        self.reported = {key: value for key, value in self.reported.items() if key in present}
        for pid, (_, identity) in scan.owners.items():
            history = self.histories.setdefault(identity, NativeCpuHistory())
            sample = history.sample(scan, pid)
            previous = self.settled.get(identity, UnavailableCpuReading.UNAVAILABLE)
            self.settled[identity] = (CpuPercent(previous.value + alpha * (sample.value - previous.value))
                                      if isinstance(sample, CpuPercent) and isinstance(previous, CpuPercent)
                                      else sample)
            if isinstance(sample, UnavailableCpuReading):
                self.reported[identity] = sample
            if pid in scan.results:
                accumulated, actual_sample, _, _ = scan.results[pid]
                assert abs(accumulated - history.accumulated) < 0.0000001, (scan, history)
                assert_cpu_value(sample, actual_sample, scan, 'native rate')
        if isinstance(self.published, CpuPublicationClock) or scan.at - self.published.at >= report:
            self.reported = self.settled.copy()
            self.published = ObservedCpuTime(scan.at)
        else:
            for identity, value in self.settled.items():
                if isinstance(self.reported.get(identity, UnavailableCpuReading.UNAVAILABLE), UnavailableCpuReading):
                    self.reported[identity] = value
        shown: dict[int, CpuReading] = {}
        for pid, (_, identity) in scan.owners.items():
            shown[pid] = self.reported[identity]
            if pid in scan.results:
                _, _, actual_settled, actual_shown = scan.results[pid]
                assert_cpu_value(self.settled[identity], actual_settled, scan, 'smoothed rate')
                assert_cpu_value(shown[pid], actual_shown, scan, 'published rate')
        return shown


def assert_cpu_value(expected: CpuReading, actual: CpuReading, scan: CpuScan, stage: str) -> None:
    # Arithmetic uses f64 here and f32 in the product. This bound is below table rounding.
    assert ((isinstance(expected, UnavailableCpuReading) and isinstance(actual, UnavailableCpuReading))
            or (isinstance(expected, CpuPercent) and isinstance(actual, CpuPercent)
                and abs(expected.value - actual.value) < 0.005)), \
        (stage, expected, actual, scan)


def assert_cpu_attribution(frames: list[tuple[int, int, str]], writer: StartedWriter,
                           unrelated: StartedWriter, ownership: FixtureCpuOwnership) -> None:
    scans = read_cpu_scans(root / CPU_OBSERVATION_FILE)
    oracle = NativeCpuOracle()
    expected: dict[int, dict[int, CpuReading]] = {}
    for scan in scans:
        ownership.check(scan)
        expected[scan.number] = oracle.observe(scan)
    by_number = {scan.number: scan for scan in scans}
    compiler = int((root / 'cpu-server/compiler-pid').read_text())
    requester = writer[0].pid
    other = unrelated[0].pid
    for number, _, rendered in frames:
        scan = by_number[number]
        compiler_owners = {pid for pid, groups in scan.counters.items()
                           for group, counters in groups.items() if group != 'tree'
                           and any(re.match(r'Known \{ pid: ' + str(compiler) + r',', identity) for identity in counters)}
        assert compiler_owners == {requester}, ('compiler CPU has the wrong invocation', compiler_owners, scan)
        for observed, charged in cpu_readings_in_frame(rendered, (writer, unrelated)):
            pid = requester if observed[1] == writer[1] else other
            value = expected[number][pid]
            assert isinstance(value, CpuPercent) and abs(charged - value.value) <= 0.501, \
                ('shown CPU differs from native scan after smoothing and hold', pid, number, charged, value, scan)


def assert_cpu_workload(writer: StartedWriter, unrelated: StartedWriter, rendered: str) -> str:
    writers = (writer, unrelated)
    compiler = int((root / 'cpu-server/compiler-pid').read_text())
    requester = writer[0].pid
    other = unrelated[0].pid
    ownership = FixtureCpuOwnership.observe(requester, other, compiler)
    started = time.monotonic()
    deadline = started + wait_seconds
    frames: list[tuple[int, int, str]] = []
    readings: list[tuple[float, int]] = []
    def observe_cpu() -> bool:
        nonlocal rendered
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False
        # Use completed frames before waiting for another publication.
        _ = terminal_snapshot()
        _ = terminal_frames.take_completed()
        scans = {scan.number: scan for scan in read_cpu_scans(root / CPU_OBSERVATION_FILE)}
        for number, published, frame in terminal_frames.take_cpu_completed():
            if not cpu_rows_are_ready(frame, writers):
                continue
            rendered = frame
            frames.append((number, published, frame))
            origin = scans[frames[0][0]].at
            requester_cpu = next(cpu for observed, cpu in cpu_readings_in_frame(frame, writers)
                                 if observed[1] == writer[1])
            readings.append(((scans[number].at - origin) / NANOSECONDS_PER_SECOND, requester_cpu))
        if cpu_observation_is_complete(readings):
            return True
        read_terminal(min(0.1, remaining))
        return False
    if not cpu_rows_are_ready(rendered, writers):
        rendered = wait_for_cpu_rows(writers)
    record_timestamp('CPU rows')
    wait_for(observe_cpu, 'CPU samples to cover smoothing and three reporting windows',
             lambda: f': need {observation_window:g}s of native scans and three sustained readings; '
                     + f'collected {readings!r}', pause=0, deadline=deadline)
    assert_cpu_attribution(frames, writer, unrelated, ownership)
    record_timestamp('CPU observation')
    return rendered


def read_pending() -> bool:
    # Append one read of reader output; False once the reader has closed its terminal.
    try:
        data = os.read(reader_terminal(), 65536)
    except OSError as error:
        if error.errno == errno.EIO:
            return False
        raise
    transcript.extend(data)
    return bool(data)

def read_terminal(duration: float) -> None:
    # Return after a completed frame. The duration bounds the wait for that event.

    deadline = time.monotonic() + duration
    # Start early enough to find a frame end split across the previous read and this one.
    frame_search = max(0, len(transcript) - len(frame_end) + 1)
    while (remaining := deadline - time.monotonic()) > 0:
        if transcript.find(frame_end, frame_search) >= 0:
            return
        if not select.select([reader_terminal()], [], [], remaining)[0]:
            return
        if not read_pending():
            return

def reader_exited_before(deadline: float, terminal_fd: int | None) -> bool:
    while True:
        finished, _status = os.waitpid(reader_pid(), os.WNOHANG)
        if finished:
            return True
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False
        if child_events.wait(remaining, terminal_fd) and not read_pending():
            terminal_fd = None

def close_reader_terminal() -> None:
    global terminal
    if terminal is not None:
        os.close(terminal)
        terminal = None

def end_reader(request: bytes | signal.Signals, exit_seconds: float = READER_EXIT_SECONDS,
               killed_exit_seconds: float = READER_KILLED_EXIT_SECONDS) -> None:
    terminal_fd = reader_terminal()
    if reader_exited_before(time.monotonic(), terminal_fd):
        close_reader_terminal()
        return
    if isinstance(request, bytes):
        try:
            _ = os.write(terminal_fd, request)
        except OSError as error:
            if error.errno != errno.EIO:
                raise
        request_name = repr(request)
    else:
        try:
            os.kill(reader_pid(), request)
        except ProcessLookupError:
            pass
        request_name = request.name
        if request == signal.SIGKILL:
            # Release unread PTY output before waiting for Darwin to finish exit.
            close_reader_terminal()
            with named_wait('reader to exit after SIGKILL'):
                _ = os.waitpid(reader_pid(), 0)
            return
    description = 'reader to exit after ' + request_name
    with named_wait(description):
        if reader_exited_before(time.monotonic() + exit_seconds, terminal_fd):
            close_reader_terminal()
            return
    for end_signal in (signal.SIGCONT, signal.SIGKILL):
        try:
            os.kill(reader_pid(), end_signal)
        except ProcessLookupError:
            pass
    close_reader_terminal()
    description = 'reader to exit after SIGKILL'
    with named_wait(description):
        if not reader_exited_before(time.monotonic() + killed_exit_seconds, None):
            raise AssertionError(description)

class UnstampedCpuFrame(Enum):
    UNSTAMPED = 'unstamped'


@dataclass(frozen=True)
class CpuFrameStamp:
    number: int
    at: int


class CompletedTerminalFrames:
    """Keep the mutable draw separate from the last completed screen."""

    # Match the valid prefix even when its terminator has not arrived.
    csi: ClassVar[re.Pattern[str]] = re.compile(r'\x1b\[[0-?]*[ -/]*([@-~]?)')
    printable: ClassVar[re.Pattern[str]] = re.compile(r'[^\x00-\x1f]+')
    osc: ClassVar[re.Pattern[str]] = re.compile(r'\x1b\][^\x07\x1b]*(\x07|\x1b\\)?')

    def __init__(self) -> None:
        self.decoder: codecs.IncrementalDecoder = codecs.getincrementaldecoder('utf-8')('replace')
        self.pending: str = ''
        self.offset: int = 0
        self.row: int = 0
        self.column: int = 0
        self.foreground: Foreground = None
        self.cells: list[list[str]] = []
        self.colors: list[list[Foreground]] = []
        self.rows: int = 0
        self.columns: int = 0
        self.published: Snapshot = ('', [])
        self.completed: list[str] = []
        self.cpu_publication: CpuFrameStamp | UnstampedCpuFrame = UnstampedCpuFrame.UNSTAMPED
        self.completed_cpu: list[tuple[int, int, str]] = []

    def take_completed(self) -> list[str]:
        completed = self.completed
        self.completed = []
        return completed

    def take_cpu_completed(self) -> list[tuple[int, int, str]]:
        completed = self.completed_cpu
        self.completed_cpu = []
        return completed

    def resize(self, rows: int, columns: int) -> None:
        if (rows, columns) == (self.rows, self.columns):
            return
        self.cells = [(line[:columns] + [' '] * max(0, columns - len(line)))
                      for line in self.cells[:rows]]
        self.colors = [(line[:columns] + [None] * max(0, columns - len(line)))
                       for line in self.colors[:rows]]
        self.cells.extend([[' '] * columns for _ in range(rows - len(self.cells))])
        self.colors.extend([[None] * columns for _ in range(rows - len(self.colors))])
        self.rows, self.columns = rows, columns

    def feed(self, data: bytearray) -> None:
        self.pending += self.decoder.decode(data)
        index = 0
        while index < len(self.pending):
            character = self.pending[index]
            if character == '\x1b':
                if index + 1 == len(self.pending):
                    break
                introducer = self.pending[index + 1]
                if introducer == '[':
                    match = required(self.csi.match(self.pending, index), 'CSI pattern rejects its introducer')
                    if not match[1] and match.end() == len(self.pending):
                        break
                    if match[1]:
                        token = match[0]
                        self.command(token[-1], token[2:-1])
                    # An invalid prefix ends before the byte that cancels it.
                    index = match.end()
                    continue
                if introducer == ']':
                    match = required(self.osc.match(self.pending, index), 'OSC pattern rejects its introducer')
                    # A trailing ESC may be the first byte of the OSC terminator.
                    if not match[1] and self.pending[match.end():] in ('', '\x1b'):
                        break
                    stamp = re.fullmatch(r'\x1b\]777;cargo-tile-cpu;(\d+);([0-9.]+)\x07', match[0])
                    if stamp:
                        self.cpu_publication = CpuFrameStamp(int(stamp[1]), int(stamp[2]))
                    index = match.end()
                    continue
                index += 1 if introducer == '\x1b' else 2
                continue
            if character == '\r':
                self.column = 0
            elif character == '\n':
                self.row += 1
            elif character >= ' ':
                match = required(self.printable.match(self.pending, index), 'printable run is absent')
                text = match[0]
                if 0 <= self.row < self.rows:
                    beginning = max(0, self.column)
                    end = min(self.columns, self.column + len(text))
                    if beginning < end:
                        self.cells[self.row][beginning:end] = text[beginning - self.column:end - self.column]
                        self.colors[self.row][beginning:end] = [self.foreground] * (end - beginning)
                self.column += len(text)
                index = match.end()
                continue
            index += 1
        self.pending = self.pending[index:]

    def command(self, command: str, parameters: str) -> None:
        if command == 'l' and parameters == '?25':
            self.published = ('\n'.join(''.join(line).rstrip() for line in self.cells),
                              [line.copy() for line in self.colors])
            self.completed.append(self.published[0])
            if isinstance(self.cpu_publication, CpuFrameStamp):
                number, at = self.cpu_publication.number, self.cpu_publication.at
                self.completed_cpu.append((number, at, self.published[0]))
                self.cpu_publication = UnstampedCpuFrame.UNSTAMPED
        elif command in 'Hf':
            position = parameters.split(';')
            self.row = int(position[0] or 1) - 1
            self.column = int(position[1] or 1) - 1 if len(position) > 1 else 0
        # Entering the alternate screen hides the test harness's own lines.
        elif (command == 'J' and parameters in ('2', '3')) or (command == 'h' and parameters == '?1049'):
            self.cells = [[' '] * self.columns for _ in range(self.rows)]
            self.colors = [[None] * self.columns for _ in range(self.rows)]
        elif command == 'K' and 0 <= self.row < self.rows:
            beginning = max(0, min(self.column, self.columns))
            self.cells[self.row][beginning:] = [' '] * (self.columns - beginning)
            self.colors[self.row][beginning:] = [None] * (self.columns - beginning)
        elif command == 'C':
            self.column += int(parameters or 1)
        elif command == 'G':
            self.column = int(parameters or 1) - 1
        elif command == 'm':
            attributes = [int(value or 0) for value in parameters.split(';')]
            index = 0
            while index < len(attributes):
                attribute = attributes[index]
                if attribute in (0, 39):
                    self.foreground = None
                elif 30 <= attribute <= 37 or 90 <= attribute <= 97:
                    self.foreground = (attribute,)
                elif attribute in (38, 48) and index + 1 < len(attributes):
                    count = 3 if attributes[index + 1] == 2 else 1
                    if attribute == 38:
                        self.foreground = tuple(attributes[index + 1:index + 2 + count])
                    index += 1 + count
                index += 1

terminal_frames = CompletedTerminalFrames()

def terminal_snapshot() -> Snapshot:
    terminal_frames.resize(terminal_rows, terminal_columns)
    terminal_frames.feed(transcript[terminal_frames.offset:])
    terminal_frames.offset = len(transcript)
    return terminal_frames.published

def screen() -> str:
    return terminal_snapshot()[0]

def measurement_cell(header: str, row: str, column: str, rendered: str) -> str:
    titles = list(re.finditer(r'\b(?:pid|parent|start|dur|cpu|mem|state|command|compiler|runs)\b', header))
    title = next((title for title in titles if title.group() == column), None)
    if title is None:
        assert column in ('compiler', 'runs'), 'missing ' + column + ' title\n' + rendered
        return ''
    def cell_start(title: re.Match[str]) -> int:
        if title.group() != 'state':
            return title.start()
        start = title.end()
        while start > 0 and not row[start - 1].isspace():
            start -= 1
        return title.start() if start == title.end() else start
    start = cell_start(title)
    end = next((cell_start(next_title) for next_title in titles if next_title.start() > title.start()),
               row.rfind('│') if '│' in row else len(row))
    if column == 'state':
        end = title.end()
    return row[start:end].strip()

def blocked_invocation_in_rendered(marker: str, rendered: str) -> bool:
    # Process discovery can publish the row before captured output supplies its state.
    return any(marker in line and 'blocked' in line for line in rendered.splitlines())

def carrier_source_in_rendered(writer: RegistrationCarrier, source: str, rendered: str) -> bool:
    lines = rendered.splitlines()
    matching = [index for index, line in enumerate(lines) if writer[1].name in line]
    if len(matching) != 1:
        return False
    child_line = matching[0]
    if not any('parent' in line and 'command' in line for line in lines[:child_line]):
        return False
    header = next(line for line in reversed(lines[:child_line])
                  if 'parent' in line and 'command' in line)
    readings = [measurement_cell(header, lines[child_line], column, rendered)
                for column in ('cpu', 'mem', 'compiler', 'runs')]
    if source == 'registration':
        return all(not reading for reading in readings)
    return any(readings)

def carrier_source_is_rendered(writer: RegistrationCarrier, source: str) -> bool:
    read_terminal(0.1)
    return carrier_source_in_rendered(writer, source, screen())

def assert_child_family(parent: StartedWriter, child: RegistrationCarrier,
                        rendered: str) -> tuple[tuple[int, ...], tuple[str, ...], tuple[str, ...]]:
    # No PTY read separates the ready screen from its matching color snapshot.
    colors = terminal_snapshot()[1]
    lines = rendered.splitlines()
    child_matches = [line for line in lines if child[1].name in line]
    assert len(child_matches) == 1, 'source change duplicates an invocation\n' + rendered
    child_row = child_matches[0]
    child_line = lines.index(child_row)
    child_header_line = next(index for index in reversed(range(child_line))
                             if 'parent' in lines[index] and 'command' in lines[index])
    command_lines = lines[child_header_line + 1:]
    rows: dict[int, str] = {}
    for writer in (parent, child):
        matching = [line for line in command_lines if writer[1].name in line]
        assert len(matching) == 1, 'source change duplicates an invocation\n' + rendered
        rows[writer[0].pid] = matching[0]
    parent_row, child_row = rows[parent[0].pid], rows[child[0].pid]
    parent_pid = str(parent[0].pid)
    assert re.match(r'^\s*│\s*' + parent_pid + r'\s', parent_row), rendered
    assert re.match(r'^\s*│\s*' + str(child[0].pid) + r'\s+' + parent_pid + r'\s',
                    child_row), rendered
    # The readable lead counts its only assembled child, whichever source supplies it.
    assert re.search(r'\s1\s*│\s*$', parent_row), 'parent loses its managed child\n' + rendered
    parent_line = lines.index(parent_row)
    parent_column = parent_row.index(parent_pid)
    child_column = child_row.index(str(child[0].pid))
    reference_column = child_row.index(parent_pid, child_column + len(str(child[0].pid)))
    family = colors[parent_line][parent_column]
    assert family is not None, 'terminal parser does not observe the family color'
    assert family == colors[child_line][reference_column], 'child loses its parent family color'
    assert family != colors[child_line][child_column], 'parent has plain pid color instead of a family'
    child_header = lines[child_header_line]
    starts = tuple(row[child_header.index('start'):child_header.index('dur')].strip()
                   for row in (parent_row, child_row))
    assert all(starts), 'start cells are absent\n' + rendered
    # The lead directory is the border title immediately above the table labels.
    heading_lines = lines[child_header_line - 1:]
    headings = tuple(line.strip() for line in heading_lines
                     if work.name in line or Path(os.fsdecode(child[3][5])).name in line)
    assert len(headings) == 2, 'source change loses a directory heading\n' + rendered
    return family, starts, headings

def assert_child_source_switch(carrier: RegistrationCarrier) -> None:
    initial = assert_child_family(first, carrier, screen())
    record_timestamp('carrier process')
    for source, trigger in (('registration', 'retire'), ('process', 'activate')):
        trigger_writer(carrier[1], trigger)
        wait_for(lambda: carrier_source_is_rendered(carrier, source),
                 'reader does not observe child source ' + source, pause=0)
        observed = assert_child_family(first, carrier, screen())
        record_timestamp('carrier ' + source)
        assert observed == initial, \
            ('child source change alters family color, start, or headings: '
             + repr(initial) + ' became ' + repr(observed) + '\n' + screen())


def settings_screen() -> str:
    _ = os.write(reader_terminal(), b's')
    def settings_are_visible() -> bool:
        read_terminal(0.1)
        rendered = screen()
        return 'Capture:' in rendered and 'auto install' in rendered and 'Commands:' in rendered
    wait_for(settings_are_visible, 'settings do not open', pause=0)
    rendered = screen()
    _ = os.write(reader_terminal(), b'\x1b')
    def settings_are_closed() -> bool:
        read_terminal(0.1)
        return 'Capture:' not in screen()
    wait_for(settings_are_closed, 'settings do not close', pause=0)
    return rendered

def capture_settings_rows(rendered: str, account: str) -> list[str]:
    lines = rendered.splitlines()
    heading = next((index for index, line in enumerate(lines) if 'Capture:' in line), None)
    assert heading is not None, 'Capture heading is absent\n' + rendered
    capture_line = lines[heading]
    heading_column = capture_line.index('Capture:')
    left = capture_line.rfind('│', 0, heading_column)
    right = capture_line.find('│', heading_column)
    assert left >= 0 and right > left, 'Capture popup borders are absent\n' + rendered
    interior = [line[left + 1:right] for line in lines[heading:]]
    end = next((index for index, line in enumerate(interior) if 'Commands:' in line), None)
    assert end is not None, 'Commands heading is absent from popup\n' + rendered
    rows = interior[:end]
    assert any(account in line and 'yours · 1 capture ·' in line for line in rows), \
        'Capture section loses the account row\n' + rendered
    return rows

def assert_settings_scroll() -> None:
    global terminal_rows, terminal_columns
    terminal_rows = 10
    transcript_start = len(transcript)
    input_attributes = termios.tcgetattr(reader_terminal())
    try:
        if scenario == 'settings-scroll-burst':
            # Queue both events while the already-rendering reader is descheduled.
            os.kill(reader_pid(), signal.SIGSTOP)
            deadline = time.monotonic() + READER_STOP_SECONDS
            description = 'reader to stop after SIGSTOP'
            with named_wait(description):
                while time.monotonic() < deadline:
                    stopped, status = os.waitpid(reader_pid(), os.WNOHANG | os.WUNTRACED)
                    if stopped:
                        assert stopped == reader and os.WIFSTOPPED(status), (stopped, status)
                        break
                    _ = child_events.wait(max(0.0, deadline - time.monotonic()))
                else:
                    raise AssertionError('reader did not stop after SIGSTOP')
        _ = fcntl.ioctl(reader_terminal(), termios.TIOCSWINSZ,
                        struct.pack('HHHH', terminal_rows, terminal_columns, 0, 0))
        written = os.write(reader_terminal(), b's')
    finally:
        if scenario == 'settings-scroll-burst':
            try:
                os.kill(reader_pid(), signal.SIGCONT)
            except ProcessLookupError:
                pass
    def popup_diagnostics() -> str:
        received = bytes(transcript[transcript_start:])
        # Inspect queued input only after timeout; successful runs never read it.
        try:
            slave = os.open((root / 'reader-terminal').read_text(),
                            os.O_RDONLY | os.O_NONBLOCK | os.O_NOCTTY)
            try:
                pending = struct.unpack('I', fcntl.ioctl(slave, termios.FIONREAD,
                                                       struct.pack('I', 0)))[0]
                unread = os.read(slave, pending) if pending else b''
            finally:
                os.close(slave)
        except OSError as error:
            unread = repr(error)
        # termios types tcgetattr as list[Any]; index 3 holds the local mode flags.
        return ('\nsettings input: ' + repr({
            'written': written,
            'canonical': bool(cast(int, input_attributes[3]) & termios.ICANON),
            'echo': bool(cast(int, input_attributes[3]) & termios.ECHO),
            'unread_input': unread,
            'received_bytes': len(received),
            'settings_in_raw_output': b'Settings' in received,
            'completed_frames': received.count(frame_end),
            'raw_tail': received[-2048:],
        }) + '\n' + screen())
    def settings_are_visible() -> bool:
        read_terminal(0.1)
        rendered = screen()
        return 'Settings' in rendered and any('▶' in line and 'mode' in line
                                             for line in rendered.splitlines())
    wait_for(settings_are_visible, 'small settings popup does not open', popup_diagnostics,
             pause=0)

def invocation_table_headers(lines: list[str]) -> list[int]:
    return [index for index, line in enumerate(lines)
            if re.search(r'\bpid\b', line) and re.search(r'\bcommand\b', line)]


def native_invocation_is_ready(marker: str, cargo_pid: str, rendered: str) -> bool:
    # The summary is the first table. The next table starts the command cells;
    # a parent column is absent when its values are empty.
    return len(invocation_table_headers(rendered.splitlines())) >= 2 and any(
        re.match(r'^\s*│\s*' + cargo_pid + r'\s', line) and marker in line
        for line in invocation_cell_lines(rendered))


def invocation_cell_lines(rendered: str) -> list[str]:
    lines = rendered.splitlines()
    headers = invocation_table_headers(lines)
    assert len(headers) >= 2, 'reader has no command cell\n' + rendered
    return lines[headers[1] + 1:]


def assert_excluded_command(enclosing: StartedWriter, nested_directory: Path,
                            rendered: str) -> str:
    markers = ['probe-nested-' + root.name + '-' + command for command in ('check', 'test')]
    for marker, command in zip(markers, ('check', 'test')):
        assert nested_directory.name in rendered, rendered
        rows = [line for line in invocation_cell_lines(rendered) if marker in line]
        assert len(rows) == 1, 'nested invocation does not retain one row\n' + rendered
        assert 'blocked' in rows[0] and 'cargo ' + command + ' ' + marker in rows[0], rendered
        nested_pid = (enclosing[1] / command / 'cargo-pid').read_text()
        assert re.match(r'^\s*│\s*' + nested_pid + r'\s', rows[0]), rendered
    assert not any(enclosing[1].name in line for line in rendered.splitlines()), \
        'excluded command becomes a row\n' + rendered
    assert enclosing[0].poll() is None, 'excluded writer ends before cleanup assertions'
    # Observe another captured write after the reader has pruned the ended
    # sibling; a mere retained empty filename would not prove live capture.
    assert all(not path.exists() for path in removed), 'reader has not swept the sibling'
    trigger_writer(enclosing[1], 'pulse')
    wait_for_files(lambda: enclosing[4].exists()
             and b'writer remains captured after reader scan' in enclosing[4].read_bytes(),
             'excluded live command loses its capture after the sweep')
    return rendered

def assert_blocked_invocation_readiness() -> None:
    marker = 'probe-first'
    discovered = 'summary\n│ 1890 -- cargo build ' + marker
    unrelated_blocked = discovered + '\n│ 1891 blocked cargo check probe-unrelated'
    ready = 'summary\n│ 1890 blocked cargo build ' + marker
    assert not blocked_invocation_in_rendered(marker, discovered), 'row discovery ends state wait'
    assert not blocked_invocation_in_rendered(marker, unrelated_blocked), \
        'another invocation supplies the blocked state'
    frames = iter((discovered, unrelated_blocked, ready))
    observed: list[str] = []
    def row_is_blocked() -> bool:
        rendered = next(frames)
        observed.append(rendered)
        return blocked_invocation_in_rendered(marker, rendered)
    wait_for(row_is_blocked, 'self-check invocation to render its blocked state', pause=0)
    assert observed == [discovered, unrelated_blocked, ready], observed
    # Excluded commands require both nested rows to reach their asserted state.
    markers = ('probe-nested-check', 'probe-nested-test')
    nested = 'summary\n│ 1890 blocked cargo check probe-nested-check\n│ 1891 -- cargo test probe-nested-test'
    assert not all(blocked_invocation_in_rendered(name, nested) for name in markers), nested
    nested = nested.replace('1891 --', '1891 blocked')
    assert all(blocked_invocation_in_rendered(name, nested) for name in markers), nested
    # A command cell can omit the parent column when its values are empty.
    summary = 'summary\n│ pid start dur state command\n│ 1890 blocked cargo check ' + marker
    celled = summary + '\n┌ 1 ─────────────┐\n│ pid start dur cpu mem state command\n│ 1891 0% 0.0G blocked cargo check ' + marker
    assert not native_invocation_is_ready(marker, '1891', summary), summary
    assert native_invocation_is_ready(marker, '1891', celled), celled
    assert not native_invocation_is_ready(marker, '1890', celled), celled


def assert_completed_terminal_frames() -> None:
    global terminal_rows, terminal_columns
    def split_frame(frame: bytes) -> Snapshot:
        previous = terminal_snapshot()
        for byte in frame[:-1]:
            transcript.append(byte)
            assert terminal_snapshot() == previous, 'snapshot exposes an unfinished redraw'
        transcript.append(frame[-1])
        return terminal_snapshot()

    first = ('\x1b[2J\x1b[H│ pid parent command\r\n'
             '│ earlier row\r\n│ cargo check probe-nested\r\n'
             '│ cargo test probe-child\r\n└────').encode() + frame_end
    _ = split_frame(first)
    redraw = ('\x1b[2;1H\x1b[32m│ cargo check probe-nested\x1b[0m'
              '\x1b[3;1H│ cargo test probe-child\x1b[K'
              '\x1b[4;1H└────\x1b[K\x1b[5;1H\x1b[K').encode() + frame_end
    for _ in range(3):
        rendered, colors = split_frame(redraw)
        assert rendered.count('probe-nested') == rendered.count('probe-child') == 1, rendered
        assert colors[1][0] == (32,), 'completed redraw loses foreground colors'
        assert colors[2][0] is None, 'foreground reset does not survive frame completion'

    previous = terminal_snapshot()
    transcript.extend(b'\x1b[2J\x1b[')
    assert terminal_snapshot() == previous, 'unfinished clear discards the completed screen'
    terminal_rows, terminal_columns = 12, 80
    assert terminal_snapshot() == previous, 'resize publishes an incomplete frame'
    redraw = ('H\x1b[38;2;12;34;56m│ resized-é\x1b[39m'
              '\x1b[2;1H\x1b[38;5;123mindexed\x1b[48;2;4;5;6m background'
              '\x1b[0m reset').encode() + frame_end
    rendered, colors = split_frame(redraw)
    assert 'resized-é' in rendered and 'probe-nested' not in rendered, rendered
    assert len(colors) == terminal_rows and len(colors[0]) == terminal_columns
    assert colors[0][0] == (2, 12, 34, 56), 'RGB foreground does not survive the resize'
    assert colors[1][0] == colors[1][8] == (5, 123), 'background SGR changes foreground'
    assert colors[1][18] is None, 'SGR reset retains a foreground'
    for _ in range(3):
        rendered, colors = split_frame(b'\x1b[3;1Hcargo check probe-nested' + frame_end)
        assert rendered.count('probe-nested') == 1 and 'resized-é' in rendered
        assert colors[0][0] == (2, 12, 34, 56), 'redraw loses unchanged cell colors'
    terminal_rows, terminal_columns = 6, 40
    rendered, colors = split_frame(b'\x1b[4;1Hcargo check probe-nested' + frame_end)
    assert len(colors) == 6 and len(colors[0]) == 40, 'shrinking keeps stale geometry'
    assert rendered.count('probe-nested') == 2, 'snapshot removes a real duplicate'
    offset = terminal_frames.offset
    assert terminal_snapshot() == (rendered, colors) and terminal_frames.offset == offset

    for index, abandoned in enumerate((b'\x1b[', b'\x1b[?25', b'\x1b]unfinished title', b'\x1b')):
        marker = f'recovered {index}'
        redraw = b'\x1b[2J\x1b[H' + marker.encode() + frame_end
        rendered, colors = split_frame(abandoned + redraw)
        assert rendered.rstrip() == marker, ('abandoned escape stalls redraw', abandoned, rendered)
        # Cancellation must also work when both escapes arrive in the same read.
        transcript.extend(abandoned + b'\x1b[2J\x1b[Hwhole read ' + marker.encode() + frame_end)
        assert terminal_snapshot()[0].rstrip() == 'whole read ' + marker

    for terminator in (b'\x07', b'\x1b\\'):
        rendered, colors = split_frame(b'\x1b[2J\x1b[H\x1b]hidden title' + terminator
                                       + b'visible text' + frame_end)
        assert rendered.rstrip() == 'visible text', 'split OSC leaks its contents into the frame'

    rendered, colors = split_frame(b'\x1b[2J\x1b[Hdiscard\x1b[\rkept\x1b[K' + frame_end)
    assert rendered.rstrip() == 'kept', 'invalid CSI consumes its cancelling carriage return'
    rendered, colors = split_frame('\x1b[2J\x1b[H\x1b[é visible'.encode() + frame_end)
    assert rendered.rstrip() == 'é visible', 'invalid CSI consumes its cancelling UTF-8 character'

def assert_reader_end_bounds_output_writer() -> None:
    global reader, terminal
    reader, terminal = fork_owned_terminal()
    if reader == 0:
        _ = signal.setitimer(signal.ITIMER_REAL, 0)
        _ = signal.signal(signal.SIGTERM, signal.SIG_IGN)
        _ = os.write(1, b'reader ready\n')
        while True:
            _ = os.write(1, b'pending reader output\n')
    def reader_is_ready() -> bool:
        read_terminal(0.01)
        return b'reader ready' in transcript
    wait_for(reader_is_ready, 'reader end stand-in to become ready', pause=0,
             deadline=time.monotonic() + 0.2)
    end_reader(signal.SIGTERM, exit_seconds=0.02, killed_exit_seconds=0.2)

def assert_killed_scenario_ends_writer_group() -> None:
    victim_arguments = list(sys.argv)
    victim_arguments[4] = '--writer-kill-victim'
    victim: subprocess.Popen[bytes] = subprocess.Popen([sys.executable, '-S', *victim_arguments],
                              stdout=subprocess.PIPE, bufsize=0)
    scenario_pid = victim.pid
    writer_pid = None
    scenario_reaped = False
    group_ended = False
    try:
        readiness: IO[bytes] = required(victim.stdout, 'scenario has no readiness pipe')
        with readiness as ready:
            with named_wait('scenario to start a writer'):
                writer_pid = int(ready.readline())
            with named_wait('writer to reach its wait'):
                assert ready.readline() == b'ready\n', 'writer readiness is missing'

        def live_writer_group() -> list[int]:
            return [pid for pid, _group in live_group_members({writer_pid})]

        before = live_writer_group()
        assert writer_pid in before, 'writer exits before the scenario is killed'
        assert len(before) > 1, 'the writer has no child to protect'
        os.kill(scenario_pid, signal.SIGKILL)
        _, status = os.waitpid(scenario_pid, 0)
        victim.returncode = os.waitstatus_to_exitcode(status)
        scenario_reaped = True
        assert os.WIFSIGNALED(status) and os.WTERMSIG(status) == signal.SIGKILL
        with named_wait('writer group to exit after scenario SIGKILL'):
            while live_writer_group():
                time.sleep(0.005)
        group_ended = True
    finally:
        if not scenario_reaped:
            os.kill(scenario_pid, signal.SIGKILL)
            _ = victim.wait()
        if writer_pid is not None and not group_ended:
            try:
                os.killpg(writer_pid, signal.SIGKILL)
            except ProcessLookupError:
                pass

def assert_concurrent_deadline_names_pending_wait() -> None:
    # The deadline is armed below, once only the second wait is pending.
    cancel_scenario_deadline()
    first_started = threading.Event()
    second_started = threading.Event()
    release_second = threading.Event()
    def finish_first_wait() -> None:
        with named_wait('finished concurrent predicate'):
            first_started.set()
            assert second_started.wait(0.2), 'second concurrent wait does not start'
    def hold_second_wait() -> None:
        assert first_started.wait(0.2), 'first concurrent wait does not start'
        with named_wait('concurrent pending predicate'):
            second_started.set()
            _ = release_second.wait()
    from concurrent.futures import ThreadPoolExecutor
    executor = ThreadPoolExecutor(max_workers=2)
    try:
        first = executor.submit(finish_first_wait)
        second = executor.submit(hold_second_wait)
        first.result(timeout=0.2)
        arm_scenario_deadline()
        second.result()
    finally:
        release_second.set()
        executor.shutdown()

def ownership_victim() -> None:
    """Start small writer and server groups before the selected exit."""
    # The server starts first, so both groups start at the same time.
    server = start_owned_group([sys.executable, '-S', '-c',
                                'import signal; print("ready", flush=True); signal.pause()'],
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL)
    writer = ScenarioOwnedWriter(
        [sys.executable, '-S', '-c',
         'import os, signal; os.fork(); print(os.getpid(), flush=True); signal.pause()'],
        root, dict(os.environ), root / 'writer-output')
    assert required(server.stdout, 'server has no readiness pipe').readline() == b'ready\n'
    wait_for_files(lambda: (root / 'writer-output').read_bytes(), 'writer to start')
    print(json.dumps(dict(scenario=os.getpid(), writer=writer.pid,
                          guardian=writer.guardian.pid, server=server.pid, root=str(root))), flush=True)
    # The caller checks that both groups exist before it releases this barrier.
    _ = sys.stdin.buffer.read(1)
    exit_path = os.environ['SCENARIO_EXIT_PATH']
    if exit_path == 'failure':
        writer.guardian.kill()
        _ = writer.guardian.wait()
        raise AssertionError('requested scenario assertion')
    if exit_path == 'timeout':
        _ = signal.signal(signal.SIGALRM, scenario_deadline_reached)
        _ = signal.setitimer(signal.ITIMER_REAL, 0.001)
        signal.pause()
    if exit_path == 'sigkill':
        os.kill(os.getpid(), signal.SIGKILL)

def assert_scenario_releases_resources(exit_path: str) -> None:
    """Check group termination and folder removal after the real launch boundary."""
    killed_processes = ('scenario', 'caller') if exit_path == 'sigkill' else ('scenario',)
    def check_exit(killed_process: str) -> None:
        mode = '--ownership-caller' if killed_process == 'caller' else '--scenario-owner'
        arguments = [sys.executable, '-S', sys.argv[0], mode,
                     binary, '--ownership-victim', '0', '0']
        release_read, release_write = os.pipe()
        victim_environment = dict(os.environ, SCENARIO_EXIT_PATH=exit_path,
                                  SCENARIO_RELEASE_DESCRIPTOR=str(release_read),
                                  CARGO_TILE_SCENARIO_SHIM=Path(source).read_text())
        victim: subprocess.Popen[bytes] = subprocess.Popen(arguments, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE, env=victim_environment,
                                  pass_fds=(release_read,))
        os.close(release_read)
        groups: tuple[int, ...] = ()
        lifetime = required(victim.stdin, 'owner has no lifetime pipe')
        victim.stdin = None
        try:
            ready: IO[bytes] = required(victim.stdout, 'scenario has no readiness pipe')
            identities: OwnershipIdentities = json.loads(ready.readline())  # pyright: ignore[reportAny]
            directory = identities['root']
            groups = (identities['writer'], identities['server'])
            for group in groups:
                os.killpg(group, 0)
            if killed_process == 'caller':
                victim.kill()
            else:
                _ = os.write(release_write, b'R')
            _, error = victim.communicate(timeout=OWNERSHIP_EXIT_SECONDS)
            expected = {'pass': 0, 'failure': 1, 'timeout': 1, 'sigkill': -signal.SIGKILL}[exit_path]
            assert victim.returncode == expected, (exit_path, victim.returncode, error)
            alive = [pid for pid, _group in live_group_members(set(groups))]
            assert not alive and not Path(directory).exists(), (
                exit_path, 'live group members', alive, 'folder remains', Path(directory).exists())
        finally:
            earlier_error = sys.exception()
            try:
                lifetime.close()
                os.close(release_write)
                if killed_process == 'caller' and victim.poll() is None:
                    victim.kill()
                # Wait for the owner to close its output pipes after cleanup.
                _ = victim.communicate(timeout=OWNERSHIP_CLEANUP_SECONDS)
            except subprocess.TimeoutExpired as cleanup_timeout:
                required(victim.stdout, 'scenario has no readiness pipe').close()
                required(victim.stderr, 'scenario has no error pipe').close()
                cause = f'{exit_path} ({killed_process}): the owner did not finish cleanup'
                if killed_process == 'scenario':
                    cause += f' (owner PID {victim.pid})'
                if earlier_error is None:
                    raise TimeoutError(cause) from cleanup_timeout
                earlier_error.add_note(cause)
            finally:
                for group in groups:
                    try:
                        os.killpg(group, signal.SIGKILL)
                    except ProcessLookupError:
                        pass

    if len(killed_processes) == 1:
        check_exit(killed_processes[0])
    else:
        # Each exit owns separate groups and a separate folder.
        with ThreadPoolExecutor(max_workers=len(killed_processes)) as executor:
            results = [executor.submit(check_exit, killed_process)
                       for killed_process in killed_processes]
            for result in results:
                result.result()

arm_scenario_deadline()

if scenario == '--ownership-victim':
    # The owner must keep its own lifetime input separate from the scenario barrier.
    sys.stdin = os.fdopen(int(os.environ['SCENARIO_RELEASE_DESCRIPTOR']), 'r')
    ownership_victim()
    cancel_scenario_deadline()
    sys.exit(0)

if scenario.startswith('--ownership-'):
    assert_scenario_releases_resources(scenario.removeprefix('--ownership-').removesuffix('-self-check'))
    cancel_scenario_deadline()
    sys.exit(0)

if scenario == '--writer-kill-victim':
    prepare_fixture()
    killed_launch = launch_writer('probe-killed-scenario', home)
    print(killed_launch.child.pid, flush=True)
    _ = finish_writer_start(killed_launch)
    print('ready', flush=True)
    signal.pause()

if scenario == '--writer-descriptors-self-check':
    prepare_fixture()
    # The caller occupies the entire mirror range before the writer starts.
    shim = bin_directory / 'cargo'
    occupied = 'exec ' + ' '.join(f'{fd}</dev/null' for fd in range(3, 10))
    _ = shim.write_text(occupied + '\n' + shim.read_text())
    # Cargo starts after publication. Inspect the registration while the shim owns it.
    _ = (work / 'build').write_text('''printf '%s' "${CARGOTILE_CAPTURE_FALLBACK-}" > "$OBSERVED/fallback"
for record in "$RECORDS"/"${CARGOTILE_NESTED-}".*; do
    if [ -f "$record" ]; then printf '%s' "$CARGOTILE_NESTED" > "$OBSERVED/publisher"; fi
done
''')
    launch = launch_writer('probe-descriptors', home, additional_environment=(('RECORDS', str(pids)),))
    try:
        assert launch.child.wait(timeout=wait_seconds) == 0
        publisher = launch.observations / 'publisher'
        assert publisher.exists(), 'shim does not publish: ' + (launch.observations / 'fallback').read_text()
        assert publisher.read_text() == str(launch.child.pid)
    finally:
        writer_notifications[launch.observations].close()
    cancel_scenario_deadline()
    sys.exit(0)

if scenario == '--writer-kill-self-check':
    assert_killed_scenario_ends_writer_group()
    cancel_scenario_deadline()
    sys.exit(0)

if scenario == '--blocked-invocation-self-check':
    assert_blocked_invocation_readiness()
    record_timestamp('assertions')
    record_timestamp('cleanup')
    cancel_scenario_deadline()
    sys.exit(0)

if scenario == '--cpu-duplicate-self-check':
    assert_duplicate_cpu_counter()
    sys.exit(0)
if scenario == '--cpu-kernel-self-check':
    assert_independent_compiler_counter()
    sys.exit(0)
if scenario == '--cpu-boundary-self-check':
    assert_exact_cpu_deadlines()
    sys.exit(0)
if scenario == '--cpu-changing-load-self-check':
    assert_changing_cpu_load()
    sys.exit(0)
if scenario == '--cpu-retention-self-check':
    assert_cpu_retention()
    sys.exit(0)

if scenario == '--cpu-delayed-drain-self-check':
    assert_delayed_cpu_drain()
    sys.exit(0)
if scenario == '--cpu-observation-self-check':
    assert_cpu_observation_waits_for_reporting_windows()
    record_timestamp('assertions')
    record_timestamp('cleanup')
    cancel_scenario_deadline()
    sys.exit(0)

if scenario == '--terminal-frame-self-check':
    assert_completed_terminal_frames()
    record_timestamp('assertions')
    record_timestamp('cleanup')
    cancel_scenario_deadline()
    sys.exit(0)

if scenario == '--reader-end-self-check':
    assert_reader_end_bounds_output_writer()
    record_timestamp('assertions')
    record_timestamp('cleanup')
    cancel_scenario_deadline()
    sys.exit(0)

if scenario == '--concurrent-deadline-self-check':
    try:
        assert_concurrent_deadline_names_pending_wait()
    finally:
        record_timestamp('cleanup')

if scenario == '--scenario-deadline-self-check':
    try:
        wait_for(lambda: False, 'deadline self-check predicate')
    finally:
        record_timestamp('cleanup')

try:
    prepare_fixture()
    if scenario == 'cpu-cache-server':
        prepare_cpu_workload()
    arguments: tuple[str, ...] = ()
    first_arguments = ('--target-dir', str(work / 'target')) if scenario == 'cpu-cache-server' else ()
    first_name = 'probe-first'
    first_command = 'build'
    nested_directory: Path | None = None
    json_format = ('--message-format=json',)
    if scenario == 'quiet-json-long':
        quiet = '--quiet'
        arguments = (quiet, *json_format, quiet, '--', '--quiet', '-q')
        first_name = 'probe-json'
        first_command = 'check'
        first_arguments = arguments
    elif scenario == 'excluded':
        first_name = 'probe-enclosing'
        first_command = 'clippy'
        nested_directory = home / ('nested-directory-' + root.name)
    retained: list[Path] = []
    removed: list[Path] = []
    # Scenario setup assigns these; the same scenario reads them again after the reader scans.
    unrelated: StartedWriter | None = None
    carrier: RegistrationCarrier | None = None
    reader_environment = dict(environment, LC_ALL='C', LANG='POSIX', TZ='UTC-11')
    # A host portal can block the appearance read before the reader opens the startup FIFO.
    reader_environment['DBUS_SESSION_BUS_ADDRESS'] = 'unix:path=' + str(root / 'session-bus')
    if scenario == 'locale':
        link_named_shell(bin_directory / 'sccache')
    if scenario in ('cpu-cache-server', 'locale'):
        reader_environment['PATH'] = str(bin_directory) + os.pathsep + os.environ.get('PATH', os.defpath)
    # Family assertions observe ANSI foregrounds even when the outer test runner is uncolored.
    _ = reader_environment.pop('NO_COLOR', None)
    os.mkfifo(root / 'reader-start')
    start_reader_process(reader_environment)
    if scenario == 'cpu-cache-server':
        idle = root / 'idle-workload.sh'
        _ = idle.write_text('''printf '%s' "$$" > "$OBSERVED/client-pid"
IFS= read -r notification < "$OBSERVED/notification"
''')
        unrelated_directory = home / ('unrelated-cpu-' + root.name)
        unrelated_directory.mkdir()
        _ = shutil.copyfile(work / 'build', unrelated_directory / 'build')
        other_target = unrelated_directory / 'target'
        # Both guardians can start while the reader waits for both baselines.
        with ThreadPoolExecutor(max_workers=2) as startup:
            first_pending = startup.submit(launch_writer, first_name, home, first_command,
                                           arguments=first_arguments)
            unrelated_pending = startup.submit(
                launch_writer, 'probe-unrelated', home, directory=unrelated_directory,
                command='build', arguments=('--target-dir', str(other_target)),
                additional_environment=(('CPU_WORKLOAD', str(idle)),))
            first_start = first_pending.result()
            unrelated_start = unrelated_pending.result()
        finish_cpu_workload_start()
        wait_for_files(lambda: all((launch.observations / 'cpu-ready').exists()
                             and (launch.observations / 'client-pid').exists()
                             for launch in (first_start, unrelated_start))
                 and (root / 'cpu-server/compiler-pid').exists(),
                 'CPU baselines are not established')
        first = finish_writer_start(first_start)
        unrelated = finish_writer_start(unrelated_start)
        release_cpu_reader()
    elif scenario == 'locale':
        first_start = launch_writer(first_name, home, first_command,
                                    arguments=first_arguments)
        first = finish_writer_start(first_start)
    else:
        first = start_writer(first_name, home, first_command, nested_directory,
                             arguments=first_arguments)

    quiet_writer = first if scenario == 'quiet-json-long' else None
    enclosing = first if scenario == 'excluded' else None
    if scenario == 'cpu-cache-server':
        wait_for_files(lambda: (first[1] / 'cpu-ready').exists(),
                       'invocation baseline is not established')
        server_pid = cache_server_pid()
        assert process_parent(server_pid) == os.getpid()
        wait_for_files(lambda: (root / 'cpu-server/compiler-pid').exists()
                 and (root / 'cpu-server/compiler-pid').read_text(),
                 'server does not start rustc')
        compiler_pid = int((root / 'cpu-server/compiler-pid').read_text())
        assert process_parent(compiler_pid) == server_pid
        client_pid = int((first[1] / 'client-pid').read_text())
        assert process_parent(client_pid) == int((first[1] / 'cargo-pid').read_text())
        unrelated_ready = required(unrelated, 'CPU setup does not assign unrelated')[1] / 'cpu-ready'
        wait_for_files(lambda: unrelated_ready.exists(),
                       'second invocation baseline is not established')
    if scenario == 'quiet-json-long':
        quiet_writer = required(quiet_writer, 'quiet-json-long setup does not assign quiet_writer')
        observed = (quiet_writer[1] / 'arguments').read_bytes().split(b'\0')
        assert observed == [quiet_writer[1].name.encode(), *(value.encode() for value in json_format),
                            b'--', b'--quiet', b'-q', b''], observed
        retained.extend((quiet_writer[2], quiet_writer[4]))
    if scenario == 'child-source-switch':
        carrier = start_registration_carrier(first)
        retained.extend((carrier[2], carrier[4]))
    if scenario == 'root-headings':
        copy_publication_to_foreign_root(first)
    if scenario == 'excluded':
        enclosing = required(enclosing, 'excluded setup does not assign enclosing')
        retained.extend((enclosing[2], enclosing[4]))
        # A removed sibling proves cleanup ran while the excluded capture
        # and its still-running nested commands retained their artifacts.
        removed.extend(seed_ended_publication(enclosing))

    for launch in writers_awaiting_nested_readiness:
        child = launch.child
        for nested in launch.nested_observations:
            wait_for_files(lambda: (nested / 'enclosing-pid').exists()
                     and (nested / 'enclosing-pid').read_text() == str(child.pid),
                     'nested command does not inherit the enclosing capture')
            nested_pid = (nested / 'cargo-pid').read_text()
            assert not list(pids.glob(nested_pid + '.*')), 'nested command publishes a capture'

    # The first scan must see each nested command after exec.
    if scenario != 'cpu-cache-server':
        release_reader()

    def reader_has_scanned():
        read_terminal(0.1)
        rendered = screen()
        marker = ('probe-nested-' + root.name + '-check'
                  if scenario == 'excluded' else first[1].name)
        marker_is_ready = marker in rendered
        if scenario == 'excluded':
            enclosing_writer = required(enclosing, 'excluded setup does not assign enclosing')
            marker_is_ready = all(
                blocked_invocation_in_rendered(
                    'probe-nested-' + root.name + '-' + command, rendered)
                and native_invocation_is_ready(
                    'probe-nested-' + root.name + '-' + command,
                    (enclosing_writer[1] / command / 'cargo-pid').read_text().strip(), rendered)
                for command in ('check', 'test'))
        elif scenario in ('locale', 'quiet-json-long'):
            marker_is_ready = blocked_invocation_in_rendered(marker, rendered)
            if scenario == 'quiet-json-long':
                cargo_pid = str(first[0].pid)
                marker_is_ready = marker_is_ready and native_invocation_is_ready(
                    marker, cargo_pid, rendered)
        elif scenario == 'child-source-switch':
            marker_is_ready = carrier_source_in_rendered(
                required(carrier, 'child-source-switch setup does not assign carrier'),
                'process', rendered)
        return marker_is_ready and 'summary' in rendered
    readiness = ('live cargo row with its blocked state'
                 if scenario in ('locale', 'quiet-json-long', 'excluded') else 'live cargo row')
    with verify_compiler_cpu() if scenario == 'cpu-cache-server' else nullcontext():
        wait_for(reader_has_scanned, 'production reader does not display the ' + readiness, pause=0)
        record_timestamp('first frame')
        rendered = screen()
        assert 'summary' in rendered, rendered
        if scenario == 'cpu-cache-server':
            rendered = assert_cpu_workload(
                first, required(unrelated, 'cpu-cache-server setup does not assign unrelated'), rendered)
    if scenario == 'settings-scroll-burst':
        assert_settings_scroll()
    if scenario == 'quiet-json-long':
        quiet_writer = required(quiet_writer, 'quiet-json-long setup does not assign quiet_writer')
        cargo_pid = str(quiet_writer[0].pid)
        rows = [line for line in invocation_cell_lines(rendered) if quiet_writer[1].name in line]
        assert len(rows) == 1, 'quiet JSON produces multiple invocation rows\n' + rendered
        cargo_pid = str(quiet_writer[0].pid)
        assert re.match(r'^\s*│\s*' + cargo_pid + r'\s', rows[0]), rendered
        assert 'cargo check ' + quiet_writer[1].name in rows[0], rendered
        assert 'blocked' in rows[0], rendered
        settings = settings_screen()
        assert 'ambiguous' not in settings and 'unconfirmed selection' not in settings, settings
    if scenario == 'child-source-switch':
        assert_child_source_switch(required(carrier, 'child-source-switch setup does not assign carrier'))
    if scenario == 'root-headings':
        account = pwd.getpwuid(capture.stat().st_uid).pw_name
        heading = '[' + account + '] ~/' + work.name
        assert sum(first[1].name in line for line in rendered.splitlines()) == 1, rendered
        assert sum(heading in line for line in rendered.splitlines()) == 1, rendered
        assert foreign_work.name not in rendered, rendered
        assert '[' + str(other_uid) + ']' not in rendered, rendered
        settings = settings_screen()
        assert str(capture_parent) in settings and '1777' in settings, settings
        assert any(account in line and 'yours · 1 capture ·' in line
                   for line in settings.splitlines()), settings
        assert not any('cleanup' in row.lower() for row in capture_settings_rows(settings, account)), settings
        ignored = str(other_capture) + ': owned by ' + account + ', not by ' + str(other_uid) + ' — ignored'
        assert ignored in settings, settings
        assert not any('configured' in row.lower() for row in capture_settings_rows(settings, account)), settings

    if scenario == 'locale':
        assert any(first[1].name in line and 'blocked' in line
                   for line in rendered.splitlines()), rendered
    assert first[2].exists() and first[4].exists(), 'live record is removed by reader'
    if scenario == 'excluded':
        rendered = assert_excluded_command(required(enclosing, 'excluded setup does not assign enclosing'),
                                           required(nested_directory, 'excluded setup does not assign nested_directory'),
                                           rendered)
    for path in removed:
        assert not path.exists(), 'reader retains ended artifact: ' + str(path) + '\n' + rendered
    for path in retained:
        assert path.exists(), 'reader removes unknown or live artifact: ' + str(path)
    record_timestamp('assertions')
    print(rendered)
except Exception:
    if scenario == 'cpu-cache-server':
        try:
            output = (root / 'cpu-server/output').read_text(errors='replace')
        except OSError as error:
            output = 'cannot read retained server output: ' + str(error)
        print('cache server output before cleanup:\n' + output, file=sys.stderr)
    raise
finally:
    record_timestamp('cleanup start')
    try:
        for server_process in detached_servers:
            try:
                os.killpg(server_process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        for observations in parent_owned_children:
            trigger_writer(observations, 'release')
        # Release every writer before waiting on any, so their release polls overlap.
        for _, observations in writers:
            for nested_command in ('check', 'test'):
                if (observations / nested_command).is_dir():
                    trigger_writer(observations / nested_command, 'release')
            trigger_writer(observations, 'release')
        record_timestamp('cleanup releases sent')
    finally:
        try:
            if reader_is_started():
                # A failed setup can leave the reader blocked before it reads terminal input.
                if sys.exception() is not None or scenario in ('cpu-cache-server', 'locale'):
                    request = signal.SIGKILL
                else:
                    request = signal.SIGTERM if scenario == 'settings-scroll-burst' else b'q'
                end_reader(request)
            record_timestamp('cleanup reader ended')
        finally:
            for server_process in detached_servers:
                description = 'cache server to exit'
                with named_wait(description):
                    try:
                        _ = server_process.wait(timeout=5)
                    except subprocess.TimeoutExpired as error:
                        raise AssertionError(description) from error
            record_timestamp('cleanup servers ended')
            for child, observations in writers:
                description = 'writer ' + observations.name + ' to exit'
                try:
                    with named_wait(description):
                        _ = child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    os.killpg(child.pid, signal.SIGKILL)
                    description = 'writer ' + observations.name + ' to exit after SIGKILL'
                    with named_wait(description):
                        try:
                            _ = child.wait(timeout=WRITER_KILLED_EXIT_SECONDS)
                        except subprocess.TimeoutExpired as error:
                            raise AssertionError(description) from error
                record_timestamp('cleanup writer ended ' + observations.name)
            for notification in writer_notifications.values():
                notification.close()
            record_timestamp('cleanup notifications closed')
        record_timestamp('cleanup')

cancel_scenario_deadline()
