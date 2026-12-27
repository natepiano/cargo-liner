# cargo-courier: the send path and the Claude route

## What it is

`cargo-courier` is one executable that sends, stores and confirms messages between agent conversations. This document describes how a message leaves the sender, how it reaches a Claude conversation, and what proves its arrival. The [README](../../../crates/cargo-courier/README.md) has the commands, the results and the settings.

A result never says more than the program can prove. A socket write is no proof, and Claude sends no reply. The proof is a record in the transcript of the recipient.

## How it works

### From the address to the route

`Address` (`src/address.rs`) reads a staff name, `staff:<id>`, `session:<id>` or `codex:<id>`. `routing::resolve_here` finds the recipient in the routing index. When the index is absent or stale, it builds the index one time and looks again. A stale index never means that a staff member does not exist.

The index (`src/routing/staff_index/`) is a header and blocks of JSON lines. A lookup reads the header and one block, and not the whole staff record. A build reads the size and the change time of the staff record again before its rename. When they changed, it starts again, at most `BUILD_TRIES` times.

`src/send/decision.rs` selects one `MessageRoute` for each message:

| Route | When | Where the text is stored |
| --- | --- | --- |
| `Direct` | Urgent mail between two conversations of one agent family on this machine | Nowhere |
| `MailboxHere` | Each other message for this machine | The mailbox of the recipient |
| `MailboxThere` | A recipient on another machine | The mailbox on that machine |

`MailboxThere` starts `cargo-courier receive` through `ssh` (`src/remote/`). The sender writes nothing before the ready line of the other program. `SshError::NotSent` proves that no byte left. After `SshError::ReplyLost`, the sender asks with `retry` and never with `new`, so one message is stored one time.

### The seam

`trait Transport` (`src/transport/route.rs`) is the only way to a conversation. Its three steps have different proofs:

1. `prove` finds the recipient and saves the position in its transcript. It writes nothing to the recipient.
2. `submit` writes the exact text one time. It calls `before_write` immediately before the first byte.
3. `check` reads the transcript after the saved position and looks for the text.

`SubmitResult` separates what is known after a submission. `Rejected` means that no message byte left or the server explicitly refused the message. `Submitted` proves that the input queue of the recipient has the text, and only the Codex route gives it. `Later` means that nothing went out, and it has the time of the next try. `Uncertain` means that a write is possible.

`check` gets an `ExpectedText`, which is a checksum and a length. So a stored record can wait for its proof and hold no part of the text.

### The Claude route

A Claude session accepts a message only from a Claude process. So one Claude session, the Courier, makes the native request, and the sender forwards the exact bytes.

1. `ClaudeTransport::prove` finds the Courier through the duty `claude-delivery`. It requires a live `listen` of that session and exactly one live process of the recipient.
2. `PendingRequest` opens two sockets in a private folder. `listen` gets a wake and prints the path of the request socket for the Courier.
3. The Courier reads the request and calls its message tool. `hook-check` compares that call with the pending request and approves only the same text for the same recipient.
4. The sender takes one native frame. `Frame::carries` requires the expected text.
5. The sender checks the process of the recipient and looks up the duty holder again. It connects, takes a place of the send limit and calls `before_write`.
6. `VerifiedConnection::write_once` writes the frame and closes its write side. It waits for the close of the recipient, at most `CLOSE_WAIT`.

Before step 6, a full send limit gives `Later`. Other failures give `Rejected`. When another process has the conversation before the write, nothing is written.

### The receipt check

`src/transport/claude/receipt.rs` reads the transcript from the saved position. An idle conversation records the input as a `user` record. A conversation at work records it as an attachment.

| `ReceiptCheck` | Meaning |
| --- | --- |
| `Confirmed` | The conversation recorded the complete input |
| `Queued` | The input queue has the text. No record shows that the conversation read it |
| `QueuedThenStopped` | The same, and the check then stopped at a limit |
| `NotFound` | The new records do not have the text. This never means failure |
| `Stopped` | The check has no answer |

Stored mail has checks at the check ages in `courier.receipt.check_age_seconds`. The first check comes directly after the submission and uses the first age. All checks of one attempt share the bytes of `courier.attempt.read_bytes`.

### Direct mail with no proof

`src/send/direct.rs` waits up to one second (`DIRECT_INTERVAL`) between checks. Proof, the urgent deadline, the read limit or a transcript error can end the checks. It takes an urgent slot before route proof and releases it before receipt checks.

When no proof comes, `mailbox::direct` tries to store a `DirectClaim` in `delivery/` of the recipient's mailbox. This record has the IDs, the names, the reply route, the `ExpectedText` and the route. The normal pass of that mailbox does the later checks.

- A proof removes the record, and the sender gets no notice.
- After the last check, `DirectResult` selects the text of one urgent notice to the sender. If the notice or alert fails, the record stays for another pass. Otherwise the pass removes it.
- When no notice can reach the sender, the owner gets one alert.
- The owner gets one alert for a damaged record. The record stays in `delivery/` if it cannot move to `damaged/`.

`DirectContext` takes the mailbox lock and reads the record again before each change. A record that another process changed stays.

### Measurements

`measure` runs the other commands on private machines and reports their time, memory and bytes. It includes the fixture peers of `tests/support/` by path, so the program needs no development dependency. `COURIER_MEASURE_FILE` names the file for the counted bytes of each command.

## Invariants

- **One write.** A missing reply, a time limit or a missing record never permits a second write. No code changes the route after a possible write.
- **The receipt decides.** The program removes the body of stored mail only after the proof. A queue row is not that proof.
- **Direct mail stores no text.** Its record has only a checksum and a length.
- **All input is bounded.** Each read of a file, a socket or a child process uses the `Budget` of the attempt.
- **No lock during an external call.** The mailbox lock is free during a submission, an `ssh` call, a timer command and a receipt check.
- **Only `src/mailbox/` changes mailbox files.** Only `src/wake/` arms timers.
- **Routes are off by default.** With a route off, stored mail stays in the mailbox and direct mail does not go out.
- **One program at both ends.** The sender, `listen` and `hook-check` must be the same executable.
- **The original sender is visible.** Each notice shows the name and the ID of the sender of each message, and never the Courier as the sender.

## Calibration and gotchas

- **Send limit.** A Claude session drops messages of one sender without an error when they come too fast. `SendLimit` permits `SEND_PLACES` (24) messages at once and then one each `PLACE_INTERVAL` (3 seconds). These values are below the measured limit of Claude Code 2.1.358. Check them again with a new version.
- **Shared queue.** A Claude session also has a limit on all messages that it did not read. All senders share it, so the program cannot count it.
- **The queue is lost with its process.** The queue row stays in the transcript after the process ends, also when the conversation starts again. So a queue row alone gives `submitted` and not `confirmed`.
- **A changed conversation ID.** `/clear` gives the same process a new session ID. The checks therefore name the process that had the conversation at the submission.
- **A large transcript.** A conversation can write more than `courier.receipt.check_bytes` between two checks. The proof can then be missed, and the result is `uncertain`.
- **Text form.** Claude escapes message tags in a body. `body::encode` does the same, and `tests/fixtures/claude_frame/cases.json` has recorded cases. Run `check.py` in the same folder after an update of Claude Code.
- **Claim fields by name.** `src/measure/claim.rs` reads claim fields by their JSON names, so the compiler does not find a changed name. The test `each_limit_stops_its_command` does.
- **Socket paths.** The path of a socket has a small maximum length, about 100 bytes on macOS. The run folders have short names for this reason.
- **Another program reads the mailbox files.** The README section "Files that another program can read" is a contract. Change it together with the code.
- **Settings version.** `SETTINGS_VERSION` is a constant. Two machines with different versions refuse to store mail for each other.
- **An unread process counts as alive.** `process::liveness` gives `Alive` when a read failed and nothing proves the end of the process. A process of another user gives `Replaced`.

## Why

- **A Courier and not a direct write.** Claude accepts a request only in the form that its own process makes. The program forwards that request and does not build it.
- **A check of the exact text.** An envelope with the correct ID can have a changed body. Only the complete text proves the arrival.
- **Later checks for direct mail.** A busy conversation can read a message minutes after `send` ended. Without a later check, the sender does not learn if a second copy is safe.
- **A record without the text.** Direct mail has a promise that no mailbox stores its body. The checksum keeps this promise and still finds the proof.
- **Four results in the notice.** An ended process permits a second send, with a possible second copy. A process that still has the message in its queue does not. One common text would be wrong for one of them.
