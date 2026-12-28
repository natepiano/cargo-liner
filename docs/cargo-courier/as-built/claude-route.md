# cargo-courier: the send path and the Claude route

## What it is

`cargo-courier` sends messages between conversations. A socket write cannot prove that Claude read the input. Only the recipient transcript can prove that. The [README](../../../crates/cargo-courier/README.md) describes the commands and settings.

## How it works

### From the address to the route

`Address` accepts a staff name, `staff:<id>`, `session:<id>` or `codex:<id>`. A lookup in `src/routing/staff_index/` reads a header and one block of JSON lines. An absent or stale index cannot prove that a recipient is absent.

When the caller permits a build, routing can rebuild the index and repeat the lookup. The builder checks the staff record size and modification time again under the installation lock. A change restarts the build within `BUILD_TRIES`. The [mailbox lock](mailbox-and-wake.md#invariants) excludes a build.

`routing::resolve_ends` finds both parties before the recipient role helps determine priority. Both priority deadlines start before lookup. `SendTimes::route` in `src/send/decision.rs` selects the route.

| Route | Mail |
| --- | --- |
| `Direct` | Local urgent mail when the sender and recipient have the same known family |
| `MailboxHere` | Other local mail |
| `MailboxThere` | Mail for a remote mailbox |

`MailboxThere` starts `cargo-courier receive` through SSH. The sender waits for the ready line before it sends request bytes. `NotSent` means no request byte left. A valid reply counts even if the write failed. After `ReplyLost`, the sender uses `retry` with the same ID. The receiver can attempt admission again or report a stored result. It checks the recipient before admission and reports its read cost.

### The local conversation search

After `decide` sets the priority deadline, `recipient_search` checks local Claude conversation addresses that no current staff row names.
Both `Direct` and `MailboxHere` use this check before they count, store or deliver mail.
The search takes no lock or delivery slot. It contacts no socket or Courier.
Staff addresses, conversations with a staff row, remote mail and Codex conversations skip the search.

1. Search the session records for the conversation ID. A record counts even without a socket or a running process.
2. If no record matches, search the project folders for the transcript name. One match suffices even if another project has a copy.
3. After the first complete miss with `--id`, check the mailbox for that ID.

`mailbox::id_trace` checks reservations in the schedule, then the index, then the current receipt pages.
It reads the schedule again after the index to find the receipt pages.
This order follows a message from reservation to receipt while another process updates the mailbox.
A trace from any sender or a read error ends the search. The usual route decides the result.

A match in either source suffices. An incomplete search also lets delivery proceed.
A missing or unreadable folder, a damaged or unreadable record, a deadline or a read limit can prevent a complete search.
The limits are 256 records, 131,072 bytes per look and 4,096 project entries.
Claude can remove a record after the directory read. The search skips that record.
The recipient search checks its deadline before each open because a failed open can bypass the file reader.

The search uses the folders of the sender by HOME. A sender that sees both folders but not all their files, for example in a sandbox or a container, would refuse in error.

The sender can know the ID before Claude writes the record.
The search has half the remaining message time. Each look has its own read allowance.
After the first complete miss and any mailbox lookup, the search needs at least `size.fast.seconds` left in its half.
The search reads this time from `waits.conf`. A fault at this step stops the send before counting or delivery.
With less time, the search returns `Incomplete` without waiting.
The command waits up to `courier.recipient.search_interval_milliseconds` before each new look.
The maximum number of waits equals the search time divided by the interval, rounded up.
The look after the last wait is final even if the clock stops. The waits cover the full search time.
If the clock reaches the end of the search time earlier, the next look is final.
Only a complete miss on the final look permits refusal.
If the search deadline passes first, the original route continues.
A refusal creates no mailbox state, log entry or alert.

### The transport

`src/transport/route.rs` defines `Transport`. `ClaudeTransport` in `claude/claude_transport.rs` and `CodexTransport` in `codex/codex_transport.rs` implement it.

1. `prove` identifies the recipient and saves a transcript cursor without sending the message.
2. `submit` calls `before_write` at most once, immediately before the first message byte. The caller can still stop the write.
3. `check` searches from the cursor for `ExpectedText`, a checksum and JSON length.

`Rejected` means no message byte left or the server explicitly refused the request. `Later` gives a time to try again without a write. Only the [Codex route](codex-route.md#submission) returns `Submitted` for queue acceptance. `Uncertain` means a write can have occurred.

### The Claude route

The sender forwards a native request from the Claude session that holds the delivery duty.

1. `ClaudeTransport::prove` requires a local holder, a live listener and one live recipient with a message socket. The listener lock distinguishes a running listener from a stale endpoint file.
2. Find one real transcript path across project folders. A change of project can leave the transcript in its original folder.
3. Check the send limit before waking the holder. `PendingRequest` opens a request socket and a delivery socket in a private folder. `listen` checks the wake version, session and request path. It prints the path without the body.
4. The holder reads the request once and calls its tool. `hook-check` verifies the holder session and process ancestry. The sender matches the session, delivery socket address, checksum and byte count once. The tool targets the temporary socket.
5. Accept the native frame only from the holder process after the hook check. Ignore empty connections. `Frame::parse` requires one complete user row after an optional authentication row. `Frame::carries` checks the encoded body. Never log frame bytes or parser errors that can expose the authentication row.
6. Check the recipient process and duty holder again. `VerifiedConnection` checks the socket peer PID and compares process starts before and after connection. Take a send place for the frame sender address and recipient session. Use the holder address if the frame gives none.
7. Call `before_write`. Forward the exact bytes once. Close the write side. The wait for peer closure ends within `CLOSE_WAIT` or the remaining deadline. Its result proves nothing.

A full send limit gives `Later` at either check. A complete Claude write still gives `Uncertain`.

### The receipt check

`src/transport/claude/receipt.rs` matches the session and the encoded body of the first peer envelope. A main thread user record or queued command attachment needs peer origin. Either confirms the input. A helper thread cannot confirm it.

| Result | Evidence |
| --- | --- |
| `Confirmed` | The transcript records the complete input |
| `Queued` | An enqueue record shows that the queue received the input |
| `QueuedThenStopped` | The reader saw that record before a limit or error stopped it |
| `NotFound` | No match in the complete records |
| `Stopped` | The check could not finish |

The [cursor](bounded-reads-and-processes.md#file-positions) stays before confirmation and can advance past an enqueue record. Direct mail keeps queue evidence across checks. Stored mail keeps only the cursor and still needs proof of a read. Stored mail uses the first check age immediately. All checks share the [attempt allowance](mailbox-and-wake.md#claims-and-settlement).

### Direct mail with no proof

`src/send/direct.rs` retries a busy urgent slot within the deadline. It proves the route with the slot and checks the destination again before writing. It releases the slot before receipt checks. It can wake the next waiter during those checks.

`look_for_proof` waits up to `DIRECT_INTERVAL` between checks. A single check can exhaust its allowance or time before the attempt ends. Other transcript errors end the loop. Queue evidence gives `submitted` without confirmation. Otherwise a possible write gives `unknown`.

Before reporting either result, the sender tries to save a `DirectClaim` in `delivery/`. It keeps identities, reply information, the route, queue evidence, `ExpectedText` and remaining bytes. A failed timer start triggers removal of the record. A failed removal leaves later checks possible. Neither failure changes the submission result.

- `DirectContext` reserves check bytes under the lock and compares the record again before settlement. Confirmation removes it without a notice.
- The last check reads the original process state before the transcript. This order includes records that the process wrote before exit. A stopped check or unknown process state takes precedence over queue evidence. See [Codex direct mail](codex-route.md#direct-mail) for persistent queues.
- Without proof, the pass saves the final result before sending an urgent notice. An unreachable sender requires an owner alert. A storage failure leaves the result for another pass. Successful removal makes cleanup due without a receipt.
- A damaged claim without indexed mail gives an owner alert. It stays in `delivery/` if it cannot move to `damaged/`.

### Measurements

`measure` uses fixture peers from `tests/support/`. `COURIER_MEASURE_FILE` collects command read counts. `src/measure/claim.rs` depends on JSON field names that the compiler cannot check. See `each_limit_stops_its_command` and the [Codex scenarios](codex-route.md#measurements-and-the-test-server).

## Invariants

- Both routes default to off. No missing reply or missing receipt permits another submission.
- Direct mail stores no body. A supplied ID checks for moved mail but cannot prevent a second direct delivery.
- Release the mailbox lock before transport calls, timer commands and transcript reads. The stored path takes it again inside `before_write`.
- `Program::require` compares executable paths. A replacement at the same path can pass. A long-running listener saves its path at startup.
- Each message names the original sender. If the native ID is unavailable, the notice gives the reason.

## Limits and gotchas

- `SendLimit` allows 24 places per pair and frees one every three seconds. Check the limits in `transport/claude/constants.rs` after a client update. Read the clock under the lock. A damaged record or excessive future time counts as full. A stopped write does not return a place. Other senders share the recipient queue.
- `LargestSearch` retains the largest complete session search during delivery or a limit stop. Above 98,304 bytes it triggers a [machine alert](mailbox-and-wake.md#recipient-and-machine-alerts). A search accepts at most 131,072 bytes and can read one more byte to detect a larger size. A larger size blocks delivery. A complete search at or below 98,304 bytes clears the mark if no larger search takes precedence.
- A process can change session ID. Its queue can disappear at exit while its transcript still shows the enqueue record. Check the original [process identity](bounded-reads-and-processes.md#process-identity).
- Keep `body::encode` consistent with Claude tag escaping. Check `tests/fixtures/claude_frame/cases.json` after client updates. Keep socket paths short for macOS.
- `SETTINGS_VERSION` must match for remote storage. The README lists the mailbox fields that other programs read. Update that contract with the code.

## Why it is this way

The holder produces the native frame that Claude accepts. The hook and frame checks bind it to one request. Matching only the delivery ID would miss a changed body.

A busy conversation can read input after the command ends. Later checks distinguish a lost queue from a live queue without storing the message text.
