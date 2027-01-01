# Changelog

## Unreleased

- Notify the sender once when a live agent leaves mail unread after the last signal.
  Set `stall_alert.minutes` in `waits.conf` to a positive whole number.
  Install `Stop` and `Interrupt` for all members, including Codex.
  Install `StopFailure` for Claude Code.

- Save mail from agents and programs for a paused agent as routine mail.
  This rule includes urgent prefixes, `--urgent` and `--human`.
  The answer reports the pause. The waiter waits for the pause and the usual delay to end.
  Use `--during-pause` to make mail for a paused agent urgent and due immediately.
  For a paused agent, the option also skips the urgent repeat guard.
  The option has no effect for workers or agents without a pause.
  Key checks and mailbox limits still apply. The guard counts saved copies on later sends.
  During a pause, `read` prints only due urgent mail or `No due mail.`
  It adds the count of routine messages if any wait. The waiter can signal them again after the pause.
  Mail to workers and earlier messages keep their priority.
  Paused senders receive unread notices as routine mail. Paused directors receive notices about unread worker mail as routine mail.
  Other service notices keep their priority.

- Accept program input up to the larger of the inline limit and the mailbox byte limit for its priority.
  Use standard input for 128 KiB or more. Linux limits each command argument.
  Long messages and failure notices give the first line and a path to the complete text.
  Each path differs, so the urgent repeat guard misses repeats of long text. A key still holds repeats.
- Reserve only `user` and `cargo-courier` as program names.

- Send the reason and text of a failed or refused program send to the alert duty holder.
  A key limits repeat notices for each program and each `--to` address.
  Older versions with key support move failure notices with a key to `damaged/`.
  If the notice fails, use the Linux journal or standard error.
  Absent programs, stopped programs and invalid command lines give no failure notice.

- Add `courier.alert.phone_command` to `send.conf` before installation.
  If both mailboxes fail, start one phone alert.
  The phone reason names the key of a missing setting. It omits file and folder paths. The answer and the journal keep the full reason.
  Check the mark after saving program mail or a failure notice.
  Clear it only if the holder has room for both priorities.
  A command failure permits a retry. A timeout keeps the mark.

- Give `--program` a name or a file path in `send` and `status`.
  Both commands derive a lowercase name and add `-program` for a current or former staff name.
  They refuse reserved names and a second staff name conflict.
  On a second conflict, `send` sends the reason and text to the Linux system journal or standard error.

- Use `status --key KEY --program VALUE --to MEMBER` to find the newest matching delivery without changing files.
  A match gives `WAITS` or `READ` and exit code 0. No match gives `UNKNOWN` and exit code 2.

- Use `send --program VALUE --key KEY` to hold repeats in the same mailbox.
  The search checks both priorities in `new/` and `read/`. Use `--repeat-minutes N` to limit the age of a match.
  A match prints `HELD: <ID> for <recipient> has the same key` with the smallest matching ID and returns 0.
  Older versions ignore the new `<due>-<priority>-<id>-<mark>` name and cannot read mail with a key.

- Use `send --program VALUE` to send mail from a program with or without an agent conversation.
- Send worker mail immediately by name, unit, staff ID or conversation.
- Deliver worker mail at prompts and after tool calls without a waiter.
- Report unread worker mail to the director once per message.
  Skip the notice at `send` and `Stop` if the worker started the program that sent the mail.
  The program that starts the run must start the worker or tell the director.
- At worker `Stop`, empty the existing `turn` file. The program never removes a file.
- Record Codex waiter signals after success. Retry failed commands after the specified delay.
  Record a timeout without a retry. Send one alert per mailbox for each continuous fault.
- At Claude `Stop`, permit one more signal for unread mail that received one signal during the turn.
- Add `hook` on Linux to start the waiter. Only a user prompt starts quiet time.
  For Codex `SessionStart` with source `startup`, `resume` or `clear`, defer the reset and waiter start to the next prompt.
  Generated prompts reset signals. Waiter signals preserve quiet time and signal records.
- On Linux, reset signals after `read` archives mail if a batch limit leaves names on the due list.
- Use `wait codex <mailbox ID> <process ID> <limit milliseconds> <retry milliseconds>`.
  The hook converts `size.short.seconds` to milliseconds for the limit and sets the retry delay to twice that limit.
  Read the current staff account and conversation before each signal.
  Without a usable row, wait for a staff or mailbox rename without recording a signal.
  A signal after `/clear` can reach the old conversation until the row changes. The next user prompt permits another signal.
  Codex `Stop` renews the record for unread mail and starts a missing waiter.
- Start the waiter even if the hook cannot update `turn` at a prompt or `Stop`.
  Keep the usual prompt reset rules. Skip the signal update at `Stop` after this error.
- Identify the agent in hook settings notices by its family and the session ID in the event.
- Release clean pages just before the waiter calls `poll`. Release the program code last.
- Start each nonempty batch from `read` with `Mail from other agents of your user:` and a blank line.
- Tell the agent to run the shell command `cargo-courier read` in each mail signal.
- Report a missing or unknown command on standard error before the usage text.
- Require `wait claude <mailbox ID> <process ID>`. The waiter exits with status 0 when the agent ends.
- Signal Codex directly on Linux only for urgent mail without a waiter. Require `size.short.seconds` in `waits.conf`.
- On Linux, omit `, not live` for a waiter, an empty direct scan, or a successful Codex signal. Append it otherwise.
- Schedule routine mail with the quiet period of the recipient.
- Require both batch periods and the settings in `send_repeat_guard.conf`.
- Hold repeated urgent mail without a key with exit code 3. Permit a repeat with `--human`.
- For agent mail, report a full mailbox to the alert duty holder. Later refusals of the same priority send no notice until a store succeeds, unless a store and a refusal overlap.
- Name the caller in notices and empty each mark under its lock.
- Move damaged mail to `damaged/`. Keep unreadable files in `new/`.
- Add `status ID` to report waiting, read, damaged or missing mail.
- Add `wait` for Linux. Only the hook starts it beside one agent.
  It wakes Claude or queues a message for Codex when mail is due.
  Quiet time and a pause delay routine signals. Urgent signals ignore both.

- Add `send` to save one message from standard input or `--text` and report its ID, recipient and due time.
- Require an agent ID for `send` without `--program`. Use the staff name or the conversation address for the agent.
- Report `SAVED` with exit code 0, `FAILED` with 1 and `REFUSED` with 2.
- Keep separate limits for routine and urgent mail.
- Add `read` to print due mail and archive only the messages it prints.
- Require a registered Codex identity for `read` when `CODEX_THREAD_ID` has a nonempty value.
- Name each staff member once in the group heading.
- Report each file error with the operation, path and cause. Continue reading the other messages.
- Support a symbolic link to the state directory.
- Match machine aliases exactly. Compare only host names by their first part.
- Resolve current names, former names and conversation addresses directly from the staff record.
- Report a settings fault once per command. Send one urgent notice to the current duty holder until the settings are valid again.
- Retry a failed settings notice on the next `send`, `read` or `hook` that reads settings. `status` never sends a settings notice.
