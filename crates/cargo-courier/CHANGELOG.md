# Changelog

## Unreleased

- Add `wait` for Linux. Only the hook starts it beside one agent.
  It wakes Claude or queues a message for Codex when mail is due.
  Quiet time and a pause delay routine signals. Urgent signals ignore both.
- Add `send` to save one message from standard input or `--text` and report its ID, recipient and due time.
- Require an agent ID for `send`. Use the staff name or the conversation address as the sender name.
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
