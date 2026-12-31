# Local mail store

The program uses one mailbox per staff ID.
A new conversation for the same member can read mail that arrived during the previous conversation.
Agents and programs can send mail. The command checks `CODEX_THREAD_ID` first.
It uses `CLAUDE_CODE_SESSION_ID` only when `CODEX_THREAD_ID` is absent or empty.
An invalid ID causes `REFUSED`. A missing ID requires `--program VALUE`.
The option takes one value and can occur once.
Both `send` and `status` use `ProgramName` to derive the name from the value.
They do not open the program file, check its existence, follow links, store the path or print it.

1. Take the last part of the path.
2. For `__main__.py`, use `std::path::absolute` and take the name of the parent folder.
3. Remove the last extension once.
4. Remove the leading dot and the final `-wrapped` together from a wrapper name such as `.tool-wrapped`.
5. Convert letters to lowercase.
6. Require 1 to 48 characters from `a` to `z`, `0` to `9`, `-` and `_`.
7. Refuse the reserved names `user` and `cargo-courier`.

For a valid program with an invalid ID, the notice names the program without a conversation.
The command refuses a missing, repeated or reserved program value before any write.
After a successful settings load, it clears the settings mark before it reads the staff record.
The command compares the name with current and former staff names without regard to letter case.
This check includes workers, removed members and members on other machines.
On a match, the command adds `-program` once. The suffix can extend the name beyond 48 characters.
A second match gives `REFUSED`. The command cannot create a failure notice with that name.
Linux sends the reason and text to the system journal. The settings notice still applies.
Mail, group headings, notices, the repeat guard and key marks use the final name.
The sender uses the schema 2 staff record to resolve the address and identify the sender.
It uses the staff name for a known sender and the conversation address for a sender without a staff row.
A program without a conversation uses its own name and the identity kind `unavailable` with reason `service_notice`.
A program that an agent starts uses `<program>, started by <agent>` and the `session` identity with the conversation ID.
Programs never store a staff ID in the sender identity.
It checks the address, sender and body before it creates a mailbox.
Current and former names of members other than workers take precedence over worker names.
With `--text`, the program checks for a second body without waiting.
It compares the size and position of a regular file.
For pipes and sockets, `FIONREAD` gives the number of bytes available now.
The check consumes no bytes. Data that arrives later cannot affect the decision.

## Workers

A worker has kind `worker` or `test_worker`. Its `parent` gives the staff ID of its director.
A director can use a bare name for its own worker. A worker can use one for a worker with the same director.
A program has no unit, even when an agent starts it. A bare worker name causes a refusal with the address hint.
Use `worker:<unit>/<worker>` for another unit. Staff and conversation addresses also select workers.
A worker must still have a staff row. The machine check uses the director row.
All worker mail is due immediately. Mailbox limits still apply. The urgent repeat guard applies to urgent mail without a key unless the sender uses `--human`.
Workers use hook output without a waiter or a direct signal.

After publication, `send` checks the process ID in `turn`.
Without a live process, it appends `, not in a turn` to the result.
It then notifies the director unless the director sent the original message or the exception below applies.
At `Stop`, the hook empties `turn` if it exists and checks all unread messages.
Both `send` and `Stop` skip the notice if the worker started the program that sent the message.
The program that starts the run must start the worker or tell the director.
The check compares the conversation ID and family of the starter with the worker row.
Mail from the worker without `--program` and mail from programs with no known starter still follow the usual rules.

The notice identifies the worker, message ID and sender.
It keeps the original priority unless the director is paused.
A paused director receives a routine notice. The director's waiter holds it until the pause ends.
For program mail, the notice names the program even when the director started it.
The service identity uses the original sender for `send` and the worker for `Stop`.
Both paths lock `unread-notices` during the check and update.
The record keeps only IDs of messages that still wait.
A missing director or a full director mailbox gives one error line. The original mail stays saved.

## Unread mail for members with a waiter

The prompt hook tries to record the process ID for all members. A record error does not prevent the signal reset or waiter start.
An interrupt or Claude error ends a turn without a director notice.
The waiter checks `turn` before it sends a notice about mail that remains unread after `stall_alert.minutes`.
The waiter and the worker hook share the locked record `unread-notices`.
Each update keeps only IDs that still wait in `new/`.
The waiter saves the notice before the ID. A prompt, a new waiter or a new signal preserves that ID.
The notice identifies `cargo-courier` and the recipient that started it.
The waiter uses immediate delivery and the sender's mailbox limits for the notice priority.
The notice keeps the original priority unless the sender is a paused agent.
A paused agent receives the notice as routine mail. The waiter holds it until the pause ends.
A worker receives the notice with the original priority even during a pause.
A routine notice joins any routine mail that already waits for the sender. The sender receives them together.
If a turn, pause or read starts while the timer runs, the waiter wakes once more and sends no notice.
If the prompt hook cannot write the turn record, the sender can receive a notice during a turn.
A worker sender receives mail without a new turn.
Program mail cannot cause another notice.

## Long program text

An agent can send up to `courier.message.body_bytes` bytes.
The input limit for a program is the larger of the inline limit and the mailbox byte limit for the original priority.
The mailbox checks the key before it checks capacity.
The command checks `--urgent` and the original prefix before it shortens the text.
For 128 KiB or more, use standard input. Linux limits the size of each command argument.

At the inline limit, the body still contains the message itself.
Above that limit, the command saves the complete text in `<mailbox>/text/<message ID>.txt`, including final line endings.
The body contains up to 200 characters of the first line, a blank line and `The full text has <n> bytes: <absolute path>`.
Both `read` and the worker hook show the short body.
The program never removes the text file. Only the message counts toward mailbox capacity.
The urgent repeat guard misses a repeated long text because each path differs. A key still holds repeats.

## Publication

1. Create missing directories with mode 0700.
2. Open the permanent `lock` file with mode 0600.
3. Take an exclusive file lock without a timeout.
4. For a message with a key, check for an earlier delivery.
5. Count regular mail files of the selected priority in `new/`.
6. Add their byte sizes to the size of the complete JSON message.
7. Check the urgent repeat guard when applicable.
8. Check the limits.
9. For long text, create `text/` with mode 0700.
10. Write the long text to a unique file in `tmp/` with mode 0600.
11. Rename the complete text file to `text/<message ID>.txt`.
12. Create a unique message file in `tmp/` with mode 0600.
13. Write the complete message.
14. Rename the message file into `new/`.

Short messages skip steps 9 through 11. A failure after step 11 can leave a text file without a message.

The same lock protects the due time, repeat check, count and rename.
For a paused agent, `send` saves new mail from agents and programs with routine priority and the usual delay.
The staff row indicates a pause when `paused` exists and its value differs from `null`.
This rule overrides `--urgent`, urgent prefixes and `--human`. It leaves key checks in effect.
The input limit and failure notices use the original priority.
For a paused agent, `send` appends `, waits for the end of the pause` to the `SAVED` answer.
With `--during-pause`, `send` makes mail for a paused agent urgent and due immediately.
It omits the pause from the answer. Urgent mailbox limits and key checks still apply.
For a paused agent, the option also skips the urgent repeat guard.
The option has no effect for workers or agents without a pause.
Mail to workers and earlier messages keep their priority.
Paused senders receive unread notices as routine mail. Paused directors receive notices about unread worker mail as routine mail.
Other service notices keep their priority.

Urgent mail uses the send time.
For other recipients, routine mail adds the quiet period from `send.conf` to the send time in milliseconds.
Producers and test producers use `producer_batch_minutes`. Other members with a quiet period use `session_batch_minutes`.
Both values must be at least 0.001 minutes. The delay in milliseconds cannot exceed `jiff::Timestamp::MAX.as_millisecond() / 2`.
The capacity scan also finds the earliest future routine time. That time takes precedence.

For `send`, `--key KEY` requires `--program VALUE`.
The key has 1 to 256 Unicode characters without control characters.
Only a send with a key accepts `--repeat-minutes N`. The same number limits apply as for the batch periods.
Without a time limit, the search covers `new/` and every date folder in `read/`.
With a limit, the search checks the time in each version 7 UUID against the current time under the lock.
In both folders, the ID time must differ from the current time by less than N minutes.
The search skips archive dates before the day before the local start date to allow for a time zone change.

The search checks both priorities in the recipient's mailbox.
It checks the mark before it inspects or opens a message file.
It ignores unreadable and damaged files.
A match requires the complete key and the program name from `SenderKind::Program`.
The starting conversation and the body do not affect the match.
The smallest matching ID wins, even in a full mailbox.
The command prints `HELD: <ID> for <recipient> has the same key` and returns 0.
It saves nothing, sends no notice or signal and leaves the full mailbox marks unchanged.
Neither `--human` nor `--during-pause` skips the key check.

For sends without a key, the urgent repeat guard uses `window_seconds` and `repeat_count` from `send_repeat_guard.conf`.
The minimum values are one second and three copies.
The guard selects urgent names by the time in the version 7 UUID.
It checks `new/` and only the local dates of `read/` that intersect the window.
It opens only candidate files and skips damaged or unreadable copies.
It compares bodies. For two agents, it compares staff IDs if both have one. Otherwise it compares conversation IDs.
For programs, it compares only the names before the first `, started by `. An agent never matches a program.
If the next copy reaches the limit, the command prints `HELD`, saves no message and returns 3.
Valid settings can still cause the command to empty the settings mark.
An urgent send skips this guard with `--human` or a key.
For a paused agent, `--during-pause` also skips this guard.
The guard counts saved urgent copies on later sends.
Two writers cannot both reserve the last place.
The program never replaces the lock file. A replacement would permit two separate locks.
The mailbox and `new/` can exist before the first send.

The priority selects a separate count and byte limit.
Routine mail cannot consume urgent capacity.
Future messages count because they already occupy space.
The program never removes a file.
For agent mail, a capacity refusal releases the mailbox lock before the command sends an urgent notice.
The notice names the mailbox, priority and limit. It uses the configured urgent limits.
The program never sends this notice for the duty holder or in response to another notice.
A failure to store the notice adds one error line and preserves `REFUSED`.
Each mailbox has separate marks for routine and urgent mail.
A successful routine store empties only `full-notice-routine`.
A successful urgent store empties only `full-notice-urgent`.
The sender releases the mailbox lock before it empties the mark.
If a store and a refusal overlap, the program can send one extra notice or no notice for that refusal.

The rename makes the complete file visible in one operation.
An interrupted write can leave a partial file in `tmp/`.
A new attempt uses a new file name, so the old file cannot block it.
`SAVED` means the message is complete in the mailbox. The program does not wait for the disk.
In the first seconds after `SAVED`, a power failure or system crash can lose the message or leave an empty file in `new/`.
`read` reports the path of an empty file on standard error and continues with the next message.
The sender prints one `SAVED` line with the ID, current recipient name and local due time.
If the result write fails, the program writes `SAVED`, the ID and the error to standard error.
It returns 0.
A caller can otherwise send the same message twice.
Before publication, a refusal gives `REFUSED` and code 2. A system error gives `FAILED` and code 1.
The `Outcome` enum in `src/outcome.rs` pairs each word with its exit code.

## Direct signals for members other than workers

After a successful store, `send` releases the mailbox lock and clears the notice mark for that priority.
On Linux, it opens `waiter.lock` for reading without creating it or following a symbolic link.
It asks `F_GETLK` about a write lock over the whole file. It never takes that lock.
A holder means the waiter handles the mail. An absent file or a free lock means no waiter.

Without a waiter, routine mail always gives `, not live`.
Only urgent mail can trigger a direct signal.
For urgent mail without a waiter, `send` uses the Codex home and current thread from the staff row.
It uses the same family rule as the conversation lookup.

1. Take the exclusive lock for all Codex signals under the state root.
2. Check the waiter lock again. A waiter that started during the lock wait handles the mail.
3. If the system clock shows a time before the message is due, return `, not live`.
4. Scan the mailbox with a separate inotify descriptor and `StaffWatch::Inactive`.
5. Skip the signal if the scan finds no new due mail.
6. Signal the thread with the count and the time limit from `waits.conf` (`size.short.seconds`).
7. After success, clear the mailbox's `signal-notice` mark.
8. Record the names even if the program cannot clear the mark.

If `read` reaches a batch limit before the queue command ends, the waiter or `send` can overwrite the reset.
The remaining mail can then miss a signal until the next reset.

A waiter at the second check counts as live.
A pause or quiet time cannot delay urgent mail.
An empty scan counts as live. Usually another process already read the urgent message or sent its signal.

The hook starts `wait codex <mailbox ID> <process ID> <limit milliseconds> <retry milliseconds>`.
The hook converts `size.short.seconds` to milliseconds for the command limit.
It sets the retry delay to twice that limit.
Under the signal lock, the waiter reads the staff row for the current account folder and conversation.
Without a usable row, it records nothing and waits for a staff or mailbox rename.
A signal after `/clear` can reach the old conversation before the row changes. The next user prompt permits another signal.
The waiter records the names after the queue command succeeds or exceeds its time limit.
After a start error or an unsuccessful exit, it records no names and scans again after the retry delay.

The waiter stores one urgent notice per continuous Codex queue fault, including errors and timeouts.
The holder of `courier.alert.duty` receives the notice unless the holder owns the affected mailbox.
The notice uses the delivery service identity and the configured urgent limits.
The waiter writes the notice ID to `signal-notice` in that mailbox under the mark lock.
A successful queue command empties the mark.
Neither write renames a file, so the mark cannot wake the waiter.

Codex needs `Stop` for all members.
For members with a waiter, the hook renews `signaled` at turn end if a recorded message still waits.
If the hook cannot open the mailbox or empty `turn`, it skips renewal. At `Stop`, it still starts the waiter.
For Claude, `Stop` changes each plain name for unread mail in `signaled` to `NAME again`.
A later scan can signal that mail once more and record `NAME twice`. Routine mail still respects quiet time and a pause.
A user prompt, a generated prompt or `SessionStart` clears all signal states, except for Codex `SessionStart` with source `startup`, `resume` or `clear`.
After archiving mail, `read` also resets signals if a batch limit leaves names on the due list.
The mail stays in `new/` until the recipient reads it.

A failed direct signal leaves the mail in `new/` and records no names.
If the command cannot record an accepted signal, it reports the error and still counts the recipient as live.
A later waiter can then signal the same mail again.
A waiter query or signal error produces one line on standard error.
The command keeps `SAVED` and exit code 0.
On Linux, `send` omits `, not live` when it finds a waiter, finds no new due mail in the direct scan, or signals Codex.
In all other cases, including on other systems, `send` adds the suffix.
Service notices never request a direct signal.

## Names and reading

`MailName` reads and writes `<due>-<priority>-<id>` for a message without a key.
For a message with a key, it uses `<due>-<priority>-<id>-<mark>`.
The mark contains exactly 16 lowercase hexadecimal digits.
It uses 64-bit FNV-1a over the UTF-8 program name, one zero byte and the UTF-8 key.
The name excludes the suffix `, started by <agent>`.
For failure notices, the mark and key comparison use `cargo-courier, started by <program> for <address>`.
The address comes from `--to`.
The command shortens addresses over 200 characters and addresses with control characters or `, started by `.
In this case, `for: <prefix>…<hash>` replaces `for <address>`.
The prefix contains up to 32 characters. It stops before the first comma or control character.
The hash uses 64-bit FNV-1a over all UTF-8 bytes of the address. It has 16 lowercase hexadecimal digits.
The JSON record includes `key` only for messages with a key.
The reader checks the key and program against the mark. A mismatch indicates damage.
Older versions ignore the marked file name and cannot read the message.
The due time is a decimal number of milliseconds since the Unix epoch.
The sender reports this time in the user zone.
The priority is `routine` or `urgent`. The ID is a canonical version 7 UUID with the RFC 4122 variant.
Other names do not enter the count, the batch or the archive.

A nonempty `CODEX_THREAD_ID` must select one staff row.
The reader uses `CLAUDE_CODE_SESSION_ID` for selection only when `CODEX_THREAD_ID` is absent or empty.
When both variables have a value, the reader checks for a conflict before it opens a mailbox.
Different staff IDs stop the command.
The reader locks the archive directory to exclude a second reader during output.
It takes the mailbox lock to list due files, move damaged files, archive the batch and reset signals.
The reader releases the mailbox lock before output.
When a worker is outside a turn, `send` waits for the reader lock while the hook writes its output.
The command uses the pause from the same staff row that identifies the reader.
During a pause, it selects only due urgent mail and leaves all routine files unchanged in `new/`.
This includes routine mail from before the pause and mail due later.
The command prints the urgent batch or `No due mail.` first.
For one routine message, it adds `1 message waits for the end of the pause.`
For more routine messages, it adds `N messages wait for the end of the pause.`
On Linux, a successful archive move with due names left clears all signal records.
Otherwise, when a pause holds routine mail, the reader clears only routine records under the mailbox lock.
It preserves each urgent name and signal state. It replaces `signaled` only if it removes a routine record.
After the pause, the next read selects due mail as usual.
The pause does not affect worker commands or worker hooks.

The reader sorts due names by numeric due time, then message ID.
It reads the JSON and checks the ID, priority and recipient against the file and mailbox.
For each file error, the reader reports the operation, path and cause on one line of standard error.
Unreadable or invalid mail uses no batch place.
A system error leaves the file in `new/`, where it still counts against capacity.
Invalid JSON, a field mismatch or a file larger than 40 MiB causes a move to `damaged/`.
The limit allows two names from the 16 MiB staff record, the escaped body and the JSON fields.
The move preserves the name and frees capacity. The error names the destination and the cause.
A failed move leaves the file in `new/`.
An error in one file does not stop the reader or change the exit code. A mailbox error stops the reader.
Single messages and group entries show `Reply to: unavailable` for programs.
The native ID line shows the starting conversation or `unavailable (a program wrote this message)`.
The group heading uses the first name for each staff ID across all conversations.

The reader prints `Mail from other agents of your user:` and a blank line before the first message.
The byte limit excludes this introduction.
The first readable message always fits.
Each additional message must fit both the count and the byte limit of the group text.
The reader stops before the first message that does not fit.
It writes one text and flushes standard output before the first archive rename.
A failed output write leaves the batch in `new/`.
A stop after output can cause a later read to print a message again.
If one archive rename fails, the reader leaves that file in `new/` and continues with the other files.
The archive uses the local read date and the original file name.
On Linux, `read` locks the mailbox again for a reset and reports any failure on standard error without changing the exit code.

## Status

`status ID` requires valid settings and a canonical version 7 UUID.
It scans all mailboxes in three passes to include files that move during the search.
The file name alone identifies the message.
It checks `new/`, then `read/`, then `damaged/`. It creates no folder and opens no message.
It changes no mailbox. With valid settings, it empties the existing `settings-notice` mark.
It skips archive dates more than one day before the local date of the ID.
Waiting and archived mail give `WAITS` with the due time and `READ` with the archive date.
Both return 0. Missing and damaged mail give `UNKNOWN` and return 2.
The damaged result names the damage. A malformed ID gives `REFUSED`.

`status --key KEY --program VALUE --to MEMBER` requires all three options and valid settings.
It accepts no ID or time limit. It uses the key, program and recipient checks from `send`.
A staff ID can identify a mailbox even if the staff file no longer lists the member.
An unknown name gives `REFUSED` and exit code 2.
The command creates no folder or lock file. It leaves the settings notice unchanged.

The key search checks only the recipient's mailbox.
It scans `new/` first and then all date folders in `read/` to find mail that moves during the search.
It opens only files with the same mark and compares the full program name and key.
The highest matching ID wins. For equal IDs, the archive takes precedence.
A match gives the same `WAITS` or `READ` line as an ID query and returns 0.
The search ignores damaged mail. Without a match, it prints `UNKNOWN: no message with this key` and returns 2.

## Failed program sends

A valid program send reads the body once before it looks for the recipient.
The holder gets the same short body for long text after the failure reason.
The notice ID names the full text file in the holder's mailbox.
During a settings fault, the inline limit is 16,384 bytes. The upper limit is 262,144 bytes.
Only text above both limits gets an excerpt within the inline limit.
The command checks the priority before it cuts the text.
It replaces invalid bytes and keeps readable characters within the limit.
For inline notices, the command removes final CR and LF characters from valid standard input, including blank input.
It keeps those characters after a read or UTF-8 error. It also keeps them for an invalid text argument.
For an excerpt, it omits an incomplete last character and adds a sentence about the cut.
For an unknown recipient, it uses the urgent prefixes for a director.

On `REFUSED` or `FAILED`, the command tries to send a failure notice to the alert duty holder.
The sender name starts with `cargo-courier, started by <program> for <address>`.
The sender name uses the same address rules as the mark.
If an agent started the program, the name ends with `, started by <agent>`.
The body starts with `Not delivered to <address>: <reason>`, a blank line and the text.
The notice keeps the original priority, key and repeat window. Routine notices use the delay of the holder.
A settings fault selects the limits of 8 messages and 262,144 bytes for each priority.
An invalid delay gives immediate delivery. With invalid settings, the key search checks all archive dates and still checks the ID time.
Older versions with key support move failure notices with a key to `damaged/`.
Within the repeat window, each program, key and `--to` address gives one notice.
Without a key, each failure gives one notice.
The notice replaces the full mailbox notice. The settings notice still applies.
Neither mark blocks the failure notice. A `HELD` send gives no failure notice.

The answer keeps the reason and exit code. It adds `. The text is in the mail of <holder>: <ID>`.
For a repeated notice, the ID identifies the first match.
If the staff file is unreadable, the command cannot identify the holder.
The command uses the journal if it cannot identify the holder, name the sender or save the notice.
Linux sends one native datagram to `/run/systemd/journal/socket` with binary `MESSAGE`, `PRIORITY=3` and `SYSLOG_IDENTIFIER=cargo-courier`.
The answer adds `. The text is in the system journal`.
On a socket error or another operating system, the command writes the reason and text to standard error.
If the write succeeds, the answer names standard error. Otherwise it adds `. The text is lost`.
A program that never runs, a stopped program and an invalid command line give no failure notice.

## Phone alerts

After the journal or standard error attempt, `journal::report` requests a phone alert for program mail.
It also requests the alert if both writes fail. The answer and exit code stay the same.
A successful failure notice needs no alert. Agent mail never starts the command.

The settings loader requires a nonempty `courier.alert.phone_command` in `send.conf`.
The alert reads that line independently. An unreadable file or a missing or empty command prevents the alert.
The command splits at spaces without a shell. A leading `~/` in the first word uses `HOME`.
The program appends `--value` before each of `program=NAME`, `recipient=ADDRESS` and `reason=TEXT`.
Each pair uses two arguments. Each value has at most 200 Unicode characters on one line.
The phone reason names the key of a missing setting. It omits file and folder paths. The answer and the journal keep the full reason.
The program uses the original address and the delivery error. It excludes the message body.
If the staff lookup fails or the name remains in use, the command uses the program name before the staff check.

The mark is `cargo-courier-phone-alert` under the absolute `XDG_RUNTIME_DIR` or `/run/user/<uid>`.
The sender checks the mark under an exclusive lock. A nonempty mark suppresses another alert.
The sender writes a unique ID and releases the lock before it starts the command.
If the sender cannot open or write the mark, it starts the command anyway.
After saving program mail or a failure notice, the sender checks the phone mark first.
An absent or empty mark ends the check. Agent mail and held messages leave the mark unchanged.
The sender releases the mark lock before it takes the mailbox lock of the alert holder.
It counts waiting files and bytes for each priority as it does for a store.
Each count must stay below its message limit.
Each priority with waiting mail needs at least twice `courier.message.body_bytes` in free bytes.
The second body size allows for the reason and header.
A settings fault selects the fallback duty and limits. The body size then equals 16,384 bytes.
A missing mailbox folder has room. The sender creates no folders for this check.
A missing holder or a mailbox error keeps the mark.
After the sender releases the mailbox lock, it clears only the same mark if both priorities have room.

The alert and the Codex signal share the command runner. All three standard streams use the null device.
A start error or an unsuccessful exit clears only the mark with the same ID.
At the `size.short.seconds` limit, the runner stops and collects the child. The mark remains because the alert can already have reached the person.
The alert reads this limit separately from `waits.conf`. Without a valid limit, it starts the command without waiting and keeps the mark.
The journal records command errors, timeouts and missing limits. If the journal fails, standard error receives the diagnostic.

## Settings faults

The first settings error stops delivery of the original mail, reading and status queries.
`send` and `status` report the fault once on standard output. `read` reports it once on standard error.
`send`, `read` and hooks for a main prompt, start or stop send fault notices.
Worker tool events with mail and waiter checks for eligible unread mail also send fault notices.
The hook uses the agent family and the session ID in the event.
The program locks `settings-notice` under the state root.
A nonempty file means that a previous command stored a notice.
All marks keep their original files.
Settings and full mailbox notices use `cargo-courier, started by <sender>` with no reply address.
The notice includes the complete sender name, including the agent who started a program.
It keeps the conversation ID when available.
If several rows claim the conversation, the settings notice uses the conversation address for the agent.
If the name with `-program` still matches a staff name, the settings notice uses `cargo-courier, started by an unknown caller`.

An empty mark permits one urgent notice.
The program reads the duty separately so another invalid setting cannot hide it.
The duty lookup ignores rows with `worktree.state` equal to `removed` or `doc.state` equal to `wrapped`.
Name and conversation lookups still include these rows.
The duty lookup treats missing, null and unknown states as current. It ignores `launch_folder.state`.
Only an unreadable duty selects `message-owner-notices`.
The notice has independent limits because the mailbox settings can contain the fault.
The program writes the message ID to the mark after publication.
A failure before publication leaves the mark empty for the next attempt.
A stop between publication and the mark write can cause a duplicate notice.
With valid settings, the next `send`, `read`, `status ID` or hook event that reads settings empties an existing mark under its lock.
This includes tool events with mail for a worker.
When `wait` checks unread mail, it writes the mark after a settings notice and clears it after a successful settings load.
Helper events and tool events without worker mail send no notice and leave the mark unchanged.

## Checks

Paths in this table start at `crates/cargo-courier/`.

| Invariant | Check |
| --- | --- |
| Long program text, limits, notices and worker delivery | `tests/long_text.rs` |
| Phone command, runtime mark and timeout | `tests/phone_alert.rs`, `tests/settings.rs`, `src/cli/command.rs` and `src/limited_command.rs` |
| Failed program sends and journal fallback | `tests/failed_send.rs` · `src/cli/command.rs` |
| Program paths, wrappers and staff names | `tests/send.rs` · `program_files_give_sender_names` |
| Program option, invalid ID and name limits | `tests/send.rs` · `invalid_program_calls_save_no_mail` |
| Missing ID without the option | `tests/send.rs` · `invalid_send_arguments_and_missing_identity_leave_no_mailbox` |
| Stored program, single message and group | `tests/send.rs` · `a_program_without_a_conversation_has_no_reply_address` |
| Starting agent with and without a staff row | `tests/send.rs` · `a_program_keeps_the_conversation_of_the_starting_agent` |
| Program names and sender forms | `src/message/mod.rs` · `program_names_preserve_the_caller_and_identify_the_outer_program` |
| Program keys, status by key, time limits and concurrent delivery | `tests/key.rs` |
| Agent and program mail during a pause | `tests/wait.rs`, `tests/send.rs`, `tests/failed_send.rs` and `tests/long_text.rs` |
| Program repeat counts | `tests/send.rs` · `urgent_copies_count_by_program_across_conversations` |
| Full mailbox after program mail | `tests/notices.rs` · `a_full_mailbox_notice_names_the_program` |
| Second staff name conflict with valid or invalid settings | `src/cli/command.rs` · `failed_sends_use_the_journal` |
| Settings faults and program names | `tests/settings.rs` · `settings_notices_name_only_valid_programs` |
| Canonical names and numeric order | `src/mailbox/name.rs` tests |
| Program mail to a worker and bare name refusal | `tests/send.rs` · `conversation_and_staff_addresses_use_the_staff_mailbox` |
| Unread notices for senders | `tests/unread.rs` |
| Worker mail, turns and notices | `tests/worker.rs` and `tests/hook.rs` |
| Address forms and former names | `src/address.rs` and `src/routing/staff.rs` tests |
| Result code after a failed output write | `src/cli/output.rs` and `tests/send.rs` |
| Empty pipes and conflicting bodies | `tests/send.rs` |
| Complete JSON, name and private modes | `tests/send.rs` · `send_keeps_one_complete_private_file` |
| Refusal before mailbox creation | `tests/send.rs` · `refused_addresses_leave_the_mailbox_tree_absent` |
| Separate limits | `tests/send.rs` · `each_priority_has_its_own_count_and_byte_limits` |
| Exclusive admission | `tests/send.rs` · `sixteen_senders_share_three_places` |
| Due order, future mail, limits, damaged files and conflicting identities | `tests/read.rs` |
| Message fields, sender identities and unknown fields | `src/message/mod.rs` tests |
| Labels, reply addresses and IDs | `src/message/notice_tests.rs` |
| Host overrides, file size and ranges | `src/config/conf_file.rs` and `src/config/rule.rs` tests |
| Faults, duty selection and mark reuse | `tests/settings.rs` |

The checks inspect the final files. They do not simulate a power failure.
