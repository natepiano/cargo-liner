# cargo-courier

Send, store and confirm messages between agent sessions.
One executable holds each command.

No command delivers mail yet. `send` checks its options and its message, and then refuses.
`status`, `receive`, `staff-index`, `listen` and `hook-check` work.
Each other command prints a `REFUSED` line and returns 2.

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

## Options of `send`

| Option | Meaning |
| --- | --- |
| `--to <address>` | The recipient. This option is required. |
| `--from <name>` | The sender name that the recipient sees |
| `--text <text>` | The message |
| `--file <path>` | The file that holds the message. `-` is the standard input. |
| `--urgent` | Deliver the message without the wait for a group |
| `--summary <text>` | A short label for the message |
| `--human` | A person wrote the message |
| `--machine <alias>` | Find the recipient on this machine |
| `--here` | Find the recipient only on the machine that runs the command |
| `--timeout <seconds>` | The time limit of a routine delivery |

`--text` and `--file` exclude each other. `--machine` and `--here` exclude each other.
With no `--text` and no `--file`, the message comes from the standard input.
A message above `courier.message.body_bytes` is refused.
Each other option of `send.py` is refused, and the refusal names the option.

## `status`

`status --id <ID> --to <address>` shows the result of a message that was sent before. It changes no file.
`--from`, `--machine` and `--here` have the same meaning as for `send`. Give the same sender and recipient as for the message.

| Result of the message | Header | `SEND_STATE` |
| --- | --- | --- |
| The recipient recorded it | `SENT` | `confirmed` |
| The mailbox has it | `KEPT` | `saved` |
| The delivery failed | `FAILED` | `failed` |
| No proof exists | `PENDING` | `unknown` |

`PENDING` includes a message that the mailbox does not know, a mailbox that is damaged and a machine that did not answer.

## `receive`

`receive` accepts one request from another machine through SSH.
The request comes from the standard input: one line of JSON and then the text of the message. No command line holds the text.
The command first prints the line `cargo-courier receive 1`. The sender sends nothing before it reads this line.
Then the command stores the message or reads its result, and prints one line of JSON.
The same request two times stores one message.
Both machines need the same `courier.settings.version`, and their clocks can differ by `courier.clock.skew_seconds` at most.
A login shell that prints text for a command without a terminal stops each request.

## Routing index

`staff-index build` reads the staff record and replaces its index in one step.
`--staff <path>` names the record. The default is `$STAFF_FILE`, or `~/.local/state/staff/staff.json`.
`--out <path>` names the index. The default is `staff.index.json` in the folder of the record.
A row that cannot be read stops the build, and the old index stays.
A record that changes during the build starts it again. After three tries the build stops, and the old index stays.

`staff-index lookup <address>` prints the recipient of an address and the bytes that it read, as one JSON line.
It reads the index in the folder of the record and writes nothing.
An address that names no recipient or more than one gives `REFUSED`.
An index that is absent or does not fit the record gives `FAILED`.

## Claude Courier

The Courier is the Claude session of the staff member that has the duty `claude-delivery`.
A sender gives it one request at a time through sockets. No file holds the text of a message.
The folder of the sockets is `$XDG_RUNTIME_DIR/cargo-courier`.
With no `XDG_RUNTIME_DIR`, it is `run` in the state folder `$XDG_STATE_HOME/cargo-courier`.

### `listen`

`listen --session <ID> --generation <number>` waits for the requests to the Courier.
The Courier starts it as a child process and reads its output.
`--session` is the conversation of the Courier. `--generation` is the `delivery_generation` in its staff row.
The command prints one line for each request:

```json
{"request_socket":"<path>"}
```

It accepts a request only from a process that runs the same program.
Only one process can listen for one generation.
The command ends when the other end of its standard input closes, and then removes its files.

### `hook-check`

`hook-check [--otherwise <program> <argument>...]` reads the input of a `PreToolUse` hook from the standard input.
A `SendMessage` call to the socket of a request needs the approval of the sender.
The sender approves one call with the exact text and address, from the Courier only.
The command prints the decision `allow` or `deny` in the form that Claude reads.
An input with a repeated key is always denied.
Each other input goes to the `--otherwise` program without a change. The command gives the output and the exit code of that program.
With no `--otherwise`, the command prints nothing and returns 0.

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

The settings are in `send.conf`, `machines.conf`, `codex_daemon.conf`, `send_repeat_guard.conf` and `user_zone.conf`.
The folder is `$CONF_DIR`, or `~/.claude/config`.
A setting that is absent or not valid takes its default, and the command names it on stderr.
`courier.route.claude` and `courier.route.codex` are `off` by default.
`zone` in `user_zone.conf` names the time zone of the `Sent:` line in a message, for example `Europe/Paris`.
A zone that is absent or not valid gives UTC.
