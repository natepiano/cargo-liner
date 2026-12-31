# cargo-courier hook

## What it is

Use `cargo-courier hook` for these Linux hook entries.

| Agent | Events |
| --- | --- |
| All Claude Code and Codex members | UserPromptSubmit, Stop, Interrupt |
| Claude Code and Codex workers | PostToolUse, PostToolUseFailure |
| All Claude Code members | StopFailure |
| Members with a waiter | SessionStart |

Codex needs the `Stop` entry for all members.

## Turn records

At each prompt, the hook tries to write the agent process ID to `turn` before any signal reset or waiter start.
At `Stop`, `Interrupt` and `StopFailure`, the hook tries to empty the record.
`Interrupt` and `StopFailure` start no waiter and send no notice to the director.
The two abnormal end events skip settings and print nothing on success.

## Workers

The hook reads the event fields directly and skips unused values, including tool results.
An event with a non-null `agent_id` belongs to a helper. The hook ignores it before it reads settings or changes state.
Tool events for other members also have no effect.

1. At `UserPromptSubmit`, write the agent process ID to `turn` under the mailbox lock.
2. For this prompt, `PostToolUse` or `PostToolUseFailure`, collect mail in the order of `read`.
3. Write and flush one JSON object with `hookSpecificOutput.hookEventName` and `hookSpecificOutput.additionalContext`.
4. Move the messages to `read/<date>/` under the same reader lock.
5. At `Stop`, empty `turn` if it exists before the check for unread mail.
6. Skip messages from programs that this worker started.
7. Use `unread-notices` to exclude messages that already have a notice.
8. Notify the director once for each remaining unread message.

Neither `send` nor `Stop` notifies the director about mail from a program that the worker started.
The program that starts the run must start the worker or tell the director.
The rule applies only while the worker has the same conversation.
After a change of the conversation, `Stop` notifies the director about such unread mail.
For a paused director, `send` and `Stop` save routine notices. The director's waiter holds them until the pause ends.

The hook prints nothing without mail.
A tool event without worker mail takes no lock and creates no files or folders.
Like a helper event, it skips settings and leaves the notice mark unchanged.
A tool event with worker mail loads settings before delivery.
On a settings fault, the hook leaves the mail in `new/`.
It sends one urgent notice to the alert duty holder per continuous fault.
When settings are valid, the hook empties the existing `settings-notice` mark.
The context starts with the introduction from `read`.
The 10,000-byte limit includes JSON escapes and the final line feed.
Later messages stay in `new/` if they exceed the limit.
For one large message, the hook gives its header and the path for the same archive date.
An output failure leaves the batch in `new/`.
If the move fails after output, the hook reports the error and leaves the message in `new/` for repeat delivery to the worker.
Workers have no quiet period, signal or waiter. Their `Stop` prints nothing and never holds the turn.
A failure to notify the director gives one error line and preserves status 0. Other hook failures give status 1.

## How it works for other members

1. The hook reads one JSON object from standard input. It needs `hook_event_name`, `session_id` and, for UserPromptSubmit, `prompt`.
2. It reads each ancestor's `/proc/<pid>/status` until the full name equals `claude` or `codex`. It skips `codex-code-mode`.
3. It matches the family and session ID against the staff record. An unknown conversation needs no waiter.
4. For SessionStart, a generated prompt or a user prompt, the hook takes the mailbox lock.
5. For a user prompt only, it writes the new deadline to `.quiet-until` and renames it to `quiet-until`.
6. It creates an empty `.hook-signaled` and renames it to `signaled`. This rename wakes a live waiter.
7. It releases the mailbox lock.
8. It starts the waiter with the staff ID as the mailbox ID.

For Codex `SessionStart` with source `startup`, `resume` or `clear`, the hook handles settings notices and skips steps 3 through 8 until the next prompt.
A prompt that contains the waiter signal text skips steps 4 through 7.
At a turn end, the hook uses the procedure below in place of steps 4 through 8.
For other prompts, the hook ignores leading white space.
It treats a prompt as generated if a line starts with `Sender native id:` or the prompt starts with a known prefix.
`GENERATED_PREFIXES` in `src/hook/constants.rs` lists these prefixes.
Generated prompts and SessionStart preserve quiet time. Only a user prompt starts quiet time.

The deadline counts milliseconds since the Unix epoch. The hook adds the quiet period from `send.conf` to the current time.
A producer or test producer uses `producer_batch_minutes`. Other members use `session_batch_minutes`.

Claude replaces the hook process with `wait claude <mailbox ID> <process ID>`.
Codex starts `wait codex <mailbox ID> <process ID> <limit milliseconds> <retry milliseconds>` in a separate process group.
The hook multiplies `size.short.seconds` from `waits.conf` by 1000 to get the limit in milliseconds.
It sets the retry delay to twice that limit.
The Codex waiter reads the account folder and conversation from the staff row before each signal.
Without a usable row, it records nothing and waits for a staff or mailbox rename.
It uses `/dev/null` for standard input, output and error.

## Turn end for members with a waiter

1. Take the mailbox lock.
2. Empty `turn` if it exists.
3. Read `signaled`. A missing file or a symbolic link counts as an empty file.
4. Keep only names that still identify regular files in `new/`.
5. At Claude `Stop` only, change each plain name to `NAME again`.
6. If names remain, rename `.hook-signaled` to `signaled` with the remaining records.
7. Release the lock.
8. At `Stop` only, start the waiter.

The rename wakes the waiter and starts a new period for unread mail.
The hook preserves quiet time, the pause and all other signal states.
The waiter records `NAME twice` after the second signal.
Codex preserves the first signal because its queue can still hold it.

## Invariants

- The mailbox lock prevents two prompts from writing the same temporary file at the same time.
- The hook uses mode `0600` and `O_NOFOLLOW` for both temporary files.
- A rename replaces a symbolic link at the destination and leaves its target alone.
- The waiter uses its own temporary file, `.signaled`.
- Only worker prompts and tool events can write standard output. Only the Claude waiter can return status 2.

## Limits and gotchas

Claude Code runs `Interrupt` instead of `Stop` when you press Esc.
On an API error, Claude Code runs `StopFailure` instead of `Stop`.
Codex 0.180.0 runs `Interrupt` instead of `Stop` on an interrupt.
Codex also skips `Stop` when a turn ends with an error.
A Codex error can leave the record full until another turn ends or the process exits.
During this time, the waiter sends no unread notice.
For workers, `send` omits `, not in a turn` and sends no notice to the director.
The next prompt delivers the saved mail.

A signal after `/clear` can reach the old conversation before the staff row changes.
The next user prompt permits another signal for unread mail.
The waiter writes `signaled` without the mailbox lock.
If it writes between the read and the rename at Stop, a message can receive a third signal.
A scan that spans Stop can erase `again` until the next Stop, but its signal wakes the agent to read another batch.
If the reader moves mail between the check and the rename, the waiter drops the stale line on its next write.
If the waiter saves `signaled` during a reset, unread mail can miss a second signal until the next reset.
For members with waiters, settings errors and errors writing `turn` or the deadline do not change the prompt reset rules.
The hook reports file errors on standard error.
At `Stop`, a mailbox open or turn record error prevents the signal update.
At a prompt or `Stop`, these file errors do not prevent the waiter start.
At `Interrupt` or `StopFailure`, the hook returns status 1 on a file error.
For a settings fault, the hook identifies the caller by the agent family and the session ID in the event.
For a main prompt, start or stop, it sends the notice even if the conversation has no mailbox.
An invalid event or a missing agent prevents the notice. The next eligible command can send it.
For members with waiters, Claude reports the fault and starts the waiter without a new quiet time.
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
