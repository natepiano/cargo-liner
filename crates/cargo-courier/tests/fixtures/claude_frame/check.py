"""Compare the encoder of the installed Claude Code with cases.json.

    python3 check.py [<another cases.json>]

The field `claude_code` of the source in cases.json names the last version that passed. For that
version the check ends at once and starts no process. For another version, or when the field is
absent, a test session of Claude Code sends each text to a private socket, and the check compares the
frames with the cases. Then it puts one of the frames into the queue of the same session, and compares
the form of the queue row with the first row of claude_transcript/idle.jsonl.

The exit status is 0 when all is equal, and 1 for a difference or for a check that did not end. The
check does not change cases.json. After a pass, a person writes the new version there.

The session uses the account in CLAUDE_CONFIG_DIR, or the default one. That account must trust the
folder of this checkout. The session ends before the model has work, except for the one message.
"""

import itertools
import json
import os
import pty
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from collections.abc import Generator
from contextlib import contextmanager
from pathlib import Path
from types import FrameType
from typing import NotRequired, TypedDict, cast

FOLDER = Path(__file__).resolve().parent
CASES = FOLDER / "cases.json"
TRANSCRIPT = FOLDER.parent / "claude_transcript" / "idle.jsonl"
STOP_SIGNALS = [signal.SIGHUP, signal.SIGINT, signal.SIGTERM]
TIME_LIMIT = 180
STOP_LIMIT = 15
POLL_INTERVAL = 0.1
# Claude Code accepts 30 messages to one socket at once, and then one more after each 2 seconds.
SOCKET_MESSAGES = 30
ENVELOPE_START = "<cross-session-message "
ENVELOPE_END = "\n</cross-session-message>"
SETTINGS = {
    "disableAgentView": True,
    "remoteControlAtStartup": False,
    "permissions": {"allow": ["SendMessage"], "deny": ["Bash", "Edit", "Write"]},
}
PLUGIN = {"name": "courier-encoder-check", "version": "0.0.1", "description": "Sends each case of cases.json."}
# Each send starts after the end of the one before, so the frames arrive in the order of the cases.
MODULE = """
async function sendEach($) {
  try {
    for (const message of JOB.messages) {
      const sent = await $.session.send(message);
      if (!sent.isDelivered) throw new Error(sent.reason);
    }
  } catch (error) {
    await $.fs.write(JOB.failure, String(error));
  }
}

export const register = (on) => {
  on("session.start", async ($, e, next) => {
    void sendEach($);
    return next(e);
  });
};
"""


class Source(TypedDict):
    claude_code: NotRequired[str]


class Case(TypedDict):
    name: str
    text: str
    encoded: str


class Recording(TypedDict):
    source: Source
    cases: list[Case]


class Message(TypedDict):
    content: str


class FrameRow(TypedDict):
    type: str
    message: Message


class SessionRecord(TypedDict):
    sessionId: str
    messagingSocketPath: NotRequired[str]


class CheckError(Exception):
    """The check found a difference or did not end."""


def installed() -> Path:
    """The program of the installed version. Its file name is the version."""
    found = shutil.which("claude")
    if found is None:
        raise CheckError("`claude` is not in PATH")
    program = Path(found).resolve()
    if not program.name.replace(".", "").isdigit():
        raise CheckError(f"the file name of `{program}` is not a version")
    return program


class Stopper:
    """Ends the check in the normal way after a signal, so the test session stops too."""

    def __init__(self) -> None:
        self.is_held: bool = False
        self.has_signal: bool = False

    def on_signal(self, _signal: int, _frame: FrameType | None) -> None:
        self.has_signal = True
        self.stop_if_free()

    def stop_if_free(self) -> None:
        if self.has_signal and not self.is_held:
            self.has_signal = False
            sys.exit(1)


STOPPER = Stopper()


def body_of(content: str) -> str:
    """The text between the tags of the envelope, without a change."""
    head, line_end, rest = content.partition(">\n")
    if not (head.startswith(ENVELOPE_START) and line_end and rest.endswith(ENVELOPE_END)):
        raise CheckError(f"the envelope has another form: {content[:200]!r}")
    return rest.removesuffix(ENVELOPE_END)


def peer(client: socket.socket) -> int:
    credentials = client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
    return struct.unpack("3i", credentials)[0]


class Session:
    """A test session of `program` with a private plugin and private settings in `folder`."""

    def __init__(self, program: Path, folder: Path, texts: list[str]) -> None:
        self.deadline: float = time.monotonic() + TIME_LIMIT
        self.failure: Path = folder / "failure"
        self.id: str = str(uuid.uuid4())
        self.config: Path = Path(os.environ.get("CLAUDE_CONFIG_DIR") or Path.home() / ".claude")
        self.sockets: list[socket.socket] = []
        messages: list[dict[str, str]] = []
        for batch in itertools.batched(texts, SOCKET_MESSAGES):
            address = folder / f"{len(self.sockets)}.sock"
            listener = socket.socket(socket.AF_UNIX)
            listener.bind(str(address))
            listener.listen()
            self.sockets.append(listener)
            messages += [{"to": f"uds:{address}", "text": text} for text in batch]

        plugin = folder / "plugin"
        job = {"failure": str(self.failure), "messages": messages}
        for name, content in [
            (".claude-plugin/plugin.json", json.dumps(PLUGIN)),
            ("hooks/hooks.json", json.dumps({"modules": ["./register.ts"]})),
            ("hooks/register.ts", f"const JOB = {json.dumps(job)};\n{MODULE}"),
        ]:
            path = plugin / name
            path.parent.mkdir(parents=True, exist_ok=True)
            _ = path.write_text(content)
        settings = folder / "settings.json"
        _ = settings.write_text(json.dumps(SETTINGS))

        words = ["--model", "haiku", "--name", "courier-encoder-check", "--session-id", self.id]
        words += ["--setting-sources", "local", "--strict-mcp-config", "--permission-mode", "default"]
        words += ["--plugin-dir", str(plugin), "--settings", str(settings)]
        # A session that starts this check must not give its own variables to the test session.
        variables = {name: value for name, value in os.environ.items() if not name.startswith(("CLAUDE", "HERDR"))}
        if "CLAUDE_CONFIG_DIR" in os.environ:
            variables["CLAUDE_CONFIG_DIR"] = os.environ["CLAUDE_CONFIG_DIR"]
        variables |= {"TERM": "xterm-256color", "COLUMNS": "150", "LINES": "50"}
        self.screen: int
        self.screen, terminal = pty.openpty()
        self.process: subprocess.Popen[bytes] = subprocess.Popen(
            [str(program), *words],
            stdin=terminal,
            stdout=terminal,
            stderr=terminal,
            cwd=FOLDER,
            env=variables,
            start_new_session=True,
        )
        os.close(terminal)
        threading.Thread(target=self.drain, daemon=True).start()

    def drain(self) -> None:
        """Reads the screen, because a session with a full terminal waits."""
        try:
            while os.read(self.screen, 65536):
                pass
        except OSError:
            pass

    def stop(self) -> None:
        self.process.terminate()
        try:
            _ = self.process.wait(STOP_LIMIT)
        except subprocess.TimeoutExpired:
            self.process.kill()
            _ = self.process.wait()
        for listener in self.sockets:
            listener.close()

    def left(self, step: str) -> float:
        """The time that is left. The plugin and the session can also end the check."""
        if self.failure.exists():
            raise CheckError(f"{step}: {self.failure.read_text()}")
        if self.process.poll() is not None:
            raise CheckError(f"{step}: the session ended with the status {self.process.returncode}")
        left = self.deadline - time.monotonic()
        if left <= 0:
            raise CheckError(f"{step}: no result after {TIME_LIMIT} seconds. Does the account trust {FOLDER}?")
        return left

    def frame(self, number: int, step: str) -> bytes:
        """The frame with the text `number`, which is the complete input of one connection."""
        listener = self.sockets[number // SOCKET_MESSAGES]
        while True:
            listener.settimeout(min(self.left(step), 1))
            try:
                client = listener.accept()[0]
            except TimeoutError:
                continue
            with client:
                if peer(client) != self.process.pid:
                    raise CheckError(f"{step}: another process used the private socket")
                client.settimeout(self.left(step))
                parts = list(iter(lambda: client.recv(65536), b""))
            if parts:
                return b"".join(parts)

    def input_socket(self) -> str:
        """The socket that the session made for its messages."""
        path = self.config / "sessions" / f"{self.process.pid}.json"
        while True:
            if path.exists():
                try:
                    record = cast("SessionRecord", json.loads(path.read_text()))
                except ValueError:
                    record = SessionRecord(sessionId="")
                if record["sessionId"] == self.id and "messagingSocketPath" in record:
                    return record["messagingSocketPath"]
            _ = self.left("the record of the session")
            time.sleep(POLL_INTERVAL)

    def put(self, frame: bytes) -> None:
        """Sends `frame` to the session itself."""
        with socket.socket(socket.AF_UNIX) as connection:
            connection.connect(self.input_socket())
            if peer(connection) != self.process.pid:
                raise CheckError("the socket of the session is not of its process")
            connection.sendall(frame)
            connection.shutdown(socket.SHUT_WR)
            connection.settimeout(self.left("the message to the session"))
            while connection.recv(65536):
                pass

    def queue_row(self) -> dict[str, object]:
        """The first queue row of the transcript."""
        while True:
            for path in (self.config / "projects").glob(f"*/{self.id}.jsonl"):
                for line in path.read_text().splitlines(keepends=True):
                    row = cast("dict[str, object]", json.loads(line)) if line.endswith("\n") else {}
                    if row.get("type") == "queue-operation":
                        return row
            _ = self.left("the queue row")
            time.sleep(POLL_INTERVAL)


@contextmanager
def session(program: Path, texts: list[str]) -> Generator[Session]:
    # The path of a socket has little room.
    with tempfile.TemporaryDirectory(prefix="courier-", dir=os.getenv("TEST_SOCKET_DIR") or "/tmp") as folder:
        # A signal during the start waits, because only a complete object can stop its process.
        STOPPER.is_held = True
        started = Session(program, Path(folder), texts)
        try:
            STOPPER.is_held = False
            STOPPER.stop_if_free()
            yield started
        finally:
            started.stop()


def encoded_text(frame: bytes) -> str:
    rows = [cast("FrameRow", json.loads(line)) for line in frame.splitlines()]
    contents = [row["message"]["content"] for row in rows if row["type"] == "user"]
    if len(contents) != 1:
        raise CheckError(f"a frame has {len(contents)} messages")
    return body_of(contents[0])


def check_row(row: dict[str, object], encoded: str) -> None:
    with TRANSCRIPT.open() as lines:
        known = cast("dict[str, object]", json.loads(lines.readline()))
    if row.keys() != known.keys() or row["operation"] != known["operation"]:
        raise CheckError(f"the queue row has another form: {sorted(row)}, operation {row.get('operation')!r}")
    if body_of(str(row["content"])) != encoded:
        raise CheckError("the queue row has another text than the frame")


def compare(program: Path, cases: list[Case]) -> None:
    different: list[str] = []
    with session(program, [case["text"] for case in cases]) as started:
        frames: list[bytes] = []
        for number, case in enumerate(cases):
            frames.append(started.frame(number, f"the case `{case['name']}`"))
            if encoded_text(frames[-1]) != case["encoded"]:
                different.append(case["name"])
        if different:
            raise CheckError(f"{len(different)} of {len(cases)} cases are different: {', '.join(different)}")
        # A text that the encoder changes shows that the row has the encoded text.
        case, frame = next(pair for pair in zip(cases, frames, strict=True) if pair[0]["text"] != pair[0]["encoded"])
        started.put(frame)
        check_row(started.queue_row(), case["encoded"])


def main() -> int:
    recording = cast("Recording", json.loads(Path(sys.argv[1]).read_text() if len(sys.argv) > 1 else CASES.read_text()))
    recorded = recording["source"].get("claude_code", "no version")
    try:
        program = installed()
    except CheckError as error:
        print(f"The check did not start: {error}", file=sys.stderr)
        return 1
    if program.name == recorded:
        print(f"Claude Code {recorded} passed before.")
        return 0
    # Claude Code refuses to send an empty text.
    cases = [case for case in recording["cases"] if case["text"]]
    left_out = [case["name"] for case in recording["cases"] if not case["text"]]
    try:
        compare(program, cases)
    except (CheckError, OSError, ValueError, KeyError) as error:
        print(f"Claude Code {program.name} is not equal to the recorded {recorded}: {error!r}", file=sys.stderr)
        return 1
    print(f"Claude Code {program.name} passed {len(cases)} cases. The recorded version is {recorded}.")
    if left_out:
        print(f"Not checked, because Claude Code sends no empty text: {', '.join(left_out)}.")
    return 0


if __name__ == "__main__":
    for stop_signal in STOP_SIGNALS:
        _ = signal.signal(stop_signal, STOPPER.on_signal)
    sys.exit(main())
