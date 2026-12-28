# cargo-courier: the mailbox and the wake

## What it is

A mailbox keeps the mail of one recipient. A claim assigns a delivery attempt to one process. A wake starts one pass over the work that is due. No process needs to stay with the mailbox between passes.

The [send path](claude-route.md) describes how mail reaches a mailbox. The [Codex route](codex-route.md) describes the queue and prompt holds. The [README](../../../crates/cargo-courier/README.md) gives the commands, settings and files that other programs read.

## How it works

### Files and commits

`Mailbox` in `src/mailbox/mod.rs` names one folder under `mailboxes/` in the state folder.

| File or folder | Contents |
| --- | --- |
| `.lock` | The file for the exclusive lock |
| `schedule.json` | Versions, counts, reservations, deadlines, prompts, wake, notices and cleanup position |
| `index.json` | One entry per message in arrival order, with its size, identity and claim state |
| `tmp/` | Files before publication |
| `pending/<message>.json` | The complete immutable message, also while a claim holds it |
| `delivery/<delivery>.json` | One `StoredClaim` or direct delivery record, without the body |
| `receipts/<priority>/<page>.json` | Results by message ID |
| `repeat.json` | Counts of direct, stored and held copies by sender and text |
| `damaged/` | Items that need the owner |
| `moved/<message>.json` | Waiting messages that `move start` took out of this service |

`Mailbox::existing` creates nothing. Mail in the index without a schedule gives `ScheduleMissing`. `Mailbox::create` flushes the parent folders and writes the schedule last.

`Mailbox::lock` calls `MailboxLock::with_clock` in `lock.rs` with the remaining wait. `durable::replace` flushes a temporary file, renames it and flushes the destination folder. `durable::publish` refuses an existing target. `durable::remove` flushes the folder after a group of removals.

`Schedule::commit` in `schedule.rs` checks the version that the caller read and advances it. `commit_with_index` checks both file forms before it replaces the index and then the schedule. The new `index_version` identifies that index. A change to the schedule alone keeps this field.

### Admission

`mailbox::admit(request: &AdmitRequest, now: Timestamp, settings: &Settings, budget: &mut Budget) -> Result<Admitted, AdmitRefusal>` finds the timer programs first. The following steps run in `src/mailbox/admission.rs`.

1. Under the lock, `reserve` checks for a stored result before it checks the age of the message. `same_message` compares the ID, sender, recipient, priority, send time and body checksum. A match gives `AlreadyStored`. A different message with the same ID gives `IdReused`. A live writer of the same ID can give `InProgress`.
2. `capacity::admission` checks the message count and file bytes for the priority. Counts include reservations and claims. Routine mail leaves the urgent reserve free. `receipts::has_room` counts each ID once, including reservations and mail that still needs a receipt.
3. `repeat::count` makes the last admission check. The schedule then commits the reservation with the writer identity, expiry, size and receipt page.
4. Outside the lock, `store` starts a timer if no confirmed wake covers the work. `pending::write_temporary` writes and flushes the message.
5. Under the lock, `store` reads the records again and checks the writer generation. If a pass used the wake, the writer can release the lock and arm another timer.
6. The writer takes the reservation, publishes the file and adds the index entry. After the commit it retires the unused timer and returns `Stored { due, wait }`.

If the file never reached its final name, `withdraw` releases the reservation.
It removes the count only if this admission added it or replaced the reservation that owned it. With a published file, `Unsettled` leaves the wake for recovery.

### Receipts and copies

`receipts::page_of` reads the first eight bytes of the SHA-256 digest of the ID string as a big-endian integer. The remainder after division by `Schedule::receipt_pages` selects the page. The page count stays fixed for the life of the mailbox. `record` replaces entries by ID and writes each affected page once.

`result::lookup(&Mailbox, &ResultQuery, &mut Budget) -> Result<StoredResult, ResultError>` takes no lock. It checks the receipt pages first. A confirmation decides at once. A failure applies to an indexed message only while the same delivery claims it. Otherwise the index gives `Saved` or `Claimed`. If the entry has gone, a second receipt lookup catches a concurrent completion. A sender or recipient mismatch gives `Unknown`.

`repeat.rs` hashes the sender key and body together. Direct and stored mail share one count.
The record keeps the last four IDs per text, including held copies. A known ID adds no copy.
It keeps its decision unless the guard removes an earlier copy of the same text. Then the guard can let a held copy pass.
Each new copy starts the window again. The threshold copy and later copies give `Hold`.
Protected mail skips the count. A full record drops the text with the oldest last copy.
For both stored and direct mail, the writer renames a temporary file to `repeat.json` without flushing the file or the folder.
A machine stop can remove or damage the record. The guard treats a missing, empty or damaged record as empty.
It stops no mail and sends no alert to the owner for this damage.

`direct::count` runs after the ID and time checks. It has a separate read allowance.
The count starts no new step after 100 ms or the message deadline, whichever comes first. A disk write can end later.
The count checks the writer state under the mailbox lock. It releases the lock before delivery.
A held copy gets an admission log entry. After a delivery error, the sender tries to remove its new count. It prints any removal error on stderr. An uncertain result keeps it.
A stopped mailbox or a count error gives a cause on stderr. Direct delivery continues without a count.

If the mailbox has no schedule, the count first checks for timer support. With support, `Mailbox::open_with_cleanup` creates the mailbox with the window end in its first schedule.
The count keeps the earlier of the cleanup deadline and the window end. It starts no timer.
`restore` can arm this wake. Cleanup keeps the mailbox until the last window ends and then removes the empty mailbox files.

### Deadlines, slots and batches

Urgent mail is due at once. The first routine reservation starts a batch. `Schedule::delivery_due` adds the quiet period to the later of the batch start and the last prompt. A routine submission starts another interval for waiting mail. A retry observes its retry time and the quiet period after a prompt. A recipient hold keeps routine mail and routine retries.

`Slots::take` in `src/wake/slots.rs` tries a file lock for the priority without waiting. A busy delivery can add its mailbox to `slots/waiting.json`. The list holds 64 entries. After a slot becomes free, `wake_waiting` requests a pass for the oldest waiter of that priority.

`deliver(&DeliveryContext, Mail, &mut Budget) -> Result<Delivered, DeliveryError>` in `src/mailbox/delivery/mod.rs` takes a slot before selection. `immediate::deliver_now` names one message. A pass requests `Mail::Oldest(priority)`.

`Selection::of` in `delivery/batch.rs` uses index sizes under the lock. It takes the oldest unclaimed message first. Only routine mail with a quiet period can add more, up to the count and byte limits. `Reserve` in `reserve.rs` uses file lengths to keep room for checks and settlement. A new batch can shrink before the claim, during text assembly or after route proof. The newest messages wait. A retry keeps its group. If even one message exceeds the read allowance, `ReadsTooLarge` postpones delivery without using an attempt.

### Claims and settlement

`StoredClaim` in `claim.rs` gives each state its own type. `Books` in `settlement.rs` holds the locked records. `Terms` supplies the settings, time and quiet period.

1. `Books::claim` saves a `PreparedClaim` before the index commit. It names the delivery, messages, destination, priority, attempt and process. The first attempt is 1.
2. `DeliveryContext::prepare` in `delivery/attempt.rs` reads the bodies. `Books::set_aside` gives each lost message a separate final rejection. The attempt checks the group size and proves the route for the remaining messages.
3. The transport calls `before_write`. Under the lock, `begin` checks the recipient, generation, hold, due time, claim owner and remaining bytes. `settlement::begin` commits the schedule before it saves `SubmittingClaim`. Only then can the transport write.
4. A postponement before permission uses no attempt. A `RejectedClaim` can have a `retry_at` time. `retry` takes the same arguments as `deliver` with a `DeliveryId` in place of `Mail`. A final rejection keeps the claim and bodies with failed receipts.
5. A possible write starts receipt checks. Until the first check, `Sent::next_check` allows the submitting process the full delivery timeout. `check(&DeliveryContext, DeliveryId)` uses the `read_bytes_left` field of `Sent`. `delivery/awaited.rs` charges a later check before it runs. It builds the text again and skips the transport if the checksum differs or a body is lost.
6. Without proof, the claim keeps the route cursor and counts the check ages that have passed. When no further check fits or remains, it becomes `UncertainClaim`. Its bodies stay. A late proof can still complete it.
7. A proof saves `ConfirmedClaim`. `Books::complete` writes receipts before it removes bodies and index entries. `Books::commit` removes the ended claim after the index and schedule commit. `Delivered::ConfirmedOpen` leaves this work to recovery when the proof fits but settlement does not.

### Recovery and the wake pass

`Pass::do_due_work` in `src/wake/pass.rs` starts with `recover(&Mailbox, Terms<'_>, usize, &mut Budget) -> Result<RecoveryStep, MailboxError>` in `src/mailbox/recovery.rs`.

- Recovery adopts an index ahead of `index_version`. An older index gives `Inconsistent`.
- It completes a published reservation or releases an unpublished one whose writer stopped. `damaged::keep` moves an unreadable publication to `damaged/`. A full folder or duplicate name leaves the file and reservation in place.
- It repairs incomplete settlements before it undoes prepared claims of stopped processes. Recovery releases the mail of a first attempt. A retry recovers its previous attempt and cause. A damaged claim with indexed mail stays for review.
- `capacity::rebuild` recounts pending files in groups after repairs. Recovery also corrects claim deadlines. `RecoveryStep::More` requests another pass at once and ends this one.

For a known recipient the pass then settles prompt holds. `Agenda::due` in `src/wake/agenda.rs` orders the work.

1. Deliver urgent messages one at a time while each delivery makes progress.
2. Check stored submissions.
3. Retry urgent claims, then routine claims.
4. Deliver one routine batch.
5. Check direct records or send their final notices.
6. Run cleanup.
7. Send notices and alerts.

A work error leaves the other work eligible. The pass returns the first error. At the CPU limit, progress permits another pass at once. With no progress, the pass requests a stall alert and delays the remaining work by the repair interval. Notices have a separate time limit.

`Pass::leave_wake` checks the recipient again under the lock. It removes the used or expired wake from the schedule. `Agenda::next_wake` takes the earliest remaining time. Blocked work waits for the repair interval or a specific time from the route. Open reservations wait at least one second.

### Timers, repair and restore

Except during admission of a message, `PreparedWake::store_in` in `src/mailbox/arming.rs` records `Starting` before the timer starts. Outside the lock, `PreparedWake::start` calls `Timers::arm`. It confirms the wake or restores the previous one only if the schedule still names this timer.

`src/wake/timer.rs` checks the repair service instance with `systemctl`. It calls `systemd-run` with a relative delay for the next 10 seconds and a UTC calendar time beyond that. `failure_properties` gives the service one start plus one retry per delay. The last failure starts repair.

- `repair.rs` keeps the error and alert in `repairs/<owner>-<mailbox>.json`. A successful pass removes the request. A failed manual pass checks coverage itself. If it cannot arrange a wake or a repair timer, it opens the alert.
- A repair with a version opens the alert before the check. A repair without a version checks even without a request. A failed check can schedule another repair on the interval grid.
- `WakeCheck::cover` in `wake_check.rs` accepts any loaded usable timer for cleanup alone. For other work, it allows one repair interval after the later of now and the due time. For a gap, it reads the recipient before the lock and checks the agenda under the lock. Restore can arm for now. Repair waits at least one interval.
- `restore.rs` checks groups with separate budgets per mailbox and timer query. It resumes after the position in `restore.json`, then checks earlier names. A failure schedules another restore. `restore_failure.rs` opens one alert on the second consecutive failure of a full restore. Success clears `restore-failure.json`.

### Cleanup and logs

`cleanup::clean(&Mailbox, Terms<'_>, usize, &mut Budget) -> Result<CleanupStep, CleanupError>` checks temporary files, reservations and receipt pages in that order. It removes expired temporary files of stopped writers. It releases expired reservations when the writer stopped and no message file remains. An index entry or claim protects its receipt. A page stays whole even if it alone exceeds the entry limit.

`More` saves the position and earliest expiry for immediate continuation. `Done` sets the next cleanup time. Before `Emptied`, cleanup checks for unknown entries and removes the schedule first. The lock stays. A damaged receipt page stays and gives an alert without failing the pass.

`log::append` writes fixed outcomes and metadata to `log/courier.jsonl`. It omits bodies, paths and error text. The program takes the log lock last and waits at most 100 ms. Size triggers rotation. Cleanup removes old logs. A log error goes to stderr and changes no command result.

### Move to another service

`src/mailbox/transfer/transition.rs` changes the writer of a mailbox. `Transfer::stop` stops the mailbox and lists its mail. `Transfer::start` lets the mailbox take mail again. It does these steps under the lock:

1. Recover the mailbox. If a prepared claim remains, return `Started::Attempt` and move nothing.
2. Link each waiting text into `moved/`. The text then has two names.
3. Change the writer state, take the texts out of the index, and commit the index and the schedule.
4. Remove the old names from `pending/` and return the number of texts.

A start can stop between these steps. The next start finishes it, also when the mailbox takes mail again:

- `linked_texts` finds each name in `pending/` that is the same file as its name in `moved/`.
- `exclude_protected` keeps the names that an index entry or a reservation needs.
- `finish_move` removes the other names and counts them in the result.

If the mailbox already takes mail, the start writes no index and no schedule. A commit there could replace the wake of a sender that waits for the lock.

### Notices and owner alerts

`src/mailbox/notices.rs` supplies the facts. `src/wake/notices.rs` sends each part outside the lock and records progress under the lock. `Notifier::store` in `notifier.rs` uses `admit_with` for protected service mail. The alert duty selects the owner.

- A final failure or uncertainty requests a notice per sender and an urgent owner alert. `DeliveryNoticeState` tracks the sent parts separately. A delivery of service notices alone requests none.
- `Books::record_delay` in `delay.rs` keeps the start of a delay across changes of cause. After 15 minutes of delay, each affected sender gets one notice. The owner learns which senders cannot be reached. For a sender that uses the old mailbox, the pass only prints a line on stderr. A hold or disabled route suppresses delay notices. Cleanup and other notices still run.
- Mailbox alerts cover damage, lack of routine space and stalled passes. A store error leaves the notice open for another pass after the repair interval. `MessageId::of_notice` gives a retry the same ID from the condition start and identifying words.
- `FailureAlerts` in `src/send/failure_alert.rs` handles direct failures and stored deliveries that exceed read limits. A direct `SENT` or stored confirmation ends the recipient condition. Large Claude session searches have a separate condition. `failure_mark.rs` uses empty `.open` and `.sent` files.

### Review and retry

`Review::read` in `src/mailbox/review/list.rs` reads the repair request before it locks the mailbox. It lists unresolved claims, final failures, damaged items and the waiting count. It reads no bodies and omits direct records.

`evidence::close` takes one native record for an uncertain or damaged claim. For a damaged claim, review uses the index and the current conversation. Unless confirmed receipts already prove completion, `Destination::proves_read` must match the complete text. Success uses normal settlement.

`restart.rs` requires a final rejection and its failure notice record. `restart` releases the mail and clears the failure count and notice. The failed receipts stay until replacement. The command commits the prepared wake before it starts the timer. A failed start leaves the mail due. The next pass makes a new delivery at attempt 1. See `the_sender_sees_the_result_of_the_new_delivery` in `review/tests.rs`.

## Invariants

- The lock file stays in place. `require_folders` rejects links below the state folder before changes.
- The mailbox lock stays free during transport calls, timer commands and receipt reads from a conversation. Under the lock, delivery, cleanup and the final recipient check of a pass use `IndexBuild::Forbidden`. If the staff index is absent or stale, cleanup keeps an empty stopped mailbox. A later cleanup can remove it when a current index shows that new mail goes elsewhere.
- Recovery never resubmits a possible write. See `a_submission_of_a_stopped_process_is_only_checked` in `recovery_tests.rs`.
- A timer version identifies the timer. Only the mailbox records decide what is due.

## Limits and gotchas

- `src/mailbox/constants.rs` limits a mailbox to 512 messages, a receipt page to 256 entries and the repeat record to 512 texts. Smaller settings affect admission. `record::read` uses fixed byte and JSON limits.
- `ScheduleHead::read` expects the first five fields within 256 bytes. Another form needs a full read.
- The mailbox allows 16 readable direct records and 64 damaged items. Cleanup never removes damaged items.
- A receipt expires after the retention period from the later of its result time and the message time. A missing or damaged repeat record counts as empty. A failed write of that record does not stop admission.
- Restore allows 60 seconds for checks and 256 units per query. A remote timer gives `RemoteNotBuilt`.
- Log writes have no flush. A crash can lose lines.
- The program never removes `moved/` or its contents. A person must remove them.
- After an interrupted `move start`, the disk count of the mailbox can stay high until the next recount. No decision depends on that count.

### The still clock in tests

`Clock::Still` in `src/budget.rs` fixes the instant of each unit test deadline. A positive lock wait cannot expire on this clock. `tests::controlled` lets a test advance time across threads. `fixture::with_flushes` in `src/mailbox/fixture.rs` can copy the state at each flush for recovery tests.

Debug commands accept `COURIER_TEST_CLOCK=still`. The value `still-no-flush` also skips durable flushes. The value `measure` selects that mode for measurement children. Release builds use the machine clock.

## Why it is this way

- The index records which messages belong to a claim. Rebuilding it from message files would lose that information.
- A crash can interrupt any part of settlement. Each step can run again, so the claim needs no list of receipts already written.
- A calendar time can pass before the timer starts. Relative delays protect near deadlines. Calendar timers cover longer waits across system sleep.
- An immediate pass over the same blocked work could repeat indefinitely. The repair interval limits those attempts.
