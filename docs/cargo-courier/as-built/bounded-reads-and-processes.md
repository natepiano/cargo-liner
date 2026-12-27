# cargo-courier: bounded reads and processes

## What it is

`Budget` in `src/budget.rs` limits bytes and time. The readers in `src/bounded/` distinguish a size error from an incomplete search. The process checks in `src/process/` use that distinction when [recovery](mailbox-and-wake.md#recovery-and-the-wake-pass) decides whether a writer stopped.

## How it works

### Read allowances

`Budget::for_attempt` deducts the settings bytes first. `with_part` limits a step to the remaining time and bytes. It charges the parent for the bytes the step used. `Deadline::remaining` leaves `SHUTDOWN_HEADROOM` before the monotonic deadline.

`CountedReader` checks the deadline and reserves bytes before each read. It returns unused bytes even on error. It repeats interrupted reads. The process counts bytes at the reader because two nested allowances can charge the same byte.

`settled_within` sets a common end for settlement. `for_settlement` can extend the attempt deadline only within that end. `after_result` limits both the remaining work and its settlement.

| Read | At the exact end |
| --- | --- |
| `read_capped` of a complete input | At the size cap, one more read must return zero. An extra byte gives `TooLarge`. With no allowance for that read, even an exact fit gives `Allowance`. |
| `read_start` of a prefix | The caller must have the full requested allowance before the read. An exact fit succeeds without a check for more input. |

`frame::check_length` checks the declared size before allocation or a payload read. `json_shape::parse` checks bytes, nesting and counts before deserialization. Containers count as values. Keys have a separate count with the same limit. Each object rejects duplicate keys after escape decoding. The scan leaves syntax checks to `serde_json`.

### File positions

`cursor_at_end` and `cursor_before_end` check for compression at the start of a regular file. A `Cursor` saves the path, device, inode, offset and preceding byte when present. `read_records` checks the identity, length and preceding byte again. It skips a line that crosses the start position. It leaves an incomplete new line for the next read.

### Process identity

A `ProcessIdentity` pairs a PID with its start in the form of the session record. The socket supplies the peer PID. `require_own` checks process access without a signal.

- Linux reads the parent and start ticks after the last `)` in `/proc/<pid>/stat`. The name can contain parentheses or incomplete UTF-8. States `X` and `x` mean exit. State `Z` means exit only with at most one thread.
- macOS charges one full `BSDInfo` before the `libproc` call. It includes exited processes in the query and treats `SZOMB` as exit. The start uses UTC seconds in the C locale form of `ps -o lstart=`.

## Invariants

- `liveness` gives `Gone` after exit, even before the parent collects the status. A different start or `OtherUser` gives `Replaced`.
- An exhausted allowance or deadline gives `ProcessError::Budget`. Propagate this error. It proves nothing about the process.
- Other failures to read the start give `Alive` in `liveness`. Recovery requires evidence of exit or replacement before it releases a prepared claim.

## Limits and gotchas

- Allow `record_bytes + 2` for a record, its newline and the preceding byte. A smaller allowance can stop each pass at the same position. A full tail can deliver every complete line and still give `TailStop::Allowance` on the final read. Prompt settlement accepts those lines. A receipt check without proof reports a stop.
- A deadline or allowance stop carries a continuation cursor. `OversizedRecord` gives a position inside the line. Use it only when the line cannot contain the proof. See [receipt checks](codex-route.md#the-receipt-and-the-cursor).
- Linux can lose the executable link when only the first thread exits. A missing link alone cannot replace the check of the process record.
- A starting process can give an empty command line or environment. `empty_text` checks the executable link. A readable link gives `ProcessError::Empty`. Otherwise the caller gets the link error, including `Gone`. The [Codex search](codex-route.md#the-owner-of-the-thread) propagates `Empty`.
- The command line prefix can cut an argument. The environment reader visits only complete variables. The descriptor scan limits each visit to 4,096 entries. It checks the link again after reading the access flags because the process can reuse a descriptor.

## Why it is this way

A PID can name a new process. A path can name a new file. A read limit can hide the end of either search. Separate identities and stop reasons prevent a second submission when the first one can still succeed.
