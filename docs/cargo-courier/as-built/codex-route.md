# cargo-courier: the Codex route

## What it is

`CodexTransport` sends one input to the queue of a Codex thread. The server can accept the input before the thread reads it. Only the history of the thread proves that it read the input.

The [send path](claude-route.md) describes the choice of route and the `Transport` trait. The [mailbox document](mailbox-and-wake.md) describes later attempts and checks. The [README](../../../crates/cargo-courier/README.md) gives the commands, settings and files that other programs read.

## How it works

### The control socket

`route::connect` in `src/transport/codex/route.rs` connects to the Unix socket `CONTROL_SOCKET` below the Codex folder of the recipient. It checks that the peer belongs to the same user. It saves the PID and start time as a `ProcessIdentity` (`src/process/`).

Each connection uses the same protocol in `src/transport/codex/`.

1. `WebSocket::open` in `websocket.rs` sends the upgrade request and checks for HTTP status 101.
2. `Client::connect` in `client.rs` calls `initialize` with `experimentalApi` and sends `initialized` after success.
3. `Client::reply` skips server requests, notifications and other reply IDs. The matching JSON-RPC reply must have a result object or report an error.

`WebSocket::receive` answers pings and accepts complete text frames. `bounded::check_length` checks the frame length before allocation. The upgrade reply and each incoming message have separate limits of 64 KiB. `json_shape::parse` rejects duplicate keys and limits replies to depth 32 and 4,096 values.

### The owner of the thread

`CodexTransport::prove(&self, recipient: &Destination, budget: &mut Budget) -> Result<ProvenRoute, RouteError>` starts in `codex_transport.rs`.

1. The staff row gives the Codex folder. For an unlisted destination, `routing::current_account` finds the row by thread. No match gives `UnknownAccount`.
2. `local_holder` requires a local holder of the duty `codex-delivery`.
3. `route::find_owner` finds the history and saves a `Cursor` at its end. It connects to the server. On Linux it also checks for standalone clients.
4. The client follows `nextCursor` in `thread/loaded/list`. For a loaded thread, `thread/read` requests no turns. The ID must match. The source must be `user`, with no parent and with `ephemeral` false.
5. `only_owner` selects `ThreadOwner::Daemon` or `ThreadOwner::Standalone`. `CodexRoute` keeps this choice with the thread, staff ID, folder, server identity, duty holder and cursor.

`history_file` in `history.rs` gets the UTC date from the UUID version 7 of the thread. It searches that day and both adjacent days under `sessions/` and `archived_sessions/`. It also checks the top level of `archived_sessions/`. The server uses its local date. The most recently modified regular file named `rollout-…-<thread>.jsonl` wins. An unsuitable ID or no match gives `NoTranscript`.

On Linux, `standalone` in `client_process.rs` checks other `codex` processes of the user. `process::visit_writable_files` finds writable histories below the resolved `sessions/` folder. The device and inode identify the target. A client proves ownership if it writes only that history and uses the same Codex folder. A client that also writes another history counts as a possible owner. A client from a different Codex folder that writes only the target gives `SeveralOwners`. On macOS only the server can prove ownership.

| Refusal | Cause |
| --- | --- |
| `NoServer` | No usable socket, an ineligible loaded thread or no proven owner, even with possible owners |
| `SeveralOwners` | Multiple proven owners, a possible owner beside a proven owner or another server writing the history |
| `ServerRefused` | The server refuses the upgrade or a call during setup or proof |
| `ProofTooLarge` | The owner search exhausts its full share of the read allowance |

### Submission

`CodexTransport::deliver` opens a second connection to the same server. `require_unchanged` compares the duty holder and the Codex folder again. A changed holder gives `NoCourier`. A changed folder or server gives `NoServer`. `CodexRoute::require_alive` checks the processes. For a standalone client, `require_thread` repeats the check of open histories.

The caller supplies `before_write: &dyn Fn(&mut Budget) -> PreWrite`. It can still return `PreWrite::Stop`. Otherwise `Client::queue_add` sends `thread/queue/add` with the thread ID and one text item. The delivery ID becomes `clientUserMessageId`.

| `SubmitResult` | Evidence |
| --- | --- |
| `Rejected` | No request byte left, the caller stopped the write or the server explicitly refused the request |
| `Submitted` | The queue returned a success object |
| `Uncertain` | The write stopped after a byte or the client got no usable reply |

### The receipt and the cursor

`CodexTransport::check` passes the mutable route, `ExpectedText` and budget to `codex/receipt.rs`. The loop in `src/transport/receipt.rs` reads only the history.

1. `read_records` in `src/bounded/file_tail.rs` checks the file identity, length and byte before the offset. It skips the rest of a line that started before the cursor.
2. `matches_input` looks for an `event_msg` with `item_completed` and a `UserMessage` in this thread. Its single text must match the checksum and JSON string length. Its `client_id` must equal the delivery ID in the text.
3. A match gives `Confirmed` and leaves the cursor before the proof. At the end, `NotFound` saves progress through complete lines. An incomplete final line waits.
4. A time or byte limit gives `Stopped`. The reader saves its progress. A changed file or lost position also stops the check.

Owner review uses `proves_read` with the complete text that the mailbox builds again. It requires the same thread and text, including the delivery ID. It does not compare the value of `client_id`.

### Direct mail

`look_for_proof` in `src/send/direct.rs` checks even after `Submitted`. Without confirmation, `unproven_report` reports `submitted` for a queue success and `unknown` for a possible write. The [later checks](claude-route.md#direct-mail-with-no-proof) use the same record for both families.

`DirectContext::settle` in `src/mailbox/direct/check.rs` uses `RecipientProcess::NotUsed` for Codex. The queue can keep the input after the process ends. A final check without proof gives `KeptInCodexQueue` or `CodexQueueUnknown` according to the queue reply. A stopped final check gives `CheckStopped`.

### Prompt hold and settlement

The completed input can arrive after the prompt hook returns. `src/prompt/codex.rs` separates the time of the hook from the proof of the turn.

1. `Mailbox::hold_prompt` in `src/mailbox/prompt.rs` adds a `PromptHold` only where routine mail waits. It saves the thread, turn, time and digest without a history read.
2. `ThreadHistory::read` reads the last 64 KiB once per thread for a command or pass. `History::proof` looks for `task_started` for the turn.
3. A `user` trigger counts as a prompt. A `queue` trigger also needs a completed input with the same thread, turn and digest.
4. `Mailbox::apply_proofs` reads the schedule again under the lock. For a queue turn, the client ID must name a stored claim for this thread. A direct record qualifies. Only then does the hold end without a prompt.
5. If routine mail becomes due before the stored wake, `settle_recipient` can call `arming::replace_wake` for an active recipient. A timer failure leaves the later wake.

`Schedule::last_prompt` takes the latest prompt or hold. At 64 holds, the oldest becomes a prompt to make room. Without proof, the hold lasts one quiet period. A pass removes expired holds before it checks the others.

### Measurements and the test server

`Recipient::prepare` in `src/measure/codex_scenarios.rs` creates a private thread and history. `CodexServer` in `tests/support/codex_server.rs` records requests from this package. `tests/support/codex_faults.rs` changes replies for failure tests.

- `codex-stored` uses `Behavior::Complete` to append the input before the reply. It checks single messages of 512 bytes and 16 KiB, then a group of two in one notice near 32 KiB.
- `send-direct-codex` uses the same behavior for urgent inputs of 512 bytes and 16 KiB.
- `codex-receipt-late` uses `Behavior::Accept` and one submission. `ClaimFile::submit_earlier` advances the checks without a clock change. Unrelated inputs test cursor progress before the fifth check finds the proof.
- `prompt-hold-settle` writes a user turn without a server. It reports the count of settled holds as a fact. A zero count does not fail the scenario, but the README tells the reader to repeat the measurement. The test in `tests/measure_codex.rs` requires 1.

## Invariants

- Proof starts no server and loads no thread.
- A changed duty holder stops the request. See `a_change_after_the_proof_stops_the_submission_before_its_request`.
- No missing reply or history record authorizes a second submission.
- A prompt decision never confirms delivery.

## Limits and gotchas

`Budget::with_part` in `src/budget.rs` caps each step at the remaining bytes and time. It charges actual reads. `src/transport/codex/constants.rs` sets the byte limits.

| Step | Bytes | Time limit |
| --- | ---: | --- |
| Owner search | 79,872 | `request_timeout` |
| New connection for submission | 16,384 | `queue_timeout` |
| Process check before the write | 14,336 | `queue_timeout` |
| Queue request and reply | 65,536 | `queue_timeout` |

- All seven history folders share 16,384 entries. Each search counts the top level of the archive, including unrelated entries.
- The initial search can miss a client that starts later. The final check tests the selected processes. A standalone client needs its first turn to open the history.
- `delivery::check_receipt` limits each check to `check_bytes` and `check_timeout` within the attempt. Only a check with at least `smallest_check` bytes can skip an oversized record.
- Prompt lookups and history reads share 256 KiB and 500 ms. A long answer can move the turn start outside the tail. A claim can also end before settlement.

## Why it is this way

- Different Codex folders can have the same thread with different queues. The folder and the thread together select the queue.
- A user can paste the exact input of a delivery. The trigger and the claim distinguish that prompt from a queue turn.
- A receipt page needs a message ID. The completed input gives a delivery ID, so prompt settlement cannot use the page.
