# cargo-courier: the Codex route

## What it is

`CodexTransport` sends one input to the queue of a Codex thread. The server can accept the input before the thread reads it. Only the history of the thread proves that it read the input.

The [send path](claude-route.md) describes the choice of route and the `Transport` trait. The [mailbox document](mailbox-and-wake.md) describes later attempts and checks. The [README](../../../crates/cargo-courier/README.md) gives the commands, settings and files that other programs read.

## How it works

### The control socket

`route::connect` in `src/transport/codex/route.rs` tries `CONTROL_SOCKET` in the account folder first. Only `NoServer` permits a second search on Linux. It tries the socket `s` in the runtime folder of the account service. On macOS the search ends at the account socket.

`socket::at_socket` checks the peer user and saves the [process identity](bounded-reads-and-processes.md#process-identity). A missing socket, a refused connection or another user gives `NoServer`.

Each connection uses the same protocol in `src/transport/codex/`.

1. `WebSocket::open` in `websocket.rs` sends the upgrade request and checks for HTTP status 101. After a broken pipe, only a complete reply head without the `HTTP/1.1 101 ` prefix changes the error to `ServerRefused`.
2. `Client::connect` in `client.rs` calls `initialize` with `experimentalApi` and sends `initialized` after success.
3. `Client::reply` skips server requests, notifications and other reply IDs. The matching JSON-RPC reply must have a result object or report an error.

`WebSocket::receive` answers pings and accepts complete text frames. `bounded::check_length` checks the frame length before allocation. The upgrade reply and each incoming message have separate limits of 64 KiB. `json_shape::parse` rejects duplicate keys and limits replies to depth 32 and 4,096 values.

### The owner of the thread

`CodexTransport::prove` starts in `codex_transport.rs`.

1. The staff row gives the Codex folder. For an unlisted destination, `routing::current_account` finds the row by thread. No match gives `UnknownAccount`.
2. `local_holder` requires a local holder of the duty `codex-delivery`.
3. `route::find_owner` finds the history and saves a `Cursor` at its end. It searches for a server. Linux also checks standalone clients and can start a server.
4. The client follows `nextCursor` in `thread/loaded/list`. For a loaded thread, `thread/read` requests no turns. The ID must match. The source must be `user`, with no parent and with `ephemeral` false.
5. `only_owner` selects `ThreadOwner::Daemon` or `ThreadOwner::Standalone`. `CodexRoute` keeps this choice with the thread, staff ID, folder, server identity, duty holder and cursor.

`history_file` in `history.rs` gets the UTC date from the UUID version 7 of the thread. It searches that day and both adjacent days under `sessions/` and `archived_sessions/`. It also checks the top level of `archived_sessions/`. The server uses its local date. The most recently modified regular file named `rollout-…-<thread>.jsonl` wins. An unsuitable ID or no match gives `NoTranscript`.

On Linux, `standalone` in `client_process.rs` checks other `codex` processes of the user. `process::visit_writable_files` finds writable histories below the resolved `sessions/` folder. The device and inode identify the target. A client proves ownership if it writes only that history and uses the same Codex folder. A client that also writes another history counts as a possible owner. `CODEX_HOME` takes precedence over the default under `HOME`. The search accepts links to the same folder. It skips vanished processes and other users. The search reads the arguments of each process that writes the target history. It reads the environment only of a client that writes no other history. Empty data in either read stops proof. An exact `app-server` argument identifies a competing server among other writers. The argument can fall outside the 8 KiB prefix. On macOS only the server can prove ownership.

| Refusal | Cause |
| --- | --- |
| `NoServer` | No eligible owner, an ineligible loaded thread or ambiguous ownership before a start |
| `SeveralOwners` | Conflicting writers after connection. This includes a possible owner beside a proven one or a competing server. A client from another account writing only this history also conflicts. |
| `ServerRefused` | The server refuses the upgrade, initialization or a thread query |
| `ProofTooLarge` | The owner search exhausts its full share of the read allowance |

### Server start on Linux

Only `find_owner` can start a server. Without either connection, it requires exactly one proven standalone client and no possible owner. A conflict gives `NoServer`. The server supplies the queue. The client still owns the thread. The route defaults to off.

1. `Unit::of` hashes the real account path. The first 16 hex digits identify `cargo-courier-codex-<hash>.service` and its private socket folder under an absolute `XDG_RUNTIME_DIR`.
2. `Unit::start` takes `$XDG_RUNTIME_DIR/cargo-courier-codex.lock` for all accounts. It reads the state and checks the unit socket again. It holds the lock through connection or failure. A sender with another `XDG_RUNTIME_DIR` has another lock. It usually finds no user manager there and starts nothing. Known limit: if that folder also has the sockets of the user manager, one server more than the places can start. The slice limit then still holds, but the kernel can end a server that has no fault.
3. `prepare` checks the client executable and identity. It settles a previous end before a new start. An active or activating service needs only verification and a connection.
4. `slice::prepare` counts matching active, activating and deactivating services. The number of places is `floor((slice MiB - 32) / server MiB)`. File pages can remain after exit. If one server cannot fit with that reserve, both memory settings take their defaults.
5. Set the runtime memory, swap and task limits of `cargo_courier_codex.slice`. Check the memory limit and zero swap with the user manager before launch. A restart can remove runtime settings. A hyphen in the slice name would create parent slices.
6. Record the open start and lifetime immediately before `systemd-run`. The transient service runs the client executable as `app-server` under `timeout` in a private network. `timeout` allows five seconds for exit. The manager enforces a lifetime limit with 30 seconds of margin. Traffic does not extend the lifetime. The service has no automatic restart. `MemoryHigh` at seven eighths of the limit slows writes before the hard limit.
7. `slice::verify` reads the kernel `memory.max` for the slice and service after launch. Each later unit connection repeats both checks under the lock, including submission. The kernel limits total memory even if the service count is wrong. A failed check requests a stop and prevents delivery even if the stop fails.
8. On a unit proof connection only, send `remoteControl/disable` with `ephemeral=true` before the thread query. Ignore an explicit refusal. Other errors stop proof.

### Early ends and the pause

`server_ends.rs` replaces `codex-servers.json` under the same lock. It flushes `codex-servers.new`, renames it and flushes the state folder. It keeps the newest 32 accounts within 14 days, at most 16 KiB. Invalid rows, duplicate hashes or oversized input clear the in-memory list. An I/O error can block a start. Different state folders share the service and lock. One sender can reset a failure before another records its cause.

- Only an open start can count. Record a failed service before `reset-failed`. Compare its monotonic runtime with the saved lifetime. For an inactive or absent service, use elapsed time at inspection. An end at or after the lifetime leaves the count unchanged.
- A launch error or wrong limit during start counts as zero runtime. An exhausted budget or a missing service group leaves the start open for later inspection. A failed check of an existing socket does not itself count an end.
- The third early end starts a pause. Only that attempt returns `ThirdEnd` with the account, cause and peak or `unknown`. Both mail paths use the [recipient alert](mailbox-and-wake.md#recipient-and-machine-alerts). A stop after the state write can lose this alert.
- `ServerPaused` gives the next start time without another alert. The pause limits starts only. After the pause, another early end starts another pause. Queue acceptance through the service clears the count and keeps the open start. Failure to save this change cannot change the submission result. The account socket leaves the count alone.

### Submission

`CodexTransport::deliver` repeats the socket search and requires the same server identity. It starts no server. `require_unchanged` compares the duty holder and the Codex folder again. A changed holder gives `NoCourier`. A changed folder or server gives `NoServer`. `CodexRoute::require_alive` checks the processes. For a standalone client, `require_thread` repeats the check of open histories.

The caller supplies `before_write: &dyn Fn(&mut Budget) -> PreWrite`. It can still return `PreWrite::Stop`. Otherwise `Client::queue_add` sends `thread/queue/add` with the thread ID and one text item. The delivery ID becomes `clientUserMessageId`.

| `SubmitResult` | Evidence |
| --- | --- |
| `Rejected` | No request byte left, the caller stopped the write or the server explicitly refused the request |
| `Submitted` | The queue returned a success object |
| `Uncertain` | The write stopped after a byte or the client got no usable reply |

### Mail outcomes without confirmation

| Event | Stored mail | Direct mail with a new ID |
| --- | --- | --- |
| No server, failed start or failed proof | Uses no try. Immediate delivery gives `KEPT` and requests a wake now. A pass that gets this result waits for the repair interval | `FAILED` |
| `ServersFull` | Same wait. No start and no new early end. The check can count the end of an earlier start first | `FAILED` with a recipient alert |
| `ThirdEnd` or `ServerPaused` | Same wait. A later start checks the pause | `FAILED` with the next start time |
| Server loss after proof before the first request byte, or explicit queue refusal | Rejection uses a try. Retry delays apply until final rejection | `FAILED` |
| Possible write without a usable reply | `KEPT` during checks. `PENDING` if checks end in uncertainty | `PENDING` with `unknown` |
| Queue acceptance | Same checks and claim rule | `SENT` with `submitted` |

With a supplied ID, a direct route failure gives `PENDING` because an earlier command could have sent the message. The [mailbox rules](mailbox-and-wake.md#claims-and-settlement) cover stops before permission and read limits.

### The receipt and the cursor

`CodexTransport::check` passes the mutable route, `ExpectedText` and budget to `codex/receipt.rs`. The loop in `src/transport/receipt.rs` reads only the history.

1. `read_records` in `src/bounded/file_tail.rs` checks the file identity, length and byte before the offset. It skips the rest of a line that started before the cursor.
2. `matches_input` looks for an `event_msg` with `item_completed` and a `UserMessage` in this thread. Its single text must match the checksum and JSON string length. Its `client_id` must equal the delivery ID in the text.
3. A match gives `Confirmed` and leaves the cursor before the proof. At the end, `NotFound` saves progress through complete lines. An incomplete final line waits.
4. A time or byte limit gives `Stopped`. The reader saves its progress. A changed file or lost position also stops the check.

Owner review uses `proves_read` with the complete text that the mailbox builds again. It requires the same thread and text, including the delivery ID. The record must contain a string `client_id`. Review does not compare its value.

### Direct mail

`look_for_proof` in `src/send/direct.rs` checks even after `Submitted`. Without confirmation, `unproven_report` reports `submitted` for a queue success and `unknown` for a possible write. The [later checks](claude-route.md#direct-mail-with-no-proof) use the same record for both families.

`DirectContext::settle` in `src/mailbox/direct/check.rs` uses `RecipientProcess::NotUsed` for Codex. The queue can keep the input after the process ends. A final check without proof gives `KeptInCodexQueue` or `CodexQueueUnknown` according to the queue reply. A stopped final check gives `CheckStopped`.

### Prompt hold and settlement

The completed input can arrive after the prompt hook returns. `src/prompt/codex.rs` separates the time of the hook from the proof of the turn.

1. `Mailbox::hold_prompt` in `src/mailbox/prompt.rs` adds a `PromptHold` only where routine mail waits. It saves the thread, turn, time and digest without a history read.
2. `ThreadHistory::read` reads the last 64 KiB once per thread for a command or pass. `History::proof` looks for `task_started` for the turn.
3. A `user` trigger counts as a prompt. A `queue` trigger also needs a completed input with the same thread, turn and digest.
4. `Mailbox::apply_proofs` reads the schedule again under the lock. For a queue turn, the client ID must name a stored claim for this thread. A direct record qualifies. Only then does the hold end without a prompt.
5. If routine mail becomes due before the stored wake, `settle_recipient` can call `arming::replace_wake` for an active recipient. A failed start tries to restore the later wake.

`Schedule::last_prompt` takes the latest prompt or hold. When a new hold exceeds 64 entries, the oldest of all entries becomes a prompt. Without proof, the hold lasts one quiet period. A pass removes expired holds before it checks the others.

### Measurements and the test server

`Recipient::prepare` in `src/measure/codex_scenarios.rs` creates a private thread and history. `CodexServer` in `tests/support/codex_server.rs` records requests from this package. `tests/support/codex_faults.rs` changes replies for failure tests.

- `codex-stored` uses `Behavior::Complete` to append the input before the reply. It checks single messages of 512 bytes and 16 KiB, then a group of two in one notice near 32 KiB.
- `send-direct-codex` uses the same behavior for urgent inputs of 512 bytes and 16 KiB.
- `codex-receipt-late` uses `Behavior::Accept` and one submission. `ClaimFile::submit_earlier` advances the checks without a clock change. Unrelated inputs test cursor progress before the fifth check finds the proof.
- `prompt-hold-settle` writes a user turn without a server. It reports the count of settled holds as a fact. A zero count invalidates the row without failing the scenario. The test in `tests/measure_codex.rs` requires 1.

## Invariants

- Proof loads no thread. Only Linux can start a queue server.
- A changed duty holder stops the request. See `a_change_after_the_proof_stops_the_submission_before_its_request`.
- No missing reply or history record authorizes a second submission.
- A prompt decision never confirms delivery.

## Limits and gotchas

[Budget rules](bounded-reads-and-processes.md#read-allowances) also limit each step to the remaining bytes and time. `src/transport/codex/constants.rs` sets the byte limits.

| Step | Bytes | Time limit |
| --- | ---: | --- |
| Owner search | 79,872 | `request_timeout` |
| New connection for submission | 16,384 | `queue_timeout` |
| Process check before the write | 14,336 | `queue_timeout` |
| Queue request and reply | 65,536 | `queue_timeout` |

- All seven history folders share 16,384 entries. Each search counts the top level of the archive, including unrelated entries.
- Server commands, state, process records and replies share the owner search allowance. More local processes reduce the bytes available for replies.
- The initial search can miss a client that starts later. The final check tests the selected processes. A standalone client needs its first turn to open the history.
- `delivery::check_receipt` limits each read to `check_bytes` and `size.fast.seconds` from `waits.conf` within the remaining attempt budget. Only a check with at least `smallest_check` bytes can skip an oversized record.
- Prompt lookups and history reads share 256 KiB and 500 ms. A long answer can move the turn start outside the tail. A claim can also end before settlement.

## Why it is this way

- Different Codex folders can have the same thread with different queues. The folder and the thread together select the queue.
- A user can paste the exact input of a delivery. The trigger and the claim distinguish that prompt from a queue turn.
- A receipt page needs a message ID. The completed input gives a delivery ID, so prompt settlement cannot use the page.
