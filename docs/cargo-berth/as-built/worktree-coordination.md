# cargo-berth

## What it is

`cargo-berth` is a reservation engine for repositories worked on through several git worktrees at once. When more than one worktree edits the same repository, two failures recur: two workers edit the same file and discover it at merge time, and work lands on trunk in an order that breaks a dependency neither worker recorded. `cargo-berth` gives those facts a home. A worktree announces the repo-relative paths it is about to touch, the tool answers whether those paths are free, and if they are it records the claim in the same locked step that decided it. Ordering between overlapping reservations is recorded as edges, integration is gated on the predecessor reaching the edge's ordering target, and both answers are enforced by git hooks rather than by convention. The interface is repo-relative paths and reservation ids; there is no separate board file to keep in sync, because every fact the tool reports is either journalled or recomputed from git.

## How it works

### Per-target reconciliation

Reconciliation reads each recorded local integration branch once, batches the reservations judged there, and derives their evidence, settlement, and merge extents against that branch. A lane that reaches its integration branch can release there; a later change made only on that branch is outside the lane's merge extent. The repository trunk comes from the main worktree's configuration, so the same pass gives the same answer from every worktree; it also supplies `ahead_behind_main` and cross-target ordering evidence. A missing non-trunk branch is shown as unresolved and its live reservations are judged at the repository trunk; unlanded ones receive `target_missing`. Released reservations retain their existing proofs, subject to the usual lost-evidence revalidation. A cheap drift can use the recorded merge extent of another worktree again after it reads only the files that it judges; [hook-cost.md](hook-cost.md) states the conditions.

For a present non-trunk target checked out in a registered worktree, reconciliation keeps a cover reservation in that checkout. The cover targets the integration branch's own parent and protects the branch's whole committed diff plus dirty paths. An existing non-released reservation in that checkout with the same recorded parent target also covers it, regardless of its claim source. A new engine cover takes the checkout's coordination-run marker or creates and publishes one; it publishes no session mapping, so an unmapped session joins through the marker. The cover extent refreshes each pass as lanes land. Lanes targeting the branch settle only when an existing cover was observed at that branch's current tip in the pass. A cover created in the pass qualifies on the next pass. When the branch lands on its parent, the cover's empty extent ends its run. Missing targets need no cover. A missing cover raises `target_uncovered` only for reservations that need it to end.

Overlap containment compares a foreign holder's committed work with the acting checkout's HEAD.
For different targets, it also checks which paths the holder would add to the acting target's tip.
Dirty paths and earlier scopes that the current comparison cannot explain stay protected.
A lane that targets its integration branch sees no committed overlap from that branch's cover.
A checkout on `main` sees the full difference from the cover.
The edit check reads loose or packed target refs without a lock.

### Storage

All checkouts share the ledger in `<common Git directory>/cargo-berth/`.
The main checkout uses `main-worktree/` there.
A linked checkout uses `checkouts/<birth-seconds>-<nanoseconds>-<inode>/`. The table calls either directory `<entry>`.
One metadata read gives the birth time, modification time and inode of `commondir`. Only the JSON mark uses the modification time.
Nanoseconds have nine digits. A rename preserves the entry. The journal keeps the original name.

The reader checks the registration before lookup and again before accepting a Git identity.
Ordinary lookup reads no link and lists no directories.
Only a hard link to `commondir` requires a search for another registration with the same device and inode.
The Git marker sweep checks the registration through the same directory descriptor that it uses for removal.
A symbolic link at the entry path prevents migration and cleanup.

The locked pass reads each owner from the filename or `identity.json`.
A readable regular file at the destination takes priority.
An unreadable Git identity stops linked migration only while an old folder or archive exists.
During sorting, the pass can move `identity.json` to the archive if a hold remains for an absent checkout.
It can then remove the old folder.
The pass publishes or syncs up to 32 checkout identities in parallel.
For a checkout with a Git identity, the pass waits for the parallel operations before it removes the old identity folder.
It replaces or removes stale links at `worktrees/<name>` and keeps the relative link for install 27.
A pass with pending migrations syncs each required shared directory once.
The pass then moves run markers for up to 32 checkouts in parallel.
Each worker verifies the entry and the link before it moves an active marker.
It skips deferred checkouts and entries that name another active run.
It reuses a matching marker copy. Otherwise, it copies the active Git marker into the entry.
It syncs and reads the copy before it verifies the source again through the open Git directory.
It removes the Git marker and syncs that directory before it removes the Git identity.
The board reports conflicting active runs and regular files at link paths as `checkout_repair_failed`.
After a stop, the earlier run keeps priority only while the Git marker names it.
After Git removal, both programs select the run in the intact entry if they recover the same checkout ID.
Install 27 also needs a working link. A whole-second mark without a Git identity gives it another ID, as described below.
Repeat the command that selects the intended run and verify publication.

A locked command publishes in the entry first.
It tries to install a missing link for a linked checkout.
With a matching link or in the main checkout, it removes the Git marker and syncs Git.
It then restores a missing entry marker without replacing a competing marker.
Without a working link, it publishes the same run in Git by rename.
A held check writes only the entry before the first complete pass.
A cover that finds no marker uses a hard link to preserve a concurrent restore.

Use the same installation order on Linux and macOS.

1. Save the installed program with its revision in the filename.
2. Save the rows and counts from `scripts/check_holders.py` for each repository.
3. Replace the program by one rename.
4. Immediately record the IDs from `pgrep -x cargo-berth`.
5. Wait for those processes to end.
6. Run `cargo-berth board --json` in each repository.
7. Stop until you understand each `checkout_repair_failed` alert.
8. Run the same script again. A larger `no marker` count indicates a loss.

Agent hooks can start the first pass earlier. In Hana the hooks make that pass.
The Hana showrunner checks for lost markers.
For a missing marker, use the restore command in “Install the new program” in `operations.md`.

While install 27 and the new program can both run, do not rename a Git registration directory.
Before you reuse an old checkout name, complete one pass with the new program after removal.
Run `cargo-berth board --json` and repair any `checkout_repair_failed` alert first.
Install 27 can follow an old link and overwrite another checkout’s entry.
Its reservations stay open.
Install 27 cannot recover whole-second identities without the Git file.

If two registrations use one ID, the pass keeps both registrations and all old files for that ID.
A locked claim can still move its marker from Git to the entry.
Identify the copy from the paths in `checkout_repair_failed`.
Remove the copy’s Git marker and Git Bash baseline.
Remove only the identity files that the alert identifies for removal in the copy.
Keep unreadable records and records with other IDs.
Run `cargo-berth board --json` there and verify the ID.
The sweep keeps an unreadable marker.
A locked `claim --run N` or the first edit of a mapped session can replace an unreadable marker file and report `published`.
Restore access or restore that marker from a verified backup.
For a damaged install 27 record, the pass uses the matching registration's unique Git ID.
Without a registration or Git ID, the pass keeps the damaged folder.
Until repair, the pass keeps each file owner's Git ID and active Git marker.
Repair the folder before another claim or locked edit to prevent marker loss.
The board reports `checkout_repair_failed` for the damaged folder.
That folder alone cannot identify the holder for a `holder_without_checkout` alert.
A separate valid archive can identify the holder.
Compare the damaged folder with open reservations before removal.
Without `identity.json`, the pass can remove unidentified files with the folder.

If the whole repair pass fails, the board shows `checkout_repair_failed` and omits `holder_without_checkout`.
Repair that failure first.
A cover can remain without a marker.
A held check can restore the marker automatically when it identifies the caller.
Other callers must use the restore procedure under “Install the new program” in `operations.md`.

A copy keeps the main identity. A linked checkout without a matching entry or Git identity receives a new ID.
A rename or a move on the same disk keeps the entry.
The pass removes stale links and saves each open holder without a registration under `checkouts/<identity>/`.
Verify that the replacement checkout contains all the work of the reservation, including uncommitted edits.
If it does, run `cargo-berth resolve <id> --recovered` there.
If it does not, restore the old checkout.
The pass also moves idle Bash baselines. The hook uses the old baseline if the move fails.

The sweep removes links for absent registrations.
It keeps each registered entry, including prunable registrations, and each identity with an open reservation.
An unreadable registration stops entry removal. Quick edits skip the sweep.

| File | Role |
| --- | --- |
| `journal.ndjson` | NDJSON record of every mutation, append-only between compactions. Truth. |
| `journal.ndjson.compact.tmp.<uuid v7>` | Staging path for a compacted journal, file-locked by its writer and renamed over `journal.ndjson` once its replay matches the original's. A `.checkpoint` sibling holds its replay checkpoint. Compaction removes an unlocked one older than 24 hours. |
| `journal-compaction-refused.json` | The journal file and length at which an automatic compaction failed, and why. Holds automatic compaction back until the journal grows past that length by the compaction threshold. |
| `journal-operations.json` | The counts of the last compaction plan for each journal operation and for each rule that keeps history, for a person to read. No command reads it. |
| `kept-work.json` | The last proof result of each kept commit, and the message state of its reservation ([Kept commits](#kept-commits)). Disposable: without it, a commit gets one more proof and an owner can get one more message. |
| `earlier-ends-checked` | An empty file. It exists after the one pass over the reservations that an earlier version ended ([Kept commits](#kept-commits)). Without it, the next append does the pass again. The quick claim of a hook does not. A reconciliation that records nothing and finds no commit without a ref does not write it. |
| `reservations.json` | Materialized projection of the journal. Disposable cache. |
| `reservations.json.tmp` | Staging path for the atomic rename that publishes a projection. |
| `replay-checkpoint.json` | Serialized replay of the journal's first bytes, so a replay decodes only the records after them. Disposable cache. |
| `replay-checkpoint.json.<uuid v7>.tmp` | Uniquely named staging path for the rename that publishes a replay checkpoint. |
| `mutation.lock` | The single file lock every mutating verb takes. |
| `repo-instance-id` | Identifies the ledger's repository instance. |
| `<entry>/identity.json` | Checkout identity with the registration time for a linked checkout. |
| `cargo-berth-run-id` | Readers check Git first. Install 27 and locked commands without a working link write this marker. |
| `<entry>/run-<identity>` | The writer publishes the run here. A held check keeps a matching marker. |
| `<entry>/bash-<identity>.json` | Bash comparison baseline and its lock. |
| `session-identities.json` | Harness session id to reservation id mapping. |
| `hook-told-<reader>.json` | The lines that one hook reader received, and the facts of each incursion line. `hook-told-repository.json` has the `holder_unread` alerts that the repository received. |
| `hook-quiet-<reader>.json` | The state digest, the time and the foreign-held files of the last quiet answer to one hook reader. Disposable cache. |
| `merge-answers-v2.json` | Saved merge answers share paths and lists. The first save uses answers from `merge-answers.json` if the new file is absent. |
| `merge-failures.json` | The merge commits whose repeated merge failed in the last hour, so that a `PostToolUse` call does not wait for the same merge again. Disposable cache. |
| `gate-targets` | Sorted recorded targets of non-released reservations other than the trunk, one full ref per line; the `reference-transaction` hook's shell filter, rewritten from replay. |

The projection is never authoritative, and it carries only what is read back from it: schema version, repository instance id, generation, journal end offset, and journal fingerprint. It holds no copy of the events, so the cost of publishing one is set by live replay state rather than by how many records the journal has ever carried.

The two schemas version independently. The journal's `CURRENT_SCHEMA_VERSION` is 2 and every record must carry it, while the projection owns `CURRENT_PROJECTION_SCHEMA_VERSION`, at 3. `read_once` reads a small `ProjectionSchemaHeader` and validates its version before decoding the rest, mirroring the journal's own header-first read. `read_validated` answers `ProjectionSynchronization::RebuildRequired` for a missing file and for any schema version other than the current one, so an unreadable cache is discarded and rebuilt rather than failing the command. Malformed bytes, a repository-identity mismatch, a cache ahead of the journal, and a fingerprint mismatch stay fatal, because none of them establishes that the file is a readable cache for *this* repository.

### The transaction surface

`ledger/mod.rs` exposes exactly one way to change state:

```rust
pub(crate) fn transact<Rejection>(
    &self,
    worktree_id: WorktreeId,
    coordination_run_id: CoordinationRunId,
    validate: impl FnOnce(ReplayedLedgerState<'_>) -> TransactionValidation<Rejection>,
) -> Result<LedgerTransactionOutcome<Rejection>, LedgerTransactionError>
```

The sequence inside is fixed: acquire the mutation lock, replay the journal (resuming from the replay checkpoint) to a `ReplayedLedgerState`, hand that state to the caller's `validate` closure, and — only if the closure returns an accepting `TransactionValidation` — append the record it produced. `transact_with_committed_action` extends the same hold to git side effects that must not be observed apart from the record, so the ref write and the journal append cannot be seen out of order. Its validator may return `CommittedActionValidation::AppendWithPrerequisites`, which appends prerequisite records in order and then the operation in the same transaction; an integrated `release` uses it to append `EvidenceRevalidated` ahead of `Release`. After the transaction returns and its lock drops, `Ledger::conclude` compacts the journal when a rewrite can free at least 16 MiB of superseded records and expired finished history (see [Journal compaction](#journal-compaction)).

`MutationLock::acquire` first attempts immediate acquisition, then queues a blocking `std::fs::File::lock` on a helper thread. Its caller waits up to `MUTATING_VERB_CONTENTION_TOLERANCE` (60 s), giving up with exit 6 and the same contention message. A timed-out receiver closes, so the helper releases any lock it subsequently acquires. Blocking waiters wake on release instead of sleeping through a polling interval. There is no advisory protocol layered on top and no lock-free append path. `PIPE_BUF` atomicity governs pipes, not regular files, so no record small enough exists to make an unlocked append safe.

Read paths do not take the lock. `Ledger::read_for_edit_check` replays through `read_validated_journal` without locking and without invoking git, which is what makes the hot `check` path cheap.

Projection maintenance is `ProjectionSynchronization`, and `ProjectionError::CacheAhead` is the specific case where the cache claims a generation the journal cannot justify — treated as corruption of the cache, never of the journal, and repaired by rebuild.

### The journal operation union

`JournalOperation` carries twenty-nine variants: `Claim`, `HolderMergeExtentObserved`, `MergeExtentObserved` (replayed from older journals, no longer written), `Widen`, `Narrow`, `Checkpoint`, `Resnapshot`, `Retarget`, `UnrecordedTargetsPinned`, `Renew`, `Release`, `ReplaceReleaseDisposition`, `EvidenceRevalidated`, `Answer`, `OverlapRefused`, `ResolveDefer`, `Sequence`, `RetireCyclicOrderingEdge`, `Incursion`, `ResolveIncursion`, `ForcedIntegrationPermit`, `ConsumeForcedIntegrationPermit`, `Bypass`, `RebindWorktree`, `RelocateWorktree`, and the four that carry integration proof across a restart — `ScopedPatchEquivalenceChecked`, `ScopedPatchComparisonAttempted`, `SuccessorScopedPatchEquivalenceChecked`, and `SuccessorScopedPatchComparisonAttempted`. Every record also carries its actor — worktree id and coordination run id — and a `RecordedAt`.

Every record of an act of its caller also carries `identity_inputs`: the process inputs available when its actor was resolved — the invocation directory plus `CARGO_BERTH_SESSION_ID`, `CLAUDE_CODE_SESSION_ID`, `CARGO_BERTH_RUN`, `GIT_DIR`, and `GIT_COMMON_DIR`. Both session variables are recorded because either can name the harness session: `CARGO_BERTH_SESSION_ID` when set, otherwise `CLAUDE_CODE_SESSION_ID` for any command other than `cargo-berth hook` and the managed git hooks. Each is a tagged state rather than a bare string (the directory as `utf8`/`too_long`/`non_utf8`/`unavailable`, each environment value as `unset`/`utf8`/`too_long`/`non_utf8`), each is bounded at `MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES` (256 JSON-content bytes) with `too_long` retaining only `observed_bytes`, and both the field and its `claude_code_session_id` input are additive: a record that omits `identity_inputs` decodes it as `JournalMutationIdentityInputs::Unrecorded`, and a `recorded` set that omits `claude_code_session_id` decodes that input as `ClaudeCodeSessionAtMutation::Unrecorded`. The program writes no `Unrecorded` session input. It writes a derived observation without `identity_inputs` (`JournalOperation::is_derived_observation`): the two merge extent observations, `EvidenceRevalidated` and the four scoped patch records. Each command that reads the same state derives the same facts, so these records need no process inputs. `actor`, `resolved_session` and the time stay in each record. These bytes are journal evidence, not replay state. No reader uses them for a decision or a message. Two limits apply at append (`ledger/record_size.rs`). `CallerJournalInput::validate` holds the part of a record the caller supplied — scopes, provenance, purpose, new reasons, explicit widenings, permit and release reasons, the retarget branch — to `MAXIMUM_JOURNAL_RECORD_BYTES` (16 KiB). `DerivedJournalRecord::encode` holds the complete record, newline and engine-derived evidence included, to `MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES` (4 MiB). Derived evidence, such as one answer binding per holder, never counts against the caller's limit. The conversion to `CallerJournalInput` matches every operation, so a new variant chooses its caller part at compile time.

`Claim` carries the origin of the reservation as `ClaimSource::{WorkPlan, FirstTouch, Explicit, Enrolled, Cover { covered_branch }}` — a claim made under a named plan and phase, one created by first touch, one a user stated outright, one `init` enrolled from a worktree's existing changes (see [worktree-enrollment.md](worktree-enrollment.md)), or one reconciliation made to cover a checked-out integration branch. `Widen` carries a reason distinguishing drift-driven widening from an explicit one. `Narrow` names files that a drift check removed from an active reservation (see [Drift](#drift)). A program from before `Narrow` cannot read a journal that contains it.

### Journal replay

`ledger/journal/mod.rs` replays the journal into a `JournalReplay`: the folded `RetainedReservationSet`, or the first `ReservationReplayError` the fold met; the coordination events; the repository identities that wrote records; the record count; the end offset; the FNV-1a fingerprint; the generation; and `SupersededExtents`, the merge extent observations later observations supersede. Each complete record is decoded once and handed to `JournalReplay::apply_record`, which folds it into the reservation set through `RetainedReservationSet::apply` and moves it into `coordination_events` when `JournalOperation::is_coordination_record` holds. After the first fold error no later record is applied to the set, so the result equals a fold of the whole record list that stops at that error.

Coordination readers receive `coordination_events()` and nothing else: `OrderingGraph` replay, the board's overlap answers and alerts, worktree enrollment's reservation history and overlaps, forced-integration permits, the gate's `decide`, the bypass audit, and pending-bypass recovery. The predicate admits every `Claim`; a `Widen` whose authorization is `Enrollment`, `Sequence`, `SequencePerHolder`, `SequenceWithExistingEdges`, `Defer`, or `Override`; `Answer`; `ResolveDefer`; `Sequence`; `RetireCyclicOrderingEdge`; `ForcedIntegrationPermit`; `ConsumeForcedIntegrationPermit`; and `Bypass`. Every other record, merge-extent observations, evidence revalidations, and scoped-patch verdicts among them, is read only by the reservation fold. `OverlapRefused` is a no-op there: it changes no reservation, edge, answer or incident. Compaction retains it while any reservation it names remains, and may expire it with finished, unreferenced history. `ReplayedLedgerState`, `ValidatedJournal` (from `Ledger::read_validated_journal`), and `ReconciledJournalSnapshot` expose `reservations()` and `coordination_events()`; `EditCheckLedgerSnapshot` holds the reservations, the `WorktreeContext` and the `BerthConfig`, with no coordination events. None carries the full event list.

An append advances the transaction's replay instead of replaying the journal again. `Journal::advance_repairing_tail` seeks to the replay's end offset, reads only the bytes after it, folds their complete records through `JournalReplay::advance_over`, continues the fingerprint over those bytes, and truncates an incomplete final record. `advance_over` is all-or-nothing: a decode error leaves the replay unchanged, and a corrupt record reports its line number over the whole journal, as a full replay does. A journal shorter than the replay's end offset no longer holds the replayed bytes and is replayed whole. `append`, `append_reconciliation_operations`, and `recover_after_recoverable_append_failure` all advance this way.

### The replay checkpoint

The journal is the source of truth. The checkpoint and projection are disposable caches.
Deleting a valid checkpoint changes only one result. A checkpoint from an older version keeps the old activity time for past releases.
After deletion, a full replay from byte 0 sets `last_activity_at` to the time of each release.
`ledger/replay_checkpoint.rs` stores the state of `JournalReplay` through `end_offset` in `replay-checkpoint.json`.
That offset follows the newline of the last complete record in the checkpoint. The gate decodes only records after that offset.

Both mutation preparation and lock-free reads can resume from the checkpoint.
`Ledger::prepare_mutation_from_replay` uses `prepare_journal` when it has no retained preparation.
It checks the prepared state under the mutation lock and uses `Journal::advance_repairing_tail` to repair any incomplete tail.

`Ledger::open_for_drift` keeps one `JournalPreparation` for all transactions of a drift call (`ReplayRetention::AcrossReads`).
Edit checks use the same retention.
Before each use, `refresh_preparation` compares the journal file with the replay source and reads only the bytes after the replay.
A replaced, compacted or shorter journal, or a different repository id, causes a new `prepare_first_journal`. A Bash hook then loads the small state, and other callers load the complete state.
An append after the preparation changes the generation under the mutation lock, and the decision is prepared again.
A batch without records leaves the replay unchanged (`ReplayAfterAppend::Unchanged`).
`ReconciledJournalSnapshot` shares the reservation set of the drift observation while the `ReplayPosition` is the same.
At a different position, the snapshot has the set of the later replay. The copy occurs after the lock is released.
The locked drift classification uses the pre-lock set only at the same `ReplayPosition`. At a different position, it uses the set of the locked replay.
The pre-lock path classification and the commit names of an incursion always come from the pre-lock set.
The board derives `IntegrationConstraintProjection` from the snapshot. The merge gate calculates it from its own replay. If a Git fact for it is absent, only these two stop.
A first-touch claim opens its own ledger. `Ledger::discard_retained_replay` frees the retained replay before that claim.
When drift reports an incursion, the Bash hook calls `reconcile_for_incursion_alert`. It opens the ledger with `Ledger::open_for_drift` again, so it loads the small state and ends merged runs. The hook states an incident only while its `IncursionIncidentStatus` is `Outstanding`. The next board read reports recovered bypass markers and checks stale scopes.

`Ledger::read_validated_journal` calls `prepare_journal` without the mutation lock.
Both paths use `ReplayCheckpoint::replay_journal`.
Edit checks use `with_validated_reservation_facts` and `prepare_reservation_read`.
`ReplayCheckpoint::deferred_edit_start` can load only the required parts and defer the rest.

The first JSON line contains a `CheckpointHeader`. The replay parts follow. Six parts have one JSON line each. The history part has one JSON line for each worktree.
`ReplayCheckpoint::load` calls `open_parts` to check the header before decoding the larger body.

1. The reader opens the file and decodes the first line.
2. `fold_format_version` matches this build's `FOLD_FORMAT_VERSION`.
3. `repo_instance_id` matches this ledger.
4. The journal device and inode match the header. A replacement file with identical bytes fails this check.
5. The journal contains at least `end_offset` bytes.
6. The header length and the seven lengths in `part_lengths` sum to the checkpoint file length. Only the history length can be zero.
7. The FNV-1a digest of bytes in `[last_record_offset, end_offset)`, including the newline, matches `last_record_digest`.
8. The replay core has the same `end_offset` as the header. A full replay decodes all seven parts.

The checkpoint has seven parts: core, live, dependencies, ordering, coordination, maintenance and history. The history part has one line per worktree. Each line holds the settled reservations and resolved incidents of that worktree. The core part stores the position of each line. The dependencies part holds each released predecessor of unreleased work, each open incident and its released subject.

A Bash hook reads core, live, dependencies, ordering and the history line of its own worktree. Settled history that it does not load is "not loaded", not "absent". If an answer needs that history, the ledger loads it and validates again. Some answers require the complete state. Post-commit drift, manual drift and other complete readers load all parts.

One process at a time rebuilds the saved state of a journal of 256 KiB or more. It holds the operating system lock on the journal file. If it ends or fails, the next process takes the lock. A checkpoint part that does not decode uses the same path. Compaction and the repair commands also replay from byte 0.

After an installation of a new program, close each board that the old program started. A running board of the old program writes the saved state in the old format, and the new program must then rebuild it. The first call of the new program in each repository reads the journal one time.

When the checkpoint needs a refresh, one hook takes the journal lock and loads the complete state. The other hooks continue with the small state.

Records after the checkpoint can name finished history that a Bash hook does not load, for example after a move of the trunk. Each Bash hook then loads the state two times until a refresh moves the checkpoint past these records. The next ordinary command does this refresh, also above the write budget. The commands that can compact the journal are these ordinary commands, except `init`. A tool hook, a Git hook and `drift` never refresh the checkpoint above the budget (`OverBudgetRefresh`).

Engine preparation takes the lock on the ledger directory. It does not load the state if the checkpoint already describes the journal for this program. The two tool hooks do this preparation themselves, inside their wait limits. If the directory lock is busy and the checkpoint describes the journal for this program, a tool hook skips the preparation and gives its usual answer.

Before its first journal record, a Bash hook does not wait for the journal lock or the directory lock.
If a required lock is busy, the hook exits with success and records no check.
It prints nothing unless the last attempt to save the replay checkpoint failed.
After its first record, it waits for these locks like an edit hook (`PreparationWait::note_record`).
The next call can miss facts that drift already recorded.
If a lock then stops the hook, it reports the recorded results and the unfinished check.
If this call replaced the Bash baseline, it tries to restore the prior one so the next call can check the files again.

After a failed store, the empty file `replay-checkpoint-store-failed` is in the ledger directory. The next successful store removes it. If the file system also refuses this file, the Bash hook stays silent.

An edit hook waits at most 20 seconds in total for the directory lock and the journal lock. At the limit, or if a lock fails, it refuses the edit. Both hooks can also wait for the mutation lock, at most 60 seconds. The 20 second limit does not include this time. An edit with `CARGO_BERTH_BYPASS=1` does not prepare the engine and does not wait. Commands wait for the journal lock and the directory lock without a limit. No hook and no `drift` call compacts the journal. This rule includes the ledger of a first-touch claim and the audit record of a bypassed edit. The next ordinary command compacts the journal.

A released reservation stores no authorizations. Its `claim` and `widen` events keep them.

Copies of the replayed state share each reservation. A copy gets its own reservation only when a record changes it.

`sequence` records no order if the repository observation has no row for one of the two reservations. It then exits with 4. `release` refuses a retained reservation without a row, also with exit 4.

A missing checkpoint or a failed check causes replay from byte 0. The checkpoint failure alone does not fail replay.
The body decoder checks individual values and scoped patch retention limits.
Only `apply` enforces all rules across records. The header checks reject a checkpoint from another journal.
`RetainedReservationSet` omits `facts.acting_head_containment` from serialization.
Every replay starts with `ForeignProtectionPolicy::FullProtection`. Callers can narrow protection after replay.

For tails of at least 16 MiB, up to eight workers decode complete records in batches of about 256 KiB.
Each worker can queue three batches. A separate worker computes the fingerprint over the complete bytes.
The caller applies events in journal order and reports the first invalid record with its original line number.
Both paths use the same schema checks and reservation rules. Replay excludes the incomplete final record.

A replay measures growth from the loaded checkpoint or byte 0.
It can refresh the checkpoint after `REPLAY_CHECKPOINT_INTERVAL_BYTES` (256 KiB) or `REPLAY_CHECKPOINT_INTERVAL_RECORDS` (256 records).
Both mutation preparation and lock-free reads can refresh it. Advancing an append alone does not refresh it.
The first write after a full replay has no size budget. Later refreshes must fit the budget of eight bytes per appended byte.
One refresh has no size budget: the refresh of an ordinary command, after the same interval, when the appended records name finished history that a drift call does not load. The command finds this with a drift replay of the checkpoint. It does so only when the interval is reached and the budget is exceeded. Each group of records causes at most one such write.
A checkpoint refresh is skipped if another process holds the journal lock. A rebuild waits for the lock, inside the limit of the caller. Plain `init` waits for the lock.
The writer checks the journal identity and published header again.
It refuses a replay that omits the settled history of some worktrees (`ReplayHistory::Drift`), so a partial state cannot replace the complete checkpoint.
It creates and locks `replay-checkpoint.json.<uuid v7>.tmp`, then calls `File::write_all`.
It calls `File::sync_all` on the temporary file before it renames the file into place. After a power loss, the published path then has the old checkpoint or the complete new one.
Concurrent readers cannot open a partial write at the published path.
The length checks and the decoder do not find each damaged byte, and the header has no checksum of the parts. A checksum would add work to each load, but the sync adds work only to a write.
After a crash, readers ignore an abandoned temporary file. A partial published file fails validation and triggers a rebuild.
If publication fails, the writer attempts to remove the temporary file. The replay result remains valid.

Plain `init` requires a usable checkpoint when the existing journal contains complete records.
If the reader cannot load a checkpoint, `init` writes one even below the refresh interval.
It reads the published checkpoint again under the journal file lock.
A lock, write or verification failure returns `ledger_unreadable`.
An empty journal needs no checkpoint.

`init --repair-projection` replays from byte 0 without using the checkpoint.
It validates the preparation under the mutation lock, removes the checkpoint and publishes the repaired projection.
`init --reinitialize-after-review` removes the checkpoint and `journal-operations.json` before replacing the journal with an empty file. It holds a lock on `repo-instance-id` while it removes the counts and replaces the journal (`lock_operations`).
Compaction attempts to store a checkpoint for the compacted file. If available, it publishes that checkpoint before renaming the compacted journal into place.
The next replay can resume from that checkpoint. A copied ledger has a different journal identity.
Its first full replay starts at byte 0 and can write a checkpoint for the copy.

The gate reports times in microseconds on deadline refusals. Set `CARGO_BERTH_GATE_TIMINGS=1` to print times after a decision.
`JournalReplay` includes `CheckpointLoad`, `JournalRead` and `RecordDecode`. The last measurement includes event application and fingerprint calculation.
Run `python3 crates/cargo-berth/scripts/gate-load.py target/release/cargo-berth` on Linux after a release build.
The script measures three gates with a checkpoint and three without one in a temporary repository.

The reader compares only the last checkpointed record with the journal.
An earlier edit or corruption can escape detection until the reader discards the checkpoint.
The replay continues the saved fingerprint, so the projection fingerprint check also misses that change.
A periodic refresh resumes from the loaded checkpoint without reading the entire prefix again.
Use `init --repair-projection` to force replay from byte 0.

### Journal compaction

`ledger/compaction/` removes superseded merge-extent observations and finished audit history older than 24 hours. `FinishedHistory` records the transition into a terminal state; evidence refreshes do not renew that clock, and a corrected disposition starts a new audit window. A released reservation or an ended run with an empty merge extent is eligible. Live and recent reservations remain, as do unresolved incursion incidents and released reservations whose Git-backed integration evidence is lost or unreadable. Outstanding checkpoints remain even with an empty extent: the journal cannot prove their worktree is present, and an orphan recovery alert can still need their protected tip. Compaction takes a conservative transitive closure over reservation identities in retained operations: live edges, deferrals, authorizations, permits, and incident-holder coverage keep their endpoints and every record those endpoints need. Historical scoped-patch verdicts, proof commits, and integrated-as evidence of those retained reservations remain unchanged. Unknown or global records remain. The last record remains to preserve the generation.

A reservation that a rule keeps is a root, and the rule is its `RetentionCause`. The causes are, in their order, `active`, `outstanding`, `recently_finished`, `open_incursion`, `unproven_integration`, `kept_work`, `final_record`, `session_receipt` and `last_selection`. [operations.md](operations.md) gives the rule of each one. Only `recently_finished` has a time limit. `retained_reservations` finds the closure from the roots, one cause after the other, and follows each record at most one time. The order decides only which cause counts a record. It does not change what the compaction keeps.

The kept journal is replayed and compared with the original fold after removing only the expired, unreferenced reservations and their spent coordination, answer, and incident records. The journal, checkpoint, and board therefore share the same retained history. Every hook reader's told-record lines expire after the same 24-hour window, even while newer notices keep its file active; stale files are removed on writes and session starts.

Replay tracks what compaction may drop as it folds. `SupersededExtents` in `JournalReplay.superseded` holds the ordinal of the latest observation naming each reservation, each observation still named by some reservation with its byte length and the number of reservations naming it, and `droppable_bytes`, the total length of the observations no reservation names as its latest. It also retains the first terminal observation needed to reconstruct an audit clock; replacing that clock with a disposition releases the old observation. These roots count in the same observation reference counts, so superseded-byte accounting describes what compaction can actually drop. It is part of the serialized fold, so the replay checkpoint carries it.

`FinishedHistory` also counts the record bytes of each reservation. `owning_reservation` gives each record at most one owner, so no record counts two times. `removable_bytes` adds three counts: the superseded observations, the observations that only expired reservations name, and the records that expired reservations own. It is an estimate. A rewrite can free less, because evidence or a dependency can keep an expired reservation. It can free more, because the count leaves out records with no single owner, for example `OverlapRefused` and an `Answer` without a reservation. It reads only the replay and starts no Git process.

Compaction prepares the rewrite before it holds the mutation lock (`prepare_compaction`), then publishes it under the lock:

1. Remove each abandoned `journal.ndjson.compact.tmp.<uuid v7>` and its `.checkpoint` sibling: a file older than 24 hours whose file lock is free. A file another compaction holds stays. An automatic compaction then stores `NotPublished` with the current time and `COMPACTION_PLAN_VERSION` in `HISTORY_COMPACTION_CHECK_FILE_NAME`. A command that is killed before step 9 ends leaves this result for the current journal file, so the next try waits 10 minutes. If another command holds the lock of that file, the compaction continues and does not store this result.
2. Replay the whole journal from byte 0, one record at a time. Keep only small facts of each record for the plan: its length, its kind and the reservations it names. Refuse when the reservation fold fails, a record names another repository, or bytes follow the final newline.
3. Count the removed and the kept records of each operation, and write the counts to `journal-operations.json` (`record_operations`). Also count the kept records for each `RetentionCause` and name the largest roots (`KeptHistory`). The write replaces the file through a temporary file, so two compactions at one time leave one complete answer. A failed write keeps the earlier file and changes nothing else. The write holds the lock of `lock_operations` for a short time. It holds the mutation lock only in the fallback of an explicit compaction (see below). Under the lock of `lock_operations` it first compares the journal file with the file of step 2. Another compaction or a reinitialization can replace the journal. Then the counts do not describe the current journal, and the step stores nothing. Known limit: `lock_operations` has no time limit. `init --reinitialize-after-review` waits for this lock while it holds the mutation lock. The compaction that holds the lock of `lock_operations` does only one read of the file metadata, one small write and one rename. The removed bytes are the bytes that the rewrite frees. When it frees none, or an automatic compaction frees fewer than `JOURNAL_COMPACTION_THRESHOLD_BYTES`, write no journal and leave the original untouched.
4. Create a new uniquely named temporary file (`create_new`), and lock it. Read the same open journal again from byte 0, copy each kept record byte for byte, and stop after the last record of step 2. Then `sync_all` the file.
5. Replay the temporary file from disk, and refuse unless its record count equals the number of the kept records, and its reservations, coordination events, repositories, and generation equal the original replay after removing only the expired, unreferenced history.
6. Release the original replay, then store the replay checkpoint for the temporary file in its `.checkpoint` sibling; the rename keeps the journal's device and inode.
7. Take the mutation lock and add to the temporary file the records appended since step 2 (`include_committed_tail`). The count of these records encodes the operation of each one again under the lock; the tail is short. Then try the lock of the journal file without a wait.
8. Rename the checkpoint into place, publish the projection of the compacted replay, and fsync the ledger directory.
9. Rename the temporary file over `journal.ndjson` and fsync the ledger directory.
10. Release the mutation lock. Then free the replay. An automatic compaction also counts the removable bytes and stores its result after the release.

Three cases stop step 7:

- An added record names a removed reservation. The rewrite is discarded. An explicit compaction starts step 2 again.
- Step 2 found an incomplete final record. An explicit compaction reads the last byte under the mutation lock. When the record is now complete, it releases the lock and starts step 2 again. When the record is still incomplete, it refuses the compaction.
- A replay checkpoint writer holds the journal file lock. An explicit compaction releases the mutation lock and waits for the writer without a limit (`lock_original_journal`). It then does step 7 again with the same rewrite.

An automatic compaction publishes nothing in these cases, and also when the mutation lock stays busy. The result of step 1 stays, and the next try waits 10 minutes from that time. After another refusal or a failure, it also stores the refusal marker. If a person removes that marker, the next try still waits until these 10 minutes end.

Only steps 7 to 9 hold the mutation lock. Both directory syncs stay under it. The first keeps the projection from being ahead of the journal after a crash. The second makes the new journal permanent before another command appends to it. After `MUTATION_PREPARATION_ATTEMPTS` discarded preparations, an explicit compaction prepares under the lock, and it then also counts the operations and writes `journal-operations.json` under the lock.

The projection publishes before the rename because lock-free readers replay the journal and then read the projection. A reader that replayed the original journal meets the new projection as one behind its replay, at the same generation and a smaller end offset, which is a rebuild to do and not an error. With the rename first, a reader of the compacted journal could meet the original projection, which claims more journal bytes than its replay: `ProjectionError::CacheAhead`. A reader whose journal file was replaced during its replay reads again (`LedgerError::JournalReplaced`, `retry_concurrent_projection_publication`). It can do this `REPLACED_JOURNAL_READ_ATTEMPTS` times, because each new read needs one more complete compaction. Only the entry points of `Ledger` read again, so the limits of nested calls do not multiply (List 6282). A projection that stays ahead stops the read after `PROJECTION_READ_ATTEMPTS`. The rename loses no append, because every append opens `journal.ndjson` by path inside a transaction that holds the mutation lock, and `Journal` holds a path, never an open descriptor. An interrupted compaction leaves the original journal untouched until step 9: a projection published for the compacted journal is behind the original, so the next locked transaction republishes it; a checkpoint stored for the temporary file fails its inode check; and a later compaction removes the temporary file once it is 24 hours old and unlocked.

The code has no memory limit for a compaction. The memory depends on the size of the reservation set, and the measured peaks are test results. The result of step 1 usually prevents a second automatic compaction of the same journal file. Several can still run at the same time, one in each command, for example when each command made its check before step 1 of the first one. Each one holds its own replays. Only one of them can publish its rewrite of a journal file. A reconciliation report holds a copy of the reservation set (`ReportReservations::CopyReplay`). The copy shares the reservations with the replay, and it stays in memory while an automatic compaction after that reconciliation runs. If the store of the checkpoint in step 6 fails, the compaction continues, and the next process replays the complete journal one time.

Compaction runs two ways:

- **After a transaction.** Once the lock drops, `Ledger::conclude` asks `due_compaction` with the transaction replay. When a compaction is due, it frees that replay and calls `compact_due`, so the command does not keep a third replay in memory. One threshold, `JOURNAL_COMPACTION_THRESHOLD_BYTES` (16 MiB), applies to all `removable_bytes`. Below it, the check does not open the journal. Expired history is compacted only by the check that runs at most once per minute. At the threshold or more, it prepares and verifies the rewrite, then waits at most 250 ms for the mutation lock. It does not wait for the journal file lock. `HISTORY_COMPACTION_CHECK_FILE_NAME` gets the time of the try before the plan. If the command is killed or cannot publish, that time stays, and the next try of that journal file waits 10 minutes. A complete plan that needs no rewrite, or a published rewrite, replaces that result. The command that wrote the record waits for this work. When a plan frees fewer bytes than the threshold, the same file keeps the counted bytes. After an automatic rewrite, it keeps the count of the new file. The next plan of that file waits until the count grows by the threshold. A saved plan of an older `COMPACTION_PLAN_VERSION` does not hold back the next plan. A saved plan of a newer version does. The threshold, a refusal marker and the wait after a try that cannot publish still apply. It never fails the command: like a checkpoint that cannot be written, a failed compaction leaves the journal whole. Lock-free reads, `read_for_edit_check` among them, never compact.
- **`init --compact-journal`.** Compacts under the ordinary sixty-second lock wait, whatever the threshold and the refusal marker say, and reports the removed and remaining records and bytes, also for each operation, or that nothing is eligible for removal.

A hook and `drift` never compact. In normal use, these commands can compact after a ledger transaction, also when the transaction added no record: `board`, `check`, `claim`, `integrate`, `release`, `renew`, `resolve`, `retarget`, `sequence`, `identity clear-session` and `init`. The edit hook, the Bash hook, the `SessionStart` hook and the Git hooks leave the work to the next of these commands.

If only hooks and `drift` run for a long time, the journal and the replay checkpoint grow without a limit. Expired history stays on the board. No record is lost, and each answer stays correct. Each checkpoint refresh writes a larger file. A rebuild from byte 0, for example after an update of the program, takes longer. An edit hook that waits 20 seconds for a rebuild in another process refuses the edit. The next command of the list does the rewrite and waits for it. To choose the time of that wait, run `init --compact-journal`.

A failed automatic compaction, a refusal or an I/O error, writes `journal-compaction-refused.json` with the journal's `device`, `inode`, and length as `end_offset`, and the `cause`. Automatic compaction skips while the journal is that same file and no longer than `end_offset` plus the threshold, so a defect costs one attempt per 16 MiB appended instead of one per transaction. Any successful compaction removes the marker, and `init --repair-projection` deletes it.

### Scopes and overlap

A reservation scope is a set of repo-relative paths. `scope/` validates them purely lexically — no filesystem probe, so a scope for a file that does not exist yet is legal, which is what claiming a file you are about to create requires. Overlap is computed on path components, not string prefixes, so `src/foo` and `src/foobar` are disjoint while `src/foo` and `src/foo/bar.rs` overlap by ancestry. `PathCase` is derived from git's `core.ignoreCase` so a case-insensitive checkout treats `Src/main.rs` and `src/main.rs` as the same path. Scope sets are reduced to a minimal antichain: a path that an ancestor already covers is dropped rather than stored twice.

### The command surface

`main.rs` is `cli::Cli::parse_arguments().run()` returning an `ExitCode`. `cli.rs` holds the whole clap surface; `verb/` holds `board`, `check`, `claim`, `drift`, `integrate`, `release`, `retarget`, and `sequence`; `hook/` holds the three harness hook events; `recovery.rs` holds `resolve` and `renew`; and `init` and `identity` are implemented in `cli.rs` itself.

| Verb | What it does |
| --- | --- |
| `init` | Creates the ledger, writes configuration at the main worktree root if absent, installs the managed hooks, and enrolls every live worktree that has work and no reservation history. `InitializationRequest::{Initialize, RepairProjection, RepairOrderingCycle, CompactJournal, ReinitializeAfterReview}` selects between first setup, cache repair, ordering-cycle repair, journal compaction, and a deliberate re-run over an existing install. |
| `check` | Asks whether paths are free, and on a clear answer claims them in the same transaction. |
| `claim` | Creates a reservation explicitly, with a stated purpose; with `--reservation <id>`, adds paths or an overlap answer to that active reservation of the acting run instead. |
| `board` | Renders current state as a terminal view, plain text, or `--json`. |
| `drift` | Compares recorded scope against what the worktree actually touched. |
| `sequence` | Records an ordering edge between two overlapping reservations. |
| `integrate` | Moves the reservation's judging branch to this worktree's head, gated on predecessor evidence. |
| `release` | Ends a reservation with a disposition. With `--keep-work --why`, the work stays saved. With `--abandon --why`, the user discards it. |
| `resolve` | Acts on an alert — an orphaned reservation, an incursion. |
| `renew` | Refreshes a reservation's activity timestamp. |
| `retarget` | Replaces an unreleased reservation's recorded target and resets its integration evidence. |
| `hook` | Answers one harness hook event — `pre-tool-use`, `post-tool-use`, `session-start` — from a raw payload on standard input. |
| `identity clear-session` | Clears the current harness session's selection. |

There is no `reserve` verb. `claim` is what creates a reservation; `check` is what creates one on first touch.

Two hidden subcommands exist solely for git to invoke — `__reference-transaction` and `__refresh-managed-hook-after-trunk-deletion` — and are not part of the user surface. `cli.rs` carries a route table over all seventeen entries, and a unit test that reads no standard input asserts each entry's real output ownership.

`CommandExecution` separates `Response` from `BoardTerminalRestored`, so a command whose output is a restored terminal is not mistaken for one that produced a payload. `TOTAL_GATE_DEADLINE` is `Duration::from_secs(10)`.

### The output envelope

Every command returns an `OutputEnvelope` with six frozen fields plus a `payload`. `OutputPayload` is a struct: `#[serde(flatten)] facts: OutputFacts` and `alerts: Vec<Alert>`. `OutputFacts` is tagged `kind`/`data` across twenty variants — `NoFacts`, `ReplayFailure`, `Init`, `ProjectionRepair`, `JournalCompaction`, `Reinitialize`, `Board`, `Reservation`, `FirstTouchReservationSelection`, `Check`, `Claim`, `Drift`, `Release`, `Sequence`, `Integrate`, `Resolve`, `Renew`, `Retarget`, `Identity`, `CoordinationIdentity` — so a consumer switches on `kind` and reads `data` directly. Alerts travel with the facts on every envelope rather than being a payload variant, because an alert is orthogonal to what the command was asked to do.

`OutputStatus` names each terminal state — `Clear`, `Claimed`, `Widened`, `Incursion`, `DriftCollision`, `BlockedByOverlap`, `BlockedByOrdering`, `Contention`, `Sequenced`, `OrderingCycle`, `Integrated`, `TrunkRewritten`, `Released`, `Recovered`, `Renewed`, and the rest — so the status is readable without parsing prose.

Exit codes are a `#[repr(u8)]` enum in `exit.rs` with a serde round-trip through `u8`:

```rust
pub(crate) enum BerthExit {
    Clear = 0, BlockedByOverlap = 1, BlockedByOrdering = 2,
    LedgerUnreadable = 4, UsageError = 5,
    BlockedByContention = 6, TerminalViewFailed = 7,
    ReservationOpen = 8, ReservationUnjudged = 9,
}
```

Exit code `2` has two meanings.

- An ordering rule blocks the command.
- A repeated `release` finds that the recorded target lost evidence of integration. The message names the target and the missing commit. Restore the commit to the target. Run `cargo-berth release <id>` again.

`release` uses three codes for a finished run. Code `0` means that the reservation ended. Code `8` means that it is still open. Code `9` means that Berth cannot judge the open reservation, and `payload.cause` gives the reason. [json-contract.md](json-contract.md#release-outcomes) has the full table.

No status uses `3`.

### The harness hook surface

`cargo-berth hook` is a public verb with three subcommands, one per harness event: `pre-tool-use`, `post-tool-use`, and `session-start`. Each reads one raw JSON payload on standard input and writes the response object that event's protocol defines, so the engine — not a front end — decides every byte a user reads.

`hook/mod.rs` holds only what all three share. `hook/process_binding.rs` makes the two decisions every event makes before any repository work starts: `HookWorkingDirectorySelection` chooses the directory whose repository owns the answer, and `HarnessSessionIdentityAvailability` (`Available | Unusable`) decides whether the process can select a disposable harness-session mapping. `hook/context_notice.rs` owns the single stdout object every event publishes when work continues; the three differ only in whether stating continuation means anything for them, which is the one thing a caller chooses. Each event's module carries only the response fields and decisions belonging to its own event.

Dispatch keeps the hook's write out of the dispatch that selected it. `Command::execute` returns `CommandOutputOwnership::HookOwnsItsResponse(HookCommand)` with nothing written, and `Cli::run` calls `HookCommand::write_response()` one frame later, so a caller that only needs to know which hook answers an invocation never reads standard input. `CommandResultReporting` has three answers: `Envelope` for the verbs that produce one, `HookProtocol(HookCommand)` for these three, and `GitHookProtocol` for the two git-invoked private commands, which return before any envelope exists.

Payload parts are domain types with named absent cases, never a bare `Option<T>`; optionals live only inside the private serde boundary structs. A payload whose `cwd` or `session_id` is present but not a string is invalid rather than coerced to an empty string — an empty `cwd` silently observes a different repository, and an empty `session_id` silently attributes drift to another session's reservation. An absent or invalid payload session id publishes a no-session selection that blocks the ambient `CARGO_BERTH_SESSION_ID` and `CLAUDE_CODE_SESSION_ID` fallback, in all three events.

`EngineAnswerOccasion` — `DirectInvocation`, `CompletedBashCall`, `OpeningSession` — is recorded once per process by the hook that owns it, and the first record stands. The verb decides which words a condition gets; the occasion decides which event those words name, because `check`, `board`, and `drift` are each shared between a hook and a person running the verb by hand.

**`hook pre-tool-use`** is the only blocking event. A silent check produces no output.
The hook writes notices to stdout. A notice gives no permission decision or reason.
With `CARGO_BERTH_BYPASS=1`, the hook skips the check and includes the audit result in `additionalContext`.
The hook writes refusals to stderr and exits with code 2.
An overlap refusal lists each holder's reservation ID, branch and activity on one line.
It includes shared scopes only when they differ from the requested scopes.
Each numbered answer includes its command. The envelope and a blocked `claim` retain all holder details.

`PayloadEditTarget` resolves to `ResolvedEditTarget`. The hook resolves symlinks and `..`
through the filesystem and keeps missing components after the nearest existing ancestor.
Inside the worktree, `WorktreeContext::git_file_location` checks the common Git directory
and verifies nested `.git` directories. The hook refuses ledger edits with `Ledger`.
Other Git metadata returns `OutsideCoordinationDomain` without a reservation or journal entry.
A link to a worktree file returns `WithinRepository` and requires the normal check.
The linked worktree's `.git` file still fails scope validation.
Absolute paths in the main checkout's Git directory remain outside the linked worktree, including the ledger.

For an external target, `CoordinationDomain` also checks the path in the payload.
A local symlink to an external directory can still require a reservation under its local name.
If that name contains `..`, `WorktreeRelativeEditName` returns `NamesNoWorktreeFile` and the hook allows the external edit.
The hook refuses an `Unresolved` target.

**`hook post-tool-use`** reports a completed Bash call and exits with code 0.
It runs drift. When drift reports an incursion it reconciles again and states each incident that is still outstanding.
Each foreground call that the hook checks returns one JSON object with `continue` true.
If the hook needs a lock that another process holds, it exits with code 0 and prints nothing. If the last store of the saved state failed, it states that. After its first journal record, it waits at most 20 seconds for the lock. Then it states what drift recorded, and that the check did not finish. The next Bash call checks again.
The Codex shell hook reads `hookSpecificOutput.berth.stop` to decide whether to stop the run.
The field is true when the check found a cause for a stop and the answer has a new line.
`hookSpecificOutput.berth.stop_causes` names each cause of the stop. [json-contract.md](json-contract.md) lists the values.
An unavailable working directory gives a separate notice.
SessionStart omits the `berth` field.

The hook states each detail line once per reader. A stop with a new line is different: see below.
The hook can repeat four statements.

- A check did not finish.
- The ledger could not save its state.
- A stop, because the hook could not verify the incursions.
- A Git read failed and the hook could not verify a changed file.

The payload identifies the reader by `session_id` and optional `agent_id`.
The ledger file `hook-told-<FNV-1a of session_id NUL agent_id>.json` lists the lines that reader received.
`hook-told-repository.json` lists the `holder_unread` alerts that `check`, `claim` and `drift` gave to the repository.
For each incursion line, the file also keeps its facts (`ToldIncursions`): the reservation, the incident id, the paths and the holders. The hook compares these facts and not the text, because a file name can contain any text of the line.
A notice has the original summary with new lines only.
A stop with a new line states each of its lines again, so the reader finds in that answer what stops the run (List 6143).
The Bash hook omits `session_worktree_mismatch` when the folder has no changed files and no commits that need protection (List 6158).
The hook checks the trunk, the targets of open reservations, their upstreams and the checkpoints of open reservations.
When the worktree has one of these branches checked out, only its upstream counts for that branch.
The local branch moves with each new commit.
The first changed file or commit that needs protection brings the warning back to a reader who did not receive it.
The hook names the check that failed when it cannot check the files or commits (List 6282).

The hook states each mismatch warning and each list of files without a local claim once in 24 hours for each session id and agent id (List 7251).
The told record marks these lines in `mismatch_warnings`.
Each line keeps its original time across session starts, including compaction and resume.
The list names up to 20 files. A changed line is stated if the reader did not receive that exact line in the last 24 hours.
The hook adds reasons when it states the mismatch, the file list or a new failure to check the files.
A reason alone never causes a warning. A maintenance notice alone gets no reason.

- The hook groups up to five changed files by local reservation ID. It includes the phase or work name from the claim when available.
  The first ID in sorted order takes a file that two claims cover. The hook counts all other covered files.
- The hook names up to three ordinary commits outside the records above, newest first. It shows the first 12 characters of each ID.
  It counts other ordinary commits in the list. At the limit of nine commits, it says that it read only the newest commits.
- When the list contains only two-parent merges, a changed file or more than eight merges (`MAXIMUM_JUDGED_MERGES`) already requires a warning.
  The hook names up to three merges, counts the others in the list and explains why it did not check them.
- With no changed files and only one to eight two-parent merges, the hook compares them with Git's own results.
  A clean merge of the target needs no protection.
  A resolved conflict counts as work. Another merge strategy or an added change counts as work when the result differs from Git's merge.
  The hook names the first merge that differs or needed a conflict resolution.

A warning can include both changed files and commits. The edit hook, the gate and the `drift` command still refuse the mismatch.
When no new lines remain, the hook omits `systemMessage` and `additionalContext`.
This includes a repeated stop instruction. The quiet response has this form when no other unit protects a dirty file.

```json
{"continue":true,"hookSpecificOutput":{"hookEventName":"PostToolUse","berth":{"stop":false,"foreign_held_files":[]}}}
```

`berth.foreign_held_files` is a field for a front end. No hook reads it now.
The list includes all files that are dirty now and that another unit protects against this worktree.
In a complete check, the hook uses the reservations from this call’s reconciliation. A call with a quiet note gives the list of that note (see "The quiet note" below).
The hook excludes work that the acting HEAD already contains.
The hook checks the session key on each journal claim across all worktrees.
A checkpoint or a missing session index or run marker does not change ownership.
The hook counts a plan-shrink claim for its caller. It excludes enrollment and cover claims from the caller’s claims.
A local claim does not hide a second holder from another unit.
On a Bash read, the hook keeps paths with uncommitted work in the other checkout.
For committed work, it compares the file IDs and modes at both heads and their unique merge base.
It asks Git to merge the trees when those entries cannot establish the result.
A different target needs a comparison only for dirty paths that the acting HEAD does not contain.
Each path appears once in sorted order relative to the repository root.
In a complete check, the list is current even when the reader already received the message. The list of a quiet note can be up to five minutes old.
A configured repository without a ledger directory has an empty list.
The hook omits the key without a configuration or when a Git comparison fails.
The hook omits the key when it cannot check the state, including during a Git operation or a ledger lock timeout.
If a later step fails, the hook keeps the list from the completed check.
A busy lock on the saved state can stop the incursion check after drift.
The hook reports other results of drift, including claims, widenings, releases, refusals, collisions and alerts.
It can also report the unfinished check.
If drift recorded only incursions, the hook reports only the unfinished check.
If drift recorded nothing, the hook prints nothing unless the last attempt to save the state failed.
Other failures include an invalid policy, a failed Git read and a timeout of the mutation lock.
In these cases the hook reports the other results and adds a stop because it could not verify incursions.
The hook omits this stop from the told record, so it reports the stop on each failure.
After a stop by a lock or one of these failures, the hook tries to restore any baseline it replaced.
It writes no quiet note. If the restore succeeds, the next call checks the files again.
A busy baseline lock can prevent the next Bash call from reporting the incursions.
An incident that such a call recorded has no statement yet. A later call that states an incursion thus adds each open incident of the worktree that is not in the told incursions of the reader. A record from an older program has no such facts, so the hook can state an incident one more time after an update. The added line says that an earlier check recorded the incident. After five added lines (`MAXIMUM_EARLIER_INCIDENTS`), one more line gives the number of the others and names `cargo-berth board`.
A later report of a stated incident can add its commits, and the hook does not state those commits. A new path or a new holder is a new fact, so the hook states the incident again.

`SessionStart` keeps only the main agent's unexpired mismatch warnings and file lists for that session.
It forgets all incursion facts and other lines, including notices about checks that failed.
It removes the record if no marked line remains.
The hook writes the record before it sends its answer. A hook that stops between these two steps can hide the marked lines of that answer for up to 24 hours: the mismatch, the file list, or both.
It also removes told records and quiet notes older than 24 hours for all readers.

**The quiet note**

A complete check loads the saved state from `replay-checkpoint.json`, which can use hundreds of megabytes in a large repository.
`hook/quiet_answer.rs` lets an unchanged Bash call end before that load.
After a completed check that tells the reader nothing new, the hook writes the ledger file `hook-quiet-<FNV-1a of session_id NUL agent_id>.json`.
The note holds a SHA-256 digest of the state before the check, the time of the answer and the list of the foreign-held files.
The next call of the same reader reads the state again. If the digest is equal, the hook gives the quiet answer with the `foreign_held_files` list of the note.
It then reads no journal record, no checkpoint and no lock.

The digest covers these parts:

- the identity of the program file, the reader, the policy and the coordination identity of the caller
- the content of `session-identities.json`, because an edit hook can write the same content again, and the value of `core.ignoreCase` in the common Git `config` file
- the device, inode and length of `journal.ndjson`
- the file identity of `HEAD` and of `reftable/tables.list` in this worktree, one of which changes at each switch, each branch and remote branch of the repository, and whether Git added, removed or moved a linked worktree
- `git status`, and the mode, inode, size, modification time and `ctime` of each file that it names
- the told record of the reader and the state of the drift fingerprint (absent, unmarked or marked for a history check)

A note needs five facts:

- the check is complete and no other run refused its claim (`DriftCheckEnd::Completed`)
- the answer shows nothing, after the told record removes the lines that the reader already received
- the list of the foreign-held files is known (`ForeignHeldFiles::checked_files`)
- no lock deferred the maintenance of a retention ref
- this call replaced the Bash baseline, the file still exists with nonzero length and no retry is pending

If a Git operation interrupts the check, the hook tries to restore any baseline it replaced. The next call must repeat the check.
A pending retry prevents a quiet note even when the restore succeeds.

Thus the first statement of a stop, a drift report or an alert writes no note. A repeat that shows nothing writes one, also while an incursion is open.
A new claim, a resolved incursion, a release and a new incident each add a journal record. The digest contains the length of the journal, so each of them ends the note.
A claim that another run refused writes no note (`DriftCheckEnd::ClaimRefused`), because the next call must ask for the scope again.
Each failed check but one writes none, also when it shows nothing, as after a timeout of the ledger lock.
If a part of the digest changed while the check ran, the next call reads another digest, so the note does not apply to it. The hook thus does not read the state again after the check. A change of a part that the digest leaves out can be late, as the list below states.
An answer with a deferred maintenance notice (`MaintenanceNotice::Deferred`) writes no note, because the next reconciliation must try the maintenance again.
An alert about a merge extent that Git cannot give (`MergeExtentUnavailable`) can write a note. A repair of a branch ends the note. After a failed read, the hook tries the read again after five minutes at the latest.

One failed check is an exception: a `session_worktree_mismatch` that shows nothing new, or that has no work to protect, writes a note.
The complete check fails in the same way while the state stays the same, so the note loses no protection.
The code selects this refusal by its type (`DriftCheckEnd::WorktreeMismatch`). Each other failure writes no note.
The digest holds each cause of the refusal: the claims, the selection of the session, the folders of the worktrees and the identity of the caller.
This note needs no baseline. A pending retry still prevents it. The five-minute limit applies to it too.

Each doubt leads to the complete check:

- a part of the state that the hook cannot read
- a Git operation in progress, or a changed path that is a directory
- a missing, damaged or partly written note
- a note older than five minutes, or a note from the future

The age limit covers what the digest leaves out:

- the time
- the files and `HEAD` of other worktrees
- a Git object that arrives without a change of a branch, for example from a fetch of an object id
- tags and replacement refs
- the `shallow` and `info/grafts` files
- the reconciliation of the full repository, which each complete check does for the other worktrees

A late fact is late by at most five minutes and the time of the next check.
A complete check that makes a cheap comparison reads another worktree only for the files that it judges ([hook-cost.md](hook-cost.md)).
Another changed file there is recorded by the next command with a complete read, so the five-minute limit does not apply to it. It overlaps no file that the check judges.
A write in another worktree does not end the note. A commit or a switch there ends it only when it changes a branch.
The reader can thus learn of an overlap, or of an alert about that worktree, up to five minutes later than from a complete check.
The list of the foreign-held files also depends on the files in the worktree of the holder, so a change there can be equally late in the list.

This is one such case. Units C and F hold file X. C has an open incursion that its reader was told, and a valid note. F then writes X with an edit. C makes a Bash call that changes nothing, and the answer comes from the note. C then edits X, and the edit check permits it, because the check trusts the retained protection and does not reconcile. Without the note, the complete check at the Bash call records the work of F, and the edit is refused. The case ends at the next reconciliation of any command or at the age limit of the note.

A call without a usable note reads `git status` one more time, about 0.08 s.

The hook emits nothing for background launches with `tool_input.run_in_background` or a nonempty `tool_response.backgroundTaskId`.

**Form C and dirty files**

Drift keeps the commit comparisons from `f828a9c82`.
For foreground Bash calls, the hook filters only the dirty paths.
The hook reads `cargo-berth-worktree-id` first.
If the file is absent, the hook checks the checkout entry.
Without a readable identity, the hook skips the comparison.
The old Git file `cargo-berth-bash.json` is newer when it exists: an older program wrote it, or a rename failed.
The hook then renames it to `<entry>/bash-<identity>.json` before the comparison.
After a failed rename, the hook uses the old file if it is still there.
Install 27 reads and updates the same baseline through the link when the identity stays the same.
A Git-only reader, changed identity or missing link can leave a stale or absent comparison.
The first Bash call can miss a rewrite after `--keep-work` or report a rewrite that did not occur.
The hook locks the baseline file directly.
This file can exist before the first complete pass writes `identity.json`.
Without a baseline, drift can miss a rewrite of a path that its fingerprint already lists.
The hook records a missing file, unknown content or a Git blob hash of the file contents or symbolic link target.
A content read failure affects only that path.
The hook reuses the hash when file type, size, inode, modification time and status change time (`ctime`) match.
A change to `ctime` forces a new hash.
The hook compares the file type and hash to distinguish a symbolic link from a regular file with identical bytes.
A change to permissions or timestamps alone does not change readable content.

`init` does not create a Bash baseline.
The first successful foreground Bash call without a baseline saves one if storage permits.
On a clean worktree with no new commits, it leaves reservations unchanged, with or without an active reservation.
With new free dirty paths, it can widen an active reservation or create a first reservation when none exists.

The hook starts with the dirty paths that `f828a9c82` selects.
It keeps that selection if it cannot read a valid baseline or save the next baseline.
This rule also applies when the lock is busy or serialization fails.

With a valid comparison, the hook removes paths with unchanged content.
A successful `check` records the run for each path.
Only that run can use the exclusion while its active local reservation covers the path.
Unknown content alone cannot exclude a path.
The cheap comparison includes rewrites outside open reservations of this worktree, even when another claim is active.
It also includes a new write to a file that the old fingerprint still lists but the baseline does not.
The hook skips this addition if a check marked the file or either version has unknown content.
The cheap comparison keeps restored paths for incursion checks.
A restored path cannot widen a reservation, and it leaves an active reservation that drift widened onto it (see [Drift](#drift)).
Before a first claim with a valid comparison, the hook checks that the files remain dirty.
Beside an active claim, it checks only rewrites outside local reservations for restoration.

Direct drift and post-commit drift update an existing Bash baseline only when they publish the drift fingerprint.
They keep existing entries and Edit marks. They remove files absent from the fingerprint.
They read only new files. A cheap comparison can claim a file with unknown contents only if its entry in the fingerprint path lists changed.
A full comparison can also claim it.
A failure before comparison leaves the old baseline intact.
After comparison, a failure, refusal or request for a recheck makes the hook restore the baseline for a retry.
The hook tries the baseline lock once. It compares each stored entry with the last contents that this call saved.
It keeps entries that another hook added or changed. Two unknown entries match for this restore.
For each match, the hook restores the entry from the first read or removes it if the prior baseline omitted the file.
Without a prior baseline, the hook marks each match as `Unknown`. This entry neither proves nor excludes a write.
The hook restores earlier Edit marks. Later marks take precedence.
It never restores files that left the saved list because they became clean or vanished.
It can bring back the Edit mark of such a file. Without the fingerprint, a later shell write to that file then gives no collision stop.
If the hook saved no baseline, a retry changes no files.
If an update or restore fails, the hook discards all baselines for that checkout.
This rule also applies when the update cannot read the Git identity.
The hook removes `cargo-berth-bash.json` and each `<entry>/bash-*.json` without waiting.
If removal fails, the hook tries to empty the file.
A hook widening selects a reservation only if the session owns it or maps to its run.

**Review tests**

| Case | Before each repair | After three reviews |
|---|---|---|
| XRev 1. Another run reads a file after direct drift | False claim | Correct |
| XRev 2. First Bash write after initialization | Miss | Correct |
| XRev 3. Restore a file that a foreign reservation protects | Miss | Correct |
| XRev 4. Write a readable file and an unreadable file | Miss | Correct |
| XRev2 1. Another run reads after a second edit to a dirty file | False claim | Correct |
| XRev2 2. The engine refuses another run's post-commit drift before the writer's hook | Miss | Correct |
| XRev2 3. A file has a modification time before the Unix epoch | Miss | Correct |
| XRev2 4. A writer edits a path after the previous holder releases it | Miss | Correct |
| XRev3 1. Retry a first claim after the reservation limit blocks it | Miss | Correct |
| XRev3 2. Another run writes a path after a successful check | Miss | Correct |
| XRev3 3. A regular file replaces a symbolic link with identical bytes | Miss | Correct |
| XRev3 4. A writer restores the modification time after a change of equal length | Miss | Correct |

**Missing or unusable baselines**

The next Bash write claims the new file or widens the reservation in all 10 cases below.
These results match `f828a9c82`.

| Case | Test suffix after `baseline_` |
|---|---|
| Upgrade | `existing_repository_after_upgrade` |
| New worktree | `new_linked_worktree` |
| Other worktree at initialization | `linked_worktree_present_at_init` |
| Explicit claim | `first_write_after_explicit_claim` |
| Drift with an active reservation | `first_write_after_direct_drift`, `first_write_after_post_commit_drift` |
| Deletion | `deleted_after_observation` |
| Invalid JSON | `truncated_json` |
| Invalid path at initialization | `unrepresentable_path_at_init` |
| Storage failure | `creation_fails`, `lock_is_busy` |
| Permission failure | `file_inaccessible` |

A ledger failure before comparison leaves a usable baseline (`baseline_reconciliation_fails_before_write`).
The next Bash write still claims the new file.

**Original comparison**

| Case | f828a9c82 | Form C |
|---|---|---|
| Another session reads existing edits without either fingerprint | False claim | False claim |
| Pull | Correct | Correct |
| Rebase | Correct | Correct |
| Switch | Correct | Correct |
| Hard reset | Correct | Correct |
| Merge | Correct | Correct |
| Another process advances HEAD | Correct | Correct |
| R1.1 HEAD advances during lock wait | Not run | Not run |
| R1.2 Message-only amend after fast-forward, hooks off | Correct | Correct |
| R1.3 Two commits after target advances, hooks off | Miss | Miss |
| R1.4 Repeated HEAD hides a caller commit, hooks off | Miss | Miss |
| R1.5 Unborn HEAD becomes valid before acquisition | Not run | Correct |
| R1.6 Retry preserves a caller commit, hooks off | Not run | Not run |
| R2.1 Import with a commit-like reflog message | Correct | Correct |
| R2.2 Incoming descendant after a foreign claim | Not run | Not run |
| R2.3 Failed HEAD read permits acquisition | False claim | False claim |
| R2.4 Failed validation permits a retry | Not run | Not run |
| R2.5 Identical commits after reset, hooks off | Miss | Miss |
| R2.6 Message-only amend of a caller commit, hooks off | Miss | Miss |
| R3.2 Reader enters the committer’s reservation | Correct | Correct |
| R3.3 Managed amend after fast-forward | False claim | False claim |
| R3.4 Reader after an index lock | False claim | False claim |
| R3.5 Reader after a mixed reset | False claim | False claim |
| R3.6 Reader between index and ref publication | False claim | False claim |
| R3.7 Failed validation followed by a journal change | Not run | Not run |
| R3.8 Missing HEAD | False claim | False claim |
| R3.8 Inaccessible fingerprint | Correct | Correct |
| R3.9 Reflog lacks timestamp and zone | False claim | False claim |
| R3.10 Retry uses a replacement baseline | Not run | Not run |
| R3.11 Ledger read fails during observation | Correct | Correct |
| Cherry-pick, hooks on | Miss | Miss |
| Cherry-pick, hooks off | Miss | Miss |
| Revert, hooks on | Miss | Miss |
| Revert, hooks off | Miss | Miss |
| Conflict resolution with `commit (merge)`, hooks off | Correct | Correct |

All 12 review cases and all 11 baseline cases give the correct result in both versions.

| Version and cases | Correct | False claim | Miss | No run | Total |
|---|---:|---:|---:|---:|---:|
| `f828a9c82` original | 12 | 8 | 8 | 7 | 35 |
| Form C original | 13 | 8 | 8 | 6 | 35 |
| `f828a9c82` all cases | 35 | 8 | 8 | 7 | 58 |
| Form C all cases | 36 | 8 | 8 | 6 | 58 |

**Known gaps**

A read can inherit an edit from another process between observations.
Without either fingerprint, the first read can widen a reservation for existing dirty files, as in `f828a9c82`.
The reader receives no session mapping.
This risk also applies when the hook cannot restore the Bash baseline after a failure.
A separate test with a valid Bash baseline confirms that the same read leaves the reservation unchanged.
The totals count only the original case without either fingerprint.
Without a Bash baseline, the cheap comparison can miss a second edit to a file that the fingerprint already lists.

The following rows retain the results from `f828a9c82`.

| Result | Rows | Conditions |
|---|---|---|
| Miss | R1.3, R1.4 | Two commits after the target advances or a repeated HEAD with hooks off |
| Miss | R2.5, R2.6 | Identical commits after reset or a message-only amend of a caller commit with hooks off |
| Miss | Cherry-pick, revert | Git hooks on or off |
| False claim | R2.3, R3.8 | Failed HEAD read or missing HEAD |
| False claim | R3.3 | Managed amend after fast-forward |
| False claim | R3.4, R3.5, R3.6 | Index lock, mixed reset or a read between index and ref publication |
| False claim | R3.9 | Reflog record without a timestamp or zone |

In the `claude` repository, commit `f1d8918096` (List 5889 part 2) makes each managed checkout move hold the Git index lock throughout the move.
This closes the R3.4 and R3.6 window only for the main move, showrunner fast-forward and gate rollback, leaving it open for manual Git commands.

All Form A finding tests compile.
Form C has no HEAD validation or retry for R1.1, R2.4, R3.7 or R3.10.
R1.6 and R2.2 finish before the required `diff-tree` pause.
The suite keeps these timing tests and the related R3.1 test disabled.

**`hook session-start`** always exits with code 0. It omits the continuation field. It reads `BoardModel::envelope_presentation` to distinguish an unconfigured repository from an unreadable ledger. Only `EngineAnswerOccasion::OpeningSession` selects `BoardReportRendering::SessionOverview` in `src/board/overview.rs`. Other occasions select `PayloadAlone`. After the notices, the overview counts entries in `Ready now`, `Waiting` and `Unresolved overlaps`. It lists instructions for reservations in the invoking worktree. It gives a reservation query and a jq filter for `cargo-berth board --json`. The hook adds each missing commit warning once, even after a second pass for a cover claim. If only warnings remain, the summary reads “cargo-berth reported on this session in its own words.” The hook stays silent when no notices, overview entries or warnings remain.

`EnvelopePresentation` is what makes silence a state rather than an emptiness check. Three variants — `NotProvided`, `NothingToShow`, and `RenderedBlocks { blocks: NonEmptyRenderedBlocks }` — where the rendered-blocks payload has a private field and a fallible constructor, so an empty rendered-blocks payload is unconstructible. `NothingToShow` serializes as the frozen `{"kind":"rendered_blocks","blocks":[]}` and deserializes back. An alert reaches a user as a rendered block on the presentation a hook publishes; nothing downstream re-derives an alert from wire facts.

`HookFacingCondition` names the conditions a hook-facing verb states in its own words rather than leaving a hook to classify a wire status: `Unconfigured`, `OutsideCoordinationDomain`, `LedgerUnreadable`, `Contention`, and `InvalidInput`. The first two render nothing. A directory under no git worktree is not a ledger the tool opened and failed to read; it is a place where there is no ledger to read and no repair anyone can perform, so `LedgerError::RepositoryNotFound` selects `LedgerReadFailureAudience::DirectCallerOnly` — the hook stays quiet, and a person who ran the verb and asked a question still reads the sentence on an unchanged envelope.

### The installed front end

The installed front end is three shell wrappers — `berth_pre_edit.sh`, `berth_post_bash.sh`, and `berth_session_start.sh` — and each decides exactly one thing: whether `cargo-berth` is on `PATH`. If it is, the wrapper `exec`s `cargo-berth hook <event>`, so stdout, stderr, and exit status pass through byte for byte and the response is identical to invoking the engine directly. The one policy each wrapper states alone is its binary-absent failure mode: pre-edit refuses with exit 2 and a stderr notice; the other two state the problem and exit 0, since neither can refuse what it reports on. Both of those notices are static JSON written with `printf` rather than composed through `jq`, so they hold when nothing else on the path does.

`tests/fixtures/front_end_corpus.json` records what the three installed hooks printed for real engine responses, and `tests/front_end_corpus.rs` is an independent oracle over it: nothing there regenerates the fixture, relaxes a comparison, or drops an entry because nothing drives it any more. Every entry is either driven by a named test or carries the measured reason it cannot be, asserted as a partition rather than a count, and `MINIMUM_FROZEN_CORPUS_ENTRIES` (50) is a ratchet so a deletion cannot balance the partition back to green.

### Enrollment

`Enrollment<T>` is `Enrolled(T)` or `Unconfigured { expected_configuration_path }`. Absence of configuration is a state the tool reports, not an error it fails on: a repository that has never run `init` gets told where the file would go. Configuration lives at `<root>/.claude/config/berth.toml`, parsed by a hand-rolled subset reader. `init` writes it at the main worktree root, whichever worktree runs it. `BerthConfig` defaults are `trunk = "main"`, `maximum_reservations = 128`, `maximum_ordering_edges = 512`, and `gate_mode = Observe`. `InitializationState::{Created, Existing}` distinguishes a file the run wrote from one it found.

### Identity

Three identities compose. A `WorktreeId` is stable per worktree. A `CoordinationRunId` identifies one run of a harness. A `ReservationId` identifies the claim. `EditAuthorization` resolves who is editing, in a fixed order:

```rust
pub(crate) enum EditAuthorization {
    Session { .. },
    Environment(..),
    Marker { .. },
    Unidentified,
}
```

`resolve_from_sources` checks the session mapping, `CARGO_BERTH_RUN` and the worktree run marker in that order.
It returns `Unidentified` if none supplies an identity.
`SessionIdentityStore` maintains `session-identities.json`. The file records the journal position that it covers.
A process can end after it appends a claim and before it publishes the index. Then the index is behind the journal.
Each reader of a selection calls `SessionIdentityStore::read_current`, which applies the journal records after that position in memory. The position check and the read use one open file.
If the file is absent, has no position or names no prefix of the journal, for example after a compaction, the reader uses the saved entries. It does not replay the complete journal. The next command that changes a selection replays the journal and moves the position to its end. For an index without a position, that replay applies explicit selections only, so a claim that is missing from the index stays missing. A damaged record after the position also leaves the saved entries in use.
Records that change no selection do not move the saved position, so each reader reads them again until the next publication. If only hooks write to the journal, that tail can become long. A reader that finds 64 KiB or more after the position (`UNSAVED_TAIL_LIMIT_BYTES`) therefore saves the index at the end of the journal. It takes the index lock only if the lock is free, reads the saved index again under it, and never waits. If the save fails, the next reader tries again. A smaller tail stays unsaved, because each save ends the quiet notes of the Bash hook. In a debug build, one read of a 64 KiB tail took 2.3 ms, and one read of a 1 MB tail took 28 to 31 ms. A held check writes the same index again when the index holds the selection, because a quiet note compares the index bytes. If only the journal holds the selection, the check writes the current index.
One selection has no journal record: a direct command that widens a reservation that the session does not own. If that command ends before the publication, the session does not select the reservation.
A session claim selects its reservation unless the source is `PlanShrink`, `Enrolled` or `Cover`.
A widening can select its reservation under the rules below.
`Checkpoint` and `Release` remove all selections for the reservation.
Marker removal reports `Removed`, `AlreadyAbsent`, `PreservedDifferentRun` or `PreservedMalformed`.
It keeps a marker that names another run or has invalid contents.

`ledger::resolve_identity(&WorktreeContext)` returns a `ResolvedEditAuthorization` with the worktree ID, coordination run ID and source of authorization.
For drift selection, the engine reads the index again only when the session selects an active reservation in another worktree.
It reads `owned_reservations` from `session-identities.json` for the same session key.
If that key claimed exactly one active reservation in the current worktree, drift uses its reservation ID and run ID.
If that key claimed no active reservation there, drift reads the claims of each other key with the same `unit_part`, for example `<unit>.phase-<label>` or `<unit>.<date>.<time>`. Exactly one active reservation of these keys in the current worktree gives the same result.
A plain session ID and the name of a unit have different unit parts. Drift thus also reads `renamed_claims` from the index: the active reservations that each Claude Code session claimed under another name (List 6158). The index takes them from the `CLAUDE_CODE_SESSION_ID` input of each claim record.
An older program did not write `renamed_claims`, so the index can miss a claim from before the update. The field `earlier_claims` has the value `read` when the index holds these claims too. If it has another value, the first command that needs the claims reads each claim record of the complete journal, one record at a time. It keeps only the claims of reservations that a session still owns. Later commands read only the index. A complete replay for an absent or damaged index also sets the value. A claim record that does not decode gives no claim and no message; only a complete ledger replay reports it.
Only the process that holds `earlier-claims.lock` reads these records. It reads parts of 32 MiB and saves the index after each part, with the end of the part in `earlier_claims.read_to`. After 3 seconds it starts no new part. The next process continues at the saved position. If the journal was replaced, it starts again at the first record. If another writer replaced the index between two parts, the reader continues at the progress in that index. One case can lose a claim: a program without `renamed_claims` appends it after the reader finds the end of the journal and before the reader saves the index.
A program that does not know `earlier_claims` removes the field when it writes the index. The next command that needs the claims then reads the complete journal again. A compaction before the end of the read also starts it again.
A command that validates its session under the ledger lock can do this read there. This occurs only after its earlier attempts became stale. Other writers then wait until the read stops, which is 3 seconds and one part at most.
While the index does not hold all these claims, an absent claim proves nothing. Then a drift check gives `contention` and not `session_worktree_mismatch`, and the Bash hook checks the files again at its next call. A `--reservation` command gives the same answer if it does not find the reservation. A process that does not get the lock does not wait. `check`, `claim`, `sequence`, `integrate` and the edit hook also give `contention` in place of a mismatch, and the hook refuses the edit. The trunk gate of Git still refuses with the mismatch, and its text says that a claim can exist here.
`EarlierClaimsNotRead` tells why the index does not hold these claims. `Unfinished` means that another process reads them, or that the next command continues the read. `Blocked` carries the file and the error, for example when the lock file `earlier-claims.lock` cannot be opened. It also carries an error in the read of the claim records, and an error in the last save of the index when the read ended at its time limit. A save that another writer prevents with the index lock is not an error. The status, the exit code and the hook decision are the same in all cases. For `Blocked`, the refusal and the text of the trunk gate also name the cause and tell the user to repair it. The Bash hook names no cause.
Two active claims under other names in the current worktree prove nothing, because drift cannot know which phase changed a file. The mismatch then stays.
A `--reservation <id>` of `board`, `check`, `claim` or `drift` also accepts an active reservation that such a key claimed, although the session selects a reservation in another worktree.
`check --reservation <id>` also selects an active reservation of the current worktree that a different session claimed, when the caller has no run identity or selects a reservation in another worktree. The other reservation stays active.
The initial check and the check under the ledger lock use this same identity.
Drift never replaces an existing selection, even when the caller supplies `drift --reservation`.
A session that works in two folders selects its reservation with `check --reservation` each time it changes folders. Drift needs no selection.
If this rule finds exactly one active local reservation, a worktree mismatch can show the `check --reservation` command that selects it.
When a session has no selection, a direct drift or check selects the reservation it widens.
This applies even when `CARGO_BERTH_RUN` supplies the run and another session owns the reservation.
For an unmapped session, the Bash hook and journal replay select only a reservation that the session owns.
Journal replay preserves that selection when it rebuilds the session index.
An explicit drift selection still requires an active reservation in the acting run and worktree.
A missing ownership record, no local claim or several active local claims leave the mismatch refusal in effect.
This rule also applies to the Bash hook. It does not override an explicit `--reservation` or a run that `CARGO_BERTH_RUN` selects.

`WorktreeAdministrativeDirectory` can hold files from older programs until the next complete pass.
`SharedLedgerDirectory` holds the checkout entries, the journal and the session mappings.

Worktree identity is persistent, not derived from the environment. Every identified `EditAuthorization` variant therefore carries the worktree id alongside the run, created on first use by `create_or_read_worktree_id` so an invocation that precedes any claim still resolves it.

The worktree, not the coordination run, is the coordination unit, and **one coordination run occupies a worktree at a time**. Two runs inside one worktree share one filesystem, one index, and one branch, so they cannot produce the merge collision a reservation exists to prevent — which is why edit blocking does not compare the run on its own. What they can produce is two runs editing one checkout, and that is refused by the occupancy rule below rather than by overlap.

Foreignness is one predicate, `Reservation::is_foreign_to_coordination_run_in_worktree`, and `AuthorizedEditingIdentity::is_foreign`, `RetainedReservationSet::drift_coverage_probe`, and `bind_widened_scopes` all read it. A holder in another worktree is foreign. A holder in the acting worktree is foreign only while it *occupies* that worktree, which `Reservation::occupies_worktree_for_another_coordination_run` decides on three terms, all three required:

- **another run** — a holder belonging to the acting run is never foreign to it.
- **`Active`** — an `Outstanding` holder has released and is only awaiting integration, so a later session in the same checkout must be free to edit the paths its predecessor left behind. A run term with no lifecycle term would make a worktree block itself.
- **`CoordinationIdentityProvenance::Presented`** — the refusal holds only between two runs that **both** presented a coordination identity. A holder claimed under an identity the engine created for itself, recorded `NotPresented`, never occupies: post-commit drift first-touches that way, and counting it would lock a checkout out against its own `--run`.

`RetainedReservationSet::active_reservation_held_by_another_run(worktree_id, coordination_run_id)` asks that predicate over live state and answers with the incumbent — `Option<&Reservation>`, not a boolean — because the refusal has to name the reservation id, the run, and the worktree a reader acts on, and a yes-or-no answer would send the caller back for facts the search already held. The provenance term is durable rather than derived at read time: the `Claim` record carries `coordination_identity_provenance`.

The occupancy question is asked before overlap, in one place — `coordination_identity::validate_worktree_occupancy` — and reached from `ClaimRunValidation::validate` (the `claim` path), `DriftRunValidation::authorize_scope_acquisition` (post-commit drift, which is that path's mirror of `ClaimRunValidation`), and `check::validate_edit_worktree_occupancy` (the pre-edit hook). Asking it before overlap is what makes the refusal repairable: left to the overlap pass, a second run would get the generic overlap answer, whose stated remedy is to record one answer for the named holder, and the `claim --override` that would record it is refused by this same rule.

Both terms of the rule arrive in the types. The holder's is its recorded `CoordinationIdentityProvenance`, read inside the predicate. The acting side is a `PresentedCoordinationRun`, threaded through `validate_worktree_occupancy` and `RetainedReservationSet::worktree_occupancy`: its field is private and its only two constructors name the two places a caller can present a run — `from_run_argument` for the `--run` flag, reached once at the `cli` claim conversion, and `from_edit_authorization`, which yields `Some` for `EditAuthorization::Environment` and `None` for a session mapping, a marker, and an unidentified caller. So the three call sites obtain their acting side there rather than each repeating a variant match, and a fourth cannot ask the question one-sidedly: a bare `CoordinationRunId` does not convert. A caller presenting nothing is still never refused, and that narrowness is deliberate — the engine's own markerless post-commit first touch reaches this same validation, so refusing an unpresented identity would refuse the engine itself.

**The resolution order is a precondition of the rule, not a tie-break.** `resolve_from_sources` consults a live harness session mapping before `CARGO_BERTH_RUN`, so a caller inside a mapped session resolves to `EditAuthorization::Session` whatever it exports, presents no run, and is never asked the occupancy question at all. Reversing that order would put every mapped session one exported variable away from refusing itself in its own worktree. `a_live_session_mapping_outranks_a_presented_run` pins it through `PresentedCoordinationRun`, which is what the rule actually consults.

The overlap chain still consults no acting-side term, and that asymmetry stays — neither `AuthorizedEditingIdentity::is_foreign`, which `conflicts_for_edit` and `conflicts_for_first_touch` reach the predicate through, nor `drift_coverage_probe` and `bind_widened_scopes`, which read `is_foreign_to_coordination_run_in_worktree` directly; every hop carries a bare `CoordinationRunId`. A same-worktree holder that presented an identity is foreign to any other run there, whatever that run presented.

`conflicts_for_claim` and `identifies_requester` deliberately still compare the worktree alone: the first is the explicit-claim overlap query that the occupancy check already precedes, and the second decides which recorded overlap answers apply, which bind the checkout they were recorded in rather than the run that recorded them.

A genuinely foreign holder in the merge-collision sense still requires a real `git worktree add`, which is what the integration tests build through their `foreign_worktree` fixture.

### Recorded integration targets

Each new `Claim` records `target: ClaimTarget` alongside `trunk_at_claim`. The target is a local `refs/heads/` ref with a source: `claim_argument`, `branch_configuration`, or `repository_trunk`. Explicit claims select `--target` first, then the claimant branch's `branch.<name>.cargoBerthTarget` setting in the common Git config, then the repository trunk. First touch and enrollment use the setting before the trunk. An invalid own-branch or unresolved setting falls back to the trunk for automatic acquisition and records the requested value and reason; an explicit claim rejects it.

Claims from older journals replay as `RecordedTarget::Unrecorded`. `init` appends one `unrecorded_targets_pinned` event when any remain, assigning the repository trunk at that moment. `retarget <reservation> --target <branch>` appends `retarget` for an unreleased holder, replacing its target and comparison commit and clearing its retained integration proof. Reconciliation and release evaluate each reservation at its recorded target. `resolve --integrated-as` checks reachability from that target after replay. A missing local target ref makes the repository trunk the judging branch for these operations and rewrite re-anchoring; a Git read failure does not trigger that fallback. Drift uses the acting session reservation's target for committed origin attribution, or each reporting reservation's target for a run without a mapped session; it batches origin reads by distinct target. The reference-transaction gate evaluates the repository trunk and every live recorded target. Every unreleased reservation whose commit newly reaches the repository trunk enters its gate decision, including reservations recorded against another target; a non-trunk proposal enters only reservations judged there. `gate-targets` is a sorted, replay-derived shell filter under the shared ledger directory; the binary makes decisions from the journal. Confirmed journal reinitialization republishes that filter from the empty replay. A prepared transaction moving two gated refs is refused before any gate record is appended.

### Claiming and the first-touch path

Each `check` or `claim` refused with `blocked_by_overlap` appends one
`OverlapRefused` record in its own transaction after the final refusal decision,
before returning the blocked envelope. Recording is best effort: a failed append
leaves that envelope unchanged. An intermediate check attempt retried after
reconciliation and a post-write incursion record no refusal.

`check` is the common path and is built to be cheap. Its full data flow, the lock-free fast path and the failure answers are in [check-under-load.md](check-under-load.md).

```rust
pub(crate) fn execute(
    check_request: CheckRequest,
    recovery_command_line: &RecoveryCommandLine,
) -> OutputEnvelope
```

`decide` runs lock-free through `read_for_edit_check`; its only git processes are the containment reads, and target branch settings and tips come from loose ref, `packed-refs`, and config files. A `check` that reads the list of worktrees after `decide` normally reads it in process. In these cases, `check` starts `git worktree list` for each such read:

- `.git/worktrees` has an entry with a name that is not valid in a Git reference. An unfinished removal can leave such an entry, for example `.removing-123-0123`.
- An entry has a `gitdir` file that is empty or not readable.
- The `HEAD` of a worktree is absent, or it is a symbolic reference that `git/worktree.rs` does not read.
- The repository uses reftable, SHA-256 or replacement refs.
- The environment has `GIT_CONFIG_PARAMETERS`, or `GIT_CONFIG_COUNT` with a key other than `maintenance.auto` and `gc.auto`. The other cases of the environment are in `read::open`.

With no conflict, when the selected reservation's run already holds every requested path in this worktree, `check` answers `clear` / `already_held` from that snapshot: no lock, no reconcile, no write. When any reservation from another worktree is unreleased, `check` reconciles before it acquires. Otherwise, with no conflict, it calls `acquire_first_touch` with `FirstTouchConflictHandling::RefuseRequest` — a single `transact` that re-replays under the lock, re-validates against the same generation, and appends the `Claim` only if the answer is still clear. The decision and the record are one atomic step; there is no window between reading clear and writing the claim.

If a holder blocks the request, `reconcile_and_retry` runs reconciliation once and checks the request again.
A lock timeout gives `contention` and exit code 6.
A Git or marker failure that prevents reconciliation gives `ledger_unreadable` and exit code 4.
The caller must prove that a reservation is dead before it treats the reservation as dead.

**A failed Git read of a holder (List 6704).** Reconciliation keeps the failed command and its error with the target or worktree.
If Git confirms that a local target branch is absent, the trunk still determines protection.
When Git cannot read the target commit, the target stays unresolved for integration and on the board (List 6722).
Usually the configured upstream ref is absent. A checkpointed reservation stays open on `release` (exit code 9).
Reservations for one worktree and target use the first available recorded trunk commit in ascending reservation ID order.
If none is available and the upstream ref is absent, reconciliation tries the local target tip.
With only the local tip, the comparison cannot find holder commits that the local tip already contains.
Without either commit, reconciliation keeps the last extent and can miss a later change by the holder.
A comparison during the outage can only add protection. It cannot prove an empty extent or a merge.
An undo cannot remove protection. The optional `kept` field lists earlier scopes that the current comparison cannot explain.
Containment preserves these scopes. Even a stacked checkout can temporarily lose access to an inherited file.
A file that the holder only received or a local target that advances during the outage can cause an unnecessary stop.
The next pass that can read both the target commit and the holder computes the extent again and removes excess protection.
If the holder is gone, `kept` prevents `release` from treating the last HEAD as proof of all work.

These limits apply during an outage or after it.

- Older programs ignore `kept`. They can permit an edit of a kept file.
  After the target returns, they can mark a removed holder's reservation as integrated.
  Replay requires a clean last observation with the same HEAD as the record.
  Older programs can also record the extent again without `kept`.
  The current program then loses the check that protects this earlier work.
- Berth compares path names for `kept`. Suppose the holder returns to an earlier commit that changes the same file.
  If that file was the only protected path, `kept` is empty and the key names the earlier commit.
  A normal pass gives the same result.
- A second claim in the same worktree can take files from the first reservation's share.
  The first reservation then lists those files in `kept` even when the comparison explains them.
  If the holder disappears, `release` refuses to end that reservation.
- `retarget` leaves the extent intact. Its recorded trunk commit can belong to the old target.
  If Git cannot read the new target, the comparison can miss a later change that the old target already contains.
- Drift checks only `protected` extents when it looks for new holder extents.
  It can report a collision for a file that the unit received from the holder.

These commands can end protection earlier.

- `release <id> --keep-work --why <reason>` ends the reservation and keeps the work.
- `release <id> --abandon --why <reason>` records a decision to discard the work.
- `resolve <id> --retire-orphan --why <reason>` retires a confirmed orphan.
- Run `resolve <id> --recovered` from a replacement worktree that contains this work.
  Berth moves the reservation to that worktree.
  The next pass that can read the target and that worktree removes excess protection.
- `retarget <id> --target <branch>` selects another target. The next pass removes excess protection if it can read that target and the holder.

Git can report a damaged object or ref as missing. For a damaged ref, `git show-ref --verify --quiet` can return exit code 1.
If Git fails to read a comparison commit, cargo-berth cannot compare the requested files.
One invalid `branch.<name>.merge` value can prevent gix from reading upstreams for all holders, even on an unrelated branch.
Until you correct the value, cargo-berth can refuse each file that these holders declared.
The error does not identify the branch.
If the status read for selected files fails, reconciliation reads the complete status. A successful read can prove an overlap immediately.
After a worktree read fails, cargo-berth checks only the requested files without another Git process.
Existing protection still applies.

- `check` and `claim` refuse a file that the holder changed or declared when the comparison cannot exclude work.
  They return `holder_unread` and exit code 6. An unreadable holder gives an alert for a file outside its declaration if the comparison fails.
- The edit hook refuses the same edit with exit code 2.
- For files that `drift` can reserve, a refusal prevents the first claim and widening for the call. Drift reports other collisions and incursions.
  If the refusal is the only finding, `drift --json` returns `holder_unread` and exit code 6.
- The Bash hook names the file and the failed command. The notice adds no stop cause.
  On refusal, the hook tries to restore any baseline it replaced and saves no quiet answer.
  With a reporting reservation, a full comparison marks the saved fingerprint on a refusal or a recheck notice.
  Without a reservation, a refusal keeps the fingerprint and any existing mark. The cheap comparison already removed any rewrites it added.
  A failed full comparison marks the saved fingerprint if drift can identify the worktree.
  This includes a failed first `git worktree list` and a failed manual `drift --full` during reconciliation.
  This also applies if drift fails before it reads the reservations.
  Examples are an unreadable configuration, ledger or journal, and a busy mutation lock during the removal of a stale run marker.
  If drift cannot write the mark, it removes the fingerprint.
  With a reporting reservation, the next cheap check reads the full history from the phase start.
  Without one, it uses the marked baseline to identify the writer.
  A cheap comparison without a history check keeps the fingerprint on refusal.
  A successful publication of a new baseline clears the mark.
  Without a reservation, an unchanged result publishes nothing, so the mark stays.
  If both units hold the file, the failed read gives only a notice for that file.
  Drift still processes other files and publishes the fingerprint under the usual rules.

Two processes in one worktree can write or remove the fingerprint at the same time, and drift takes no lock for it.
If an older list without a mark stays, the next check can miss a write or a commit, also with a reservation.
If an older marked list stays or the file is absent, only a unit without a reservation can miss a write.

One Bash call can make two commits. The first changes `taken.rs` and the second changes `seed.rs`.
If both holder reads fail, the second full comparison still checks `taken.rs`, even though only the first commit changed it.
The same rule applies to a sibling checkpoint.
Drift checks the actual protection of a committed file before it considers the file for widening.
For committed files outside widening, drift skips work that the prepared history identifies as inherited or as a covered integration.
For a merge with two parents at `HEAD`, drift can prove that the unit received the file without a change.
The holder must declare the file and use its claim branch. Its `HEAD` must match the branch tip.
The separate fast-forward proof applies only to the holder with that proof and the files that the `HEAD` commit introduced.
It requires an in-process read of the latest `HEAD` reflog entry.
It does not cover a fast-forward before the unit's own commit or a fast-forward with a sibling checkpoint at `HEAD`.
In those cases, the unit can receive a notice while drift cannot read the holder. The notice adds no stop.
If the holder changed or declared the file and the second read cannot verify it, drift reports the failure and marks the fingerprint.
Keep the reservation until the next check compares the unresolved file again. Drift can still reserve other files.
When drift requests another check, it does not reserve the committed files outside widening.
This rule applies even if another holder releases those files before the lock.
If the second read proves the holder has no work in that file, drift gives no notice and uses the usual fingerprint rules.

A received file can also get the notice in these cases.

- The holder did not declare the file.
- A sibling reservation holds the file at a checkpoint.
- The unit received the file during a rebase.
- The merge has more than two parents.
- The holder's `HEAD` differs from the tip of its claim branch.

Two cases can hide a collision after the notice.

- The reservation that wrote the file takes a checkpoint before the next check, for example at its release.
  It can be a sibling reservation or the only active reservation of the unit.
  Drift does not compare that commit again and gives no warning.
  The holder gets a stop at its next use of the edit tool, `check` or `claim` on the file.
  After release, the Bash hook can stop the acting unit for a new write or a rewrite.
  The cheap comparison adds a rewrite only if no open reservation of the acting worktree covers the file.
  The saved baseline must show a change between two known contents. The file must have no Edit mark.
  A collision can remove the drift fingerprint. The next Bash call checks writes that the baseline proves.
  The told record hides lines that this reader already received.
  Without the fingerprint, a first claim gives no collision stop for a file with unknown contents or an Edit mark.
  It also gives no collision stop without a saved Bash baseline.
  A Bash write of the holder to a declared file gives no stop.
  If neither unit gets one of these stops before the acting unit merges, the collision stays hidden.
- Drift refuses a first claim and the unit then commits the file.
  Drift gives one notice for the write and none for the commit. It never compares commits for a unit without a reservation.

Under load, a Git call can fail. An agent can then receive this refusal for an edit, a check or a claim.
The agent runs the command again.

Known limit: While the failure prevents verification of a declared file, the acting unit cannot reserve that new file.
Each Bash hook that checks the affected write reports the unresolved failure.

Known limit: If Git cannot read the holder's target, drift cannot compare files outside the holder's declaration.
If both units changed such a file, drift gives an alert and adds the file to the acting unit's reservation.
Later calls do not repeat the alert for that write.

`claim` takes the explicit path, with `conflicts_for_claim`; `check` uses `conflicts_for_edit`, which additionally consults `EditAuthorization` so a run that already holds the path is not blocked by itself. The first-touch path must go through an authorization-filtering conflict query — one that ignores recorded overlap answers will refuse edits the answers already permitted.

A bare `check` uses a valid harness-session mapping when one exists. A usable session id with no mapping opens a new reservation in the acting run; without a usable session id, it reuses the run's only active reservation in the worktree, opens one when none exists, or reports ambiguity when several exist. `check --reservation` selects that explicit reservation. A clear check protects only paths no active reservation of that run in that worktree declares (`partition_first_touch_protected_scopes`). When every path is already covered, an explicit or mapped selection reports `already_held` under the selected reservation and publishes that selected reservation to the harness-session mapping. A fresh, unmapped session instead reports `already_held` under the sibling holding the first path, leaves the session unmapped, and reports `session_mapping_publication.status = "left_unmapped"`; a later bare check under that session can open new work.

The post-tool-use hook widens only the acting run's sole active reservation in the worktree. With several, it leaves unheld paths unattributed and reports the candidate reservations, even when the hook session maps to one of them. Direct drift and post-commit drift use the session selection or the unique local claim described above. An explicit reservation takes precedence.

A mixed check under a fresh phase session reports the paths already protected by siblings in `acquisition.already_held`, with each sibling's reservation id and its requested scopes; the new reservation holds only the remaining paths. At `maximum_reservations`, opening another phase returns `reservation_limit_reached` without appending a claim or publishing that phase's mapping.

An explicit phase checkpoint does not adopt committed paths from a released sibling whose protected checkpoint is the current comparison head. Working-tree edits to those paths, or a later commit that changes them, remain eligible for the acting phase to acquire.

A named `claim <paths> --reservation <id>` continues that active reservation of the acting run and worktree, using the same eligibility rule as explicit `check`. It retains the recorded target, phase-start head, purpose and plan/phase; `--target`, `--head`, `--why`, and `--plan/--phase` conflict with the selector. Without the selector, claim creation and oldest-reservation answer binding are unchanged.

Named permissive overlap answers widen only the selected reservation with paths neither it nor an active sibling already holds, and report sibling coverage in `acquisition.already_held`. Widening uses no reservation slot. Named `--defer` reserves nothing; an all-held permissive answer also records an answer-only event. Both bind the selected reservation during replay and publish its harness-session mapping. Named `--replace` considers only edges incident on the selected reservation, leaving siblings' edges alone.

### Lifecycle and git evidence

`reservation/lifecycle.rs` keeps four orthogonal types rather than one fused stage enum: `ReservationLifecycle`, `IntegrationEvidenceStatus`, `EditBlockingStatus`, and `ReleaseDisposition`. Neither `lifecycle.rs` nor `evidence.rs` uses `Option` in these types — every state that could be "not known yet" is a named variant instead.

`ReservationLifecycle` has exactly three variants: `Active`, `Outstanding { protected_tip }`, and `Released { disposition }`. A checkpoint changes `Active` to `Outstanding`. The same `release` command can then change `Outstanding` to `Released`.

`Released` is terminal. `resnapshot` accepts only `Outstanding` and `apply_widen` rejects a released reservation; a journal that resnapshots a released reservation fails replay.

`release_without_checkpoint` accepts four dispositions from both `Active` and `Outstanding`.
Each disposition cancels the ordering edges of the reservation. None claims integration or requires a protected tip.

- `KeptOnBranch` (`release --keep-work --why`) records that the work stays saved. A retention ref can keep a commit after the holder deletes the branch.
- `Abandoned` records the decision to discard the work.
- `RetiredOrphan` records retirement by `resolve --retire-orphan` or `reconcile::append_orphan_retirements`.
- `UnchangedScopes` records the target commit where reconciliation found no change in the reserved scopes.

`append_orphan_retirements` retires an `Active` reservation only when `WorktreeRegistry::classify` returns `Orphaned` and `MergeExtent::proved_empty_key` proves an empty extent.
The recorded HEAD must match the trunk. The observation must show no tracked changes or untracked files. The claim branch must also have no unmerged work.
A deleted worktree cannot supply another observation.
Without that proof, the reservation stays an `active_constraint` with `edit_blocking_status: blocking` until the user runs `resolve`.
`Reservation::is_terminal` requires `!is_active()`. Only a checkpoint or a disposition can change `ReservationLifecycle` from `Active`.
`append_orphan_retirements` retains all other holders, including a prunable `OrphanCandidate` and a locked `Unavailable`.
A row of a deleted worktree can confuse a reader, but it does not remove protection.
Retiring a live holder immediately stops protection for its work in every session.
`append_orphan_retirements` also retains an `Outstanding` orphan. `alert::for_orphaned_outstanding` reports a `RecoverabilityVerdict` for its saved commit.

For a checkpoint, automatic release and `resolve --integrated-as` use the same
test for a rewritten change. `scoped_patch_equivalence` in `git/patch.rs`
first checks the whole phase.

1. Git replays the complete change from `phase_start_head` to `protected_tip`
   on the candidate commit. No protected file can have a conflict or change.
2. The target commits that brought the work must follow each other in the
   first-parent history of the affected files.
   Git can omit a merge from its patch list when the affected files match one parent.
   Git still lists the merge if the only matching parent is an excluded commit outside the merge bases and named boundaries.
   A phase merge has a parent after the first that the protected tip reaches and the phase start does not.
   If copies remain separate, the check can exclude omitted merges that brought no known copy.
   This step requires a known patch copy or a phase merge. The check then computes the position again.
   If the initial or new position is `Unproven`, the check can count unmatched phase merges as copies.
   This step requires no unmatched protected commit. It preserves an existing proof by fast-forward.
   Both steps require coverage without a change or conflict. The replay from the phase start must still pass.

See [the false refusal for two phase merges](rebase-settlement.md#historical-trunk-candidate).

When different commits brought different files of one change, `separate_paths_position` excludes only shared history.
An omitted merge outside that shared history still separates the two parts of the change.

The position check normally ignores a target commit that the protected tip contains.
It also ignores a target merge if the protected tip contains all parents after the first.
These commits neither count as copies nor separate copies.
The check normally excludes holder merges from unmatched work.

The first position check keeps all target commits and counts the scoped holder merges as unmatched work in these cases.

- No scoped target commit would remain.
- No protected patch needs a copy outside the shared history.
- The holder renamed a file within the reservation.
- A replay from the real merge base or a listed commit changes a reserved file or causes a conflict in the reservation.

Main can copy a change that the holder later removes.
The check then keeps all target commits if the replay list includes the original commit in the holder's history.
Even with all target commits, the check can accept the extra text that the sixth limit below describes.

If at least two target commits changed affected files and one was a merge, Git also runs `git rev-list --parents`.
This read identifies which merge brought each commit, even when no copy exists.
One evaluation can start up to two extra `git rev-list` processes to identify phase merges ([hook-cost.md](hook-cost.md#the-cost-of-finding-phase-merges)).

The following coverage check runs if the first position check would ignore shared history or exclude a holder merge.
It also runs before the check excludes an omitted merge or counts an unmatched phase merge.
One comparison runs it at most once.
It skips protected renames.
It can run even when the replay from the phase start already reports missing work.

1. Git merges the protected tip into the target from the real merge base.
   This checks every reserved file, including files that match the phase start.
   The replay costs up to two processes, `git merge-tree` and `git diff`.
2. One `git rev-list --full-history` process runs if the replay finds no change or conflict.
   It lists commits on the holder's branch that changed reserved files during the phase.
   cargo-berth excludes commits on the first-parent line of main.
   It keeps commits that main received through a merge.
   The list can grow if the holder merged main after main merged many branches.
3. Git repeats the replay from each listed commit, at up to two processes per commit.
   The check stops at the first replay that fails to confirm the work.

For N listed commits, coverage adds up to `2 + 1 + 2N` Git processes per comparison.
N has no limit.
One evaluation can compare the historical candidate first and the current target second.
Each comparison has its own list.

If a Git process fails, exceeds its time limit or gives unreadable output, cargo-berth stores no verdict for that comparison.
The reservation stays open and the next pass repeats the check.
A conflict that the holder resolved earlier does not by itself make the check keep all commits.

If the whole phase fails these checks, cargo-berth looks for merges that brought main into the holder branch.
It skips this step for a rewrite with mapped destinations and for a phase with no change to reserved files.

1. Git lists the phase commits that the target does not contain.
   Ancestry proves the commits that the target already contains.
2. cargo-berth walks from the protected tip toward the phase start.
   A commit with no parent prevents division into parts.
   If a merge joins the phase start and a commit on the list, cargo-berth keeps the refusal for the whole phase.
   The branch of that commit can start earlier and lack a change from the phase start.
   Replay from that branch can miss a later reversal of the change.
   If both parents appear on the list, cargo-berth keeps the refusal for the whole phase.
   The starting tree of a part can already contain a copy of work from the other branch.
   Replay from that tree can miss the loss of that work on main.
   A merge with more than two parents also prevents division.
   Each remaining merge separates parts.
   Without a separating merge, the refusal stands.
3. cargo-berth checks the last part first.
   Each part that changes reserved files needs the same replay, position and coverage checks as the whole phase.
   Each replay uses the start of its part.
4. At each separating merge, Git merges the two parents again with its usual rename detection.
   A conflict in the reservation or a difference from the recorded merge in a reserved file stops the proof.

Only a `release` that leaves an `Outstanding` reservation open can name the first part without proof.
If the committed work has proof and only pending files keep the reservation open, `release` gives no part notice.
When Git identifies a part without proof, `release` gives one of these messages.

- cargo-berth cannot prove that the integration target has the work of commits `{start}..{last}` of reservation `{id}`.
- Git cannot repeat merge commit `{commit}` of reservation `{id}` with the same result in the reserved files, and cargo-berth cannot prove that the integration target has its work.

The check can still refuse a phase that main has.
Two parts change the same line, and main squashes the phase.
Main then changes a line that the holder took from main.
That later change prevents replay of the whole phase.
The squash contains the final text of the line that both parts changed, so the first part also fails replay.
The reservation stays open although main has the work.

Main can also cause a false refusal when the holder never edits the restored file.

1. File `f` starts at `a`. The holder commits outside the reservation.
2. Main changes `f` to `b`. The holder merges main.
3. Main restores `a`. The holder merges main again.
4. The holder edits reserved file `g` in commit H and then commits outside the reservation.
5. Main edits another line of `g` and merges H in commit K.
6. Main repeats `b`. Replay from the first main edit would restore `a`.

The first holder merge and the target have `b` in `f`.
Replay from that merge gives `a`, the value at the phase tip.
The coverage check therefore refuses to count K as a phase merge.
The restoration check does not run.
Verify that K contains the work.
Use `resolve <id> --integrated-as <commit>` with the full commit ID of K.
Run `release <id> --keep-work --why <reason>` to end the reservation. The work stays saved.

Seven limits remain.

- Main can delete a line that the holder keeps in a merge or restores in a later commit.
  If main copies the other work immediately, both checks can accept the work without that line.
  A squash counts as a copy.
  One intervening commit can give the same result if the shared main commit also changed a file of the work.
  `resolve --integrated-as` then accepts the state.
  Automatic release keeps the reservation while a merge of the holder's current branch still changes a reserved file.
  Automatic release can accept when the holder resets its branch to main.
  It can also accept when the worktree is at main and the claim branch no longer exists under its original name.
  The same applies at main if the holder started the claim with a detached `HEAD`.
  The reservation then ends, and the commit with the line stays in a saved ref ([Kept commits](#kept-commits)).
- Main can merge the holder's work and remove a line that the holder kept.
  For example, main changes a line and the holder takes that commit by fast-forward.
  The holder restores the original line and edits another line.
  Main can keep its own text by hand in the merge and accept the other edit.
  A later merge misses the lost line only if main's history includes the holder commit that kept the line.
  The restoration check runs only when counting unmatched phase merges changes `Unproven` to `Contiguous`.
  A shared main commit and a phase commit outside the first-parent line of main must change the same reserved file.
  A phase merge changes the file if its result differs from any parent.
  A restoration that main took by fast-forward alone does not qualify.
  The file must match at the phase start and the protected tip.
  Replay from a shared main commit can then detect a restoration that the merge discarded.
  This check misses a lost line if the same file has a net change.
  If main does not reach a holder merge of main, the parts can still prove the work after `Separated`.
  The parts accept the holder commit because main reaches it, even if main lost the restored line.
- A holder rename can make replay follow another file that main moved outside the reservation.
  Without an intervening main change, both checks can miss the holder's edit to that file.
  `resolve --integrated-as` then accepts the state.
  Automatic release keeps the reservation while its merge extent names the new path outside the reservation.
  If another open reservation of the holder covers that path, automatic release can also accept this state.
  The reservation then ends, and the commit with the edit stays in a saved ref.
- Main can copy a commit before the holder amends it to remove part of the work.
  If main copies the next commit immediately, both checks can accept the extra text.
  The original commit no longer appears in the holder's history.
  The history looks the same as if another author wrote that text on main.
  Do not amend a commit after main copies it.
- Main can take a commit by fast-forward and take its revert by fast-forward or a merge with `--no-ff`, directly or through another branch.
  Main then copies the commit again.
  Both checks accept the text, because main made the last decision.
  For example, main takes an edit by fast-forward and merges a holder commit that restores the original line and edits another line.
  Main then repeats the first edit in a direct commit.
  The check in limit 2 can detect this loss until another proof succeeds.
  For example, a later unrelated merge can edit the other file and supply an apparent copy.
  The extra replays keep the complete text conflict from main.
  A third text or an adjacent edit can hide every lost line in that conflict.
  A remove/change conflict also blocks release.
  For example, the holder removes a file that main added.
  Main later adds a new file at the same path.
- Main can copy work before the holder removes part of it in a later commit.
  If the copies on main follow each other, `resolve --integrated-as` and automatic release can both accept.
  One intervening commit can give the same result.
  Main keeps the text that the holder removed.
  This can also happen without shared history or when one merge on main brought only part of the work.
  A merge of the holder branch gives the same content because main and the holder changed the text in different orders.
  If the holder removed a complete file change, a saved ref keeps the commit.
- Main can change or restore lines of an earlier part after it takes that part by a merge.
  With `git merge -s ours`, main took the part by a merge that kept none of its lines.
  When the other parts pass, cargo-berth accepts the release.
  Main still reaches the earlier commits, so no commit is lost.

To remove part of the work after main copies it, follow these steps.

1. Merge main into the holder branch so that it contains the copy.
2. Remove the part in a new commit on the holder branch.
3. Merge the holder branch into main.

Automatic release can end a saved checkpoint before step 2 if main has all its work.
Then claim the files again before step 2.
After step 2, automatic release keeps the reservation while a merge of the holder's current branch still changes a reserved file.
Do not reset or delete that branch before step 3.
Do not name an earlier main commit with `resolve --integrated-as` before step 3.
A copy of the removal commit instead of the merge can leave the reservation open until main merges the holder branch.

If reconciliation during `resolve` records the requested witness, the command reports that release.
When the comparison finds missing work, the refusal asks for a target commit that carries the work.
For an outstanding reservation, the refusal offers `--retire-orphan` only
when cargo-berth verifies that the holder is absent. For a released reservation
with lost evidence, the refusal always offers `--retire-orphan`.

Explicit `resolve --integrated-as` can release an active reservation without a
checkpoint. The named commit must be reachable from the reservation's target
proof commit and the repository trunk. It must contain the clean work head and
any existing claim branch tip.

`HolderIntegration::observe_work_head` in `reservation/absent_holder.rs` creates
a `CleanHolderHead` from a verified observation. For a live holder, it reads
status at the current worktree path and reads HEAD from Git again after status.
It uses `HolderScopeChanges::for_scopes` to compare Git path bytes. A non-UTF-8
path outside every scope does not prevent recovery. A rename across a scope
boundary counts as a change. For a verified absent holder, it uses the last
recorded clean work head, which is `head` in the key of the merge extent.
`Reservation::absent_holder_branch_at_target` is the second proof for an absent
holder. It needs `left_branch.tip` of the same key on the target, and the claim
branch if it exists. `release` and `resolve --integrated-as` both use it, so one
path on two branches does not hide one of the commits.

`validate_absent_holder_integration` in `recovery.rs` repeats the observation on
each attempt, including the attempt under the ledger lock. A changed HEAD, a
scoped change, or a locked or unverifiable registration requires a checkpoint.
A Git read failure returns `RecoveryRejection::Git`.

Reconciliation can record a new clean HEAD before recovery validates it.
The test for a newer live HEAD uses a sibling claim to keep the reservation
active through reconciliation.

The journal records `integrate_absent_holder` with `HolderIntegration` evidence.
It records `holder_head_integrated` for a live holder and
`holder_absent_and_head_integrated` for a verified absent holder. Replay checks
the absent holder's work head against its recorded observation.

`edit_blocking_status` is computed, never stored. `Reservation::edit_blocking_status()` is a `const` projection of lifecycle — `Active` blocks, `Outstanding` defers to its integration evidence, `Released` is `Clear` unconditionally — and the blocking filter runs before either identity predicate, so a clear holder is dropped before foreignness is consulted. The journalled `edit_blocking_status` field is recorded for audit and is not authoritative on replay: a journalled `Released` + `Blocking` contradiction replays to an effective `Clear`.

`RetainedReservationSet::apply` (`reservation/retention.rs`) folds one record into live reservation state, and the journal replay is its only production caller. Every consumer — board, gate, drift, integration — reads the set that replay folded rather than maintaining a parallel view. `RetainedReservationSet::replay`, the fold over a whole event list, is `#[cfg(test)]`: it is the reference the replay fold is tested against, and production code cannot call it.

`IntegrationProofRef` (`git/refs/mod.rs`) selects the commit that proves integration.
For a target with an upstream, only the upstream commit proves integration (`Upstream`).
A local merge can show `not_integrated` before a push. An unreadable upstream leaves the evidence unavailable.
A branch without an upstream uses the local branch (`LocalOnly`).
`IntegrationProofRef` does not fetch.
Before a reservation ends as merged, a manual `board`, `claim` or `release` fetches the remote upstream (see [rebase-settlement.md](rebase-settlement.md#upstream-confirmation)).
`--integrated-as` recovery does not fetch.
Checkpoints, `current_trunk`, reconciliation, scoped patch checks, unchanged-scope releases, `release` and `--integrated-as` recovery use the proof commit.
Merge extents normally use this commit.
When Git cannot read the target commit, comparisons with a recorded trunk commit or the local target tip can only add protection (List 6722).
They do not count as complete observations.
Drift records both the local target and its upstream.

For a released reservation, the repository trunk can independently prove integration when the recorded target does not resolve. Reconciliation checks whether the trunk contains the protected tip. A positive ancestry check prevents the lost evidence alert. A missing upstream never makes the local target branch a source of proof.

Each open reservation keeps its recorded HEAD at `refs/cargo-berth/heads/<reservation-id>/<commit-id>`. A claim protects the checkout HEAD. The last successful merge extent observation supplies each later HEAD. An unavailable checkout keeps its last observation. The release check uses the same `recorded_claim_tip` function. The holder can have work on its claim branch and also at HEAD. The ref then keeps one of the two commits (`MergeExtent::work_tip`). Only its own branch keeps the other commit. If the other commit is at a detached HEAD, only an earlier record of that HEAD can keep it.

The ledger holds the mutation lock while it protects the new HEAD and appends the record. If Git refuses the update, the ledger stops before the append. The error names the reference and lock file and explains when to retry. After a successful append, the ledger updates replay and publishes the session mapping. It then deletes the old reference if the old commit is a direct parent of the new HEAD. The new HEAD keeps such a commit. Each other old commit keeps its reference until a proof ([Kept commits](#kept-commits)). The test reads one commit object and starts no Git process, so a hook can do it. An interruption can leave both references. Reconciliation uses the journal to select the current reference. A lock refusal during deletion leaves the new record intact. Reconciliation reports each deferred deletion transaction once in the response or on stderr. Direct release and other deletion failures report on stderr. The next reconciliation retries the deletion.

The end of a reservation does not remove the last ref of a commit without a proof ([Kept commits](#kept-commits)). `--keep-work` records the holder HEAD as the kept tip. The holder can leave the claim branch with committed work. The release then records the tip of that branch, but only if that tip or the integration target contains HEAD. In each other case, and after a Git error, HEAD stays the kept tip. The ref of the kept tip does not protect both tips. The claim branch can have work that the kept tip does not have, or Git cannot read the branch. The message then names the branch. It tells the user to keep the branch until the integration target has that work. If the release cannot read the holder HEAD, it records `KeptWork::Unknown`. Later release checks use the recorded HEAD, so reconciliation keeps or repairs that ref. For an active reservation, `resolve <id> --retire-orphan --why <why>` removes the ref at once. After `--retire-orphan` replaces the disposition, the next reconciliation removes the ref. After `--integrated-as`, the ref stays until a proof. A Bash hook can reconcile without the finished history of other worktrees. It keeps the ref of each reservation that it did not load. Only a complete load changes those refs.

Reconciliation repairs missing references for open reservations from older journals. If an old commit is missing, reconciliation continues. `SessionStart` includes the warning in its stdout response. Other callers write this warning to stderr.

```text
Reservation <id> cannot retain its recorded HEAD <tip> because the commit is missing. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve <id> --retire-orphan --why <why>`.
```

The warning can repeat on each reconciliation. The edit hook skips reconciliation when the selected reservation already covers the edit. The checkpoint has its own ref at `refs/cargo-berth/reservations/<id>`. When a new checkpoint replaces it, `heads/<id>/<commit>` keeps the old checkpoint until its proof, unless the old checkpoint is a direct parent of the new one. Both refs protect commits from branch deletion and `git gc --prune=now`. The `git/` module uses `std::process::Command` and `gix`.

A file name that is not valid, for example with a backslash, stops the read of the merge extent. The journal then keeps the last recorded HEAD. Each reconciliation still gives the new HEAD a ref at `heads/<id>/<commit>`, unless the target has the commit (`list_unrecorded_heads`). The end of the reservation keeps this ref as each other one. The new commit of a rewrite that such a name stops gets the same ref. The alert of an active reservation (`merge_extent_failure`) and the notice of `release` name the file and the ref that holds the commit.

A squash gives no proof for a commit with such a name, because the proof cannot compare the file (`CommitProof::UnholdableFile`). The commit is then `Unproved`, and only a new target or a new HEAD of the reservation gives a new attempt. The ref goes without help only if the target history, the HEAD of the open reservation or the kept tip contains the commit. If not, a person must delete it.

### Kept commits

The rule: `cargo-berth` never removes the last ref of a commit that has no proof on the target. The exceptions are `--abandon` and `--retire-orphan`, because a person discarded the work. The limits below name what the proof cannot see. The proof of a reservation covers only its files. A branch reset, an amend or a deleted branch can thus leave a commit that only a `cargo-berth` ref holds.

**End of a reservation.** Each ref below `heads/<id>/` moves to `refs/cargo-berth/kept-work/<id>/<commit>`. The recorded HEAD and the protected checkpoint also get such a ref. This includes commits from before the claim. The ledger writes the new refs before it appends the end (`RetireHeads::prepare` and `RetireHeads::prepare_operation` in `src/git/refs/recorded_heads.rs`). It deletes the old refs after the append. If Git refuses a new ref, the append does not occur, and the reservation does not end in this pass. If Git refuses only a deletion, the reservation ends and the next reconciliation deletes the ref. A ref to a commit that Git does not have stays at its place, so it does not stop the end of a reservation. The rule is the same for each end:

| End | Refs |
| --- | --- |
| `Integrated`, `RewrittenIntegration`, `UnchangedScopes`, an absent holder, an automatic retirement, and the end of a plan shrink hold | Each commit keeps a ref until its proof. |
| `release --keep-work` | `kept-work/<id>` has the kept tip. The other commits, with the protected checkpoint, stay below `heads/<id>/` until their proof. |
| `--abandon` and `resolve --retire-orphan` | No ref stays, because a person discarded the work. |

Git cannot hold the ref `a/b` and a ref `a/b/c` together. So one reservation never has both names: if `kept-work/<id>` exists, the other commits stay below `heads/<id>/`. Before `--keep-work` writes `kept-work/<id>`, an earlier transaction moves each ref below that name to `heads/<id>/`.

**Reservations that an earlier version ended.** Such a reservation can have only `reservations/<id>`, because a different reservation depends on it. That ref goes when the last dependent reservation ends. Before it deletes such a ref, this version gives each such commit a ref below `kept-work/<id>/` or `heads/<id>/` (`keep_commits_of_earlier_ends`). The usual proof then decides. Discarded work gets no ref. A hook can work without the full history. The pass then leaves out each ended reservation that it did not load, and a later append does the pass again. The file `earlier-ends-checked` shows that this pass is complete, so a ref that a person dropped does not come back. A reconciliation that records nothing also does the pass, because it can delete a ref. It writes the file only if the pass found a commit without a ref. A commit in a hook that changes no reservation thus changes no file.

**Proof.** A `board` or a `release` by hand judges the kept commits (`kept_work::review` in `src/kept_work.rs`). A `claim` judges none, so a unit does not wait for these proofs. The reconciliation of a `claim` can still end a landed reservation. The refs of its commits then stay until the next `board` or `release`. A commit has a proof if one of these conditions is true:

- The target has the commit in its history.
- The commit, and each earlier commit that the target does not have, has its own proof. A merge of such a commit changes no file of the target. As an alternative, the target or an earlier commit of its history has the same change in all files that the merge changes.
- The recorded HEAD of the open reservation, or the kept tip of `--keep-work`, has the commit in its history, and a ref holds that HEAD or tip. After a person drops `kept-work/<id>` or moves it to a different commit, the kept tip gives no proof.

The commits that the commit has and the target does not have are its range. One ref can hold them all, so the second condition judges each commit of the range (`KeptCommit::prove` in `src/kept_work.rs`). It needs no data from the journal. Commits without a reservation, or of a different reservation, thus need the same proof. If a later commit removed a part, a commit before it has no proof, and the ref stays.

The proof of one commit (`commit_proof_on`) obeys these rules:

- It needs a net change in each file that one of the commits up to it changed. If a later commit removed a file, or gave it back its first content, there is no proof. The proof covers all files, not only the reserved files.
- If no commit changed a file, a merge of the commit into the target must change nothing. This is the case for a merge that takes each file from one of its parents.
- If the merge changes nothing on the target, the proof succeeds even after a file or folder move.
- Otherwise, each path that the merge names must belong to the change. If the target moved a file or folder, the merge can name a new path. If no commit in the range changed that path, the ref stays.
- The replay (`replayed_change`) checks every original path and keeps the target lines at each line conflict. It does not follow moves. A missing part or a conflict between an edit and a deletion stops the proof before the history search. For example, the target takes both edits and moves one file. If it then edits the same or adjacent lines in the other file, the ref stays.
- If the replay finds no missing part, cargo-berth checks only the files that the merge names on the target and in its history.

If the target history has the commit itself, a later revert does not matter, because that history keeps the commit. After the proof, the refs go.

One pass judges at most `MAXIMUM_KEPT_WORK_PROOFS` (8) kept commits and gives at most 8 proofs. Each commit of a range counts as one proof. If the pass has no proof left before the end of a range, the ref stays, and the message waits. The next pass first takes the commits without a result, then those that wait longest. `kept-work.json` keeps each result and the proved commits of each reservation (`ProvedCommits`). A proved commit gets no second proof while the target history has the target commit of its proof. That history keeps the content. A rewritten target, or a different target without that commit, clears the list.

A commit without a proof gets a new attempt only if the target commit or the HEAD of the reservation moved, or if Git could not read the evidence. A commit that Git does not have has no proof. Its ref stays until the same condition gives a new attempt. A hook and a `claim` give no proof.

**Message.** The owner gets one message for each ended reservation, and only if no branch has one of its kept commits. "A branch has it" means that a local branch or the HEAD of a worktree contains the commit. A remote branch alone is not sufficient. The message names all such commits:

```text
Reservation <id> ended, but <target> has no proof of commit <commit>. cargo-berth keeps the commit. To continue the work, run `git branch <name> <commit>`. If you do not need it, run `git update-ref -d <ref>`.
```

The message gives the full name of each ref that holds the commit, below `kept-work/<id>/` or `heads/<id>/`. If a file name prevents the proof, one more sentence after the first one names the commit and the file: "cargo-berth cannot compare the work of commit <commit>, because no reservation can hold the file name <file>." A proof that Git could not finish does not stop the message.

One `git rev-list` serves all kept commits of a full pass. If a branch still has the commit, the message waits until no branch has it. If a different session owned the reservation, `kept-work.json` keeps the message for that session. The next `PostToolUse` or `SessionStart` hook of that session gives the text one time and starts no Git process. A full pass by hand gives a waiting message the present names of the refs. If all the refs of a commit are gone, that pass removes the commit from the message. A `board` or a `release` that ended the reservation also prints it. After a `claim` ended the reservation, the next `board` or `release` gives the message. `--keep-work`, `--abandon` and `--retire-orphan` give no such message.

**Cost.**

- The number of Git processes for one proof depends on where `commit_proof_on` stops.
  - 3, if a later commit removed a file or gave it back its first content.
  - 4 if the merge changes nothing on the target or names a path outside the change. The path check needs no Git process.
  - 5 or 6 if the replay finds a missing part.
  - If replay finds the full change, `prove_saved_work` checks the current target first.
    If that proof fails, it searches for a historical candidate and checks that commit if it finds one.
    Each comparison can add a parent read and up to `2 + 1 + 2N` processes for shared history.
    Each whole phase comparison can also run one `git rev-list <protected_tip> ^<phase_start>` to identify merges of phase commits.
    A phase part skips this read because the target reaches none of its commits.
    The number N of listed commits has no limit, so one proof has no fixed process limit.

  All proofs of one pass use one `git merge-tree --stdin` process, so a later proof starts one process less. If Git must read the history, each proof can start a few more. A commit in the target history needs none, because the full pass reads that history in process one time for each target commit. If that read needs Git, the usual proof runs. If the last commit of a range has a proof, one `git rev-list` reads the range. Then each other commit of the range gets a proof, until one fails or the pass has no proof left.
- All kept commits share a limit of 8 proofs per pass.
  The pass has no fixed limit on Git processes.
  A long range after a squash can need several passes.
  Other kept commits can use some of the 8 proofs and delay the range.
  A merge or fast-forward needs no proof if the target history already contains the commits.
- If Git itself fails during a proof, for example because it cannot read an object, the result is `JudgmentResult::Unavailable`. Such a commit is always due again (`KeptCommit::is_due`), also when no branch changed. If the failure stays, each `release` and each `board` that a person or an agent starts directly repeats up to 8 proofs. A `claim` and a hook give no proof. The cost ends when Git can read the commit and the target again. A missing commit does not have this cost, because it waits for a new target commit.
- After the target moved, at most one more Git process for each reservation tells if the proved commits stay valid. It runs only if the read in process does not find the old target commit. This is the case for a rewritten target, a shallow clone or a replace ref.
- The proofs run in `board` and `release` by hand, after the reconciliation and before the command prints its answer. They run outside the mutation lock, so they do not make other commands wait. The lock covers only the removal of the refs and the write of `kept-work.json`. If the pass cannot get the lock in 60 seconds, or cannot read the branches, it saves the results of its proofs. The next pass then does not repeat them. The Git hooks, `claim` and `check` give no proof.
- If no commit needs a proof and no message can be necessary, the full pass reads only the refs and `kept-work.json`. It does not read the journal again and does not take the mutation lock.
- The full pass starts exactly one more `git rev-list` if a message can be necessary, before it takes the lock. The number of Git processes does not increase with the number of old refs, because of the proof limit. The pass reads all the refs in process.
- Each append, except the quick claim of a hook, checks one time if the file `earlier-ends-checked` exists.
- The one pass over earlier ends reads the refs, checks their commits and writes the new refs in one transaction. It gives no proof. A hook can do this pass. It repeats until one append loaded each ended reservation that has a ref below `reservations/`. A reconciliation that records nothing can also repeat it. It only reads if each commit has its ref.
- A kept ref stays until its proof, or until a person drops it. Git keeps its objects for that time. An amend, or a rebase with a conflict, also gets a ref and can get a message.

**Limits.**

- A drop with `git update-ref` records no reason.
- An older `cargo-berth` program still deletes the refs below `heads/` without a proof. If it ends a reservation after `earlier-ends-checked` exists, the commit can keep only `reservations/<id>`. After an older program ran, delete `earlier-ends-checked` before the dependent reservation ends. The next append then does the pass again. A ref that a person dropped can then come back.
- If compaction removed the reservation, the repository trunk judges its commits when `kept-work.json` has no target for it. Such a commit gives no message.
- After a squash, the target has only the last content. If a commit of the branch changed the same lines again, or removed its own draft, an earlier commit has no proof. The ref then stays. The owner gets one message after no branch has the commit, also when all the final work landed. This is common for a branch with more than one commit.
- After a person drops `kept-work/<id>`, one other ref below `heads/<id>/` can stay after the target has its work. No commit is lost. A person can drop that ref.
- When the target has the kept tip, `cargo-berth` deletes `kept-work/<id>` only if the ref still holds that tip (`remove_landed_kept_work`). A ref that a person moved to a different commit stays until a person deletes it. Until then, compaction also keeps the reservation.
- Do not make `kept-work/<id>` a symbolic ref. A later reconciliation can then fail at each write until a person deletes the ref. No deletion changes the branch that the symbolic ref names. If the repository needs Git for its reads, a symbolic ref to a branch at the kept tip counts as a ref to that tip. The refs of the earlier commits then go. If the branch moves later, no `cargo-berth` ref holds the kept tip.
- An undo on the target can let the ref go in three cases: in a new file, directly beside a line that the target edited again, or around a merge of the target into the branch. The content of the part is then still in the history of the target.
- The squash of a branch with a temporary file gives no proof. The ref stays, and the owner can get one message. This is also possible for a branch that merged the target after a squash.
- A message for a session that does not come back waits. The commands in the operations guide show its ref.
- If the command cannot write its output, the message is lost. The ref stays.
- `--keep-work` fails if a ref below `kept-work/<id>/` names a commit that Git does not have.

[Kept commits](operations.md#kept-commits) in the operations guide gives the commands.

### Integration proof

Ancestry is the fast answer, not the only one. When a reservation's protected tip stops being an ancestor of trunk, the change the reservation made *inside its own scopes* — measured from `phase_start_head` — is compared against trunk history: first against the earliest historical trunk commit that could contain it, then against current trunk. An amended, rebased, or squashed commit whose scoped content survives still certifies; the same paths carrying different content do not. `IntegrationEvidenceStatus::Integrated { trunk_oid, proof, witness }` carries the trunk the evidence was evaluated against, the proof as `IntegrationProof::{ProtectedTipAncestor, ScopedPatchEquivalent, RewrittenWitnessAncestor}`, and the commit containing the work as `IntegrationWitness::{EvaluatedTrunk, Historical(..)}`. Records written before `proof` decode as `ProtectedTipAncestor`, and records without `witness` as `EvaluatedTrunk`. A released `RewrittenIntegration` revalidates by one ancestry query against its witness and never reaches scoped replay. `docs/cargo-berth/as-built/rebase-settlement.md` covers candidate discovery, the witness, settlement, and rewrite capture.

Successful ancestry checks need no extra Git process.
Otherwise, reconciliation first compares the whole phase across all scopes.
After a refusal, it can compare the parts between merges of main.
Git must reproduce each separating merge in the reserved files.
It can compare a historical candidate and then the current target in one evaluation.
Each comparison can read merge parents and check shared history, even if the first replay reports missing work.
The number of Git processes depends on the history and has no fixed limit.
`GitCommandExecution` distinguishes a process failure from a Git answer.
Exit 1 from `merge-base` means unrelated histories and gives the definitive result `Different`.
Exit 1 from `merge-tree` signals a conflict.
It gives `Different` only if the reservation covers the conflict.

The cache uses the proof subject and target.
`IntegrationProofSubjectRevision` tracks changes to the baseline, protected content and scopes.
`Widen`, `Resnapshot`, a `RewrittenIntegration` release and replacement of the release disposition advance the revision.
Ordinary revalidation keeps it.
`RetainedScopedPatchTargetVerdicts` keeps definitive verdicts for the two most recent targets.
Each entry records its witness, evaluator version and position rules.
Lookup reuses an `Integrated` verdict.
It reuses `NotIntegrated` or `TrunkRewritten` only if both the evaluator version and the position rules are current.
A saved negative verdict gives `ObjectUnknown` when Git cannot resolve the protected commit. This check starts no new comparison.
The journal records a verdict as `ScopedPatchEquivalenceChecked`.
For `ObjectUnknown` or `HistoricalEvidenceUnavailable`, it records only `ScopedPatchComparisonAttempted`.
These results can come from a temporary fault, and a stored verdict would keep that fault after a restart.
Both records survive a restart.

Reconciliation admits **one** new scoped evaluation per trunk target per pass.
Historical candidate discovery, certification, current-trunk replay and mapped rewrite acceptance share that slot.
A stopped rewrite has one separate slot for each target.
Reconciliation uses a limited history of attempts to select subjects in turn.
It gives a skipped subject priority on the next pass.
Repeated `ObjectUnknown` results cannot block other subjects.
During deferral, `DeferredScopedPatchIntegrationStatus` reports `StillValid` only for an equivalence proof against the observed trunk.
It reports `Degraded` for an equivalence proof against an earlier target or an ancestry proof that failed the reachability check.
In both cases, reconciliation records `NotIntegrated` in `EvidenceRevalidated` before it updates the schedule.
A replay of the journal then gives the correct state.

Successor edges use the same proof on a different axis. `SuccessorIncorporationEvidence` — `ProtectedTipAncestor`, `IntegratedTrunkAncestor`, `ScopedPatchEquivalent`, `NotIncorporated`, `PredecessorUnknown`, `SuccessorUnknown`, `SuccessorWorktreeMissing`, `SuccessorWorktreeUnverified`, `ComparisonFailed` — is reported per predecessor as `PredecessorSuccessorIncorporation`. The subject is the predecessor's checkpoint tip, or the witness commit for a `RewrittenIntegration` release; only a checkpoint tip enters scoped comparison, so a successor holding equivalent content without the witness commit keeps holding. `OrderingEdge::readiness` reads only the snapshot; the git work assembles every predecessor's subject into one `descendant_commits` call. Successor verdicts have their own cache, keyed by the predecessor's proof-subject revision and the successor head, with its own retention limit (512, against 2 for trunk targets) because twenty heads are twenty targets. A deferred head keeps reporting `AwaitingSuccessorIncorporation`: a deferral never reads as incorporation.

The cost standard requires identical Git arguments for one subject and twenty subjects.
Predecessor ancestry and worktree comparisons use `history::read_tips`.
Each comparison uses one parent walk for all its subjects.
Shallow history, grafts or replace refs can require one `rev-list --parents` instead.
The availability check and the repair of retention refs each use one Git call.

Before the ledger lock, `provenance::read_committed_foreign_paths` reads the candidates from `PreLockForeignPathClassification`.
It skips attribution when no candidate needs it.
It reads the path logs in parallel with one parent walk for all anchor ranges.
This walk has the same `rev-list --parents` fallback.
Each log includes commits that at least one of its anchors or the first parent of `HEAD` lacks.
`PhaseStartTargetFirstParentHistories::path_log_boundary` names each parent outside this range with `^`.
Git considers these parents when it simplifies merges.
The limited log therefore selects the same commits in the range as the complete walk.
The log reads the complete history in three cases.

- Drift lacks the parent graph.
- The graph lacks a start.
- The boundary exceeds 500 parents (`MAXIMUM_BOUNDARY_COMMITS`).

A shallow boundary acts as a root and keeps the limit.
`CommittedWriteSelection::observe` uses the same limit.
It needs its own log because Git simplifies merges according to the entire path list.

One additional walk reads checkpoint ranges for released reservations in the acting worktree whose ranges contain their protected tips.
Drift skips this walk when no reservation qualifies.
With a `UsableAncestor`, drift checks the local upstream and reads origin membership once per distinct target.
It uses the acting session's reservation or each reporting reservation for a run or an unknown identity.
Classification under the lock and the subsequent report share the batch.
Neither needs another Git call.
`IncursionAttributionAnchorState` distinguishes `UsableAncestor`, `NotAncestorOfHead` and `ObjectUnknown`.
An unreadable anchor yields no report.

### Answering an overlap

An overlap has a bounded answer set:

```rust
pub(crate) enum ConflictAuthorization {
    NoConflict,
    Enrollment { overlaps },
    Sequence { overlaps, blocker, direction, edge_id, reason, replaced },
    SequencePerHolder { overlaps, holders, reason, replaced },
    SequenceWithExistingEdges { overlaps, holders, replaced },
    Defer { .. },
    Override { .. },
    ExistingAnswersCoverEveryOverlap { overlaps },
}
```

All four user-selectable answers — before, after, defer, override — exist so that **both** parties may continue editing the overlapping path. Only the integration order differs between them. An answer never revokes edit access. Each answer covers the shared scopes it recorded and ignores `scope_revision`, so a holder whose merge extent grows elsewhere leaves the answer standing, while a newly shared path asks again. `Enrollment` is engine-written by `init`: it binds every counterpart at once, holds integration like a deferral until `sequence` orders the pair, and covers the same way. The board reports such a pair while at least one endpoint is live and drops it once both have ended.

`sequence <first> <then>` orders any two reservations through `OrderingGraph::prepare_edge`. A pending deferral between them becomes a `ResolveDefer` record, whatever either endpoint's lifecycle. Without one, both endpoints must be nonterminal (`TerminalEndpoint` otherwise), and a `Sequence` record stores the edge with explicit `scopes`: the combined scopes of every `Override` answer between the pair, or the predecessor's reserved scopes when no answer joins them. Scopes are presentation only; the gate reads an edge's endpoints and readiness.

An answer records in the one `claim` invocation that carries it. `validate_authorization` recomputes the conflicts under the ledger lock; when the holders the answer names are exactly the conflicting holders, `ConflictAuthorization::answered` builds the authorization from those conflicts' exact holder bindings and the claim appends at exit 0 with the ordinary `claimed` envelope. `--before` and `--after` repeat once per holder and mix in one claim, each flag choosing the order for the holder it names: the CLI turns them into one `SequencedBlocker { blocker, direction }` per distinct holder and refuses a holder named by both flags. An answer to one holder records `Sequence`, and an answer naming several records `SequencePerHolder`, one `SequencedHolder { blocker, direction, edge_id }` per holder, from which replay adds one acquisition edge per holder in that holder's direction and the board lists one `sequence` answer row per holder. `--defer` and `--override` exclude every other answer flag. Naming the holders' reservation ids is what keeps a decision from applying to changed facts: a conflicting holder the answer leaves unnamed, or a named reservation that does not conflict, refuses the claim as `blocked_by_overlap` with an unanswered claim's exit code and payload; its message names the holders the answer left out and prints the one claim that answers every current holder (`phase-reservations.md`, "Incomplete overlap answer"), and an answer whose holders no longer overlap at all is `invalid_input`. `--override` names one holder, so it records only while one holder conflicts. A sequence answer whose edges would carry the graph past `maximum_ordering_edges` is refused `ordering_edge_limit_reached`. The journalled authorization keeps the answer kind, the named blockers, each holder's direction and edge for a sequence, the exact shared scopes, and the caller's reason.

A run re-rules an order by claiming again with the opposite flag and `--replace`. Without `--reservation`, each permissive claim makes a new reservation, and conflicts exclude the claimant's own worktree, so without a check a `--before H` answer and a later `--after H` from the same run both stood, and the board held edges ordering the same work both ways. `replaced_orderings` runs in `validate_authorization` after the holder-set check: the claimant's reservations (`OrderingContext::requesters`) are the nonterminal ones of its coordination run and worktree (only the selected reservation for `--reservation`), and `OrderingGraph::contradicted_orderings` returns each live edge between one of them and a named holder that points opposite to the direction the answer chose, as a `ContradictedOrdering { reservation_id, edge_id, holder }`. Without `--replace` any such edge refuses the claim as `contradicts_live_ordering` (exit 1, `blocked_by` naming the earlier reservations); with it the edges are recorded in the authorization's `replaced`, and `apply_authorization` removes them before adding the claim's own edges, so one record carries both halves of the re-ruling. `--replace` that contradicts nothing is `invalid_input`, so a re-ruling that no longer applies never records, and clap requires `--before` or `--after` beside it. The CLI carries the flag as `OrderingReplacement::{Keep, Replace}` on `PermissiveOverlapAnswer::Sequence`. Without `--reservation`, the same direction again records an edge on the new reservation. With `--reservation`, an existing edge in that direction is reused: `SequenceWithExistingEdges` binds the newly approved `overlaps` to each holder's `ClaimSequenceBinding::ExistingEdge`, retaining its `SequencedHolder` identity and direction and its original reason. A mixed answer uses `NewEdge` for holders without an edge, so only those bindings count toward the edge limit. Replay validates each existing binding against the live edge and extends its approved scopes without adding another edge. The board lists the new scopes as a `sequence` answer bound to that edge. A named claim reuses an existing answer when its edges cover the requested paths. If the session changes reservations, the journal records the new selection. `sequence` continues to refuse duplicate endpoints. The earlier reservation is kept and only its edge retires: releasing it would touch retention, compaction and session mappings, and would cancel its edges to other holders. A retired edge id stays reserved so it is never reused, the edge limit counts the claim's new edges less the ones it retires, and the board marks the earlier answer's consequence `replaced` with the reservation whose answer retired it.

Who chooses the answer is routing, not validation. The optional `approver` key names the worktree whose session chooses overlap answers; like `trunk` and `gate_mode`, the main worktree's file supplies it whenever that file exists. A blocked claim or edit check carries `OverlapApprover { worktree, caller_is_approver }` in its payload, and the refusal text says either that this session chooses, or to send the overlap to the session in the approver worktree and record the order it chooses with the claim command. With no approver configured, the calling session chooses. The engine never checks who records an answer.

### The edge graph

`edge/` stores ordering edges and derives readiness rather than storing it:

```rust
pub(crate) enum EdgeReadiness {
    Holding { hold: EdgeHold },
    Cancelled,
    Fulfilled,
}
```

`holds_successor()` is one structural match over that enum, so there is exactly one place that decides whether an edge blocks. `EdgeHold` carries `UnintegratedPredecessorEvidence` — the concrete git fact that keeps the hold alive. Six of its variants name a failed check: `PredecessorUnknown` for the predecessor, `SuccessorUnknown` for a successor `HEAD` that Git cannot read, `SuccessorWorktreeMissing` for a successor without a worktree, `SuccessorWorktreeUnverified` for a listed worktree at the recorded folder that Berth cannot verify, `ComparisonFailed` for a comparison that Git did not complete, and `TargetUnknown` for a branch that orders the edge. The wire states `object_unknown` for all six. Only the text for `PredecessorUnknown` tells the reader to run `cargo-berth release <predecessor>` (List 6282). Readiness asked about a reservation that the snapshot does not carry produces `MissingReadinessFact`, which fails closed with exit 4 rather than assuming the edge is clear.

Admission, replay and repair check for cycles only among live reservations. They omit released reservations and reservations that compaction removed. An `Outstanding` reservation with an `Empty` merge extent still counts. A later failed observation can change its extent to `Unavailable`. A new claim counts from the start of its transaction. An older cargo-berth binary refuses a journal if an order closes a cycle through a released reservation. The way back after a recorded order through a released reservation is a forward fix, not the old binary.

Only the transaction's `ReplayedLedgerState` constructs a `CycleFreeOrderingOperation` (`edge/declaration.rs`). It checks each operation's complete set of edges against the cached graph before the write. A reconciliation batch extends one graph in publication order. The append does not repeat the check. A claim, widen or sequence that closes a live cycle returns `ordering_cycle` (exit 2) and names the cycle in order (`OrderingCycle`, `edge/cycle.rs`). `introduces_ordering` matches every `JournalOperation` variant without a wildcard.

`init --repair-ordering-cycle` (`ledger/ordering_repair.rs`) finds the first edge in append order that closes a live cycle under the mutation lock. It verifies replay without that edge and appends one `RetireCyclicOrderingEdge` record. It keeps all reservations and all other edges. A second independent live cycle prevents the write. A journal without a live cycle needs no repair record. The repair deletes the replay checkpoint and publishes the projection. The board shows the retired edge's answer as `Cancelled`.

An edge between reservations judged at the same branch uses that branch's integration evidence. An edge across branches waits for the predecessor's protected tip or any commit that previously proved its integration at its target to reach the repository trunk. Retaining earlier proof commits matters when the target advances or rewrites after one of those commits has landed on trunk. The edge can fulfill sooner when the `HEAD` of the successor's worktree incorporates the predecessor directly. A proposed branch update adds one condition: when the proposed tip contains a recorded tip of the successor, that tip must also contain the predecessor (`ProposedLanding`, List 6282). A recorded tip at the start of the claim does not count, because it holds no work. The tip contains the predecessor if it contains the protected tip, a commit that proved the integration, or the witness of a rewritten landing such as a squash (`PredecessorLanding`). Otherwise the edge holds, because the predecessor is not on the trunk and the update does not bring it. If the tip contains the successor and Git cannot find out if it contains the predecessor, the edge holds with `PredecessorUnknown`. If both answers are unknown, the edge holds with `ComparisonFailed`. An unknown recorded tip of the successor alone does not hold the edge, because Git can remove a replaced tip. One exception stays: a successor `HEAD` that has only equal content (`ScopedPatchEquivalent`) fulfills the edge without this condition. One rare hold is a known limit. It occurs when all these conditions are true. The target of the predecessor is not the target of the successor and not the proposed branch. The proposed branch has the work of the predecessor only as new commits that no recorded proof names. A squash, a rebase or a cherry-pick makes such commits. The recorded tip of the successor lands without the commit of the predecessor, and the successor `HEAD` contains that commit. The edge then holds, although the branch has the work. Before List 6282, it was fulfilled. A new release of the successor does not end the hold for that recorded tip. After the merge of the predecessor's target, the release usually keeps the tip, because an open claim on that target can own the merged commits. If a release replaces the tip, the reservation keeps the replaced tip, and the order still applies to it. An update that brings the `HEAD` of the successor's worktree is admitted, because this `HEAD` contains the predecessor. If the `HEAD` does not contain it, first land the predecessor on its target. Then merge that target and the target of the successor into the worktree. Without the second merge, `integrate` refuses the `HEAD` as a non-fast-forward update. The `HEAD` then also brings the newer commits of the predecessor's target. The refusal and the board line name these steps and this effect (`EdgeOrderingTarget::new_commits_step`). If the snapshot has no evidence for the predecessor at the proposed tip, `MissingReadinessFact` stops the command with exit 4. Once the predecessor reaches trunk, the successor still waits until its head incorporates that work. `RepositorySnapshot` compares recorded branch identities, with a missing target falling back to trunk and an unreadable target keeping its name (`EdgeJudgingTarget::Unreadable`); equal branch tips do not make two branches the same target. Holds present the branch they wait on through `EdgeOrderingTarget::{RepositoryTrunk, SharedTarget, CrossTarget { predecessor, trunk }, Unreadable, Unavailable}`: `RepositoryTrunk` for a same-target edge at the trunk or a cross-target predecessor judged at the trunk, which prescribes `cargo-berth integrate <predecessor>`; `SharedTarget` for a same-target edge at another branch, named in the hold; `CrossTarget` for a cross-target predecessor judged at another branch, which prescribes landing that branch on the trunk and, if the trunk gets that branch only as new commits, landing the `HEAD` of the successor that contains it; `Unreadable` for the branch that Git cannot read, which can be the target of either reservation or the trunk; and `Unavailable` only after deserialization, because the wire does not carry the target. Reconciliation derives cross-target evidence from each completed reservation snapshot, extending the trunk's existing reachability batch for commits introduced during the pass. A proposed trunk update re-derives that evidence, including retained target proof commits; a proposed non-trunk target update carries the actual trunk evidence and substitutes only that target's reservation evidence. `integrate` moves the reservation's judging branch, including the repository trunk when its recorded target is missing.

### Liveness and reconciliation

`worktree/` classifies whether a reservation's holder still exists. `reconcile.rs` runs the reconciliation pass that turns a dead holder into an alert. Reconciliation can retire an active orphan with a proven empty extent and no unmerged work after any required cover and upstream confirmation.
An orphan with a checkpoint needs a release or a recovery command. Reconciliation releases a live reservation itself in three cases. The merged run and settlement cases need a fetch by the same command when the target has a remote upstream ([rebase-settlement.md](rebase-settlement.md#upstream-confirmation)). The stale case needs it when the holder committed in its scopes. A merged run ends as described under **Merging ends the run.** A stale reservation has no owner activity for `STALE_AFTER`. If its holder worktree is live, it is released as `UnchangedScopes` (`reservation/unchanged.rs`) when each of these conditions is true. The holder worktree has no committed, staged, unstaged or untracked path in the scopes against the target. The claim branch has no unmerged path in the scopes. The target has the work of the protected commit, if there is one (`target_has_released_work`). `HolderScopeChanges` reads `git diff <target>...<head>` and the shared status once per holder, target and head; a failed read keeps the reservation. Direct board reads, terminal refreshes and claim capacity recovery run this scan.
Without a cover, the target must add no change to the trunk in the reserved or accepted files. Settlement releases an `Outstanding` reservation whose `reservation::judge_integration` judgment is `Integrated` against the actual tip of its judging branch (and, at a present non-trunk target, a cover observed at that target's tip), as `Integrated` or `RewrittenIntegration(witness)` in that pass. The judgment is `Integrated` only when the reservation's own merge extent is `Empty`; a `Protected` extent keeps it outstanding whatever the committed evidence says. A holder's observation is the paths `git merge-tree` of the target tip and the holder head changes against that tip, plus its tracked dirty and untracked paths, so a target change made after the holder's branch point never enters it; a head the target already contains observes no committed path. If the holder left the claim branch of a reservation, the unmerged paths of that reservation on the branch also count (`observe_left_work`). `MergeExtentKey::left_branch` names the tip of the branch and these paths, and `head` stays the commit of the holder. A holder that returns to the branch has a key without `left_branch`, so Git is read again. `ActingHeadContainment` compares each of the two commits with the acting checkout. Each reservation's extent is its share of one observation per holder worktree and target: the observed paths its own scopes contain, plus every observed path no sibling in the group contains. [parallel-phases.md](parallel-phases.md) covers the share split and the judgment. The committed hook and evidence against a proposed trunk never settle.

During an open merge, the merge extent excludes staged files that match the single merge parent if the target contains that parent (List 6585).
If Git confirms that the target lacks that parent, the merge extent excludes only staged files that match the current target.
Conflicts and manual edits stay protected.

**A locked worktree keeps its identity.** `WorktreeRegistry::classify` validates a locked checkout at its recorded folder. If no registration has the recorded folder, it also searches the locked registrations for a moved holder. If the registration at the recorded folder has a different valid worktree identity, `classify` searches the same registry read for the recorded identity. A registration without a valid identity can be the holder itself, so it starts no search. Exactly one valid checkout with the identity is the moved holder. Without a search, or if no checkout or more than one checkout has the identity, the result for the recorded folder stays: `Unknown` for a different checkout, `Unavailable` for a locked one and `OrphanCandidate` for a prunable registration. This search starts no Git process and reads no file. A valid locked checkout gets liveness `Unavailable` and keeps its HEAD. A moved checkout also gets its new recorded root. Two rules use this HEAD whether the checkout moved or stayed in its original folder.

1. `check` and `claim` read the current work of the locked checkout. They refuse a path that it changed, even if the change came after the last observation.
2. For another reservation's first checkpoint, `release` checks for commits that the locked checkout shares and the target lacks. It refuses the checkpoint if such a commit changed a path the locked holder claims. This rule excludes a linear checkpoint history that the locked checkout received only through merges.

If Git reports the registration at the recorded folder as prunable, its liveness stays `OrphanCandidate`. The lock of a checkout with a different valid identity does not count, so the result for the recorded folder stays `Unknown` (List 6282).

**A linked worktree keeps its protection when Git cannot read its HEAD.** If `append_worktree_head` cannot read a linked HEAD or its branch, `worktrees` finds out if that worktree is the command's own worktree. If it is, the command reports the read error, which names the HEAD or the branch. If not, `worktrees` requests the list from Git. `WorktreeRegistry::parse` treats a zero HEAD without a branch or detached marker as `WorktreeHead::Unavailable`. The holder keeps its last protection. When the holder retains unmerged work, the `MergeExtentUnavailable` notice names the holder. A live holder with no readable HEAD can require a second read. The usual overlap rule still applies to files that the reservation protects. Its own `release` refuses. For another worktree's first checkpoint beside a live holder, `ForeignCheckpointComparison::intersection` calls `prove_no_reserved_path_changed`. The proof must show that no unlanded commit changed a path the holder reserved. An unreadable main HEAD stops the command.

If two registrations have the same folder, the list from Git does not show which HEAD belongs to the checkout. `read_heads_of_shared_roots` then reads the HEAD from the checkout itself (List 6409). If this read fails, each of the two gets `WorktreeHead::Unavailable`. The liveness does not change. A checkout without an identity or a readable HEAD cannot prove that the holder is absent. `CheckoutHead::read` takes the commit from the branch that `HEAD` names, so the commit and the branch agree when `HEAD` changes during the read. For a detached `HEAD`, it reads `HEAD` again for the commit. If `HEAD` changes between these two reads, the commit can be of a branch while the state is `Detached`. The check of the claim branch is not skipped then.

**A holder that the pass could not read.** `check`, `claim` and the edit hook skip the [second read](hook-cost.md#the-second-read-of-a-holder) if they cannot read the target commit of the holder. They read only the requested files that no other rule judges. If another rule judges all requested files, they skip the second read. The second read has three possible results.

- If the read finds no work in the requested files, the change passes without an alert.
- `holder_unread` with exit code 6. The change is not permitted. Try again. If the text says that the worktree is not readable and the error stays, repair that worktree.
  If the text says that the target is not readable and the error stays, check the target branch and the branch configuration in Git.
- The change passes with the alert `holder_unread`. The files that the unreadable worktree changed but did not reserve have no protection. Send the alert to your showrunner.

### Alerts and recovery

`Alert` carries six variants. `TargetMissing` names an unreleased reservation whose non-trunk target ref is gone and the `retarget` command that repairs it. `TargetUncovered` lists the reservations that wait for a current cover on a present non-trunk target.
The board groups waiting reservations by target and cause. A failed comparison with the trunk puts the affected IDs in a separate entry for the same target.
The release transaction checks the cover at the commit that proves integration. A change to the target can change the cause.
The JSON alert omits the cause.
`MergeExtentUnavailable` keeps a reservation's last observed protection while a branch observation fails. Its text names the ref of a HEAD that no record names. For an active orphan it names the commands that end the reservation. `HolderUnread` names a worktree that `check` or `claim` could not read, its open reservations and the error; only that answer has it, not the board. `OrphanedOutstanding` is a protected reservation with no validated worktree holder. `LostIntegrationEvidence` is a released reservation that no longer has affirmative integration evidence; it carries the reservation id, protected tip, evidence status, and a recovery split into `NameCarryingTrunkCommit { trunk_oid, action, retirement }` and `ResolveTrunkFirst { action }`, so neither case emits an `--integrated-as <target-oid>` instruction naming an integration target tip that does not carry the work, and `resolve` refuses such a commit. `retirement` names `resolve <id> --retire-orphan --why <reason>` for work that landed where git cannot match it. Its rendered notice points at `cargo-berth board --reservation <id> --json`, which reads that one reservation, not the whole board. Its `trunk_oid` is the observed tip of the branch the reservation is judged at. It is derived on every reconciliation from replayed state and that already-materialized tip, so the *first* drift envelope detecting a rewrite reports it, and the derivation is pure — it adds no git subprocess and no per-reservation cost. Alerts travel on every envelope. The board's `BoardAlert` adds the board-only views `StaleReservation` and `UnrecordedBypasses`. An orphan alert carries everything needed to act: `protected_tip`, `BoardBranchRefStatus`, `ObjectAvailability`, `BoardRetentionRefStatus`, `RecoverabilityVerdict`, `OrphanRecoveryConsequence`, and an `OrphanResolutionAction` built from the already-observed tip of the orphan's judged branch: `Recover` offers `resolve <id> --recovered` plus `--integrated-as <commit>` only when reconciliation proved an integration target commit carries the work, otherwise `--recovered`, `--retire-orphan`, and `--abandon` with the resolved integration target named as not containing the tip, or states that the integration target must resolve first, and `RetireOrAbandon` offers `--retire-orphan` and `--abandon` when the commit is unavailable. An outstanding orphan does not settle on its own because with no checkout to observe, its merge extent is `unavailable` and its integration judges as `object_unknown`, so it stays outstanding until one of these actions or a `release` runs. `release <id>` ends the orphan reservation if its worktree is gone and `kept` lists no paths. The target must also contain the saved commit and the later recorded work. Each session can run it from each worktree. See [Release after the worktree is removed](diagnostics.md#release-after-the-worktree-is-removed-list-6218). `recovery.rs` implements `resolve` and `renew` against those verdicts.

### Coordination identity and recovery commands

`validate_coordination_identity` serves the Git gate and the ordinary verbs.
It can refuse a stale session mapping, a stale marker, or a session and worktree mismatch.
`validate_worktree_occupancy` can refuse an acquisition when another run holds the worktree.

Use the checkout in the message when the refusal gives a work-start command.

```sh
~/.claude/scripts/lib/py ~/.claude/scripts/direct/phase_reservation.py claim --session-dir <unit run directory> --phase <work id> --repo <folder>
```

Replace the work placeholders with the unit run directory and work ID.
Cargo-berth fills in the folder if it knows the path.

- A stale session mapping can remain after the mapped work ends. Clear it from the same session before retrying. Clear mappings only for finished or abandoned work.
- A stale worktree marker requires `cargo-berth board --json` before the work-start command. The board reconciles reservations and removes the inactive marker.
- An occupied worktree requires the incumbent to finish and release its reservation before the caller starts work there. If the incumbent still works there, use a separate checkout.
- A mismatch names the checkout of the reservation that the session selects.
  If the command names a reservation in another checkout, the refusal also names that reservation and checkout.
  A Git hook refusal names the checkout where Git ran.
  In these two cases, the message names the session's work folder and the step's work folder.
  Run the step from the session that has that work.
  For unit work, dispatch the step to the worker of that phase.
  Other mismatch refusals can give a command to continue the mapped work in its holding checkout.

The occupancy refusal applies to acquisition. On post-commit drift, the same command can also record an incursion.

The edit hook and post-Bash hook use the same refusal text as the engine.
The wire payload omits clear actions for session and worktree mismatches.

The `reference-transaction` hook exports `CARGO_BERTH_REFERENCE_TRANSACTION_ISSUING_DIRECTORY=$PWD` before it changes directory to the policy worktree, and the binary reads it as the issuing directory. There is no fallback to the process's own working directory. A hook that does not export it is refused with `GateError::HookReportedNoIssuingDirectory` before any worktree is resolved; the refusal exits 5 and names both repairs — rerun `cargo-berth init`, or set `CARGO_BERTH_BYPASS=1` to proceed now. A managed hook that old also predates the template fingerprint, so the refused run has already replaced it and a plain retry passes too.

A resolve reports what it accomplished rather than that it ran: `recorded_now` when the invocation appended the disposition, `already_recorded_by_same_coordination_actor` (also exit 0) when the retained actor's worktree and run ids equal the caller's, and `already_recorded_by_different_coordination_actor` (exit 5, `invalid_input`) naming the resolving worktree, run, event id, and time in typed fields. `JournalActor::has_coordination_identity` is the single comparison: responsibility means equality of the ids the journal recorded, never sameness of process. `IncursionIncidentStatus::Resolved` retains its resolving actor, reconstructed on replay from the record's own actor, so earlier records replay unchanged and no journal lookup exists.

### Drift

`drift/` checks whether a worktree changed a file outside its scope. `DriftComparisonChoice` selects
a cheap fingerprint comparison or a full comparison from the phase start. The cheap comparison uses
two Git calls. The full comparison reads committed history in one batch for all reporting
reservations.

Full drift reads foreign protection before it applies containment. For committed files, it also
checks active claims that the merge extent does not yet include. It reads the history of those files
before it takes the lock. Reconciliation can record a new merge extent for a holder from the first read.
Drift can also read history for committed files in that extent.
The path history starts at the lane's phase start. Write selection can exclude commits from earlier side branches.
The new extent gives the holder no additional standing at the first read.
A known holder held the file at the first read, including by declaration.
Drift reads a simplified log for those files alone.
It reads a separate `--full-history` log for files with holders that reconciliation first records.
One reservation can be known for one file and new for another.
A file with both kinds of holder enters both logs.
Drift uses the log that fits the holder for classification, claims at the write and the incursion report.
Under the lock, one reservation represents each foreign worktree for all its files.
If a new reservation represents a known worktree, drift uses the `--full-history` log for that reservation, also for a file with a known holder.

In the target checkout, drift checks a cover (`ClaimSource::Cover`) through `covered_path_contribution` first.
For a new holder outside this cover check, one tip must prove both the commits and the file version.
Drift checks the live claim branch tip and the protected tip separately.
The first-parent line of that tip must contain every remaining file commit outside the integration target that the lane received.
The merge at `HEAD` keeps its separate check for a file that matches the first parent and the live holder.
The unique merge base of `HEAD` and that same tip must also be on the tip's first-parent line.
Drift then compares the file at `HEAD` with the file at that base.
The object ID and mode must match. Two absent entries match.
An unknown tip, a missing or ambiguous base, or a failed read gives no proof for that tip.
Only holders from the first read can use earlier chains from the reflog.
Drift uses the same rule to classify the write and list the commits of an incursion.
For an ordinary new holder, finished work from a sibling or another unit does not prove receipt.
If no holder held the file at the first read, claim times cannot prevent a collision either.
Earlier lane work or work that the holder committed before its claim can cause a collision.
A fast-forward, rebase, cherry-pick or squash of unrecorded work can also cause a collision.
The next full drift finds the holder at its first read. It then uses the claim time and can give no stop.
If the earlier history read in `select_unit_writes` fails, drift ends with an error.
If the log for new holders fails or times out, drift keeps their blockers and continues.
The failure does not remove a stop for a known holder.
One incident can hold evidence from both logs.
If the log for new holders fails, that incident can show unavailable history for a known holder too.
A failure of the simplified log ends drift with an error.
If shared attribution fails, drift ends with an error only when a committed candidate has a known holder.
Otherwise, drift keeps the blockers and continues.
Reconciliation keeps the new extent after this error.
The next check then finds that holder at its first read, and the collision of the first check can be absent.

Under the lock, drift checks current protection with containment. The first read keeps
every reservation that contributes to the foreign worktree's protection. A different reservation can
represent the same worktree under the lock without causing a collision. Drift checks the evidence
for each blocker. A new reservation, a new declaration or an extent change after reconciliation
can leave drift without history for the file. A new blocker then causes a collision.
With history, a new blocker causes no collision if the integration target already contains all changes.
If a write enters a holder's scope, drift reports an
incursion for a holder from the first read. For a new blocker, drift reports a collision even if
another worktree already held the file.

A second reservation of the same worktree can first block the file under the lock.
If a change after reconciliation leaves drift without history for that reservation, drift can report a false incursion for received work.

Full drift has seven known limits after a merge.

- Drift can lack proof from a new holder's first-parent line.
  The holder can rewrite its branch, merge the target or lane, or merge its own topic branch with the change.
  The holder can leave the claim branch or detach `HEAD` without a protected tip that proves receipt.
  A shallow repository, multiple merge bases or an octopus merge at `HEAD` can also cause a false stop.
- Git can combine the holder's change with a change from the target or another unit.
  The combined file differs from the holder's version, so drift can stop even when the lane wrote nothing.
  A merge of two new holders of one file can give the same result.
- In the target checkout, a new cover can account for all listed commits without a file comparison.
  Drift can miss work before the phase start or a rejection of the cover's change followed by another commit.
  A fast-forward can also pass this check.
- If the file matches the holder's version, drift can miss earlier lane work that the lane replaced, reverted or shared with the holder.
- A merge can reject the holder's change and keep an earlier version from the holder.
  If another commit follows before the first drift, lane write selection can exclude the file before the comparison.
  A lane or target checkout can also miss the rejection if the first read already found the holder for that file.
- When reconciliation first records received work, drift can report no new problem.
  The next full drift can name the same file as committed and unreserved.
  Only the next check can use the recorded extent to check containment.
- A new reservation can represent a worktree that has a known holder of the file.
  If that worktree merged a side commit on the file and kept its own version, the `--full-history` log lists that commit.
  Drift can then report a false incursion. The journal keeps the incursion until an answer.

A new file in the call can also correct the result for a known file.
The new file can make drift read the first-parent chain of the reservation that represents the worktree.
That chain can prove that the lane only received the known file.
Without the new file, drift can report a false incursion for the known file.

Drift reports no change when nothing moved. It can widen a reservation to include a free path. A new
blocker can prevent widening and cause a collision. Drift checks current holders for working tree
edits.
`DriftPathAttributionOutcome` names six results, including `first_touch_claimed` and
`post_write_incursion`. `PostWriteFreePathProtection` describes a write to an unclaimed path.
`DriftEffect` records the result.

Drift selects only `Active` reservations. An `Outstanding` reservation is past the point where widening its scope is meaningful.

**A git lock stops drift.** Drift is the only place that checks `index.lock`. It reads the worktree's own git dir, a linked worktree's included, before reconciliation, journal work or fingerprint reads. With the lock present it answers `DriftOutcome::NotChecked { not_checked: DriftNotCheckedReason::GitOperationInProgress }`, status `git_operation_in_progress`, and writes no journal event, fingerprint or told record. The `PostToolUse` hook returns a quiet answer with `stop: false` and omits `foreign_held_files`. An explicit `drift` reports the lock. Berth never deletes or ages the lock.

**Pending Git operations defer drift.** `git::WorktreeOperation::observe` reads one shared marker set: `rebase-merge` and `rebase-apply` name `Rebase`, `MERGE_HEAD` names `Merge`, `CHERRY_PICK_HEAD` names `CherryPick`, and `REVERT_HEAD` names `Revert`; no marker means `Idle`. `comparable_worktree`, inside `prepare_drift_execution`, returns the unchanged empty report for every pending operation before fingerprint observation, upstream lookup, committed-history attribution, or first-touch acquisition. Enrollment reads the same type. Rewrite reconciliation defers only for `Rebase`. After an abort, a clean tree reports nothing; after a completed merge, committed-origin classification applies. A cherry-pick or revert with `--no-commit` that completes leaves no pending marker, so its dirty paths read as this worktree's edits.

**Acquisition needs a path that carries work.** Drift classifies incursions and collisions for all observed changes.
`ObservedDriftChanges::carries_work` excludes restored files from widening.
During ledger preparation, drift checks for overlap before it checks free files for new protection.
`src/verb/claim/post_write_protection.rs` defines `PostWriteProtection` and `FreePathDecision`.
If Git listed a file only as untracked, `PostWriteProtection` checks that file on disk.
Before a first claim, the Bash hook checks paths that the second Git status omits.
Beside an active claim, it checks only rewrites outside local reservations that the second status omits.
It removes files that became clean from the changes, the fingerprint and the Bash baseline.
It keeps vanished untracked files for the overlap check.
After the ledger acquires the lock, drift checks the decisions again.
Only `NotFound` and `NotADirectory` indicate a vanished file. A broken symbolic link counts as present.
Git can list a file as both tracked and untracked after `git rm --cached`. The tracked change takes precedence.
In a full comparison, a phase commit also takes precedence. Drift compares these paths with the repository’s case policy.
If drift cannot read that policy, it keeps possible case aliases.

Three limits apply to file selection and preparation.

- On a case-sensitive disk with `core.ignoreCase=true`, two untracked names can differ only in case.
  If one vanishes, the first claim can omit the remaining file.
- A run with two active reservations can get an ambiguous ownership request for a free file that already vanished.
  The Bash baseline keeps the file entry, so an identical rewrite causes no second request.
- After eight failed attempts, the ledger runs the full preparation under the lock.
  A changed file decision, journal or session index can cause an attempt to fail.

**A drift-added file without work leaves the reservation.** Each drift check removes a file from an active reservation when all of these are true:

- A drift check or the edit hook added the file. `Reservation::drift_added` holds these files. So a file that the edit hook added and that nobody changed leaves at the next full comparison. A file of a `Claim` is never in it, also when a first touch made the claim.
- The check runs in the worktree of the holder, and its run can widen the reservation.
- `HEAD` is on the branch that the claim recorded. The files of another branch do not show the work of the reservation. So the file stays with a detached `HEAD` and with a claim that recorded no branch.
- The file is the same as at the start of the work: no change in the folder, nothing staged, and no commit between the start and that branch touches it. A file that one commit changed and a later commit changed back stays. An amend at the start commit or a rebase can move the phase start past commits of the reservation, and a version before List 6206 moved it at a reset also. So the check also compares with the commit of the claim, which never moves.
- No order, delay or override answer names the file, on either side. `ReservationFacts::without_answered_files` reads the answers of each unreleased reservation and the `answer` records. The file stays in every reservation of both worktrees, also when a drift check added it after the answer. When the answering reservation is released, its answer no longer applies.
- The unit did not declare the file. A `claim --reservation` or a `check --path` that names a drift-added file writes an explicit `Widen` record, and replay removes the file from `drift_added`. The claim answers `widened`, although the reservation held the file before. A `check --path` without `--reservation` can name a file that another reservation of the same run and worktree holds. The record then goes to that reservation, the answer stays `already_held`, and the session keeps its selection. A `sequence` record does the same for its files.

One scope always stays, because the scopes of a claim are never in `drift_added`.

A cheap comparison examines only the files that changed since the last comparison. A full comparison examines each drift-added file. `drift/unchanged_files.rs` finds the files before the ledger lock and checks the reservation again under the lock. One check covers each active reservation of the worktree. One `Narrow` record names all the files of one reservation. The effect is `DriftEffect::Narrowed`. The `PostToolUse` hook does not state it, because the session has nothing to do.

The next edit adds a removed file again. The `PostToolUse` hook adds it when the file changes between clean and dirty. With two or more active reservations of the run in the worktree, that hook gets `Ambiguous` and adds nothing. A claim that names the reservation then adds the file.

The file stays when a read gives no answer: Git fails, the history is not readable, or a status cannot show a change of the file. A status shows no change of an ignored file or of a file with `assume-unchanged` or `skip-worktree`. A repository in which only Git can read the status, for example one with a submodule, keeps all its files. This rule does not apply when only a changed file with a filter driver needs Git (`GitReadRequirement::FilterDriver`). The removal then uses the status from Git. If the metadata or the attributes of one of the files to remove are not readable, all the files stay (`files_that_status_can_show`, List 6409). An absent file needs no attributes. Without its attributes, a changed file can look unchanged.

The removal changes only the reservation. The protection against another worktree comes from the merge extent, which holds no unchanged file.

**Committed incursion classification uses commit origin.** The pre-lock pass reads history for every committed path with a present foreign holder, including a path that is also dirty. Within each reservation's phase range, commits already reachable from its integration target or that target's locally available upstream are excluded from authorship. A committed-only path whose commits are all excluded raises no incursion. A dirty path still represents a present write, even when its committed history came entirely from the target. Upstream lookup never fetches; an unconfigured upstream or missing upstream objects falls back to the local target alone. This origin basis filters authorship only. Release, settlement and integration read the target's proof commit (`IntegrationProofRef`, described under Lifecycle and git evidence).

**Received commits are not writes.** `drift/writes.rs` builds `CommittedWriteSelection` from `drift/selection.rs`. It excludes commits that a recorded integration target, its local tip or its upstream already carries. If all integration tips precede all phase starts, the phase graph proves this without another Git process. Write selection and incursion classification share `phase_commit_origin`. It uses the first-parent history from reconciliation. The values of `PhaseCommitOrigin` are `UnitWritten`, `ReceivedFromMergeBranch` and `Unclassified`. A phase receives the other side of an earlier merge, even from a branch outside the recorded targets.

By default, work that enters with the merge at `HEAD` counts as a unit write. Git can omit a commit when the merge drops its change. Git considers all files in one log together. A second file can thus keep that commit in the log. An omitted commit causes no new incursion. Earlier incidents stay open. A commit that the unit already had still counts if the log includes it, even within finished work.

The merge itself can cause an incursion. Drift checks for a dropped change only at a merge at
`HEAD`. If drift does not run at that merge, a later run misses the dropped change.
A single `git merge -X ours` or `git merge -s ours` command starts no post-commit hook.
No automatic full drift then sees that merge at `HEAD`. If the unit rejects a holder's change,
drift names the merge. If the file matches the phase start again, drift sees no committed change
to that file. If the unit renamed the held file, Git can merge the holder's change into the new
name. Drift does not detect when the merge drops that change at the new name.

A two-parent merge at `HEAD` can keep the first parent's version of a held file. Drift excludes
that merge for a holder only when the file also matches the live head on the claim branch.
Drift compares the object ID and mode at all three commits. Three absent entries also agree.
The live first-parent chain must be known. For an outstanding holder, the protected tip must be
the phase start, the live head or a commit on that chain. The protected tip alone never proves
that the merge kept the file. A failed read or a different version keeps the stop. Drift checks
other holders and earlier writes separately.

Drift checks each holder separately. It follows first parents from the worktree head only when that
head equals the current tip of the claim branch. A different or unreadable head, a missing or
unreadable branch, or a detached claim leaves this chain unavailable. A holder that leaves its
branch at a different commit thus keeps the stop. For example, a holder can create a branch after
the claim and commit there. For an outstanding reservation, drift also checks the chain from the
protected tip. Both walks stop at the phase start and exclude it. A commit on either holder chain
can count as received work, including a commit after a checkpoint. Except at a merge with more than
two parents, drift accepts either of two proofs. The receiving phase's known first-parent line
excludes the commit, or the merge at `HEAD` introduced it. The first proof still applies after
another commit or merge in the target checkout. If drift cannot prove the phase line, only the merge
at `HEAD` can prove receipt. A second run in the same worktree counts as the holder because the
worktree identifies the holder. A cover uses its own integration check. Without proof from either
chain, the incursion stays.

Drift checks the claim branch's reflog in process only for a commit outside the receiving phase's
proven first-parent chain. It skips this check if the current holder chain contains the commit. The
holder must still use the claim branch. Its head must match the branch tip even when drift cannot
prove the current chain. An amend or rebase can identify a former tip. Its first-parent chain must
reach the original claim head, even if a hook moved the phase start. Drift counts only commits after
that head. A missing or unreadable reflog supplies no proof.

The reflog can attribute another unit's commit to the holder. A fast-forward or reset can put that
commit on the claim branch before an amend or rebase removes it. A branch rename can also transfer
another branch's reflog to the claim branch.

Drift uses the observed graph and reads missing intervals before the lock. For a committed file with a holder, drift reads holder history in the process even without a merge at `HEAD`. A third unit's commit can still enter a holder that received it through a merge. If the holder fast-forwards, rebases or resets its claim branch onto that commit, its first-parent chain includes the commit. A later merge then causes no incursion against that holder. If the receiving unit fast-forwards instead, both units can have the commit on their first-parent chains. The incursion then stays.

**Finished work** includes the commits after the phase start through the protected tip of an outstanding reservation. When the merge receives that tip, `record_received_finished_work` excludes the complete range of received work for all holders. It uses the observed graph. A partial range without the tip has no such exemption. A reopened reservation has no finished-work exemption. A unit can merge third-party work that enters an active holder's file before the unit checkpoints. The incursion belongs to that unit. A later unit that receives the checkpoint incurs no incident for that work.

The trunk gate still checks the order of the finished work. In `gate/decision.rs`, `entering_reservations` finds the protected tip in the branch. The gate refuses an early landing in `enforce` mode and warns in `observe` mode. A second release or a rebase can replace the protected tip. The gate also checks `Reservation::replaced_protected_tips` for open reservations. A second release that keeps the protected tip (`LaterCheckpoint::Stays`) adds no replaced tip. A replaced tip counts only when the ordering target lacks the predecessor. It never proves a landing. The reservation's `integrate` command ignores it. A tip equal to the phase start carries no work. Both the refusal and the warning name the replaced tip. A landing of a replaced tip consumes a forced permit. The current tip then needs a new permit. Release removes the replaced tips.

For a two-parent merge, `writes::written_paths` excludes files that match Git's automatic merge. A
manual edit can count even without a conflict. Drift checks merges that list files different from
both parents. At `HEAD`, drift also checks a two-parent merge when the combined diff omits a queried
file or the entire merge. Both write selection and incursion attribution use
`writes::include_head_resolution`. They share the saved `git merge-tree` answer. If a manual change
concerns an omitted file, one `git diff-tree` compares the merge with its second parent. A file that
matches the second parent adds no merge write. If `git diff-tree` fails, drift counts each remaining
omitted path as a merge write. It uses the log or reads the merge time and subject in process.
Without those details, drift keeps the stop without naming the merge. If the automatic merge fails,
drift keeps listed paths and checks omitted paths against the second parent. Unknown ancestry keeps
the observed paths. Staged, unstaged and untracked paths stay unit writes.

An octopus merge has more than two parents. It keeps the stop for a holder's commit even when the
merge drops no change. A finished commit of an outstanding holder is the exception: it gives no
stop, also when the merge drops its change. Drift checks only the merge at `HEAD` for dropped changes. A third branch can
drop the holder's change in a merge. If the unit then merges that branch cleanly, drift gives the
unit no stop. A later merge can lose the holder's change without a conflict.

**An incursion names only its entering commits.** `name_incursion_commits` uses the history from
before the lock. It lists a commit only if it entered at least one named holder during that holder's
claim. It omits commits that the target already carried. Working-tree edits alone have no commit.
Each `IncursionCommit` gives the subject, paths and origin. For `phase_authored`, the phase's
first-parent chain must include the commit. This can include a manual edit at the merge tip. Drift
must also prove that every chain of every named holder excludes the commit. An unreadable chain or a
cover prevents that proof. Without proof, a commit outside the integration target has origin
`not_on_target`. In a target checkout, drift reports `phase_authored` with the same proof and
`unknown` otherwise. If drift cannot determine target membership, it reports `unknown`. The text for
`phase_authored` states only “on this phase's own line, not on the first-parent line of a named
holder”.

**Drift checks claim times only for files with a holder at the first read.**
For committed changes alone, drift uses the file history to check every blocker, including one that claimed the file between reads.
Drift excludes finished work and commits that the integration target already contains from the claim time check.
For a holder from the first read, drift also excludes each commit that the lane received from that holder.
A cover in the target checkout can prove integration before this check.
For an ordinary new holder with incomplete proof, drift checks claim time without excluding any commits by receipt.
A commit from one holder can still enter another holder's scope.
Drift drops a blocker only if its claim follows the latest applicable commit. Without a commit time, drift keeps the blocker.
`RecordedAt::follows` compares whole seconds, so a claim in the same second as the commit counts.
Drift uses the original claim time even when the holder added the path later. For staged,
unstaged or untracked changes, drift checks the current blockers without a time filter.

**An incursion answer covers each path and the commits that entered it.** Each `BlockedIncursionPath` pairs the path, its actual holders, and `IncursionCoverageEvidence`. `KnownEnteringCommits` carries a non-empty commit set: an observation of a subset remains covered even when new holders appear; a new entering commit reopens the path. `WorkingTreeWrites` covers repeated working-tree observations and the single commit recording that write; a further entering commit reopens the path, and `HistoryUnavailable` covers repeated observations whose history remains unavailable. These are distinct states, with no optional or empty commit list standing for either. Earlier paired records lacking evidence and the older independent holder/path arrays decode as `LegacyHolderCoverage`, retaining their holder-subset coverage rule.

Coverage belongs to the exact entering run and worktree, across its sibling reservations. Outstanding covered paths report under the retained incident; resolved covered paths stay answered. New paths or entering commits create an incident naming only the uncovered paths. Thus `resolve --every-incursion` remains resolved on the next hook check when no new commit enters a path. Subjects are classified in reservation-id order and `with_pending_incursions` projects each new incident before the next sibling. `another_run_stands_accused` separately suppresses duplicate charges against a `FirstTouch` or `Cover` reservation when another run reported in the same pass already has an outstanding incident for the overlap.

**The occupancy refusal withholds acquisition and nothing else.** Post-commit drift asks the occupancy question from inside the ledger transaction, at the acquisition step, in `DriftRunValidation::authorize_scope_acquisition`. Both halves of that placement matter. Asking it earlier aborts the invocation before `observation::observe` runs, so a second presented run's commits would leave no incursion record against any foreign holder anywhere in the repository. Asking it only outside the lock lets a run that raced the incumbent's claim pass the question and then acquire under it. Observation and classification therefore run for a refused run exactly as they do for an unrefused one, and the answer withholds only the widening and the post-write first touch.

**First claim after a commit.** `execution::execute_inner` can claim files before the drift transaction when all three conditions hold.

- The reporting set is empty.
- The call requires a post-write first touch.
- Reconciliation found no unread holder.

`claim::acquire_first_touch` calls `validate_worktree_occupancy` inside its own transaction.
Post-commit selection includes active reservations across all runs in the worktree.
An empty reporting set therefore lets drift report `DriftScopeAcquisition::Permitted`.
`an_empty_post_commit_reporting_set_means_this_worktree_has_no_incumbent` tests this rule.

**A refusal outranks the two conditions whose remedies it would refuse.** In `OutputEnvelope::drift`, `ScopeAcquisitionRefused` is selected above `DriftAttributionRequired` and `ObjectUnknown` — but below every drift effect, so an incursion, a collision, or a widen still wins. The reason is the remedy each of the lower two names: `drift --reservation <id>` for an ambiguous attribution and `drift --full` for an unreadable phase start, both of which this same rule would refuse. Neither combination arises through the claim path, because the occupancy rule prevents two presented runs from both holding `Active` reservations in one worktree, so the ranking is pinned in `drift/report.rs` against reports assembled directly rather than through a ledger fixture.

**The refusal travels on the report rather than replacing it.** `DriftScopeAcquisition` is `Permitted` or `RefusedToSecondRun { rejection }`, and it is a field of `DriftReport`. A refusal that displaced the report would turn an incursion the caller must act on into a rejection that reads as "nothing happened"; one envelope states both. `DriftWideningAuthorization` is the projection of that answer onto the single thing it withholds from classification. Expressing the refusal by rewriting `ResolvedDriftSubjects::widening` instead reached further than intended: `drift/classification.rs` reads that same field as its blocker filter, so the rewrite also changed which holder a subject could be told it entered.

**A refused run's write into the incumbent's own scopes is reported, never journalled.** The cross-worktree case needs nothing extra — `subjects.reporting` names every active reservation in the worktree, the incumbent is among them, and its entry into a holder elsewhere is reported and journalled as any other incursion is. The same-worktree case is not reachable that way: the incumbent is the only subject and a reservation never enters its own scopes, while the refused run holds no reservation and so can never be a subject at all, because `JournalOperation::Incursion` carries a mandatory subject `reservation_id`. `classification::attribute_refused_run_entry` answers it on the report. It gathers the observed paths that carry work, runs them through `conflicts_for_first_touch` under the *refused* run's own identity, and on any holder replaces `DriftReport::path_attribution` with `DriftPathAttributionOutcome::IncursionDetected { paths, conflicts, protection: PostWriteFreePathProtection::NotAcquired }`. Reported and not journalled is what any writer holding no reservation already gets, which `post_write_drift_detects_but_cannot_prevent_a_foreign_incursion` pins. Without this the refused run's most direct offence — writing straight into the paths the incumbent reserved — was the one thing the engine said nothing about.

**One committed-history read answers both parties' questions.** `git::phase_committed_path_diffs` writes a single `diff-tree --stdin` input holding one pair line per readable phase start and a lone line for the observation target. Git prefixes each record with the first object of the line that produced it, so the pair records key to their anchors and the lone record keys to the target itself, and one invocation answers both what every reporting reservation's phase range carries and what this invocation's own commit introduced. `--cc` and `--root` are what keep that second record readable when the commit is a merge or the repository's first. An anchor already standing at the target is dropped from the pair lines rather than compared with itself, and the caller supplies that empty range from the target's own record — the subtlest step in the read.

**An unclaimed path is attributed once, at the commit that introduced it.** A phase range keeps every commit until the phase advances, so a path an earlier commit introduced sits inside every later full comparison. Its own post-commit check already asked who it belonged to: a widen covered it, and an ambiguous or withheld answer left it unclaimed. Asking again at every later commit raised the same ambiguity for a path nobody touched this time, which is how a lockfile committed once appeared as ambiguous drift at every checkpoint after it. `classification::classify_locked` therefore skips an unclaimed path that reached the observation only through the range (`ObservedDriftChanges::committed_only`) and not through `HEAD`'s own commit (`ObservedDriftChanges::head_commit_introduced`). Foreign standing is unaffected: an incursion or collision on a committed path is still judged against the holders in force when it was committed. `post_commit_drift_does_not_name_a_path_an_earlier_commit_touched` pins it.

**What a refused run is told about its own commit stops at that commit.** `ObservedDriftChanges::acting_run_attributable_paths` is the observed working-tree paths plus `HEAD`'s own commit, and nothing from any phase range. A range runs from its subject's phase start, so the incumbent's earlier commits sit inside it the moment a second run commits onto the same branch. A commit range is not an authorship record: attributing one to whoever ran next reports the incumbent's own writes back to the newcomer as an incursion the newcomer committed, and that accusation carries a blocking exit code, which makes it a wrong decision rather than a wrong sentence.

**A refusal is presented as a refusal, not as a widening and not as an aborted check.** Two renderings read `DriftScopeAcquisition`. In the envelope's `presentation`, a refused acquisition is a `RenderedOutputBlock` of its own, summarised "cargo-berth refused this run's scope acquisition in a worktree another run occupies." and published ahead of any widening block rather than appended to one --- front ends render `presentation` and never parse `message`, so a refusal filed under a widening line such as "cargo-berth added docs/plan.md to reservation <id>" would tell the reader a footprint grew on the invocation that refused to grow it. On the post-commit hook, a refusal carrying no drift effect lands in `OutputStatus::InvalidInput`, the status that also carries a request which never ran, so `post_commit_rendering` asks the payload which of the two it holds. A refused run completed its check: the stderr says so, leaves the commit in place, and offers no by-hand `cargo-berth drift --full`, an invocation this same rule would refuse the same way. A refusal that does carry a drift effect renders under that effect's status exactly as before, the rejection already being the tail of `message`.

**An outstanding-incursion notice says how large its backlog is.** Each `OutstandingIncursion` carries `outstanding_count`, the number of incidents standing for that straying reservation's run in its worktree, and a `resolution.every_flag` naming `resolve <id> --every-incursion`, which answers all of them in one appended disposition. `resolve <id> --incursion <incident-id>` accepts any reservation of the incident's run in its worktree, since drift reports the incident under each of them. A notice naming one incident reads as though answering it ends the matter; resolving is per-incident, so a backlog accumulated before dedup landed would otherwise stay invisible and permanent. With a single outstanding incident the wording is what it was.

**A rewritten branch re-anchors its phases.** `<phase_start_head>..HEAD` means "what this phase changed" only while HEAD's history still contains `phase_start_head`, and a rebase, amend, or reset makes that false. The committed `reference-transaction` gate detects a rewrite when the previous tip is not an ancestor of the proposed one, captures git's rewrite map and the commits the rewrite created, and emits `Resnapshot { Active }` in that invocation for each `Active` reservation claimed on that branch. Where map pairs touch the old phase, the mapped interval must pass scoped replay before the anchor moves. Where none do, `git::rewritten_phase_anchor` finds the replacement by position: the phase's commits survive a rebase as patch-equivalents contiguous at the tip, so the anchor is the commit beneath the last of them. Counting them is not enough and neither is patch identity alone — a rebase drops a commit whose patch already reached the new base, and the upstream commit carrying that patch is itself an equivalent, so both read a dropped commit exactly like a replayed one. A reset to a commit of the phase, also the undo of a merge, replays nothing. The new tip is then on the first-parent line of the old tip above `phase_start_head`, so the phase keeps its start and the kept commits stay its work. A reset to a commit that only the second parent of a merge reaches is not on that line. The older rule then applies and the start can move. No file becomes free, because the removal of a file also compares with the claim commit. `Outstanding` reservations re-anchor later, in ordinary reconciliation, from the `branch_rewrite` pending marker the hook writes. Drift stands aside entirely while `rebase-merge` or `rebase-apply` exists, because git runs `post-commit` for every replayed commit and nothing re-anchors until the branch reference moves at the end.

### The integration target gate

`gate/` enforces on git's `reference-transaction` hook, so any prepared update to the repository trunk or a live recorded target is evaluated regardless of which porcelain command produced it. The hook reads replay-derived `gate-targets` only to decide whether to start the binary; the binary replays the journal before deciding. `GateMode` is `Observe` or `Enforce`; `Observe` records and warns, `Enforce` refuses. A hook move of the repository trunk to a commit that the trunk's upstream proof ref already contains is `HookMoveIntegration::AlreadyIntegratedUpstream`: the gate decides `Observed` with its holds, needs no permit and consumes none. A move the upstream does not contain, a trunk with no upstream or a missing upstream ref, and every non-trunk move keep the ordinary decision. On the hook path an observed update gets one line naming the target ref and how many entering reservations are held, and points at `cargo-berth board`. The gate adds one line for each held reservation that a replaced tip brings (`output::replaced_tip_text`). A refused update gets one explanation per held reservation (`output::trunk_gate_refusal_text`) that counts scopes where `integrate` lists paths, followed once by the reconciliation alerts. `GateDecision` has five variants and every one carries the generation it was decided against. `evaluate_reference_transaction` handles the hook path and `evaluate_integration` the verb path, sharing the readiness derivation.

`gate/install.rs` manages exactly two hooks:

```rust
const MANAGED_HOOKS: &[ManagedHook] = &[REFERENCE_TRANSACTION_HOOK, POST_COMMIT_HOOK];
```

`ManagedHookInstallation` and `ManagedHookActivationOutcome` report what installation did. Each hook body carries a marker comment identifying it as managed, so a subsequent run can recognize its own file and refuse to overwrite a hand-written one. Installed hooks get `EXECUTABLE_PERMISSIONS` (`0o755`). The post-commit hook runs `CARGO_BERTH_POST_COMMIT=1 <executable> drift --full` and always exits 0; if the executable is missing or non-executable it prints a message telling the user to run `cargo-berth drift --full` by hand and states that the commit remains in place.

The rendered `reference-transaction` hook classifies phase/ref pairs in shell and spawns the binary only for actionable ones: `preparing`, `aborted`, and unknown phases exit before the binary; `prepared` invokes when the transaction names the configured trunk ref or a full ref listed in `gate-targets`; `committed` invokes for any local `refs/heads/*`, because it captures a local rewrite's map, reanchors phase starts, and consumes forced-integration permits. In the committed phase, the binary checks ancestry and reads `gate-targets` before the journal; an ordinary fast-forward to an unlisted branch stops there. The same shell filter gates the bypass recording. The filter is shell builtins only: one `read` loop buffers stdin and classifies each record with `case` patterns, routing straight to the binary on any byte outside tab and printable ASCII, so a skipped `committed` run starts no process. A skipped `prepared` run still checks that the trunk ref exists: it reads the loose trunk ref file under the common git directory, and starts `git show-ref` only when that file holds no object name, as for a packed or reftable trunk. The byte scan runs under `LC_ALL=C`, restored before anything starts, because bash 3.2 (macOS `/bin/sh`) matches bracket ranges by collation otherwise. A shell drops NUL as it reads; git writes ref names as C strings, so its input holds none. Records buffer in batches of 128, because appending each to one growing string is quadratic in transaction size. The *unchanged bytes* are piped into the binary with `printf '%s'`, a missing final newline included. Anything unclassifiable invokes the binary: skipping is not a failure mode this table produces.

Trunk-rename refresh keys on the deletion alone, since `git branch -m` emits only the delete. Candidate branches are those sharing the deleted trunk's tip, and a candidate is admitted only when its newest reflog subject matches `Branch: renamed {deleted} to {candidate}` exactly; `LocalBranchRenameProof` short-circuits to `MultipleMatches` at the second proof, and zero or several proofs leave the hook untouched. The rewrite runs in the hidden `__refresh-managed-hook-after-trunk-deletion` subcommand, spawned detached because it cannot run inside the hook that triggered it, and `PendingManagedHookReplacement` keeps the swap atomic so a failed write leaves the previous hook rather than an empty permissive one.

The engine compares the version in the common Git directory with the package version, `FOLD_FORMAT_VERSION`, and fingerprints of both managed scripts.
A match skips preparation. On a mismatch, the engine locks the shared ledger directory and checks the version again.
The directory lock survives journal replacement. Required replay takes the journal lock for checkpoint publication. A replay of a large journal from byte 0 also takes this lock.
The engine refreshes `reference-transaction` and `post-commit` before the gate timer starts.
It checks both executable scripts and the private context before it publishes the version atomically.
Plain `init` records the same version after verification.

The reference hook also exports `CARGO_BERTH_REFERENCE_TRANSACTION_TEMPLATE`.
If the fingerprint differs or is absent, the engine checks the installed reference hook independently.
It replaces an outdated managed script only when the policy worktree matches.
The running hook finishes from its open file. The next transaction uses the replacement.

`GitHookExecutionPolicy` normally enables hooks. Private reference writes in `git/refs/mod.rs` suppress hooks. Hook discovery in `init` and target updates in `integrate` retain the default policy. Git subprocesses append `core.hooksPath=/dev/null` to the Git configuration environment, so command traces keep the same arguments. Checkpoint repairs and deletions share one `update-ref --stdin` transaction per pass. Recorded HEAD edits use gix first when the repository supports it. If the edit fails, Git retries the complete batch. Both paths use zero wait for reference and packed reference locks. On termination signals the handler asks gix to remove its registered lock files before the default signal action.

Forced permits are one-use: `ForcedIntegrationPermit` grants and `ConsumeForcedIntegrationPermit` spends. The committed audit decides each reservation alone (`permit_operations` in `gate/audit.rs`). An uncovered hold of one reservation thus does not stop the record of a permit of another. This also applies if the gate did not run before the update, but the audit runs after it. An update with `CARGO_BERTH_BYPASS=1` has no audit. `Bypass` records a gate bypass. `CARGO_BERTH_BYPASS=1` is evaluated before any ledger read, so an unreadable ledger can still be bypassed — and both managed hooks honor it in their first lines.

### The board

`board/rows.rs` builds a `BoardModel` with eighteen top-level fields, and `board/tui.rs` renders it with ratatui, crossterm, and `tui_pane` across six panes.

The terminal polls events against a monotonic one-second refresh deadline, including under sustained key or resize input. `ReconciledBoardSource` retains the invocation directory and ledger handle. Each movement check reads journal metadata and the small projection stamp without replay, locking, or publication, at a cost independent of journal length; an unreadable projection counts as moved. A changed position reruns reconciliation and `BoardModel::build`, then replaces pane documents and their position together. An unchanged position skips reconciliation. A refresh failure keeps the last good rows and position, displays the failure in the status line, and retries. Pane selection and scroll positions survive successful refreshes, clamped to the new content.

The Overview contains only the Reservations table (ID, Session, Stage, Blocking, Race paths; one row per non-terminal reservation), built from the same `BoardReservationSnapshot` rows as the Reservations pane. Session labels are display-only and never serialized ([parallel-phases.md](parallel-phases.md)). Terminal documents omit the five top-level diagnostics (`journal_position`, `recovered_bypasses_this_invocation`, `integration_order`, `targets`, `git_cost`) and every section's nested `journal_position`. These fields remain unchanged in `board --json`; all other model fields retain their pane assignment.

`board/answers.rs` replays every `RecordedOverlapAnswer` — an answer to an overlap with another reservation — and `board_overlap_answers` splits them by the answering reservation (the requester, or the deferred side of a sequenced deferral) before it builds each answer: a live reservation's answers fill `live_overlap_answers`, and only they compute a consequence; a released reservation's answers are only counted in `released_overlap_answer_count`. Each non-resolved reservation row sits in exactly one of `ready_now`, `waiting`, and `unconstrained_reservations`: a `waiting` entry pairs one hold (`ordering_edge`, or `unresolved_overlap` for a live endpoint of a listed overlap) with the held reservation's row, and a reservation with several holds has an entry for each. `unresolved_overlaps` drops a pair once both endpoints are released, and its `DeferralConsequence` names which integrations the pair still holds. A widen that records no new answer (`NoConflict` or `ExistingAnswersCoverEveryOverlap`) is scope growth and yields no entry, so a long-lived lane's automatic widens cannot fill the section. Three output modes exist: the terminal view, plain text, and `--json` carrying the full model. The model includes a `git_cost` block with six dimensions — trunk resolution calls, worktree list calls, reservation evidence revalidations, protected predecessor ancestry queries, worktree ahead/behind computations, and orphan recovery evidence queries — so the cost of rendering the board is visible in `board --json`. A terminal that cannot be driven exits 7 rather than reusing a data error code.

`board --reservation <id> --json` is a placement-independent lifecycle read for one reservation, whichever board section lists its row. The selector requires `--json` and is rejected at the command line otherwise, so it never reaches the TUI path. `ReservationLifecycleSnapshot` is projected from `Reservation::evidence_state` rather than re-matched: `Active`, `Outstanding { protected_tip }`, `ReleasedAfterCheckpoint { protected_tip, disposition }`, `ReleasedWithoutCheckpoint { disposition }`. An unknown id rejects as `ReservationLifecycleQueryRejection::UnknownReservation`, never as an absent value. Both this read and the board rows publish `Reservation::effective_merge_extent`, an `EffectiveMergeExtent` that serializes an active or outstanding reservation's `MergeExtent` unchanged as `Live` and wraps a released one's as `Released { at_release }`, because reconciliation stops observing a released reservation and `edit_blocking_status` is `Clear` for it.

The selected report also includes `ordering_edges` and `overlap_answers`, derived
from the same coordination projection as the full board. Edges include both
waiting and settled constraints naming either endpoint; answers include every
live entry naming the reservation as requester or holder. Empty matches are
empty arrays. Entries retain the full board's shapes: waiting edges have
`hold = "ordering_edge"`, settled edges carry `settlement`, and each sequence
answer links to its edge by `edge_id`. Multiple scope answers bound to a reused
edge remain separate entries. Presentation lists `Ordering edges` and
`Overlap answers` after the lifecycle and extent details.

### The generated output contract

`output_contract.rs` generates the wire contract in-crate rather than from a build script, and `crates/cargo-berth/generated/output-contract.json` is the checked artifact. One test rewrites it on request; the ordinary run regenerates it in memory and byte-compares. Four declaration macros pair each variant with its pinned wire name in one list and generate both a test-visible inventory and an exhaustive match, so a status, verb, journal operation, or trunk observation cannot be added without appearing in the contract. The contract gives `exit_code` as an integer and does not list the exit codes. The [README](../../../crates/cargo-berth/README.md#process-exit-codes) lists them.

The artifact holds four top-level keys — `$schema`, `contract`, `version`, `schemas` — and pins the shape of each wire value, not the combinations they may appear in. No table enumerates which verb, status, exit code, and payload kind may occur together, so nothing rejects a success envelope carrying a rejection sub-status. Every `schemars` definition name is pinned to its wire name, so no Rust rename can move the generated bytes — a property a test proves by declaring a genuinely distinct type carrying the same wire name.

`ReplayFailurePayload { reason, subject, effect }` types every replay hard stop: `reason` is generated exhaustively from the replay error enums, `subject` is a three-arm identity union, and `effect` is `HardStop`. Without it the roughly twenty replay invariant failures collapse into one untyped `ledger_unreadable` envelope. `docs/cargo-berth/as-built/json-contract.md` is the document independent consumers read.

### Semantic types at the boundaries

Types name their semantic role rather than their representation, and no domain-state `Option<T>` survives at a boundary that carried one: a state that could be "not known yet" is a named variant instead.

`WorktreeComparability::Comparable(WorktreeId)` identifies the checkout for comparison.
`WorktreeComparability::DeferredPendingOperation` defers comparison while Git changes the checkout.

`EnvironmentCoordinationRunSelection::{NotSupplied, UnusableFallbackToMarker, Identified}` is internal to `EditAuthorization::resolve_from_sources` and converted before its single authorization read, preserving the one-read guarantee. `OverlapSelection` converts all six clap optionals in one place, called once with `?`, so no downstream helper receives a raw optional and the "choose only one overlap answer" arm stays reachable. `GitCommandOutputAvailability::{Available(Output), Unavailable(io::Error)}` carries the error and its exact diagnostic through the conversion. `FilesystemReferenceResolution::{Resolved, RequiresGitResolution { rejection_if_git_reports_missing }}` has the producer pick the fallback error, so the reader matches two arms and never inspects a payload — and no wire status, payload member, or diagnostic names the fallback.

Reconciliation creates the first identity for an enrolled checkout before the post-commit worker starts.
This first creation takes the ledger lock one extra time.
The wait limit is 60 seconds, the same as for a claim.
Later identity reads need no ledger lock.
The worker only reads the identity.
If the identity is missing or unreadable, the worker reports a read error.

`HarnessSessionId` is a type rather than a validated string: 1 to 256 **characters** — not bytes, so a 256-character multibyte id is valid — with no control characters. It travels as itself to every consumer, and none re-validates it.

### Environment variables

| Variable | Effect |
| --- | --- |
| `CARGO_BERTH_RUN` | Supplies the coordination run id, consulted after the session mapping. |
| `CARGO_BERTH_BYPASS=1` | Skips gate evaluation; read before any ledger access, and honored by both git hooks and by the pre-edit wrapper before it reaches the engine. |
| `CARGO_BERTH_POST_COMMIT=1` | Marks a `drift` run as hook-invoked, selecting warning rendering and binding its harness session to `CARGO_BERTH_SESSION_ID` alone. |
| `CARGO_BERTH_SESSION_ID` | Supplies the harness session id of any command other than `cargo-berth hook`, which takes its session from the payload alone and never reads this. A set but unusable value selects no session. It is the only session variable the managed git hooks read: the `reference-transaction` gate, its refresh worker, and post-commit `drift`. |
| `CLAUDE_CODE_SESSION_ID` | Set by Claude Code to the id its hook payloads carry as `session_id`. Supplies the harness session id of any command other than `cargo-berth hook` and the managed git hooks only when `CARGO_BERTH_SESSION_ID` is unset, so a claim a Claude Code session runs directly maps under the key its edit hooks read. The managed git hooks never read it, because git hands its hooks the environment of whichever process ran git. |
| `CARGO_BERTH_REFERENCE_TRANSACTION_ISSUING_DIRECTORY` | Exported by the managed `reference-transaction` hook before it changes directory; the gate reads the issuing checkout from it and has no fallback. |
| `CARGO_BERTH_REFERENCE_TRANSACTION_TEMPLATE` | Exported by the managed `reference-transaction` hook: the fingerprint of the template it was rendered from. Any value but the binary's own makes the gate replace an outdated managed hook. |
| `CARGO_BERTH_NO_REMOTE_READ=1` | No command reads a remote. The local copy of the upstream decides, and a merge that needs a read is reported as not confirmed. The edit hook and the Codex shell hook set it for the commands that they start. |
| `GIT_CEILING_DIRECTORIES` | Bounds worktree discovery as it bounds git's: the walk up from the invocation directory never moves into a listed directory, relative and empty entries are ignored, absolute entries before the first empty entry are canonicalized (kept as given when canonicalization fails), and absolute entries after it are used as given, without resolving symlinks. `docs/cargo-berth/as-built/test-git-and-discovery.md` covers discovery. |
| `CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH` | Test-only path for the timeout of each queued wait. The sibling file with the `.acquisitions` extension records each lock attempt. |

## Invariants

- The journal is truth; `reservations.json` is a cache. Any code that reads the projection must tolerate rebuilding it, and no code may treat a projection value as authoritative over a replay.
- Every mutation goes through `Ledger::transact` or `transact_with_committed_action`. A new verb does not get its own append path. The two maintenance paths, compaction and `init --repair-ordering-cycle`, hold the same mutation lock.
- A path that journals ordering edges takes a `CycleFreeOrderingOperation`; a new `JournalOperation` variant needs an explicit arm in `introduces_ordering`.
- Decision and record happen in one lock hold against one generation. Reading a clear answer and appending in a separate step is unsound and is not permitted anywhere.
- The mutation lock is the only anti-interleaving mechanism for writes. No record size makes an unlocked append safe.
- Caller input in a record never exceeds `MAXIMUM_JOURNAL_RECORD_BYTES`, and a complete record never exceeds `MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES`, counting the newline. Derived evidence never counts against the caller limit.
- Records are never edited. Nothing is changed in place; a correction is a new record — `ReplaceReleaseDisposition` corrects a disposition, it does not rewrite one. It applies only to a released disposition whose git evidence is lost (`recovery::release_evidence_is_lost`), and its replacement is a verified `RewrittenIntegration` or a user-confirmed `RetiredOrphan`; replay rejects any other replacement.
- Journal compaction is the only removal. It drops superseded observations and finished, unreferenced history past the 24-hour window, keeps retained records byte for byte and in order, and publishes only after replay from disk equals the expected retained reservations, coordination events, repositories, terminal clocks, and generation.
- Every journal record carries `CURRENT_SCHEMA_VERSION`; any other version makes the journal unreadable.
- Overlap is decided on path components, never string prefixes, and always through the `PathCase` derived from `core.ignoreCase`.
- Scope validation stays lexical. No path check may require the file to exist.
- Scope sets stay a minimal antichain.
- All four overlap answers, and an `Enrollment` authorization, leave both parties able to edit the shared path. Any conflict query on the first-touch path must apply authorization filtering, or recorded answers are silently ignored.
- Live reservation state is derived only by the journal replay's record-by-record fold through `RetainedReservationSet::apply`; `RetainedReservationSet::replay` is test-only.
- Coordination readers receive only `coordination_events()`. A reader that needs an operation `is_coordination_record` excludes moves that operation into the predicate, whose match has no wildcard arm, so a new operation is placed on one side at compile time.
- A transaction replays the journal once. An append advances the held replay over the appended bytes; only a journal found shorter than the replay's end offset is replayed again.
- Berth ignores `replay-checkpoint.json` if a header check or decoding fails. Deleting an older checkpoint lets replay replace old activity times for past releases. This is the only change to the result. `FOLD_FORMAT_VERSION` changes with any change to the serialized form of `JournalReplay` or a type it holds. Version 16 adds the `kept` field to `RetainedMergeEvidence::Protected`.
- `lifecycle.rs` and `evidence.rs` carry no `Option`. A new state is a new variant.
- The four lifecycle types stay orthogonal. Fusing them into one stage enum is not an available simplification.
- Integration evidence is derived from git, never a stored boolean: ancestry against the retention ref, scoped patch equivalence when ancestry fails, or witness ancestry for a rewritten integration. `trunk_oid` is always the evaluated tip of the reservation's judging branch, and the integration commit always comes from `witness.resolve(trunk_oid)`.
- A widen resets an outstanding reservation's integration evidence to `NotIntegrated`, so a proof never extends to scope it did not check.
- Only definitive scoped-patch verdicts are cached, keyed by the trunk or successor target together with the proof-subject revision. An `ObjectUnknown` comparison is transient and is never made durable, and a historical proof that could not be evaluated is journalled as an attempt, never as a negative verdict.
- A deferred comparison never reads as incorporation, and a degraded verdict is journalled before the schedule update so the correct answer is the one that replays.
- Git cost per pass does not scale with paths, commits, reservations, or successor heads. The standard is exact argv equality at one subject and at twenty, measured on an unfiltered trace.
- `edit_blocking_status` is computed from lifecycle and evidence, never stored. `Released` is terminal and reports `Clear` unconditionally, so no gate may key repair eligibility on it.
- An `Outstanding` holder never blocks another run in the same worktree, and the blocking filter runs before either identity predicate, so a `Released` holder never reaches a foreignness question.
- A worktree admits one coordination run at a time, and the refusal holds only between two runs that both presented an identity: same worktree, another run, `Active`, and `Presented` on the holder, with the acting side carried as a `PresentedCoordinationRun`. Both terms are enforced by construction, so a new call site cannot apply the rule to one side only; the session-mapping-before-environment resolution order is what keeps a mapped session out of the question entirely.
- `identifies_requester` and `conflicts_for_claim` compare the worktree alone, and `has_other_active_reservation` compares the run alone across every worktree. A run term on the first strands recorded overlap answers in the checkout that recorded them; a worktree term on the second changes the question from whether the run still owns live work anywhere to what one checkout may edit.
- Identity is resolved exactly once per invocation, through `resolve_identity`, and every journal record except a derived observation carries the bounded `identity_inputs` observed at that resolution.
- Every published recovery `argv` is directly executable. A command that cannot be represented as text is omitted from the action set rather than degraded, and the set is never empty.
- The gate reads the issuing checkout from the variable the managed hook exports, never from the process's working directory. A hook that does not export it is refused, not assumed away.
- Responsibility for a resolution is equality of the ids the journal recorded, never sameness of process.
- The projection versions independently of the journal. A cache that is unreadable but identifiably this repository's rebuilds; one whose identity or fingerprint does not match is fatal.
- Private reference writes suppress hooks. Git subprocesses receive the hook configuration through the environment, never through argv. In-process edits start no Git command.
- The `reference-transaction` dispatch table fails toward invoking the binary. Anything it cannot classify is treated as actionable.
- The ledger protects each new recorded HEAD before the append. If Git refuses that ref, the append does not occur. This is the usual case of an old lock file: a new commit of a live worktree becomes the recorded HEAD. Until a person removes the lock, each command that must record this HEAD then stops with an error, also in the other worktrees. `protect_unrecorded_commits` writes the ref of a commit that no record names. Ordinary reconciliation, the prepared gate and the committed audit call it before they plan the ends. If Git refuses such a ref, only that reservation stays open. The commands of the other reservations continue, and so does a trunk update. `release` of that reservation and a `resolve` that ends it stop with an error (`LedgerError::CommitRefRefused`). `resolve <id> --rehome` and the answer to an incursion continue. If the refused ref is the only cause that keeps it open (`withheld_ends`), its orders and overlaps do not refuse this update or its `integrate` command. If the target does not have its work, it keeps its holds. The pass keeps all rewrite markers until Git accepts the refs. It saves finished comparisons so the next pass can compare another reservation for the same target. If the last matching pair cannot identify the refused split tip, the next pass repeats that comparison. The command names the reservation, the lock file and the step that removes the lock. A rejected `integrate` includes this notice when the reservation does not enter the target update. A Git hook writes this to stderr. Only deletion can wait for the next reconciliation.
- `cargo-berth` never removes the last ref of a commit that has no proof on the target. Only `--abandon`, `--retire-orphan` or a person with a Git command can remove it. [Kept commits](#kept-commits) gives the limits.
- Each outstanding reservation has a checkpoint ref at its protected tip. The ledger updates checkpoint refs after a successful append under the same lock. A released reservation keeps its checkpoint ref only while a nonterminal dependent needs it. For `RewrittenIntegration`, the checkpoint ref points to the witness.
- Edge readiness is derived, never stored. `holds_successor()` remains the single decision point.
- A readiness question about an absent snapshot entry fails closed with exit 4.
- Cargo-berth refuses a claim, widen or sequence that closes a cycle among live reservations before it writes the operation.
- The overlap answer set is closed. A new answer is a new `ConflictAuthorization` variant, not a flag on an existing one.
- An overlap answer is bound to the holder it names and to the conflicts recomputed under the lock; any other conflicting holder refuses it.
- Drift creates no first touch or incursion while `WorktreeOperation` names a pending operation; only recorded Git state supplies this guarantee.
- A post-write first-touch claim considers only paths that Git reported as modified. It skips free untracked files that disappeared before the disk check.
  Drift still reports other holders. Another program can remove a file or create it again after the final check under the ledger lock.
  A file that returns after that check has no protection until the next check or claim.
  A file that disappears after acquisition keeps its reservation until the usual rules remove it.
  The edit hook, `check` and explicit `claim` can still reserve files before creation.
- A path that reached a drift observation only through a commit is classified against the holders whose `claimed_at` does not follow that commit's committer time; a path the working tree holds open is classified against the present. The commits an incursion names are cut the same way. Incursion attribution reads git once, before the lock, and never inside it.
- Reconciliation raises an alert when it cannot determine whether an orphan's
  work is safe. A user can abandon, retire, or recover the reservation.
  Explicit `resolve --integrated-as` can release a live holder whose scopes are
  clean and whose head the named commit contains. Reconciliation settles an
  `Outstanding` reservation when the judging branch tip contains the scoped
  work and the reservation's merge extent is `Empty`. If the target has a
  remote upstream, the same command must fetch that upstream first.
- A reconciliation failure never relaxes a block.
- Editing fails open and integration fails closed when the ledger is unreadable.
- `CARGO_BERTH_BYPASS` is read before any ledger access so a broken ledger can never trap a user. The pre-edit wrapper `berth_pre_edit.sh` reads it before its `exec`, because after the `exec` no shell is left to time out a hung engine; it writes a pending marker with `"action":"editing"` in pure shell, and `prepare_pending_bypass_recovery` imports the marker's action, defaulting to `integration` for markers written before the field existed.
- A bypass is recorded, never forgiven — `Bypass` records go in the journal and surface on the board.
- Forced permits are single-use and their consumption is journalled.
- Every `GateDecision` carries the generation it was decided against.
- Both managed hooks honor `CARGO_BERTH_BYPASS` in their first lines and carry their marker comment; installation never silently replaces an unmanaged hook.
- The post-commit hook always exits 0. Drift warns, it never blocks a commit.
- Alerts are a field on every envelope, orthogonal to `OutputFacts`.
- Exit codes stay stable. Only exit code `2` has two meanings. Keep `TerminalViewFailed` separate from `LedgerUnreadable`.
- The six frozen envelope fields and the `kind`/`data` tagging of `OutputFacts` are wire contract.
- `Enrollment` keeps "not configured" as a reported state, never an error.
- Git is reached only through `git/`. This module runs Git commands with `std::process::Command`. It uses gix for reads and recorded HEAD edits.
- `SessionMappingChange` records a session selection for a regular claim.
  A plan shrink with a session reports `left_unmapped`. Enrollment and cover claims leave the selection unchanged.
- A named claim can select its reservation through a widening or an answer.
  A widening with `WidenCause::Drift` preserves any existing selection.
- An explicit `check --reservation` selects the reservation in the live index when it widens a free path or reports `already_held`.
  A full index rebuild can lose either choice when the journal has no separate selection record.
- A checkpoint, a release or an empty merge extent for an ended run retires the mapping.
- A coordination-run marker belonging to a different run, or one that cannot be parsed, is preserved rather than removed.
- The engine writes every byte of a harness hook response. A front end may decide whether the engine can be reached; it may not rebuild, reformat, or supplement what the engine said.
- Every hook process binds its repository and harness session from the payload before any repository work starts. An absent or invalid payload session id publishes a no-session selection rather than falling through to `CARGO_BERTH_SESSION_ID` or `CLAUDE_CODE_SESSION_ID`.
- Outside `cargo-berth hook` and the managed git hooks, `CARGO_BERTH_SESSION_ID` names the harness session and `CLAUDE_CODE_SESSION_ID` names it only when the first is unset. A set but unusable `CARGO_BERTH_SESSION_ID` selects no session rather than falling through to `CLAUDE_CODE_SESSION_ID`.
- A managed git hook process — `__reference-transaction`, `__refresh-managed-hook-after-trunk-deletion`, and `drift` under `CARGO_BERTH_POST_COMMIT=1` — selects its harness session from `CARGO_BERTH_SESSION_ID` alone before any lookup, because git hands its hooks the environment of whichever process ran git. An unset or unusable value selects no session.
- `pre-tool-use` is the only hook event that can refuse. `post-tool-use` and `session-start` always exit 0, whatever they report.
- A payload-named edit path is resolved through the filesystem. Collapsing `..` textually on a path a payload named as an edit target is not permitted.
- An empty rendered-blocks presentation is unconstructible. Deliberate silence is `NothingToShow`.
- A condition a hook's reader cannot act on renders nothing. `Unconfigured` and `OutsideCoordinationDomain` are both silent to a hook while a direct caller still reads the message, and the wire fields are the same either way.
- No domain-state `Option<T>` at a boundary. A state that could be absent is a named variant, named for what it means rather than for what a failure claimed.
- The frozen front-end corpus is never shrunk to satisfy a coverage assertion, and its coverage is an asserted partition, never a count.

If reservation replay fails for a reconciliation batch, cargo-berth protects each new HEAD before the append. It keeps all existing references.
A missing commit stops that batch. For an unchanged tip, `RetireHeads::prepare` warns about the missing commit and continues.

## Known limits

During deletion, gix reads `packed-refs` before it acquires the lock and can overwrite a concurrent change.

## Calibration and gotchas

| Value | Setting |
| --- | --- |
| `MUTATING_VERB_CONTENTION_TOLERANCE` | 60 s before exit 6 |
| `FINISHED_HISTORY_RETENTION` | 24 h, with live dependencies and open-alert evidence retained |
| `SAVED_STATE_HOOK_WAIT` | 20 s in total for the directory lock and the journal lock before an edit hook refuses the edit, and before a Bash hook with a new record ends. Codex ends an edit hook after 30 s, and its Bash hook ends `cargo-berth` after 25 s. Claude Code ends a hook after 600 s. An edit hook that reaches the limit of its harness does not stop the edit |
| `COMPACTION_PUBLICATION_LOCK_WAIT` | 250 ms for the mutation lock after a verified rewrite |
| `COMPACTION_PUBLICATION_RETRY_INTERVAL` | 10 minutes after the start of a compaction that was killed or not published |
| `HISTORY_COMPACTION_CHECK_INTERVAL` | 60 s between maintenance checks. A check rewrites only when it frees at least the compaction threshold |
| `MAXIMUM_JOURNAL_RECORD_BYTES` | 16 KiB of caller input per record |
| `MAXIMUM_DERIVED_JOURNAL_RECORD_BYTES` | 4 MiB per complete record, newline included |
| `TOTAL_GATE_DEADLINE` | 10 s |
| `STALE_AFTER` | 24 h of owner inactivity before a reservation reads stale |
| `HarnessSessionId::MAXIMUM_CHARACTERS` | 256 |
| `SymbolicReferenceDepth::MAXIMUM` | 32 |
| `EXECUTABLE_PERMISSIONS` | `0o755` |
| `maximum_reservations` | 128 |
| `maximum_ordering_edges` | 512 |
| Cheap drift comparison | 2 git calls |
| Full drift comparison | 3 git calls, batched: one `diff-tree` over every phase start and the target, one ancestry walk, one working-tree status |
| Target upstream read | In each pass, `claim`, `release` and a manual `board` fetch each target branch with a remote upstream and a locally merged reservation. Each pass shares a 5-second limit across all remote reads. A `release` can make two passes. Git runs outside the journal lock. If the tracking ref is locked, cargo-berth retries once. `CARGO_BERTH_NO_REMOTE_READ=1`, `--keep-work` and `--abandon` each prevent the fetch. |
| Incursion attribution | Before the lock, a committed file with a present foreign holder requires a path log with `%ct`. Each target adds an origin walk and a local upstream lookup. Drift reads the range graph and one claim reference per holder in process in ordinary repositories. It reads missing holder intervals in process and accepts only a first-parent line to the phase start. If history requires Git, each missing interval uses one `rev-list --first-parent --parents` process. The merge checks above can add a merge comparison and a second-parent diff. |
| `DELETE_CONTROL_BYTE` | `0x7f`, rejected in ref names |
| `SCOPED_PATCH_TARGET_RETENTION_LIMIT` | 2 trunk targets |
| `SUCCESSOR_SCOPED_PATCH_TARGET_RETENTION_LIMIT` | 512 successor heads |
| Cold scoped comparisons | one per target per reconciliation pass |
| Scoped-patch fallback | roughly 12 git invocations per evaluation |
| `CURRENT_PROJECTION_SCHEMA_VERSION` | 3, independent of the journal's 2 |
| `REPLAY_CHECKPOINT_INTERVAL_BYTES` | 256 KiB folded past the replay's start before the checkpoint is rewritten |
| `REPLAY_CHECKPOINT_INTERVAL_RECORDS` | 256 records folded past the replay's start before the checkpoint is rewritten |
| `FOLD_FORMAT_VERSION` | 16 |
| `COMPACTION_PLAN_VERSION` | 1. Increase it when a plan writes new facts or removes other records |
| `LARGEST_HISTORY_ROOTS` | 10 roots in `journal-operations.json` |
| `JOURNAL_COMPACTION_THRESHOLD_BYTES` | 16 MiB of superseded merge extent observations and expired finished history before a transaction compacts the journal, 16 MiB more of them after a plan that freed too little, and 16 MiB appended past a failed automatic attempt before the next |
| `MAXIMUM_RECORDED_IDENTITY_INPUT_VALUE_BYTES` | 256 JSON-content bytes |

- A claim, checkpoint, widen, renew or release sets `last_activity_at` to the journal event time. A `Narrow` record leaves it unchanged, because a removal is no activity.
  This includes a release through `IntegrateAbsentHolder`. A later correction to the release disposition leaves the time unchanged.
  A refused release leaves the time unchanged. Unrelated journal events do not refresh a reservation.
  The board excludes released reservations from stale alerts.
  An older replay checkpoint keeps its saved activity time for past releases.
  A full journal replay uses the release time.
- `decide` runs without the lock, and its only git processes are the containment reads; target settings and tips are read from files. An entry in `.git/worktrees` with an invalid name also makes `check` start `git worktree list`, as "Claiming and the first-touch path" describes. Adding a git call to `decide` changes the cost of the most frequent operation in the system.
- `DriftPathAttributionOutcome::Ambiguous` exists only in the command payload and is never journalled — it describes a question the run could not answer, not a fact about the repository.
- The cheap drift comparison detects that something moved; it cannot attribute which reservation moved it. Attribution needs the full comparison.
- Drift runs after the write, not before. A path is discovered as touched, then classified.
- Git committer time is whole seconds and `RecordedAt` is milliseconds. `RecordedAt::follows` truncates the record to the second before comparing, and a tie keeps the holder; comparing at millisecond precision would drop a holder that claimed in the same second the commit landed.
- The order in `execute_inner` is fixed: observation, pre-lock classification, the attribution read, the lock, then report naming. Moving the attribution read after the lock puts three git processes inside the mutation lock; moving it before the pre-lock pass reads history for every path instead of the ones with a foreign holder.
- `git diff-tree --stdin` accepts a lone commit line beside its pair lines and prefixes that record with the commit's own id. One invocation answering two questions is what holds the pinned process budgets; those budget assertions are ratchets and are not relaxed to admit a second read.
- A completed-but-refused post-commit run carries `OutputStatus::ScopeAcquisitionRefused`, not `InvalidInput`: the two conditions a status must separate are a request that never ran and a run that observed everything and was refused only its acquisition. Both exit 5, so a consumer keying on the exit code alone still cannot tell them apart. That status outranks `DriftAttributionRequired` and `ObjectUnknown` in the drift status selection, because each of those names a follow-up command — `drift --reservation <id>`, `drift --full` — that this same rule refuses; ranking either first hands a refused caller a remedy that cannot succeed. Drift effects still outrank all three, so a refused run that committed an incursion is still reported as an incursion.
- Case-insensitive checkouts are common on macOS. Any path comparison written without `PathCase` will pass on Linux CI and fail on a developer machine.
- `git gc --prune=now` will drop a reservation's tip if the retention ref is missing, which is why the ref is written under the same lock as the record.
- Branch deletion is expected and normal; the retention ref is what makes evidence survive it.
- A projection that is ahead of the journal (`ProjectionError::CacheAhead`) indicates a stale or foreign cache, not journal damage. The response is rebuild, never truncate.
- Replay cost is set by the bytes appended since the replay checkpoint, not by journal length. With a current checkpoint the post-tool-use hook measured 0.097 s on a 58.7 MB journal and 0.100 s on a 69.6 MB journal, about 0.08 s of it the hook's `git status`. The first command without a checkpoint replays from byte 0 once: 0.58 s on that 69.6 MB journal, writing a 2.55 MB checkpoint. The size of the checkpoint sets the memory and the time of a command that loads it: a 50 MB checkpoint used about 390 MB for each hook process. The quiet note avoids that load for an unchanged Bash call.
- A large journal written before compaction existed is compacted once after the upgrade, by the first mutating command that is not a hook or `drift`, or by `init --compact-journal`. Hooks and `drift` do not compact. A 134 MB journal became 9.1 MB, 14,054 records removed, in several seconds. After that, an automatic plan runs about once per 16 MiB of new counted bytes, and it rewrites the journal only when it frees at least 16 MiB. The removable part has no fixed limit. History that a plan kept can become removable later, and it then waits until the count grows by 16 MiB. Records with no single owner are not in the count, and a busy lock can delay a rewrite. A try that is killed or cannot publish delays the rewrite by at least 10 minutes, and the journal can grow more in that time. After an upgrade that increases `COMPACTION_PLAN_VERSION`, a command that can compact makes one new plan when at least 16 MiB are due. The check for expired history runs at most once per minute, so a later command can make the plan. There are two exceptions. A refusal marker prevents the new plan until the journal grows by 16 MiB. A saved `NotPublished` result delays it for at most 10 minutes. If a program without the version makes a plan later, one more new plan follows.
- A tool that reads `journal.ndjson` directly must identify records by `event_id`. Compaction changes line numbers and byte offsets, shortens the file, and replaces its inode. A copied ledger can also hold a `journal.ndjson.compact.tmp.<uuid v7>` file and its `.checkpoint` sibling from an interrupted compaction, or the refusal marker.
- The replay checkpoint and the `Checkpoint` journal operation are unrelated. The operation records a reservation's protected tip; the replay checkpoint is a cache file of replayed state.
- A clone starts with no ledger. Ledger state is deliberately not committed to the repository.
- Git omits the untracked `.claude/config/berth.toml` when it creates a worktree. `WorktreeContext::configuration_lookup` gives `BerthConfig::read` the main and linked roots. The main file supplies every setting, including both limits. Berth reads the linked file only if the main file is missing. If neither file exists, berth reports `unconfigured` with the main file path where `init` writes the configuration. A bare repository has no main worktree, so each worktree uses only its own file.
- The `reference-transaction` hook fires for every ref update including ones no porcelain command names. Filtering on branch name alone is not sufficient; the trunk name comes from configuration and the other gated branches from `gate-targets`.
- Git gives the `reference-transaction` hook no old commit for a new branch, and also for `git update-ref` without an old value, `git branch -f` and `git checkout -B`. In `prepared`, `ReferenceMovement::classify` reads the present commit of the branch as the old commit. Only the exact full ref name can supply this commit. If it cannot read one, all history of the proposed commit is new. In `committed`, the branch already has the proposed commit, so such an update is `NoMove` and the audit does not run.
- An overlap answer that leaves a conflicting holder unnamed, or names a reservation that does not conflict, is refused, not partially applied; the refusal prints the complete claim to copy. `--before`, `--after` and `--defer` repeat once per holder; `--override` names one holder, so it needs the requested scopes narrowed until one holder remains.
- The board's `git_cost` block exists because board rendering is the most git-expensive operation; a change that adds queries shows up there.
- `Alert::recovery_evidence_query_count` returns 4, 3, or 2 depending on branch status, so alert-heavy boards cost proportionally more.
- The board TUI requires a real terminal. Piping it exits 7, distinct from any data problem. Under a sandbox that blocks `openpty`, the terminal-attached tests fail for that reason alone.
- Configuration parsing accepts only the subset of TOML the tool needs. Unusual TOML syntax in `berth.toml` will not be understood.
- The shipped dependency set is `clap`, `crossterm`, `ratatui`, `serde`, `serde_json`, `tui_pane`, `unicode-width`, and `uuid`, with `tempfile` for tests. There is no TOML crate, no time crate, and no error-handling crate.
- Reservation ids are UUID v7, so id ordering is roughly creation ordering — useful for reading a journal, not a substitute for the recorded timestamp.
- The `__reference-transaction` subcommand is hidden and its argument handling is driven by git's hook protocol, not by user ergonomics.
- Wall time is not driven by git process count. Fitting measured per-cell maxima against git argv gives roughly 8.6 ms per git process over a ~0.234 s intercept at zero of them, so the floor alone exceeds a 0.20 s budget and the five-git outcome measured slower than the twenty-two-git one. A plan that reaches a latency target by cutting git arity is unreachable on its own arithmetic.
- Concurrency bought the first order of magnitude on the scoped-patch reads — worst case 7.34 s to 0.28 s — and then stopped helping. What remains is per-process spawn overhead no overlap removes.
- A harness must never set an environment variable the engine reads as a scheduling switch. A measurement that changes the code path it measures is void however green it reads; that defect once serialized every timed concurrent read.
- `git::reference_lookup` returns `Missing` only on git's own exit 2. A failed `rev-parse`, a spawn failure, and malformed output each propagate as an error; collapsing any of them back into absence reintroduces a repaired defect.
- `rev-list --stdin` exits 128 on a single unknown object, blanking every result. `--ignore-missing` plus a per-item membership check confines the damage to the item actually missing.
- `anchor..HEAD` and "descendants of anchor" are different sets: a commit merged from a branch that forked before the anchor is in the first and not the second.
- Batching a per-item query silently converts a degradable failure into a fatal one. The origin query maps its failure to a named "cannot classify" state and must never propagate with `?`.
- A filter that drops unreadable anchors, combined with a collector that defaults the gap, produces a confident wrong answer instead of an error.
- `core.hooksPath = ""` does not resolve to the repository root — git rejects the empty path outright, so a hook configured that way never fires under any condition.
- An absent reflog proves nothing: reflogs can be disabled, so a missing entry leaves the hook alone rather than inferring a rename from a shared tip.
- After a proven trunk rename the hook and `.claude/config/berth.toml` disagree on the trunk name, and re-running `cargo berth init` reverts the hook to the stale configured value.
- `ReleasedWithoutCheckpoint` cannot raise the lost-evidence alert; it carries no integration status at all.
- A reported misattribution of a linked worktree's resolve does not reproduce, and was investigated on 2026-08-26 from the journalled actors, marker contents, invocation directory, and command route it recorded: the directories were passed in the correct order and a linked worktree's resolve is attributed to the linked worktree. The `identity_inputs` record on every journal record exists so a recurrence is diagnosable rather than re-investigated.
- `verify.sh test <package>` resolves lib and bin targets only and cannot see `crates/cargo-berth/tests/`, so a scoped package run reports green while every integration suite goes unrun. Name each integration target explicitly.
- A fixture edited until it passes stops proving its property. Call counts asserted without statuses, a helper filtering out the calls that had begun to scale, and a released fixture that could not show blocking status all went green while checking nothing. Every assertion change has to say what it still proves.
- `normalize_absolute_path` collapses `..` textually, which is sound only when every component left of a `..` is a real directory. It applies to a working directory the harness reports itself sitting in, never to a path a payload names as an edit target — reversed, the hook coordinates a file the write never touches while the write lands outside the repository uncoordinated.
- `Path::file_name()` is `None` for a path ending in `..`, so `<repo>/absent/../held.rs` reaches no existing ancestor and refuses visibly rather than resolving.
- On macOS a worktree under `/tmp` is discovered as `/private/tmp/...`. The payload namespace and the canonical namespace genuinely differ, which is why `CoordinationDomain` carries both.
- `hook/mod.rs` is a shared protocol across three events. A new hook event extends it rather than growing a fourth private copy.
- Because the wrappers are pass-throughs, changing a hook's rendered text changes what users see with no front-end edit — and no front-end file to forget.
- This package's suite contains wall-clock-bounded tests. Concurrent verification runs push them past their deadlines even when compiles are serialized; those failures are contention and clear on a quiet rerun.
- Workspace-wide builds enable `clap/wrap_help` through an unrelated member's dependency, which rewraps `long_about` text. Help-text assertions must normalize whitespace, and package-scoped verification cannot observe this class of defect.

## Why it is this way

**The ledger lives in the common git dir, not the working tree.** Coordination state is about the repository instance, not about its contents. Putting it in the working tree would make it a merge conflict, put it in diffs, and make a clone inherit another machine's reservations. Under the common git dir it is shared by every worktree of one repository and absent from a fresh clone, which is exactly the scope it needs.

**The journal is append-only between compactions and the projection is disposable.** A mutable state file has no recovery story: once it is wrong, nothing can tell you what it should have been. An append-only record can always be replayed, which makes every corruption of the cache repairable and makes the history auditable without a separate audit log. The cost is a replay on every command, which the replay checkpoint bounds by the records appended since it was written rather than by the journal's length, and a transaction's append advances the replay it already holds instead of reading the journal again.

**Compaction bounds finished audit history and removes superseded observations.** Completed, unreferenced work has a 24-hour audit window. Live reservations, open evidence alerts and their transitive coordination dependencies retain their complete integration proofs. After that window, the work waits in the journal, the checkpoint and the board until a rewrite can free 16 MiB and the count is 16 MiB more than after the last plan. During this wait, a trunk rewrite that removes the proof of the work gives no lost-evidence alert, because reconciliation does not judge that proof again. A loss that the ledger recorded inside the window is an open evidence alert, so compaction keeps the reservation until a user resolves it or the proof returns. A rewrite reads the complete journal two times, writes the kept records and replays them, and a command waits for it. With a 303 MB journal, a rewrite for a few kilobytes held a command for seconds, up to once per minute. Replay verification still refuses any rewrite that changes retained facts.

**The reservation fold is the only reader of most records.** In a measured 126 MB journal, merge-extent records were 119.8 MB and evidence revalidations another 3.2 MB, and no reader other than the reservation fold reads either. Folding reservations during the replay and handing the other readers only `coordination_events()` means each record is decoded once, and only the few records coordination depends on are kept in memory as events. Those readers keep their `&[JournalEvent]` code unchanged; the predicate, not each reader, decides what they see.

**The replay checkpoint validates its boundary, not its prefix.** Hashing the checkpointed prefix on every load would cost the whole-journal read the checkpoint exists to avoid. Device and inode catch a journal replaced by a copy, the length check catches truncation, and the last record's digest catches a rewrite at the boundary. An edit inside the prefix of a file the tool only appends to, or replaces whole through compaction's rename, is the case left undetected, and `init --repair-projection` deletes the checkpoint. The header sits on its own line ahead of the body so a stale checkpoint is rejected without decoding the replay it carries.

**One transaction function, not per-verb append paths.** The correctness argument for this system is short: everything that changes state does so under one lock, after one replay, against one generation. That argument only holds if there is one place to check. A second append path would not just add a bug, it would make the invariant unverifiable.

**Overlap is component ancestry.** String prefix matching makes `src/foo` conflict with `src/foobar`, which is wrong in a way users notice immediately and stop trusting. Component ancestry is the same rule git itself uses for pathspecs.

**Scope validation is lexical.** The most common claim is for a file the worktree is about to create. Requiring the path to exist would make the primary case fail, so path checking never touches the filesystem.

**Claiming happens on first touch.** Declaring a reservations block up front fails on the thing that actually happens: work discovers files. A declared block is either stale within minutes or maintained by hand at exactly the moment the user has the least attention to spare. First-touch claiming makes the reservation a consequence of the edit, so it cannot drift from what the worktree is doing. The accepted cost is that the claim is created by the same command that answers the question, which makes `check` a mutating verb and forces the acquisition into the transaction.

**Acquisition is inside the check, not after it.** Read-then-write is a race with a real window: two worktrees can both read clear and both append. Making the clear branch acquire inside the same `transact` closes it. This is the reason `check` cannot be a pure read.

**One permission rule on the first-touch path.** The authorization filter and the widened-scope binding answer the same question and must not be duplicated. Two rules on that path drift apart, and when they do the symptom is an edit refused despite a recorded answer that permits it. A `claim` without an answer uses the same rule through `authorization_from_recorded_answers`: `HolderProtection` in `reservation/overlap_answers.rs` compares an answer with the holder, its current protection and the path. When each overlap has an answer, the `claim` record carries `existing_answers_cover_every_overlap`; when one has none, the claim is refused and names each holder, unless `default_answer` records one. The new reservation gets no ordering edge from an earlier `--before` or `--after` answer, as a first-touch claim gets none. The edit check, a claim and a widening accept the answer of any blocking reservation of the worktree, an answer record of the worktree, or an answer of the holder. A widening binds only the overlaps that have an answer. The binding, `existing_answers_cover_every_overlap`, is a record and gives no permission to a claim, a widening or an edit. Only the answers themselves permit: an answer of a reservation that still blocks edits, an answer record of the worktree, or an answer of the holder's side. So a binding that an older version recorded without an answer permits nothing, and a claim that used the answer of a sibling reservation loses the permission when that sibling is released. `OverlapAnswers` in `reservation/overlap_answers.rs` sorts all scopes of one overlap for the edit check, the claim and the widening. It computes the protection of the holder one time. All requesters use one protection against a holder of another worktree, because that protection covers their complete worktree. Between two worktrees, an answer names the oldest blocking reservation of the other worktree that still protects a path, which can be a different path. When that reservation ends or protects nothing, a second reservation of the worktree becomes the oldest one. If it protects the path, the edit is refused until a new answer. This applies to the worktree of the holder and to the worktree of the requester. An answer in a reservation of the worktree of the holder also stops when that reservation ends or protects nothing. An `answer` record of the worktree continues.

**Claiming is mandatory rather than advisory.** An advisory tool is one that reports what already went wrong. Since the enforcement is at the ref level anyway, making the claim mandatory costs nothing extra and turns a report into a guarantee.

**No exception for the root manifest.** Shared files like a workspace manifest were considered for a permanent exemption, on the grounds that everyone touches them. But those are precisely the files where uncoordinated edits collide most expensively. They go through the same rule, and the answer mechanism — sequence, defer, override — is what makes that tolerable.

**Checkpoint is not release.** Reaching a good state and giving up the paths are different events. Fusing them would force a worker to either hold a reservation past its usefulness or lose the recorded tip that later evidence depends on. `Checkpoint` records the tip; `Release` gives up the scope.

**The answer set is closed.** Sequence, defer, override, and the case where existing answers already cover every overlap are the complete set of things a user can mean. Leaving it open-ended would push the decision into free text that nothing downstream can act on. A closed enum means the gate can enforce the answer later without re-interpreting it.

**Edge status is derived.** A stored "ready" flag is a second source of truth about whether a predecessor landed, and git already knows. Deriving readiness from ancestry means the answer cannot go stale, and it means a rewritten trunk is noticed rather than silently trusted.

**Four lifecycle types instead of one stage enum.** A fused enum forces every combination into a named state and produces states that cannot occur alongside states that can. Keeping lifecycle, integration evidence, edit blocking, and release disposition separate means each has only its own legal values, and a new value in one does not multiply against the others. The related choice to ban `Option` in those modules is the same reasoning: `None` names the absence of information without saying which absence it is.

**Exit codes separate conditions that call for different actions.** Blocked by overlap and blocked by ordering call for different responses from a caller, so they are different codes. Contention means retry. An unreadable ledger means repair. A terminal that will not render is not a data problem and does not share the data-error code — collapsing them would make a display problem look like corruption.

**Nothing is removed on inference.** The tool can prove a worktree is gone; it cannot prove the work is abandoned. Auto-removing a reservation on that evidence would silently discard someone's claim on the strength of an inference. An alert plus an explicit `resolve` keeps the decision with the person who has the missing context. Automatic release rests on proof instead. Settlement releases an outstanding checkpoint when git shows the whole scoped phase on the actual tip of the branch it is judged at and the reservation's own merge extent shows no work outside that proof. When the target has a remote upstream, the command fetches it before the release. If the fetch fails, the reservation stays open.

**Merging ends the run.** A run that has done work — an observation once found unmerged paths, its checkout committed past the phase start, or its claim is `ClaimSource::Enrolled` — ends on the first reconciliation that sees its checkout clean, with no net branch change, at a head its recorded target contains, and finds no unmerged path of the reservation on its claim branch. When that target has a remote upstream, the run ends only in a hand-run `board`, a `claim` or a `release` that fetched the upstream. A failed fetch keeps the run open. An uncommitted edit to `.claude/config/berth.toml` does not make a checkout dirty for this purpose, tracked or not. Reconciliation checkpoints it at that head and, when `judge_integration` returns `Integrated` for its `Empty` extent, settles it as integrated in one append, so it becomes the same released reservation settlement produces. Nothing in the ordinary workflow calls `release`: sessions commit and merge, and a first-touch reservation that waited for a release verb stayed active for days, widening across unrelated tasks and blocking every other run in its checkout. A clean tree can hide work in a stash or an ignored file, but in this repository `git stash` is denied and the tool has one user, so that risk does not justify a release step nobody runs. A clean claim that has not written yet keeps running, so a pre-edit check is never ended before its write lands.

**A stacked checkout already contains the commits of its base branch.**
Containment compares the merge result with the acting HEAD. It protects changed and conflicted paths, dirty paths and scopes in `kept`.
A stacked checkout can edit inherited files when the current comparison explains them. Later holder changes stay protected.
`ActingHeadContainment` in `reservation/containment.rs` selects foreign holders whose protection overlaps the requested paths.
It reads HEAD and compares each distinct holder head with the acting HEAD.
It reads one merge pair and one name-only diff from the trunk to the result tree.
It uses gix for the diff and calls `git diff` when necessary.
It skips these reads when no candidate holder has committed protection.
One `git merge-tree --stdin` session serves each checkout. The `RepositorySnapshot` caches the pairs.
Under the lock, replay checks each holder against its observed head.
A changed head, a missing key or a failed read preserves all protection.
`RetainedReservationSet` stores the policy in `ForeignProtectionPolicy`. The method `with_acting_head_containment` selects `ExcludeContainedWork`.
Check, claim, first touch, drift and enrollment use this policy.

**Fail open for editing, closed for integration.** These have asymmetric costs. If the ledger is unreadable and editing is blocked, the tool has bricked the repository for everyone — a coordination aid that stops work is worse than no aid. If the ledger is unreadable and integration proceeds, an unverified merge lands on trunk. So the cheap-to-recover direction fails open and the expensive-to-recover direction fails closed.

**Bypass is evaluated before any read.** The one situation where a user most needs to escape the tool is the one where the tool is broken. Any bypass path that first consults the ledger would fail exactly when it is needed, which is why both the binary and both hook scripts check the variable first.

**A bypass is recorded, not forgiven.** Removing the escape hatch would make the tool something people work around. Making the escape hatch invisible would make the ledger lie. Recording every bypass keeps both properties: the user can always get out, and the board always shows that they did.

**Enforcement is at the ref level.** A pre-commit hook can be skipped, and a verb-level check only covers the verbs. `reference-transaction` fires for every ref update, which means the gate sees merges, resets, and pushes made by tools that never heard of `cargo-berth`.

**The gate ships observing before it enforces.** A gate that starts refusing on day one gets disabled on day one. `Observe` produces the same records without blocking and warns in one line per update. It adds one line for each held reservation that a replaced tip brings. Thus a repository can see on the board what enforcement would have done before turning it on.

**Two release valves, not one.** Forced permits handle the case where the gate is right about the facts and wrong about this particular merge; they are one-use and journalled, so the exception does not become the norm. `CARGO_BERTH_BYPASS` handles the case where the tool itself is the problem. Collapsing them would mean either no way out when the tool is broken, or a permanent global off switch for a single exception.

**Drift detects after the write.** Intercepting writes would mean sitting in front of the editor, which is neither possible nor desirable. Comparing what the worktree actually touched against what it claimed catches the same divergence with no interception, and the cheap fingerprint comparison keeps the common case at two git calls so the check can run often.

**Moving and being modified are different questions.** The cheap comparison starts with the symmetric difference between the last fingerprint and the current one.
It includes files that returned to their committed contents. A post-write claim covers only files that still have changes.

The Bash hook also checks files that both fingerprints list.
It checks them for a first claim and beside an active claim.
With multiple eligible claims of the acting run, the hook reports `attribution_required` once and widens none.
A file counts as changed again if the hook knows both contents and the current contents differ from the saved baseline.
The cheap comparison skips rewrites of files that an open reservation in the same worktree covers, even across runs.
A mark from the Edit hook prevents the cheap comparison from adding the rewrite.

**A first claim checks authorship for each conflicting file.**
When drift lacks a usable fingerprint, the full comparison can include earlier writes and committed files.
The Bash baseline proves only working tree writes. It proves a write when a file first becomes dirty or its known contents change.
The hook needs known current contents in both cases.
An Edit mark, unknown contents on either side or a missing baseline leaves the writer unknown.
The fallback report names only files with proof and the holders of those files.
The claim still protects free files even when the hook cannot identify the writer.
The hook saves the new baseline before the claim. The next call stays quiet if the contents stay the same.

The following limits apply to writes between Bash checks.

- A command can rewrite a changed file and then release it with `--keep-work` or `--abandon`.
  The hook can claim it again after the command, even if direct drift ran between the rewrite and the release.
- The cheap comparison gives no new claim for a shell rewrite of a file with an Edit mark.
  A quiet answer keeps the mark. The next complete comparison saves the new contents and removes the mark.
  Only a later write with different contents can then trigger a claim for that file.
- A busy baseline lock prevents a completed check from saving a quiet note.
  The next Bash call can detect the rewrite if the lock is free and the old baseline remains.
- If the baseline lock is busy and the hook then stops, the next call can miss an incursion for this reader.
  Another hook can already have saved the new contents.
- If `update_baseline` cannot acquire the lock, it discards the baseline even if this call replaced nothing.
  This can occur when the hook removes a vanished file. The fingerprint still lists the rewritten file, so the rewrite stays hidden.
- A failed hook also discards the baseline if a parallel hook holds the lock. If that other hook passes and publishes the fingerprint with the file, the write of the failed hook can stay hidden.
- If the process ends after it saves the baseline but before it claims the file, the baseline can hide a rewrite.
- A parallel hook can overwrite another hook’s baseline with an older status.
  The next call can name the same file again. The told record hides the repeated line for the same reader.
  A subagent with a separate record can still receive it.
- Two hooks of one reader can run at the same time. If one saves a quiet note and the other restores the baseline, the note can delay the retry by up to 5 minutes.
- Two hooks can start without a saved baseline. If one fails and the other publishes the drift fingerprint, a write of the failed hook can stay hidden.
  The fingerprint lists the file, and its saved contents are unknown. The write stays hidden until the contents change after the next Bash check.
- A hook can read the baseline again for more history. If a parallel hook restores the baseline between the two reads, the write of that hook can stay hidden.
- Direct drift can publish the fingerprint while the saved contents of a file are unknown. A rewrite before the next Bash check can then stay hidden.
- With unrelated histories, Git cannot prove that this worktree already contains the work of the holder.
  The hook stops as a precaution.
- A failed baseline save hides the rewrite.
- The hook reads reservations before it locks the ledger.
  If a parallel command releases the file then, the hook can still count it as held and skip the rewrite.
- Another process can end the only active claim between the first reservation read and the ledger lock.
  The hook then has no claim to widen and makes no first claim. The write stays hidden.

Both comparison modes exclude vanished free untracked files from new protection.
Drift omits free files that the final preparation marked as vanished from the fingerprint it publishes.
The Bash hook removes their entries and marks from the baseline.
It also removes entries and marks for files that became clean between status reads. It keeps the earlier contents of other files.
The hook also removes these entries when an incursion prevents publication but drift permits acquisition.
Direct drift refreshes the baseline after publication. If either update fails, the caller discards the baseline without waiting for its lock.
The next Bash hook can then detect a file with the same name and contents.
If both deletion and truncation fail, the old baseline can still hide the write.

**The commit-time drift check warns and never blocks.** A post-commit hook that fails leaves the user with a commit already made and a tool telling them it should not exist. Warning after the fact, and always exiting 0, keeps the commit valid and puts the finding where the user can act on it.

**The board is computed, not stored.** A maintained board file is a second copy of facts git and the journal already hold, and it is wrong the moment someone forgets to update it. Recomputing means the board cannot disagree with reality — and publishing the git cost of that recomputation keeps the price of the choice visible.

**One standalone binary.** Building this as a cargo subcommand crate keeps it installable with `cargo install`, invocable as `cargo berth`, and usable from a git hook as a plain executable. A library would have required a host; an editor plugin would have covered one editor and left the hooks unguarded.

**The engine owns the harness protocol; the front end owns nothing.** An installed front end and an installed engine upgrade at different moments. Every byte a front end composes itself is a byte the two can disagree about, and the disagreement shows up as a user reading text no version of the engine would have produced. Reducing the front end to `exec` makes that class of defect unconstructible: installing a new engine is the whole repair, and there is no front-end file that can be forgotten. The wrappers keep exactly one decision, whether the engine can be reached, because that is the one thing the engine cannot answer for itself.

**A condition the reader cannot act on is silence.** A hook speaks unprompted, after every tool call, in whatever directory a session happens to sit in. A notice there costs attention on every command and is repaid only if the reader can do something with it. A repository outside coordination and a directory under no repository at all are both conditions with no action attached, so they render nothing — while the same verb run by hand, where a person asked the question, still answers it in full. The wire fields never change between the two; only whether anyone is told unbidden.

**The occasion is recorded, not inferred.** `check`, `board`, and `drift` each serve a hook and a person running the verb directly. Letting the verb decide which event its words name would fuse two questions that move independently — which words a condition gets, and which occasion those words are for. `EngineAnswerOccasion` is recorded once by the hook that owns the process, so a response knows its occasion as a recorded fact rather than deriving one.

**Name each state.** `IdentityLookup::Missing` tells reconciliation to check the registration again under the lock.
The drift worker requires a recorded identity to compare files.
Only a pending Git operation can cause `comparable_worktree` to defer comparison.

**Integration proof survives a rewrite.** Ancestry against the protected tip is the cheap answer and the wrong *only* answer: rebasing, amending, and squashing are ordinary, and each one moves work onto trunk under a commit the reservation never named. Comparing the change the reservation made inside its own scopes asks the question that actually matters — did this work land — and answers it for a commit that no longer exists. Path existence would accept a file whose edits were later removed; whole-blob equality would reject the proof the moment trunk legitimately edits the same file again; the checkpoint's trunk snapshot as a baseline would attribute trunk's own concurrent commits to the reservation. Scoped content measured from the phase start is the predicate none of those failures reach.

**Only definitive verdicts are cached, and a deferral degrades rather than affirms.** A cache exists because the fallback comparison costs a dozen subprocesses; it is bounded because the alternative is paying that on every pass. But an `ObjectUnknown` answer is a fact about the environment, not about the repository, and storing it would make one failed subprocess durable across every future restart. The same asymmetry governs deferral: copying materialized evidence through a skipped comparison re-affirms proofs reachability has just refuted, which is a false positive — the class this system ranks strictly worse than a false negative, because a false negative holds work and a false positive lands it unverified.

**The git hook classifies before it spawns.** `reference-transaction` is the highest-frequency event git has: a three-commit rebase delivers 75 of them, of which berth wants a handful. Paying a process spawn per delivery made a rebase cost eight seconds where the same rebase without hooks cost a quarter of one, and — because the bypass check lived inside the binary — setting the escape variable still paid five of those seconds. Classifying in shell builtins, with no helper process for a transaction the binary has no use for, is what makes the gate affordable enough to leave on. The table fails toward invoking the binary because a false negative silently drops the trunk gate while a false positive costs one invocation.

**Recovery is an argv, not a sentence.** A front end that reads a recovery out of prose is a parser of text the engine is free to rewrite, and the failure is silent: the text changes and the front end renders nothing, or worse, something stale. Publishing `argv` and `cwd` as typed fields means the front end prints a line the user can run. It also means a command that cannot be faithfully represented as text has exactly one disposition that does not mislead — omission — since the argv is meant to be executed verbatim and a damaged one is worse than an absent one.

**The wire contract is frozen first.** Envelope fields, `kind`/`data` tagging, exit codes, and the journal operation names are consumed by hooks, scripts, and harnesses that upgrade on their own schedule. Fixing them before the behavior settles means later work adds variants rather than renaming fields.

Mutation-lock contenders block in the kernel instead of retrying with a growing sleep. A waiting writer has a 60-second acquisition deadline; an abandoned waiter closes its descriptor when it wakes. The contention message still tells the caller to wait and retry.
