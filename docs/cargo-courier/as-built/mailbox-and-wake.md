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

`Schedule::commit` in `schedule.rs` checks the version that the caller read and advances it. `commit_with_index` checks both file forms before it replaces the index and then the schedule. The new `index_version` identifies that index. A change to the schedule alone keeps this field. Versions never wrap. The byte limit applies before the layout check. A newer layout gives `NewerLayout` before the current shape rules apply.

### Admission

`mailbox::admit` finds the timer programs first. The following steps run in `src/mailbox/admission.rs`.

1. Under the lock, `reserve` checks for a stored result before it checks the age of the message. `same_message` compares the ID, sender, recipient, priority, send time and body checksum. A match gives `AlreadyStored`. A different message with the same ID gives `IdReused`. A live writer of the same ID can give `InProgress`.
2. `capacity::admission` checks the message count and file bytes for the priority. Counts include reservations and claims. Routine mail leaves the urgent reserve free. `receipts::has_room` counts each ID once, including reservations and mail that still needs a receipt.
3. `repeat::count` makes the last admission check. The schedule then commits the reservation with the writer identity, expiry, size and receipt page.
4. Outside the lock, `store` starts a timer if no confirmed wake covers the work. `pending::write_temporary` writes and flushes the message.
5. Under the lock, `store` reads the records again and checks the writer generation. If a pass used the wake, the writer can release the lock and arm another timer.
6. The writer takes the reservation, publishes the file and adds the index entry. After the commit it retires the unused timer and returns `Stored { due, wait }`.

If cleanup removes the schedule before the first lock, admission can reopen the mailbox once. A repeat can finish publication for a stopped writer.

On failure, `withdraw` tries to release the reservation. It removes the repeat count only if this admission added it or replaced the reservation that owned it. The count of an uncertain direct copy stays. If publication can have succeeded, `Unsettled` leaves the wake for recovery. The remote answer is `Unknown`. Never infer failure from this result.

### Receipts and copies

`receipts::page_of` reads the first eight bytes of the SHA-256 digest of the ID string as a big-endian integer. The remainder after division by `Schedule::receipt_pages` selects the page. The page count stays fixed for the life of the mailbox. Only admission applies the configured page limits. `record` prepares all affected pages before writing each once. The last entry for an ID wins.

`result::lookup` takes no lock. It reads the page count from the schedule. A missing schedule gives `Unknown`. It checks receipts before the index. A confirmation decides at once. A failure applies to an indexed message only while the same delivery claims it. Otherwise the index gives `Saved` or `Claimed`. If the entry has gone, a second receipt lookup catches a concurrent completion. A sender or recipient mismatch gives `Unknown`.

`SenderKey` uses the staff ID across conversations, the native ID for a session or a name checksum without either ID. The index, receipts and repeat record use the same key.

`repeat.rs` hashes the sender key and body together. Direct and stored mail share one count. The last copy sets the window unless its time exceeds the allowed clock skew. The record keeps the last four IDs per text, including held copies.
A known ID adds no copy. It keeps its decision unless the guard removes an earlier copy of the same text. Then the guard can let a held copy pass.
The threshold copy and later copies give `Hold`. Protected mail skips the count. A full record drops the text with the oldest last copy.

`take_back` has its own read allowance and keeps the deadline of its caller. For lost messages, `take_back_all` uses the budget of the delivery. A failed removal can leave an extra copy until expiry. Stored mail ignores the error. A direct send prints it on stderr.

`RepeatRecord::save` renames a temporary file to `repeat.json` for stored and direct mail. It flushes neither the file nor the folder.
A machine stop can remove or damage the record. The guard treats a missing, empty or damaged record as empty. It stops no mail and sends no alert to the owner for this damage.

`direct::count` runs after the ID and time checks. It has a separate read allowance.
The count starts no new step after 100 ms or the message deadline, whichever comes first. A disk write can end later.
The count checks the writer state under the mailbox lock. It releases the lock before delivery.
A held copy gets an admission log entry. After a delivery error, the sender tries to remove its new count. It prints any removal error on stderr. An uncertain result keeps it.
A stopped mailbox or a count error gives a cause on stderr. Direct delivery continues without a count.

If the mailbox has no schedule, the count first checks for timer support. With support, `Mailbox::open_with_cleanup` creates the mailbox with the window end in its first schedule.
The count keeps the earlier of the cleanup deadline and the window end. It starts no timer.
`restore` can arm this wake. Cleanup keeps the mailbox until the last window ends and then removes the empty mailbox files.

### Deadlines, slots and batches

Urgent mail is due at once. The first routine reservation starts a batch. `Schedule::delivery_due` adds the quiet period to the later of the batch start and the last prompt. A routine submission starts another interval for waiting mail. A routine retry observes its retry time and the quiet period after a prompt. It needs no second batch interval. A recipient hold keeps routine mail and routine retries.

`Slots::take` in `src/wake/slots.rs` tries a file lock for the priority without waiting. A busy delivery can add its mailbox to `slots/waiting.json`. A full list keeps its 64 entries. Try the slot again after registration. A release before registration wakes nobody. Each mailbox still has its own wake. After a slot becomes free, `wake_waiting` requests a pass for the oldest waiter of that priority.

`deliver` in `src/mailbox/delivery/mod.rs` takes a slot before selection. `immediate::deliver_now` names one message. A pass requests `Mail::Oldest(priority)`.

`Selection::of` in `delivery/batch.rs` uses index sizes under the lock. For `Mail::Oldest`, it takes the oldest unclaimed message first. Only routine mail with a quiet period can add more, up to the count and byte limits. `Reserve` in `reserve.rs` uses file lengths to keep room for checks and settlement. A new batch can shrink before the claim, during text assembly or after route proof. The newest messages wait. A retry cannot shrink its group to meet a size limit. If even one message exceeds the read allowance, `ReadsTooLarge` postpones delivery without using an attempt.

The [read budget](bounded-reads-and-processes.md#read-allowances) spans processes. `ROUTE_BYTES` estimates the route reads before proof. After proof, the reservation for the second read is at least the number of bytes that proof used. With fewer than `LAST_READ_BYTES` left, even an unrelated read or pre-write failure can give `ReadLimit`. Check stderr for the cause. After either size refusal, immediate delivery requests a wake now. A pass waits for the repair interval.

### Claims and settlement

`StoredClaim` in `claim.rs` gives each state its own type. `Books` in `settlement.rs` holds the locked records. `Terms` supplies the settings, time and quiet period.

1. `Books::claim` saves a `PreparedClaim` before the index commit. It names the delivery, messages, destination, priority, attempt and process. The first attempt is 1.
2. `DeliveryContext::prepare` in `delivery/attempt.rs` reads the bodies. `Books::set_aside` gives each lost message a separate final rejection. Each lost message keeps its space and leaves the repeat count. One attempt settles only the losses that fit the read allowance. If losses remain, it returns `Postponed` before route proof. If no message remains, it returns `Lost`. The attempt checks the group size and proves the route for the remaining messages.
3. The transport calls `before_write`. Under the lock, `begin` checks the recipient, generation, hold, due time, claim owner and remaining bytes. `settlement::begin` commits the schedule before it saves `SubmittingClaim`. Only then can the transport write.
4. A postponement before permission uses no attempt. A missing or stale staff index at `begin` returns the mail for immediate reconsideration. A `RejectedClaim` can have a `retry_at` time. `retry` uses the same delivery ID. A final rejection keeps the claim and bodies with failed receipts.
5. A possible write starts receipt checks. Until the first check, `Sent::next_check` allows the submitting process the full delivery timeout. `delivery/awaited.rs` uses `Sent::read_bytes_left`. It builds the text again and skips the transport if the checksum differs or a body is lost.
6. Without proof, the claim keeps the route cursor and counts the check ages that have passed. When no further check fits or remains, it becomes `UncertainClaim`. Its bodies stay. A late proof can still complete it. A late rejection for the same attempt can replace uncertainty. A different writer generation prevents another automatic attempt. Other mail can proceed in separate claims.
7. A proof saves `ConfirmedClaim`. `Books::complete` writes receipts before it removes bodies and index entries. `Books::commit` removes the ended claim after the index and schedule commit. `Delivered::ConfirmedOpen` reports confirmation and leaves the remaining work to recovery.

Each receipt read uses `size.fast.seconds` from `waits.conf` or the remaining budget, whichever is shorter.
With 8 seconds per read and 5 seconds for settlement, n later checks that all hang take up to n × 13 seconds.
New urgent mail goes first in each pass.

A fast time fault leaves stored delivery active. The first check reserves no bytes and the claim stays `submitting` with zero checks.
Later checks of stored and direct mail leave claims unchanged and wait for the repair interval.
The next pass after repair resumes due checks, even after the last check age. A completed direct record can still give its notice.

A later check reserves its body and transcript reads in the claim before it releases the lock. Settlement returns unused bytes against the latest stored balance. A crash before the reservation can leave the initial settings, schedule and claim reads uncharged.

### Recovery and the wake pass

`Pass::do_due_work` in `src/wake/pass.rs` starts with `recover` in `src/mailbox/recovery.rs`.

- Recovery adopts an index ahead of `index_version`. It removes reservations for indexed messages and restores missing receipt counts for confirmed claims. An older index gives `Inconsistent`.
- It completes a published reservation or releases an unpublished one whose writer stopped. `damaged::keep` moves an unreadable publication to `damaged/`. A full folder or duplicate name leaves the file and reservation in place. The damage notice excludes that reservation from further passes. Admission can replace a damaged file for the same ID. An I/O error can leave publication unsettled.
- It repairs incomplete settlements before it undoes prepared claims of stopped processes. A separate rejection for a lost message must settle first. Otherwise recovery could release it with the original group. Recovery releases the mail of a first attempt. A retry recovers its previous attempt and cause. A damaged claim with indexed mail stays for review.
- `Books::recount` keeps one lock across all groups and calls `capacity::rebuild` for each group. Reservations count once. An unindexed pending file adds only its disk blocks. Recovery also corrects claim deadlines. `RecoveryStep::More` requests another pass at once and ends this one.

For a known recipient the pass then settles prompt holds. With no staff row, the pass can still use the family in a claim for receipt checks. A disabled route blocks stored submissions and their checks. Direct records use their own route lookup. `Agenda::due` in `src/wake/agenda.rs` orders the work.

1. Deliver urgent messages one at a time while each delivery makes progress.
2. Check stored submissions.
3. Retry urgent claims, then routine claims.
4. Deliver one routine batch.
5. Check direct records or send their final notices.
6. Run cleanup.
7. Send notices and alerts.

A work error leaves the other work eligible. The pass returns the first error. At the CPU limit, progress permits another pass at once. With no progress, the pass requests a stall alert and delays the remaining work by the repair interval. Notices have a separate time limit.

`Pass::leave_wake` permits a staff index build before the lock. It checks the recipient again under the lock. If this check fails, it uses the initial facts for scheduling and reports the error. It removes the used or expired wake from the schedule. `Agenda::next_wake` takes the earliest remaining time. Blocked work waits for the repair interval or a specific time from the route. Open reservations wait at least one second.

### Timers, repair and restore

Except for the timer that protects publication, `PreparedWake::store_in` in `src/mailbox/arming.rs` records `Starting` before the timer starts. Outside the lock, `PreparedWake::start` calls `Timers::arm`. It confirms the wake or restores the previous one only if the schedule still names this timer. `has_wake_for` requires a confirmed, unexpired wake. A later version can cover a reservation even when its timer runs after the original due time.

Keep the previous timer until confirmation. Overlapping failed starts can leave a timer name without a timer. Repair and restore can replace a missing timer even during a start. A schedule-only change can arrange recovery while the index is ahead.

`src/wake/timer.rs` checks the repair service instance with `systemctl`. It calls `systemd-run` with a relative delay for the next 10 seconds and a UTC calendar time beyond that. `failure_properties` gives the service one start plus one retry per delay. The last failure starts repair. The manager interpolates retry delays, so the list must form a positive, nondecreasing geometric sequence.

`unit_name` includes the owner, mailbox and version. Use the same name when detecting a used timer. The 255-byte limit includes the suffix. Use `%i` for the repair instance because `%I` converts hyphens to slashes. The start uses half the remaining time to leave time for retirement.

- `repair.rs` keeps the error and alert in `repairs/<owner>-<mailbox>.json`. A successful pass removes the request. A failed manual pass checks coverage itself. If it cannot arrange a wake or a repair timer, it opens the alert.
- A repair with a version opens the alert before the check. A repair without a version checks even without a request. A failed check can open the alert and schedule another repair on the interval grid. Requests for one owner and mailbox that select the same grid time share one timer name.
- `WakeCheck::cover` in `wake_check.rs` accepts any loaded usable timer for cleanup alone. For other work, it allows one repair interval after the later of now and the due time. For a gap, it reads the recipient before the lock and checks the agenda under the lock. Restore can arm for now. Repair waits at least one interval. If the recipient or agenda read fails, the stored deadline supplies the fallback. Include new work in both the agenda and the schedule coverage check.
- `restore.rs` checks groups with separate budgets per mailbox and timer query. It resumes after the position in `restore.json`, then checks earlier names. A failed check does not stop other mailboxes. A timed-out query with less than a full attempt left counts as unchecked. A failure requests another restore for the same scope. Without a known machine name, restore records no failure and requests nothing. Without timer programs, it requests nothing and leaves the alert open. `start_once` accepts an existing timer or its service. `restore_failure.rs` opens one alert on the second consecutive failure of a full restore. Success clears `restore-failure.json`. A single-mailbox restore leaves this file alone. Repair and restore send open alerts outside the lock, even after an arming failure.

### Cleanup and logs

`cleanup::clean` checks temporary files, reservations and receipt pages in that order. It removes expired temporary files of stopped writers. It releases expired reservations when the writer stopped and no message file remains. An index entry or claim protects its receipt. A page above the entry limit must be the first counted work of a call.

A temporary name gives only a PID. Without a reservation for that PID, cleanup requires `Gone`. A reused PID can delay removal. Expired files and reservations that must stay wait for the repair interval. Referenced expired receipts wait for the receipt retention period.

Call `keep_until` before `move_after` because the saved position includes the earliest expiry. `More` saves the position and earliest expiry for immediate continuation. `Done` sets the next cleanup time. Before `Emptied`, cleanup checks for unknown entries and removes the schedule first. The lock stays. The first damaged receipt page gives a notice without failing the pass. A successful read clears its notice. An unknown entry blocks removal and gives an error after the schedule commit. After schedule removal, errors go only to stderr.

`log::append` writes fixed outcomes and metadata to `log/courier.jsonl`. It omits bodies, paths and error text. The program takes the log lock last and waits at most 100 ms. Size triggers rotation. A rotation error still permits an append, so the current file can exceed its limit. Cleanup removes old logs. A log error goes to stderr and changes no command result.

### Move to another service

`src/mailbox/transfer/transition.rs` changes the writer of a mailbox. Recovery and the change of generation share one lock. An odd writer generation accepts mail. An even one blocks admission and stored submissions. `Transfer::stop` ends the delay. A prepared claim can defer the list. `Transfer::start` lets the mailbox take mail again. It holds the lock throughout the move.

1. Recover the mailbox. If a prepared claim remains, return `Started::Attempt` and move nothing.
2. Link each present waiting text into `moved/`. The text then has two names.
3. Remove old failure receipts from readable pages before the index loses those messages. A damaged page stays and still prevents admission of the same ID.
4. Commit the index and the new writer generation.
5. Remove the old names from `pending/` and return the number of texts.

A start can stop between these steps. The next start finishes it even when the mailbox already accepts mail.

- `linked_texts` finds each name in `pending/` that is the same file as its name in `moved/`.
- `exclude_protected` keeps the names that an index entry or a reservation needs.
- `finish_move` removes the other names and counts them in the result.

If the mailbox already takes mail, the start writes no index and no schedule. A commit there could replace the wake of a sender that waits for the lock.

### Notices and owner alerts

`src/mailbox/notices.rs` supplies the facts. `src/wake/notices.rs` sends each part outside the lock and records progress under the lock. `Notifier::store` in `notifier.rs` uses `admit_with` for protected service mail. The alert duty selects the owner.

- A final failure or uncertainty requests sender notices and an urgent owner alert. `send_delivery` groups messages by reply route. The claim keeps a rejection cause or the last check result. `DeliveryNoticeState` tracks the sent parts separately. A group of service notices alone gets a sent marker without another notice. A sender without an ID can share the service name checksum.
- `Books::record_delay` in `delay.rs` keeps the start of a delay across changes of cause. The 15 minutes start at the later of the delay and the message due time. The pass tracks each sender through an indexed message. It transfers that marker when the message leaves. The owner alert lists unreachable senders. Later omissions can appear only on stderr while the alert receipt remains. For a sender that uses the old mailbox, the pass only prints a line on stderr. A hold or disabled route suppresses delay notices. Cleanup and other notices still run.
- Mailbox alerts cover damage, lack of routine space and stalled passes. A store error leaves the notice open for another pass after the repair interval. `MessageId::of_notice` gives a retry the same ID from the condition start and identifying words.
- `Notifier::store` treats `IdReused` and `Unsettled` as success for a notice. A crash before the progress update can permit a duplicate after the receipt expires. After a time limit, untried notices stay due if at least one notice succeeded. If none succeeded, the open condition notices wait for the repair interval. Failed condition notices move to the end of the list. A delay notice has no stored position.

### Recipient and machine alerts

`FailureAlerts` in `src/send/failure_alert.rs` uses a new ID and an empty mark for each alert. Direct faults, stored read limits and the [third server end](codex-route.md#early-ends-and-the-pause) share one condition per mailbox. A direct `SENT`, including `submitted`, or a confirmation of stored mail by `send` or `wake` clears it. Review and recovery alone leave it. The owner can also be the recipient. Claude session searches have a separate machine mark.

1. Claim `.open` before storage. Another failure can take the mark after the alert time limit.
2. Rename it to `.sent` on success. Try to remove it on error. A crash or slow final write can leave a stored alert without its mark.
3. During cleanup, remove recipient marks for unlisted mailboxes. A failed staff lookup leaves the remaining marks.

A wait fault opens one urgent stored notice for the holder of `courier.alert.duty`.
A failed `send` reports the fault first. Each pass checks for faults at its end, even without a due check.
The notice and its `machine-failures/wait-times.open` mark use `delivery_timeout`.
The first command that loads both valid times removes the mark, including its `.sent` form.

Other failure alerts and their open marks use `size.short.seconds`. With a fault in that time, they use `delivery_timeout`. `send` limits settlement to three seconds beyond the message deadline. After the result line, `send` shares one deadline across alerts and their settlement. It ends 4.5 seconds after the earlier of the result and the message deadline. A disk write in progress can finish later.

### Review and retry

`Review::read` in `src/mailbox/review/list.rs` reads the repair request before it locks the mailbox. It accepts different index and schedule versions. It lists uncertain and damaged claims, final failures, damaged items and the unclaimed count. An inconsistent change request can trigger a recovery wake. It reads no bodies and omits direct records.

`evidence::close` takes one native record for an uncertain or damaged claim. For a damaged claim, review uses the index and the current conversation. Unless confirmed receipts already prove completion, `Destination::proves_read` must match the complete text. Success uses normal settlement. The evidence read accepts at most `check_bytes` and can read one more byte. It uses the deadline of the review. A change of time zone can change the reconstructed text and invalidate proof. Review refuses a retry while the writer is stopped.

`restart.rs` requires a final rejection and its failure notice record. `restart` releases the mail and clears the failure count and notice. The failed receipts stay until replacement or transfer. Transfer skips damaged pages. Recovery uses the index and the failure notice to finish an interrupted release. Count the replacement receipts again even when `record` adds no new IDs. The command commits the prepared wake before it starts the timer. A failed start leaves the mail due. The next eligible delivery starts at attempt 1. See `the_sender_sees_the_result_of_the_new_delivery` in `review/tests.rs`.

## Invariants

- The lock file stays in place. Replacing it would permit a second writer. `require_folders` rejects folder links below its base. The base itself can be a link. Cover new removal and replacement paths in `tests/removal.rs`. Its isolated filesystem checks that links leave outside targets unchanged.
- Release the mailbox lock before transport calls, timer commands and transcript reads. `before_write` takes it again for the final check. Under the lock, delivery, cleanup and the final recipient check of a pass use `IndexBuild::Forbidden`. If the staff index is absent or stale, cleanup keeps an empty stopped mailbox. A later cleanup can remove it when a current index shows that new mail goes elsewhere.
- Recovery never resubmits a possible write. See `a_submission_of_a_stopped_process_is_only_checked` in `recovery_tests.rs`.
- A timer version identifies the timer. Only the mailbox records decide what is due.

## Limits and gotchas

- `src/mailbox/constants.rs` limits a mailbox to 512 messages, a receipt page to 256 entries and the repeat record to 512 texts. The two priority counts share the 512 places. An excessive sum resets both counts and preserves the byte settings. A receipt check larger than the attempt allowance resets both read settings. The batch limit is 32. Smaller settings affect admission. Keep the read limits independent of these settings so older files stay readable. `record::read` accepts only regular files. Keep parser error text out of loss reports because it can quote the message.
- `ScheduleHead::read` expects the first five fields within 256 bytes. Another form needs a full read. Append new fields after these five. Include new notices in the schedule size tests.
- The mailbox allows 16 readable direct records and 64 damaged items. Cleanup never removes damaged items. At `DAMAGED_NOTICES`, a new notice can replace the oldest one with no item, even if still open.
- A receipt expires after the retention period from the later of its result time and the message time. A missing or damaged repeat record counts as empty. A failed write of that record does not stop admission.
- Restore allows 60 seconds for checks and 256 units per query. A remote timer gives `RemoteNotBuilt`.
- Log writes have no flush. A crash can lose lines.
- The program never removes `moved/` or its contents. A person must remove them.
- After an interrupted `move start`, the disk count of the mailbox can stay high until the next recount. No decision depends on that count.

### The still clock in tests

Unit tests use `Clock::Still` by default. It fixes the instant of a deadline. A positive lock wait cannot expire on this clock. `tests::controlled` lets a test advance time across threads. `fixture::with_flushes` in `src/mailbox/fixture.rs` can copy the state at each flush for recovery tests.

Debug commands accept `COURIER_TEST_CLOCK=still`. The value `still-no-flush` also skips durable flushes. The value `measure` uses the machine clock and normal flushes for measurement children. Release builds use the machine clock.

## Why it is this way

- The index records which messages belong to a claim. Rebuilding it from message files would lose that information.
- A crash can interrupt any part of settlement. Each step can run again, so the claim needs no list of receipts already written.
- A calendar time can pass before the timer starts. Relative delays protect near deadlines. Calendar timers cover longer waits across system sleep.
- An immediate pass over the same blocked work could repeat indefinitely. The repair interval limits those attempts.
