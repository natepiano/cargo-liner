import json
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path
from types import SimpleNamespace

root = Path(__file__).resolve().parent
sys.path.insert(0, str(root))
import berth_board
import board

registrations = root / 'repo/.git/worktrees'
original = '/home/natepiano/worktrees/cargo-liner/cargo-liner-style/worktree/.git'
entry, = [item for item in registrations.iterdir() if (item / 'gitdir').read_text().strip() == original]
repo, journal = board.prepare(root)
unit = root / 'trees' / entry.name
assert Path(shutil.which('cargo-berth')) == root / 'cargo-berth'
assert Path(subprocess.check_output(['git', 'rev-parse', '--absolute-git-dir'], cwd=unit, text=True).strip()) == entry
print('unit', unit, (entry / 'HEAD').read_text().strip(), 'journal', journal.stat().st_size)
traces = []


def capture(*args, **kwargs):
    assert kwargs['cwd'] == unit
    result = subprocess.run(*args, **kwargs)
    traces.append((result.returncode, result.stderr))
    return result


# Keep the original reader and save the child timing output before the reader discards it.
berth_board.subprocess = SimpleNamespace(run=capture)
samples = []
for i in range(21):
    traces.clear()
    start = time.time_ns()
    first = berth_board.read_board(unit)
    middle = time.time_ns()
    second = berth_board.read_board(unit)
    end = time.time_ns()
    assert len(traces) == 2
    elapsed = [middle-start, end-middle, end-start]
    reconcile = []
    checks = []
    for (code, stderr), value, begin, stop in zip(traces, (first, second), (start, middle), (middle, end)):
        assert code == 0 and isinstance(value, berth_board.Board) and value.reservations(), (stderr[:800], str(value)[:200])
        lines = stderr.splitlines()
        mark, = [int(line.split()[-1]) for line in lines if line.startswith('D 6 render ')]
        offsets = [line for line in lines if line.startswith('offset ')]
        assert offsets and all(int(line.split()[1]) > 0 for line in offsets)
        assert begin < mark < stop
        reconcile.append(mark-begin)
        checks.append([len(value.reservations()), stderr.count('D 3 pass '), stderr.count('D 3 attempt '), offsets])
    row = elapsed + reconcile + [sum(reconcile)]
    print('sample', json.dumps([i, row, checks, journal.stat().st_size]))
    if i:
        samples.append(row)
    del first, second, value

for name, series in zip(('selection', 'enrollment', 'pair', 'rec1', 'rec2', 'rec_sum'), zip(*samples)):
    print(name, statistics.median(series)/1e6, sorted(series)[18]/1e6, max(series)/1e6, sum(t > 450000000 for t in series))
