# cargo-courier

Agents and programs can send local mail to agents with `cargo-courier`.
Each staff ID has one mailbox. Mail stays there when the member changes sessions.
The program does not start a session or send mail to another machine.

## Commands

```text
cargo-courier send --to NAME [--program VALUE [--key KEY [--repeat-minutes N]]] [--urgent] [--human] [--during-pause] [--text TEXT]
cargo-courier read
cargo-courier status ID
cargo-courier status --key KEY --program VALUE --to MEMBER
cargo-courier --help
cargo-courier --version
```

For a missing or unknown command, the program prints the `REFUSED` reason and then the usage text on standard error.
It leaves standard output empty and exits with code 2.

### Send

1. Give a current name, a former name, `staff:<id>`, `session:<uuid>` or `codex:<uuid>` with `--to`.
2. Supply the message with `--text` or on standard input.
3. Check the result and keep the message ID.

Names ignore letter case. Use a lower-case UUID with hyphens for a conversation.
A conversation address selects the mailbox of its current staff member.
An unknown address stops the command. An ambiguous address lists the candidates.
For a current or former name, the command considers members who are not workers first.
If only workers match, a name selects your worker or a worker with the same director as you.
A program has no unit, even when an agent starts it. A bare name cannot select a worker for a program.
Use `worker:<unit>/<worker>` to select a worker by director name and worker name.
You can also use a worker's staff ID or conversation address.
The program checks the machine of the director. Use `send.py` for another machine.

Without `--text`, use a pipe or redirect a file. The command refuses a terminal as standard input.
With `--text`, the command checks once for data on standard input.
If data is ready, the command refuses both sources.
An empty pipe, a terminal, a closed input or the end of a file permits `--text`.
The check does not wait for later data.

```sh
cargo-courier send --to reviewer --text 'The build is ready.'
printf '%s\n' 'The build is ready.' | cargo-courier send --to reviewer
```

The body must contain UTF-8 text with at least one nonblank character.
The size check includes final line endings. A successful inline send omits final CR and LF characters.

Use `--program VALUE` once to send mail from a program.
Give a name or a file path such as `"$0"` in a shell or `__file__` in Python.

```sh
cargo-courier send --program night-check --to reviewer --text 'The checks passed.'
```

Both `send` and `status` use the last part of the path.
For `__main__.py`, they use the folder name. A bare `__main__.py` uses the working directory name.
Neither command opens the program file, follows links, saves the path or prints it.

The command removes the last extension once. It then changes a wrapper name such as `.tool-wrapped` to `tool`.
It converts letters to lowercase. For example, `bin/Night-Check.py` gives `night-check`.
The result must contain 1 to 48 characters from `a` to `z`, `0` to `9`, `-` and `_`.
The command reserves only `user` and `cargo-courier`.

If the name matches a current or former staff name, the command adds `-program` once.
The check ignores letter case and includes workers, removed members and members on other machines.
The suffix can extend the name beyond 48 characters. A second match gives `REFUSED`.
Mail, notices, repeat checks and key searches use the final name.

`send` checks `CODEX_THREAD_ID` first. If it is absent or empty, the command checks `CLAUDE_CODE_SESSION_ID`.
An invalid ID causes `REFUSED` even with `--program`. Without an ID, only a program can send mail.
For a valid program with an invalid ID, the holder receives a failure notice without a conversation.
The command refuses a missing, repeated or reserved program value before any write.
After a successful settings load, it clears the settings mark before it reads the staff record.
If the name with `-program` still matches a staff name, `send` cannot name the sender of a failure notice.
Linux sends the reason and text to the system journal. The separate settings notice still applies.

| Caller | Sender name | Sender native ID |
| --- | --- | --- |
| Agent | Staff name or conversation address | Conversation address |
| Program without an agent | `night-check` | `unavailable (a program wrote this message)` |
| Program that an agent started | `night-check, started by <agent>` | Conversation address of the agent |

`<agent>` uses the staff name or the conversation address if the agent has no staff row.
For program mail, `read` prints `Reply to: unavailable` in single messages and groups.

`--urgent` or the exact prefix `URGENT:` makes the message urgent.
For a director, the prefixes are `URGENT:`, `FAULT:`, `OUTAGE:` and `BLOCKED:` in any letter case.
The prefix must start at the first character. All other messages have routine priority.
For a paused agent, `send` saves new mail from agents and programs as routine mail.
This rule also applies to an urgent prefix, `--urgent` and `--human`.
Any value of `paused` in the staff row except `null` means a pause. A missing field means no pause.
The waiter signals this mail only after the pause and the usual delay end.
A key still limits repeats. The urgent repeat guard does not apply.
Mail to workers and earlier messages keep their priority.
Paused senders receive unread notices as routine mail. Paused directors receive notices about unread worker mail as routine mail.
Other service notices keep their priority.

Use `--during-pause` for a message about the pause itself or an announcement from the user.
For a paused agent, this option makes mail urgent and due immediately, with or without `--program`.
Urgent mailbox limits and key checks still apply. The input limit and failure notices use the original priority.
For a paused agent, the option also skips the urgent repeat guard.
The option has no effect for workers or agents without a pause.

Urgent mail and all worker mail are due immediately.
Routine mail for other recipients waits for their quiet period.
A producer or test producer uses `producer_batch_minutes`. Other members with a quiet period use `session_batch_minutes`.
If routine mail already waits for a future time, the new message uses the earliest such time.

Agents can send up to `courier.message.body_bytes` bytes.
The input limit for a program is the larger of the inline limit and the mailbox byte limit for the original priority.
The mailbox checks the key before it checks capacity.
For 128 KiB or more, use standard input. Linux limits the size of each command argument.

Above `courier.message.body_bytes`, the command saves the exact program text in `text/<message ID>.txt` in the recipient's mailbox.
The body shows up to 200 characters of the first line, a blank line and the file location.
For example, the last line has this form.

```text
The full text has <n> bytes: <absolute path>
```

The command keeps the file after `read`. The file does not count toward mailbox capacity.
The urgent repeat guard cannot match long texts because each body has a different path.
Use a key to hold repeats of long texts.

Use `--key KEY` with `--program VALUE` to identify a delivery.
Use 1 to 256 Unicode characters without control characters.
The command checks both priorities in the recipient's `new/` and all date folders in `read/`.
It opens only files with a matching mark and checks the full program name and key.
The body and the conversation that started the program can differ.

Use `--repeat-minutes N` only with a key. The same number limits apply as for `session_batch_minutes`.
The command counts an ID only if its time differs from the current time by less than N minutes.
It skips archive dates before the day before the local start date.
For a match, the command prints the following line with the smallest matching ID and returns 0.

```text
HELD: <message ID> for <recipient> has the same key
```

This check precedes mailbox limits and applies even with `--human` or `--during-pause`.
A match saves nothing, sends no signal or notice and leaves full mailbox marks unchanged.

Without a key, the repeat guard counts urgent copies from the same sender with the same body in the configured window.
The guard counts each program by name across all conversations. It counts the starting agent separately.
The count includes archived copies and the proposed message.
At `repeat_count`, the command prints `HELD`, saves no message and returns 3.
Use `--human` to permit this copy. All other checks still apply.
The guard counts the saved copy on later sends.

For agent mail, a full mailbox causes a refusal and one urgent notice per priority to the alert duty holder.
The notice identifies the recipient, priority and limit.
A successful store empties only the mark for its priority in that mailbox.
If a store and a refusal overlap, there can be one extra notice or no notice for that refusal.
A full mailbox of the duty holder causes no notice. A notice never causes another notice.

On `REFUSED` or `FAILED`, `send` tries to send the reason and text to the alert duty holder for a valid program.
Older versions with key support move failure notices with a key to `damaged/`.
The notice keeps the priority, key and repeat time. It replaces the full mailbox notice.
The separate settings notice still applies. Neither notice mark blocks the program failure notice.
For long text, the notice gives the path to the complete file in the holder's mailbox.
Only text above both limits gets a warning and an excerpt within the inline limit.
During a settings fault, the inline limit is 16,384 bytes. The upper limit is 262,144 bytes.

The answer keeps its exit code and adds `. The text is in the mail of <holder>: <ID>`.
Within the repeat window, the same program, key and `--to` address give the first notice ID.
A different address gives a separate notice.
Without a key, each failure gives a notice. A `HELD` send gives none.

If the command cannot create or deliver the notice, Linux uses the system journal.
The answer adds `. The text is in the system journal`. The phone alert does not change the answer.
Other systems and Linux journal errors send the reason and text to standard error.
If this write fails, the answer adds `. The text is lost`.
A program that never runs, a stopped program and a wrong command line give no failure notice.

When the command saves the original mail, it prints one line.

```text
SAVED: <message ID> for <current staff name>, due <YYYY-MM-DD HH:MM zone label>[, not live][, waits for the end of the pause]
SAVED: <message ID> for <worker name>, due <YYYY-MM-DD HH:MM zone label>[, not in a turn]
```

The name comes from the staff record, even when the address uses a former name.
The due time uses the configured time zone.
For a paused agent, `send` adds `, waits for the end of the pause` unless you use `--during-pause`.
For a worker, `send` adds `, not in a turn` if the mailbox lacks a live agent process ID in `turn`.
It then notifies the director unless the director sent the mail or the worker started the program that sent it.
The program that starts the run must start the worker or tell the director.
Workers receive no signals.

For other members on Linux, a running waiter signals the recipient when mail is due.
Without a waiter, only an urgent message makes `send` signal a Codex agent directly.
Routine mail without a waiter always gives `, not live`.
The staff row must supply the Codex home folder and current thread.
On Linux, `send` omits `, not live` when it finds a waiter, finds no new due mail in the direct scan, or signals Codex.
A closed Codex agent can receive a direct signal in its queue. It reads the mail when it opens.
If the queue accepts the signal, `send` omits `, not live`.
In all other cases, including on other systems, `send` adds the suffix.
A signal error goes to standard error. The message stays saved and the command returns 0.
`SAVED` means the message is complete in the mailbox. The program does not wait for the disk.
In the first seconds after `SAVED`, a power failure or system crash can lose the message or leave an empty file in `new/`.
`read` reports the path of an empty file on standard error and continues with the next message.
The command gives no read receipt.
If the result write fails, the command writes `SAVED`, the ID and the error to standard error.
The message remains in the mailbox and the command returns 0. Do not send the message again.

### Read

`read` takes no options. It needs a conversation that matches a staff row.
A nonempty `CODEX_THREAD_ID` must identify one staff member.
If `CODEX_THREAD_ID` is absent or empty, `read` uses `CLAUDE_CODE_SESSION_ID`.
If the variables identify different members, the error names both.
An identity error stops the command before it prints or moves mail.

During quiet time or a pause, `read` prints only due urgent mail.
It leaves routine mail unchanged in `new/`, including mail from before the pause.
With no due urgent mail, it prints `No due mail.`
During a pause, it adds a final line if any routine mail waits.
The line counts all routine messages, including those due later.
For one message, it prints `1 message waits for the end of the pause.`
For more messages, it prints `N messages wait for the end of the pause.`
After the pause, the next `read` delivers due mail as usual.
A pause does not affect a worker's `read` or hook.

The command orders due mail by the time in the file name, then by message ID.
Before the first message, it prints `Mail from other agents of your user:` and a blank line.
This introduction does not count toward the byte limit.
It prints one message or a group. The group heading names each staff ID once, even across conversations.
Each entry shows the sender and the local send time.
`Delivery ID:` gives the message ID.
`Reply to:` gives `staff:<id>` for a staff sender and `unavailable` for other senders.
A line that imitates a notice label gets a quotation mark (`> `) before it.

The first message always fits. The count and byte limits apply when the command adds another message.
The byte limit counts the group text, including labels.
With no readable due mail, the command prints `No due mail.`
For each file error, the command reports the operation, path and cause on one line of standard error.
It continues with the next message. An unreadable or damaged file takes no place in the batch.
If the command cannot read or move a file, it leaves that file in `new/`.
A later read can print a message again if the move failed.
An error in one mail file alone gives exit code 0. A mailbox error stops the command.

The command archives the messages it printed after it writes and flushes the output.
On Linux, `read` resets signals after archiving mail if a batch limit leaves names on the due list.
Otherwise, when a pause holds routine mail, it clears only routine signal records.
It keeps urgent signal records even if an archive move fails.
It moves invalid or oversized mail to `damaged/` under the original name.
The same rule applies when the ID, priority or recipient does not match.
The error gives the new path and cause. A successful move frees mailbox capacity.

### Status

Use `cargo-courier status ID` with the version 7 UUID from `SAVED`.
The command checks file names without opening messages or creating folders.
It changes no mailbox. With valid settings, it empties the existing `settings-notice` mark.

| Result | Meaning |
| --- | --- |
| `WAITS: <ID>, due <time>` | The message waits in a mailbox. |
| `READ: <ID>, <date>` | The reader archived the message on this local date. |
| `UNKNOWN: <ID>` | No mailbox contains the message. |
| `UNKNOWN: <ID>, damaged` | The reader moved the message to `damaged/`. |

A malformed ID gives `REFUSED`.

Use `cargo-courier status --key KEY --program VALUE --to MEMBER` to find the newest delivery of a program key.
Supply all three options. Omit the ID and `--repeat-minutes`.
The command uses the same key, program and address rules as `send`.
A `staff:<id>` address still works after the member leaves the staff file.
An unknown name gives `REFUSED` and exit code 2.

The command checks only this mailbox. It changes no file or folder.
It returns `WAITS` or `READ` with the highest matching ID and exit code 0.
If both folders contain this ID, it returns `READ`.
Without a match, it prints `UNKNOWN: no message with this key` and returns 2.
This includes missing mailboxes and mail in `damaged/`.

### Hook

Use `cargo-courier hook` for Linux hook entries. It reads one JSON object from standard input.

| Agent | Events |
| --- | --- |
| All Claude Code and Codex members | UserPromptSubmit, Stop, Interrupt |
| Claude Code and Codex workers | PostToolUse, PostToolUseFailure |
| All Claude Code members | StopFailure |
| Members with a waiter | SessionStart |

Codex needs the `Stop` entry for all members.

The hook ignores events with a non-null `agent_id`.
At each prompt, the hook tries to write the agent process ID to `turn` before any signal reset or waiter start.
At `Stop`, `Interrupt` and `StopFailure`, the hook tries to empty the record.
`Interrupt` and `StopFailure` start no waiter and send no notice to the director.

A tool event checks settings only when the worker has mail.
A settings fault triggers a notice. Valid settings clear the notice mark.
For workers, prompts and tool events return mail in `hookSpecificOutput.additionalContext` or print nothing if no mail waits.
The JSON output fits in 10,000 bytes. A single large message gives its header and archive path.
`Stop` skips unread mail from programs that this worker started in its current conversation.
For each other unread message, it notifies the director unless the director already got a notice.
The worker hook starts no waiter and never holds the turn.

For other members, only a user prompt starts quiet time. The hook then resets mail signals.
Generated prompts and `SessionStart` reset signals and preserve quiet time.
A waiter signal preserves both.
For Codex `SessionStart` with source `startup`, `resume` or `clear`, the next prompt handles signals and starts the waiter.
If the hook cannot update `turn`, it reports the error and still starts the waiter at a prompt or `Stop`.
A prompt still follows its signal reset rules. At `Stop`, the hook skips the signal update after this error.
A successful Claude `Stop` update permits one more signal for unread mail that received one signal.
For Codex, `Stop` preserves signal states and starts a missing waiter.
The hook uses the agent family and the event session ID for settings notices.
The hook starts a waiter at a prompt, an eligible start or a normal stop.

### Wait

Only the hook starts `cargo-courier wait`. It runs beside one agent on Linux.
The Claude form is `cargo-courier wait claude <mailbox ID> <process ID>`.
The Codex form is `cargo-courier wait codex <mailbox ID> <process ID> <limit milliseconds> <retry milliseconds>`. Both forms exit when the agent ends.
Before each signal, the Codex waiter reads the account folder and conversation from the staff row.
Without a usable row, it records no signal and waits for a staff or mailbox rename.
After `/clear`, a signal can reach the old conversation before the staff row changes.
The next user prompt lets the waiter signal unread mail again.
Before it waits for mail, the waiter releases clean pages of the program and its libraries.
It releases the program code last, just before `poll`.
When mail is due, the waiter wakes a Claude session or queues a message for Codex.
Quiet time and a pause delay routine signals. Urgent signals ignore both.
The hook converts `size.short.seconds` to milliseconds for the command limit.
It sets the retry delay to twice that limit.
The Codex waiter records the names after the queue command succeeds.
If the command cannot start or returns an error, the waiter records no names.
It scans again after the retry delay and retries for unread mail until success or agent exit.
If the command exceeds its limit, the queue may already have the signal.
The waiter records the names and skips the retry.

The waiter sends one urgent notice per continuous fault to the holder of `courier.alert.duty`.
It skips the notice if that holder owns the affected mailbox.
The `signal-notice` mark in that mailbox prevents duplicate notices. A successful queue command clears the mark.

For `wait`, exit code 2 wakes Claude and exit code 1 indicates an error.

### Unread mail

After a signal, the waiter checks for unread mail when the live recipient has no active turn record.
The period starts at the last signal or the observed end of a pause, whichever comes later.
At turn end, the period restarts if the hook renews `signaled`.
After `stall_alert.minutes`, `cargo-courier` sends one notice to the sender.
The notice keeps the original priority unless the sender is a paused agent.
A paused agent receives the notice as routine mail. The waiter holds it until the pause ends.
A worker receives the notice with the original priority even during a pause.

> <recipient name> did not read your message <message ID> within <N> minutes after the last signal. <recipient name> is still running. The message still waits. You get this line only once.

The line uses `1 minute` for one minute.
The waiter skips program mail, mail to self and senders without an active staff row.
A routine notice joins any routine mail that already waits for the sender. The sender receives them together.
If a turn, pause or read starts while the timer runs, the waiter wakes once more and sends no notice.
If the prompt hook cannot write the turn record, the sender can receive a notice during a turn.
The notice starts no worker.
A full mailbox causes a retry after another full period.

Limits

- A Codex error ends a turn without a hook. No line comes until a later turn ends.
- If a Claude signal starts no prompt, no process counts the minutes.
- With one or two minutes, Codex compaction before the prompt hook can cause a false notice.
- A second signal starts the period again for all unread mail.
- Without `Interrupt` and `StopFailure`, an interrupt or Claude error prevents a notice until the next normal turn end.
- Another tool's `Stop` hook can send the agent back to work. A notice can arrive during that turn.
- Codex can start a turn without the prompt hook, for example after a result from its own helper. That turn has no record. A notice can arrive during that turn.

### Exit codes for send, read and status

| Code | Meaning |
| --- | --- |
| 0 | The command succeeded. This includes `HELD` for a matching key. A saved message keeps this code even if the result write fails. |
| 1 | A disk or system error stopped the command. A failed send prints `FAILED:`. |
| 2 | The command lacks valid input, settings or mailbox capacity. A refused send prints `REFUSED:`. This code also applies to `UNKNOWN`. |
| 3 | The urgent repeat guard held a message without a key. |

## Files

The staff record is `$STAFF_FILE` or `~/.local/state/staff/staff.json`.
It must contain JSON with `schema` equal to 2 and a `rows` array.
The maximum size is 16,777,216 bytes. The program reads the record directly.

Each row has an `id`, a `name` and a `kind`.
A worker row gives the staff ID of the director in `parent`.
The program also uses `former_names`, `current_session`, `family`, `home` and `duties`.
It checks `launch_folder.machine`, `worktree.machine` and `doc.machine` in that order.
The first machine must match a local alias or host for a normal send.
An alias must match exactly. The command compares host names by the part before the first dot.

The state root is `$XDG_STATE_HOME/cargo-courier`.
If the variable is absent, empty or relative, the root is `~/.local/state/cargo-courier`.
The state root can be a symbolic link to a directory.
The program creates directories with mode 0700 and files with mode 0600.

```text
mailboxes/<staff ID>/
    lock
    full-notice-routine
    full-notice-urgent
    signal-notice
    turn
    unread-notices
    damaged/<due>-<priority>-<message ID>[-<mark>]
    tmp/<unique ID>
    text/<message ID>.txt
    new/<due>-<priority>-<message ID>[-<mark>]
    read/<YYYY-MM-DD>/<due>-<priority>-<message ID>[-<mark>]
settings-notice
```

The due time counts milliseconds since the Unix epoch.
The priority is `routine` or `urgent`. The message ID is a version 7 UUID with the RFC 4122 variant.
Only messages with a key have a mark. It has 16 lowercase hexadecimal digits.
The mark uses 64-bit FNV-1a over the UTF-8 program name, one zero byte and the UTF-8 key.
For a failure notice, the mark uses the sender name without the final `, started by <agent>` suffix.
The sender name starts with `cargo-courier, started by <program> for <address>`.
The command shortens addresses over 200 characters and addresses with control characters or `, started by `.
For these addresses, it uses `for: <prefix>…<hash>` with the FNV-1a hash of the complete address.
Older versions ignore this file name and cannot read the message.
The archive date uses the time zone of the reader at the time of the read.
Files with other names in `new/` do not count as mail.
An interrupted write can leave a file in `tmp/`. The program never removes a file.

Each valid mail file contains one JSON object. Unknown fields make a message invalid.

| Field | Content |
| --- | --- |
| `id` | Message ID |
| `from` | Display name in `name` and sender facts in `identity` |
| `to` | Original address |
| `recipient` | Staff ID |
| `sent_at` | UTC time in RFC 3339 format |
| `priority` | Mail priority |
| `body` | Message text |
| `key` | Program key. The command omits this field for messages without a key. |

The identity has a `kind`. A `staff` identity has `staff_id` and `native_id`.
A `session` identity has only `native_id` with its kind.
Program mail uses `session` for a known conversation. Otherwise it uses `unavailable` with the reason `service_notice`.

## Phone alerts for undelivered program mail

If neither the recipient nor the alert holder receives program mail, `send` tries the journal and then standard error.
It also starts the phone command, even if both writes fail. Agent mail never starts this command.
If `send.conf` is unreadable or the command is missing or empty, there is no phone alert.
A fault in another setting does not prevent the alert.

For example, set `courier.alert.phone_command=~/bin/alert --channel mail`.
The command uses spaces between arguments. Only the first word expands a leading `~/`.
The program starts the command without a shell. It appends these arguments.

```text
--value program=NAME --value recipient=ADDRESS --value reason=TEXT
```

Each value occupies one argument with its key. Each value uses one line of at most 200 characters.
The phone reason names the key of a missing setting. It omits file and folder paths. The answer and the journal keep the full reason.
The command receives no message body. It uses null streams for input, output and errors.

The first fault sets `cargo-courier-phone-alert` in the runtime folder.
The program uses an absolute `$XDG_RUNTIME_DIR` or falls back to `/run/user/<uid>`.
Without a usable runtime folder, each fault gives an alert.
After it saves program mail or a failure notice, `send` checks the mark.
The mark stays until the alert holder has room for a notice of each priority.
For each priority, the message count must stay below its limit.
If mail of that priority waits, the mailbox also needs at least twice `courier.message.body_bytes` in free bytes.
Agent mail and `HELD` results leave the mark unchanged.

The text can reach the journal for another reason.
For example, a staff member can still use the program name after `send` adds `-program`.
If the holder has room, later saved program mail can clear the mark while the name conflict continues.
The next failure then gives a new alert.

A start error or an unsuccessful exit permits another attempt. A timeout keeps the mark.
Without a valid `size.short.seconds`, the program starts the command without waiting and keeps the mark.
The journal or standard error records command failures and a missing time limit.

## Settings

Add `courier.alert.phone_command` to `send.conf` before you install this version.
Each command that requires settings refuses to work without this line.

The commands `send`, `read` and `status` require the settings below.
`hook` reports a settings fault. Only a Claude member with waiter support can start a waiter without settings.
The waiter loads settings for eligible unread mail and for Codex queue fault notices.

Put the five UTF-8 files in `$CONF_DIR` or `~/.claude/config`.
Each file has a limit of 65,536 bytes. Each setting needs a line of the form `key=value`.
The first occurrence of a key wins.
A `key.host` line takes precedence over `key`.
Use the lower-case host name before the first dot.
A hash sign at the start of a line or after a space or tab starts a comment.
The program ignores section headings and unrelated lines.

Use whole numbers for counts and sizes. A positive integer can be at most 18,446,744,073,709,551,615.

| File | Key | Required value |
| --- | --- | --- |
| `send.conf` | `courier.message.body_bytes` | 1 to 16,384 inline bytes |
| | `courier.batch.messages` | 1 to 32 messages |
| | `courier.batch.bytes` | At least the body limit in bytes |
| | `courier.mailbox.routine_messages` | 1 to 512 messages |
| | `courier.mailbox.routine_bytes` | Positive number of file bytes |
| | `courier.mailbox.urgent_messages` | 1 to 512 messages |
| | `courier.mailbox.urgent_bytes` | Positive number of file bytes |
| | `courier.alert.duty` | Nonempty duty name |
| | `courier.alert.phone_command` | Nonempty command line for a phone alert |
| | `producer_batch_minutes` | At least 0.001 minutes, up to `jiff::Timestamp::MAX.as_millisecond() / 2` milliseconds |
| | `session_batch_minutes` | Same range as for producers |
| `send_repeat_guard.conf` | `window_seconds` | Whole seconds, at least 1 |
| | `repeat_count` | Whole number, at least 3 |
| `waits.conf` | `size.short.seconds` | Whole seconds for one Codex signal or phone alert, at least 1 |
| | `stall_alert.minutes` | Whole minutes before an unread notice, at least 1 |
| `user_zone.conf` | `zone` | Name of an available zone file, such as `UTC` |
| `machines.conf` | `aliases` | One or more machine aliases separated by spaces |
| | `<alias>.hosts` | One or more host names for each alias, separated by spaces |

The zone search checks `$TZDIR`, `/etc/zoneinfo` and `/usr/share/zoneinfo` in order.
The two priorities have independent limits. Each file in `new/` counts at its full size, including JSON and future mail.

### Settings notice

`send`, `read` and `status` stop at the first settings fault and report the file and cause.
`send` or `status` writes the fault once on standard output in the `REFUSED` line.
`read` writes the fault once on standard error.
For a missing or invalid setting, the error names the key.
On a settings fault, `send`, `read` and main prompt, start or stop hooks send one urgent notice to the holder of `courier.alert.duty`.
The same rule applies to worker tool events with mail and to the waiter check for eligible unread mail.
Duty selection skips rows with `worktree.state` equal to `removed` or `doc.state` equal to `wrapped`.
Other state values and missing states do not exclude a row.
If it cannot read that duty, it uses `message-owner-notices`.
During a settings fault, both notices use built-in limits of 8 messages and 262,144 bytes per priority.

The program writes `settings-notice` after it stores the notice.
A nonempty mark prevents another settings notice. A failed store leaves the mark empty and reports the error.
The next `send`, `read` or hook that reads settings tries again.
`status` never sends a settings notice.
With valid settings, `send`, `read`, `status ID` and hook events that read settings empty the mark under its lock.
When `wait` checks unread mail, it writes the mark after a settings notice and clears it after a successful settings load.
Helper events and tool events without worker mail skip the settings check.
They send no notice and leave the mark unchanged.

Settings and full mailbox notices use `cargo-courier, started by <sender>`.
An agent uses the staff name or the conversation address.
For a program, `<sender>` includes the name of the starting agent when available.
The notice keeps the conversation ID if available. It has no reply address.
If several rows claim the conversation, the settings notice uses the conversation address for the agent.
For an agent without a valid ID, the settings notice uses `cargo-courier, started by an unknown caller`.
The same rule applies if the name with `-program` still matches a staff name. In both cases the identity stays unavailable.
