# cargo-courier waiter

## What it is

One waiter signals due mail for one mailbox. It starts before the settings reader and the other commands.

```text
cargo-courier wait claude <mailbox ID> <process ID>
cargo-courier wait codex <mailbox ID> <process ID> <limit milliseconds> <retry milliseconds>
```

Use a nonempty mailbox ID without a slash. The names `.` and `..` are invalid.
Specify the command limit and retry delay in whole milliseconds above zero.
The hook converts `size.short.seconds` to milliseconds for the command limit.
It sets the retry delay to twice that limit.

## How it works

The waiter creates missing folders with mode `0700` under the state folder. Each mailbox uses `mailboxes/<ID>/`.

| Mailbox path | Use |
| --- | --- |
| `waiter.lock` | The waiter uses `F_SETLK` for an exclusive POSIX lock on the whole file without waiting. The file stays in place. |
| `new/<time>-<priority>-<ID>[-<mark>]` | Time in milliseconds since 1970. The message ID is a version 7 UUID. The waiter ignores names that `read` rejects. |
| `quiet-until` | One decimal time in milliseconds. A missing, unreadable or damaged file gives no delay. The waiter ignores symbolic links. |
| `signaled` | One name per line with an optional signal state. The waiter writes `.signaled` and renames it to `signaled`. |
| `signal-notice` | The ID of the urgent notice for a continuous Codex queue fault. Success empties this file. |

If another waiter holds the lock, a Claude waiter exits immediately.
A Codex waiter checks the holder's command line. It exits if the holder watches the same Codex process.
Otherwise, it retries every 100 ms for up to 60 seconds. It exits immediately if its own Codex process ends.

The waiter watches renames into the mailbox and `new/` before it scans. It lists `new/` before it reads `quiet-until`.
The waiter and `read` use the same rule for the due time of each message.

- Urgent mail uses the time in its name. A later pause does not change the priority.
- During a pause, `send` saves new mail from agents and programs for the paused agent as routine mail.
  With `--during-pause`, mail for a paused agent becomes urgent and gets an immediate signal.
  Mail to workers keeps its priority.
  Paused senders receive unread notices as routine mail. Paused directors receive notices about unread worker mail as routine mail.
  Other service notices keep their priority.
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
During a pause, `read` prints only due urgent mail or `No due mail.`
If routine mail waits, it adds the count of all routine messages.
The reset for a partial batch still clears all records.
Otherwise, when a pause holds routine mail, `read` removes only routine records.
It keeps urgent names and states. It replaces `signaled` only if it removes a routine record.
After the pause, the waiter can signal due routine mail again, even if it sent two signals before the pause.

The count includes first and second signals in this batch. For example, two messages give this line.

```text
2 messages wait for you from other agents of your user. Run this shell command now: cargo-courier read
```

Claude receives the line on standard error. The Claude waiter records names before it writes the line.

Codex `Stop` preserves signal states and renews the record for unread mail.
If the hook cannot open the mailbox or empty `turn`, `Stop` skips renewal for both families.
A turn record error at a prompt or `Stop` does not prevent the waiter start.

1. The waiter takes the exclusive lock on `codex-signal.lock` in the state folder.
2. It checks the owner and reads the current staff row through a buffered reader.
3. It scans again under the lock to check the pause after the account lookup.
4. It checks the owner again before it signals Codex.
5. It sets `CODEX_HOME` for the child to the `home` of the row.
6. It runs `codex queue --thread <current_session> --message <line>` from `PATH` under the same lock.
7. On success or timeout, it records the names under the lock.
8. It releases the lock before it sends a notice or waits.

A successful command clears the notice mark for this mailbox. A failed record ends the waiter with an error.
If the command fails to start or exits with an error, the waiter records no names.
It waits for the specified retry delay before the next scan. For a 30-second limit, the hook sets a 60-second delay.
During the delay it releases clean pages and polls only the agent descriptor. New mail cannot shorten the delay.
The next scan excludes mail that the agent read. Retries end when the command succeeds, the mail leaves or the agent ends.
If the command exceeds its limit, the queue may already have accepted the signal. The waiter records the names without a retry.

A command error or timeout causes one urgent notice per continuous fault.
The waiter loads the settings and staff for the notice only if the mark has no notice ID.
The holder of the alert duty (`courier.alert.duty`) gets no notice about its own mailbox.
A notice error goes to standard error. The waiter continues.

The waiter needs a unique Codex row with a home folder and a conversation in a valid staff file.
Without that row, it records no names and sends no signal.
It checks again after it starts the staff folder watch to cover a concurrent rename.
It releases the signal lock before it waits for a staff or mailbox rename.

| Status | Meaning |
| --- | --- |
| 0 | The agent ended before or after startup. Claude found the lock busy. Codex already has a waiter or the 60-second limit expired. |
| 2 | Claude has due mail. |
| The failure status of the program | An argument or waiter error. Standard error gives one line if the pipe remains open. |

## Unread notices

When no signal is due, the waiter checks names in any signal state that still wait in `new/`.
It excludes IDs in `unread-notices`. Without a candidate, it sets no notice timer.
The recipient needs a staff ID and a live process. A turn record with a live process ID prevents a notice and its timer.

Only then does the waiter load settings for this check. It reads the staff file after the settings.
The recipient needs one active staff row without a pause.
Without such a row, the waiter sets no notice timer and watches the staff folder for a rename.
A settings fault uses the existing one-time settings notice.
The waiter sets no notice timer and continues to signal mail. A rename permits another check.
The period uses `stall_alert.minutes` from `waits.conf`.
It starts at the modification time of `signaled`. The waiter uses the current time for a future timestamp.
An observed end of a pause starts a new period.
The earliest mail or notice deadline controls the poll.

After the period, the waiter takes the reader lock and the lock on `unread-notices`.
It checks the staff row, the turn and the signal time again before the first notice.
It checks the agent process before each message.
The waiter marks program mail, mail to self and mail from missing or removed senders without a notice.
For each other message, it saves a notice in the sender's mailbox before it marks the ID.
The notice keeps the original priority unless the sender is a paused agent.
A paused agent receives the notice as routine mail. The waiter holds it until the pause ends.
A worker receives the notice with the original priority even during a pause.
A stop between these writes can cause a duplicate.
A failed delivery leaves the ID unmarked. The waiter retries after a full period.
The waiter prints no error for this check. Claude uses standard error as the text of its next signal.
The check starts no process. The waiter keeps no staff data, settings or message text while it sleeps.

## Invariants

- The waiter never moves or removes messages. It keeps earlier signaled names still in `new/`.
- A pause check error leaves routine mail pending. It cannot block due urgent mail.
- Another program can query `waiter.lock` with `F_GETLK` without taking the lock. Do not use `flock` on this file.
- The waiter avoids symbolic links at `quiet-until`, `signaled` and `.signaled` because closing another descriptor for `waiter.lock` releases the lock.
- No child inherits the waiter lock. The Codex child does not inherit the signal lock. It has no input or output. The kernel sends it SIGKILL if the waiter ends.

## Limits and gotchas

A signal after `/clear` can reach the old conversation before the staff row changes.
The next user prompt permits another signal for unread mail.
The waiter needs Linux and inotify. It stops and collects a command that exceeds its limit.
If the waiter stops after the queue accepts the signal but before the record write, a later waiter can repeat the signal.

## Why it is this way

The hook writes the quiet time before later mail arrives. Reading it after the list protects that mail.
The second scan accounts for changes during lock contention. If the owner ends during the wait, the next waiter can still signal the mail.
