# cargo-courier waiter

## What it is

One waiter signals due mail for one mailbox. It starts before the settings reader and the other commands.

```text
cargo-courier wait claude <mailbox ID> <process ID>
cargo-courier wait codex <mailbox ID> <process ID> <seconds>
```

Use a nonempty mailbox ID without a slash. The names `.` and `..` are invalid.
Give the Codex command a time limit in whole seconds above zero.

## How it works

The waiter creates missing folders with mode `0700` under the state folder. Each mailbox uses `mailboxes/<ID>/`.

| Mailbox path | Use |
| --- | --- |
| `waiter.lock` | The waiter uses `F_SETLK` for an exclusive POSIX lock on the whole file without waiting. The file stays in place. |
| `new/<time>-<priority>-<ID>` | Time in milliseconds since 1970. The message ID is a version 7 UUID. The waiter ignores names that `read` rejects. |
| `quiet-until` | One decimal time in milliseconds. A missing, unreadable or damaged file gives no delay. The waiter ignores symbolic links. |
| `signaled` | One name per line with an optional signal state. Before each signal, the waiter writes `.signaled` and renames it to `signaled`. |

If another waiter holds the lock, a Claude waiter exits immediately.
A Codex waiter checks the holder's command line. It exits if the holder watches the same Codex process.
Otherwise, it retries every 100 ms for up to 60 seconds. It exits immediately if its own Codex process ends.

The waiter watches renames into the mailbox and `new/` before it scans. It lists `new/` before it reads `quiet-until`.
The waiter and `read` use the same rule for the due time of each message.

- Urgent mail uses the time in its name.
- Routine mail uses the later of that time and `quiet-until`.
- The waiter checks the staff record for due routine mail that can receive a first or second signal. A matching row with a non-null `paused` value holds this mail.
- A missing file or row permits delivery. An unreadable or damaged file holds routine mail. The pause and the Codex account check share one watch on the staff folder.

The waiter polls inotify and the process descriptor of the agent until the next due time. Without a deadline, it waits for an event.
Before it waits for mail, the waiter collects the read-only ranges of the program and its libraries.
It checks that the mapping has no private copied page in memory or in swap.
Both `Anonymous` and `Swap` must be zero in `/proc/self/smaps`.
The waiter frees the text of `smaps` and calculates the timeout.
It releases the clean ranges in one loop, with the program code last, then calls `poll`.
After an interruption, it calculates the timeout again and retries without releasing pages.
The waiter skips page release during retries for `waiter.lock`.

### Signals

The waiter reads these lines from `signaled` for mail still in `new/`.

| Line | Meaning |
| --- | --- |
| `NAME` | The waiter sent one signal. |
| `NAME again` | Claude Stop permits a second signal. |
| `NAME twice` | The waiter sent two signals. |

The waiter ignores malformed lines. It omits stale names on the next write.
The same due time, quiet time and pause rules apply to both signals.
If other mail triggers a write, a message that must wait keeps its `again` state.
A user prompt, a generated prompt or `SessionStart` clears all signal states, except for Codex `SessionStart` with source `startup`, `resume` or `clear`.
After archiving mail, `read` also resets signals if a batch limit leaves names on the due list.

The count includes first and second signals in this batch. For example, two messages give this line.

```text
2 messages wait for you from other agents of your user. Run this shell command now: cargo-courier read
```

Claude receives the line on standard error. Both waiters check the agent before they record a signal.

Codex Stop starts a missing waiter and preserves the signal record.

1. The waiter takes the exclusive lock on `codex-signal.lock` in the state folder.
2. It checks the owner and reads the current staff row through a buffered reader.
3. It scans again under the lock to check the pause after the account lookup.
4. It checks the owner again before it records the due mail.
5. It sets `CODEX_HOME` for the child to the `home` of the row.
6. It runs `codex queue --thread <current_session> --message <line>` from `PATH` under the same lock.

The waiter needs a unique Codex row with a home folder and a conversation in a valid staff file.
Without that row, it records no names and sends no signal.
It checks again after it starts the staff folder watch to cover a concurrent rename.
It releases the signal lock before it waits for a staff or mailbox rename.

| Status | Meaning |
| --- | --- |
| 0 | The agent ended before or after startup. Claude found the lock busy. Codex already has a waiter or the 60-second limit expired. |
| 2 | Claude has due mail. |
| The failure status of the program | An argument or waiter error. Standard error gives one line if the pipe remains open. |

## Invariants

- The waiter never reads, moves or removes message bodies. It keeps earlier signaled names still in `new/`.
- A pause check error leaves routine mail pending. It cannot block due urgent mail.
- Another program can query `waiter.lock` with `F_GETLK` without taking the lock. Do not use `flock` on this file.
- The waiter avoids symbolic links at `quiet-until`, `signaled` and `.signaled` because closing another descriptor for `waiter.lock` releases the lock.
- No child inherits the waiter lock. The Codex child does not inherit the signal lock. It has no input or output. The kernel sends it SIGKILL if the waiter ends.

## Limits and gotchas

A signal after `/clear` can reach the old conversation before the staff row changes.
The next user prompt permits another signal for unread mail.
The waiter needs Linux and inotify. It stops and collects a command that exceeds its limit.
A failed command gives one error line. The waiter continues without a retry. The mail stays in `new/`.

## Why it is this way

The hook writes the quiet time before later mail arrives. Reading it after the list protects that mail.
The second scan accounts for changes during lock contention. If the owner ends during the wait, the next waiter can still signal the mail.
