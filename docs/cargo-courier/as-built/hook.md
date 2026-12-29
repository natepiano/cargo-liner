# cargo-courier hook

## What it is

Use `cargo-courier hook` for these Linux hook entries.

| Agent | Events |
| --- | --- |
| Claude Code | SessionStart, UserPromptSubmit, Stop |
| Codex | SessionStart, UserPromptSubmit |

## How it works

1. The hook reads one JSON object from standard input. It needs `hook_event_name`, `session_id` and, for UserPromptSubmit, `prompt`.
2. It reads each ancestor's `/proc/<pid>/status` until the full name equals `claude` or `codex`. It skips `codex-code-mode`.
3. It matches the family and session ID against the staff record. A worker or an unknown conversation needs no waiter.
4. For SessionStart or a user prompt, the hook takes the mailbox lock.
5. For a user prompt only, it writes the new deadline to `.quiet-until` and renames it to `quiet-until`.
6. For both events, it creates an empty `.hook-signaled` and renames it to `signaled`. This rename wakes a live waiter.
7. It releases the mailbox lock.
8. It starts the waiter with the staff ID as the mailbox ID.

A user prompt is a UserPromptSubmit without the waiter signal text.
Stop and a waiter signal skip steps 4 through 7.
SessionStart preserves any existing quiet time.

The deadline counts milliseconds since the Unix epoch. The hook adds the quiet period from `send.conf` to the current time.
A producer or test producer uses `producer_batch_minutes`. Other members use `session_batch_minutes`.

Claude replaces the hook process with `wait claude <mailbox ID> <process ID>`.
Codex starts `wait codex <mailbox ID> <session ID> <process ID> <seconds>` in a separate process group.
The time limit comes from `size.short.seconds` in `waits.conf`.
The Codex waiter inherits `CODEX_HOME` and `HOME` from the hook. It uses `/dev/null` for standard input, output and error.

## Invariants

- The mailbox lock prevents two prompts from writing the same temporary file at the same time.
- The hook uses mode `0600` and `O_NOFOLLOW` for both temporary files.
- A rename replaces a symbolic link at the destination and leaves its target alone.
- The waiter uses its own temporary file, `.signaled`.
- The hook writes no standard output. Only the Claude waiter can return status 2.

## Limits and gotchas

If the waiter saves `signaled` during a reset, unread mail can miss a second signal until the next prompt or SessionStart.
The hook still resets signals if the settings or the deadline write fail.
A prompt file error goes to standard error. The hook still starts the waiter.
A settings fault triggers the usual notice. Claude reports the fault and starts the waiter without a new quiet time.
Codex needs the time limit and exits with status 1.

| Status | Meaning |
| --- | --- |
| 0 | No waiter needed, or Codex started the waiter. |
| 1 | The hook failed. Standard error gives the cause. |
| Claude waiter status | The waiter replaced the hook. |

## Why it is this way

The process ID lets the waiter follow the agent through an intermediate shell.
An agent can stop after a signal and before it reads the mail.
The reset lets the waiter signal that unread mail again when the agent restarts.
The hook publishes the deadline first so the waiter sees the new quiet time when it reads the empty signal record.
