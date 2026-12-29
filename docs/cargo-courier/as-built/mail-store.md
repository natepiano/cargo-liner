# Local mail store

The program uses one mailbox per staff ID.
A new conversation for the same member can read mail that arrived during the previous conversation.
Only an agent can send mail. The command checks `CODEX_THREAD_ID` first.
It uses `CLAUDE_CODE_SESSION_ID` only when `CODEX_THREAD_ID` is absent or empty.
A missing or invalid ID stops the send before any file write, including a change to the settings notice.
The program reads the schema 2 staff record once for a normal command.
It uses the staff name for a known sender and the conversation address for a sender without a staff row.
Only a service notice has the identity kind `unavailable` and the reason `service_notice`.
It checks the address, sender and body before it creates a mailbox.
For a current or former name, only members who are not workers enter the candidate list.
If only workers match, the command refuses the send and recommends `send.py`.
With `--text`, the program checks for a second body without waiting.
It compares the size and position of a regular file.
For pipes and sockets, `FIONREAD` gives the number of bytes available now.
The check consumes no bytes. Data that arrives later cannot affect the decision.

## Publication

1. Create missing directories with mode 0700.
2. Open the permanent `lock` file with mode 0600.
3. Take an exclusive file lock without a timeout.
4. Count regular mail files of the selected priority in `new/`.
5. Add their byte sizes to the size of the complete JSON message.
6. Refuse the write if another file would exceed either limit.
7. Create a unique file in `tmp/` with mode 0600.
8. Write the complete message.
9. Rename the file into `new/`.

The same lock protects the count and the rename.
Two writers cannot both reserve the last place.
The program never replaces the lock file. A replacement would permit two separate locks.
The mailbox and `new/` can exist before the first send.

The priority selects a separate count and byte limit.
Routine mail cannot consume urgent capacity.
Future messages count because they already occupy space.
The program never deletes mail to obtain space.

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

## Names and reading

`MailName` reads and writes `<due>-<priority>-<id>`.
The due time is a decimal number of milliseconds since the Unix epoch.
The caller supplies this time separately from the send time.
The priority is `routine` or `urgent`. The ID is a canonical version 7 UUID.
Other names do not enter the count, the batch or the archive.

A nonempty `CODEX_THREAD_ID` must select one staff row.
The reader uses `CLAUDE_CODE_SESSION_ID` for selection only when `CODEX_THREAD_ID` is absent or empty.
When both variables have a value, the reader checks for a conflict before it opens a mailbox.
Different staff IDs stop the command.
The reader locks the archive directory to exclude a second reader during output.
It takes the mailbox lock only to list due files and move the batch. A slow output stream cannot delay senders.
The reader sorts due names by numeric due time, then message ID.
It reads the JSON and checks the ID, priority and recipient against the file and mailbox.
For each file error, the reader reports the operation, path and cause on one line of standard error.
It skips unreadable or invalid mail without using a batch place. The file still counts against mailbox capacity.
An error in one file does not stop the reader or change the exit code. A mailbox error stops the reader.
The group heading uses the first name for each staff ID across all conversations.

The first readable message always fits.
Each additional message must fit both the count and the byte limit of the group text.
The reader stops before the first message that does not fit.
It writes one text and flushes standard output before the first archive rename.
A failed output write leaves the batch in `new/`.
A stop after output can cause a later read to print a message again.
If one archive rename fails, the reader leaves that file in `new/` and continues with the other files.
The archive uses the local read date and the original file name.

## Settings faults

The first error stops the command.
`send` reports the fault once on standard output. `read` reports it once on standard error. The program locks `settings-notice` under the state root.
A nonempty file means that a previous command stored a notice.
If another command removed the mark during the lock wait, the program opens the current path again.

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
The next command with valid settings removes the mark under its lock.

## Checks

Paths in this table start at `crates/cargo-courier/`.

| Invariant | Check |
| --- | --- |
| Canonical names and numeric order | `src/mailbox/name.rs` tests |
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
| Faults, duty selection and mark removal | `tests/settings.rs` |

The checks inspect the final files. They do not simulate a power failure.
