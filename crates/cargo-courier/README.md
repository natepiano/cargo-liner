# cargo-courier

Send, store and confirm messages between agent sessions.
One executable holds each command.

No command is built yet. Each command prints a `REFUSED` line and returns 2.

## Commands

| Command | Purpose |
| --- | --- |
| `send` | Send one message to one recipient |
| `status` | Show the result of a message by its ID |
| `receive` | Accept a request from another machine |
| `staff-index` | Build or read the routing index |
| `wake` | Do the due work of a mailbox |
| `timer` | Arm or fire the timer of a mailbox |
| `repair` | Find each mailbox that has no timer |
| `restore` | Arm the timers again after a restart |
| `prompt` | Record a user prompt (`record`, `hold`, `settle`) |
| `hook-check` | Check one tool call before it sends |
| `listen` | Wait for requests to the Claude Courier |
| `review` | Show the mail that needs its owner |
| `measure` | Measure the resource use of each command |

`cargo-courier --help` prints this list. `cargo-courier --version` prints the version.
An option name has no short form: `--tex` is not `--text`.

## Results

`send` and `status` print one result line, `<HEADER>: <detail>`.

| Header | Exit | Meaning |
| --- | ---: | --- |
| `SENT` | 0 | The intended conversation recorded the complete input. |
| `KEPT` | 0 | The mailbox has the complete message and a recovery deadline. |
| `REFUSED` | 2 | Rejected before any write. Nothing is kept. |
| `FAILED` | 3 | Proof exists that the destination did not accept the message. |
| `HELD` | 4 | The repeat rule held this copy. |
| `PENDING` | 5 | The outcome is uncertain. A second send can make a duplicate. |

These lines can follow, in this order:

```text
SEND_HANDOFF: resume | batch
SEND_ID: <message ID>
SEND_STATE: saved | submitted | confirmed | failed | uncertain | unknown
SEND_ACTION: <one sentence>
```

Each other command returns 0 for success, 2 for a usage error or a refusal, and 3 for a failure.

## Settings

The settings are in `send.conf`, `machines.conf`, `codex_daemon.conf` and `send_repeat_guard.conf`.
The folder is `$CONF_DIR`, or `~/.claude/config`.
A setting that is absent or not valid takes its default, and the command names it on stderr.
`courier.route.claude` and `courier.route.codex` are `off` by default.
