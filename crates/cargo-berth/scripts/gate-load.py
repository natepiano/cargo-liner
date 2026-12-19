"""Run python3 crates/cargo-berth/scripts/gate-load.py target/release/cargo-berth on Linux."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import tempfile


def extend_journal(journal, size):
    # Copy the CLI's renewal format. Give each record a new generation and UUIDv7.
    renewal = json.loads(journal.read_bytes().splitlines()[-1])
    if renewal["op"] != "renew":
        raise ValueError(renewal["op"])
    generation = renewal["projection_generation"]
    renewal.update(event_id="EVENT", projection_generation="GENERATION")
    template = json.dumps(renewal, separators=(",", ":")).encode() + b"\n"
    with journal.open("ab") as stream:
        while stream.tell() < size:
            generation += 1
            event = f"01940000-0000-7000-8000-{generation:012x}".encode()
            stream.write(template.replace(b"EVENT", event).replace(
                b'"GENERATION"', str(generation).encode()
            ))
    print(f"{journal.stat().st_size} bytes, generation {generation}", flush=True)


def reproduce(root, args):
    env = dict(PATH=os.environ["PATH"], HOME=str(root), GIT_CONFIG_NOSYSTEM="1",
               CARGO_BERTH_RUN="01940000-0000-7000-9000-000000000001",
               CARGO_BERTH_REFERENCE_TRANSACTION_ISSUING_DIRECTORY=str(root))

    def run(*command, data=""):
        return subprocess.run(command, cwd=root, env=env, input=data, text=True,
                              stdout=subprocess.PIPE, check=True).stdout.strip()

    def git(*arguments, data=""):
        return run("git", "-c", "core.hooksPath=/dev/null", *arguments, data=data)

    git("init", "-q", "-b", "topic")
    git("config", "user.name", "Gate fixture")
    git("config", "user.email", "gate@example.invalid")
    config = root / ".claude/config/berth.toml"
    config.parent.mkdir(parents=True)
    config.write_text('trunk = "main"\ngate_mode = "enforce"\n')
    git("add", "-f", str(config))
    git("commit", "-qm", "base")
    git("branch", "main")
    base = git("rev-parse", "HEAD")
    run(args.binary, "init")
    claim = json.loads(run(args.binary, "claim", "file:topic.txt", "--json"))
    reservation = claim["reservations"][0]

    for branch in ("topic", "main"):
        commits = []
        for index in range(args.depth):
            parent = f"from {base}\n" if index == 0 else ""
            value = str(index)
            commits.append(
                f"commit refs/heads/{branch}\ncommitter Gate <gate@example.invalid> "
                f"{1700000000 + index} +0000\ndata 4\nstep\n{parent}"
                f"M 100644 inline {branch}.txt\ndata {len(value)}\n{value}\n\n"
            )
        git("fast-import", "--quiet", data="".join(commits))
    git("read-tree", "-u", "-m", "HEAD")
    run(args.binary, "renew", reservation)
    ledger = root / ".git/cargo-berth"
    journal = ledger / "journal.ndjson"
    extend_journal(journal, args.mib * 1024**2)
    previous = git("rev-parse", "main")
    tree = git("merge-tree", "--write-tree", "main", "topic")
    proposed = git("commit-tree", tree, "-p", "main", "-p", "topic", "-m", "merge")
    update = f"{previous} {proposed} refs/heads/main\n"
    pin = ["taskset", "-c", args.cpus]
    command = [*pin, args.binary, "__reference-transaction", "prepared", "refs/heads/main"]
    print(os.uname().nodename, args, flush=True)
    # Seed the checkpoint with a complete replay. The renewal leaves a short tail.
    run(args.binary, "renew", reservation)
    checkpoint = ledger / "replay-checkpoint.json"
    with checkpoint.open() as stream:
        print("Seed", stream.readline().strip(), flush=True)
    env["CARGO_BERTH_GATE_TIMINGS"] = "1"
    workers = []
    try:
        for _ in range(args.workers):
            workers.append(subprocess.Popen([*pin, "yes"], cwd=root, env=env,
                                            stdout=subprocess.DEVNULL))
        for state in ("valid", "missing"):
            for number in range(1, 4):
                if state == "missing":
                    checkpoint.unlink(missing_ok=True)
                print(state, number, "load", os.getloadavg(), flush=True)
                result = subprocess.run(command, cwd=root, env=env, input=update,
                                        text=True, capture_output=True)
                print(result.returncode, result.stderr, flush=True)
                if "Gate times" not in result.stderr:
                    raise RuntimeError("Missing gate timings")
                if args.baseline and "total deadline" in result.stderr:
                    continue
                result.check_returncode()
                if not checkpoint.exists():
                    raise RuntimeError("The gate did not publish a checkpoint")
    finally:
        for worker in workers:
            worker.terminate()
        for worker in workers:
            worker.wait()
    # Check the entire journal and merge without CPU contention.
    run(*command, data=update)
    print("Control passed", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--baseline", action="store_true", help="Accept deadline refusals")
    parser.add_argument("--cpus", default="0,1")
    parser.add_argument("--workers", type=int, default=24)
    parser.add_argument("--depth", type=int, default=5000)
    parser.add_argument("--mib", type=int, default=278)
    options = parser.parse_args()
    options.binary = options.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory() as directory:
        reproduce(Path(directory), options)
