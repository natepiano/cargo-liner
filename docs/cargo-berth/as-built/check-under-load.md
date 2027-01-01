# cargo-berth: edit check under load

## What it is

Both agent harnesses call `cargo-berth check` before an edit.
The fast path requires a recorded identity at the current registration or in Git.
Ordinary identity lookup reads no link and lists no directories.
First creation and recovery after a copy take the ledger mutation lock.
The selected run must protect the requested paths. The snapshot must show no conflict.
It returns `clear` and `already_held` even if it skips the marker write or publication fails.
It takes no ledger mutation lock and runs no reconciliation.
The edit hook must answer while another command holds the lock.
A wait can cause the hook to time out and stop a valid edit.
A replay can also rewrite its checkpoint (`ledger/replay_checkpoint.rs`).

When reconciliation is necessary, it observes each holder worktree on its own thread.
It prepares those observations outside the ledger mutation lock.
It checks the journal and session index versions before publication.
After `MUTATION_PREPARATION_ATTEMPTS` (8) invalidations, it prepares under the lock (`ledger/preparation.rs`).
A reconciliation failure returns its own envelope.
At the ledger mutation lock deadline, it returns `contention` and exit code 6.

The problem was measured on natedev in `hana_catalyst-inspectors` (17 worktrees, load average 63–127). Every check reconciled whenever any foreign reservation was unreleased, which was always true there. One traced run waited 2.6 s for `mutation.lock`, held it for about 10 s, and ended at 14.3 s. Of the time under the lock, 5.5 s was 11 sequential `git status --porcelain -z` calls (0.15–1.32 s each); `update-ref --stdin` took 1.2 s and the rev-lists about 1.5 s. Other runs ended at 5.8 s, at 23 s, or at the 10 s lock deadline. Checks queued behind each other's reconciles, so edit hooks reached their 25 s limit and blocked clean edits.

## How it works

### Two callers, one engine

- **Native Claude Code hook.** `hook/pre_tool_use.rs::execute` resolves the edit
  target. Inside a Git directory in the worktree, the hook refuses ledger edits
  and silently allows other files. Neither result calls `check` or takes its lock.
  For worktree files, the hook enters the root. It selects the session name in the
  payload and calls `check::execute` with `CheckReservationSelection::EditHook`.
  `render_pre_tool_use_answer` maps the exit code to a hook result:
  - `Clear` gives no permission decision. The hook sends any notice as context.
  - `LedgerUnreadable` (4) fails open. Any notice gives context without a permission decision.
  - `BlockedByOverlap`, `BlockedByOrdering`, `UsageError`, `BlockedByContention` (6), `TerminalViewFailed`, `ReservationOpen` (8) and `ReservationUnjudged` (9) refuse. `check` does not return 8 or 9. The hook writes the engine's rendered blocks to stderr and exits 2.
- **Phase edit caller.** The Python hook calls `cargo-berth check <scopes> --json`
  in the worktree with the stored work name in `CARGO_BERTH_SESSION_ID`.
  The CLI parses a bare check to `SessionMappingOrNew` and
  `--reservation <id>` to `Explicit(id)`.

Both callers reach `verb/check.rs`:

```rust
pub(crate) fn execute(
    check_request: CheckRequest,
    recovery_command_line: &RecoveryCommandLine,
) -> OutputEnvelope
```

### Data flow in `check::execute`

`execute_at` calls `RepositorySnapshot::discover` once.
Each decision, reconciliation and locked acquisition uses this snapshot.
Each decision refreshes the repository observation and keeps the caches for merge pairs and history.
A valid saved answer avoids a new merge.
`execute_after_read` adds the automatic releases from capacity recovery to the answer.

1. **Read and decide without the ledger lock.**
   - `CheckInputs::read` reads the configuration, reservation facts, replay position and path case without starting Git.
     Replay can refresh its checkpoint and take the journal file lock.
   - It builds exact-file scopes for acquisition and minimal scopes for refusal.
   - `CheckIdentity::read` reads the marker once and resolves the caller.
   - `decide` uses `ActingHeadContainment::observe_for_edit` for holders whose protection touches the requested scopes.
     A foreign checkout that protects none of the requested paths costs no history read or merge comparison.
   - It validates the coordination identity and worktree occupancy before it takes the ledger mutation lock.
     A stale or released session mapping returns `invalid_input` and `stale_session_mapping` with exit code 5.
   - It computes `conflicts_for_edit`.
   - The fast selection requires no conflict, the caller's original authorization, a parseable target, and no change to the session selection.
   - When those conditions hold, `decide` calls `claim::selected_reservation_check_acquisition`. Otherwise it returns `NeedsLockedDecision`.
   - It sets `MergeObservationRequirement::Required` when any reservation from another worktree is not `Released`.
2. **Fast return.** `CheckDecision.acquisition` is a `CheckAcquisitionDecision`:
   ```rust
   pub(in crate::verb) enum CheckAcquisitionDecision {
       HeldBySelectedReservation(HeldCheckAcquisition),
       NeedsLockedDecision,
   }
   ```
   `check` calls `HeldCheckAcquisition::publish` for `HeldBySelectedReservation`.
   It passes the returned scopes and acquisition to `OutputEnvelope::clear_check`.
3. **`Required`** goes to `reconcile_and_retry`.
4. **`NotNeeded` with no conflicts** goes to the locked `acquire_first_touch`. A `Blocked` answer there falls to `reconcile_and_retry`.
5. **Any other case** goes to `reconcile_and_retry`.

`reconcile_and_retry(invocation_directory, repository, declared_scopes, reservation_selection, recovery_command_line, capacity_recovery)`:

1. Runs `reconcile::reconcile_for_check(repository)`.
2. If reconciliation fails, return `error.into_output(CommandVerb::Check)`.
3. Otherwise calls `decide` again.
4. With no conflicts, or a configured `default_answer`, `unread_holder::judge` reads the requested files of each holder that the pass could not read. A refusal answers `holder_unread`, exit 6 ([hook-cost.md](hook-cost.md#the-second-read-of-a-holder)). Without a refusal, the locked `acquire_first_touch` runs. With conflicts and no `default_answer`, it records the refusal through `refusal::record` and answers `blocked_check`. Reconcile alerts, retention maintenance and automatic releases are attached to either answer.

### Fast-path selection (`verb/claim/acquisition.rs`)

```rust
pub(in crate::verb) fn selected_reservation_check_acquisition(
    reservations: &ReservationFacts,
    repository_trunk: &IntegrationTarget,
    scopes: ReservationScopeSet,
    selection: CheckReservationSelection,
    identity: CheckIdentity,
    path_case: PathCase,
) -> CheckAcquisitionDecision
```

| Selection | Identity | Result |
| --- | --- | --- |
| `EditHook` / `SessionMappingOrSingleActive` / `SessionMappingOrNew` | `EditAuthorization::Session { reservation_id, .. }` | the mapped reservation |
| same | anything else (unmapped session, `CARGO_BERTH_RUN`, marker) | `NeedsLockedDecision` |
| `Explicit(id)` | `Session { reservation_id }` with `reservation_id == id` | `id` |
| `Explicit(id)` | harness session `Unavailable` | `id` |
| `Explicit(id)` | any other identity (the mapping would be created or moved) | `NeedsLockedDecision` |

The selected reservation must pass `FirstTouchReservationSelection::from_explicit_selection`, which requires it to be active for the acting run and worktree. Then `partition_first_touch_protected_scopes` must return `AlreadyHeld`: every requested exact-file scope is covered by an active reservation of the selected reservation's run and worktree, siblings included.

The answer is built by the helpers the locked path uses:

- `already_held_acquisition` records `kind: AlreadyHeld`, the selected reservation's id, its target and its `phase_start_head`, with `already_held: vec![]`.
- `CheckIdentity::read` saves the marker when it identifies the caller.
- `HeldCheckAcquisition::publish` updates the session index when the session requires an entry.
  If the selection changes, the check skips the marker write.
- The check reads the marker again. If both reads name the selected run, the check writes no marker.
  A matching second read reports `published` even if the marker changed location.
  A change to another run reports `unavailable`.
- If both reads find no marker, the check uses a hard link to create it without replacing a concurrent publication.
  If both reads find the same other run in the entry, the check can replace it.
  Only a command with the ledger lock can move a different Git marker.
  See `operations.md` for the remaining races and recovery steps.
- Each write syncs a temporary file before publication and syncs the directory afterwards.
- A failed sync reports `unavailable` with its diagnostic. An explicit selection without a harness session applies only to the current invocation.

The message is "No foreign reservation overlaps the requested paths; the acting run already holds them." (`output.rs::clear_check`).

### Concurrent holder observation (`reconcile.rs`)

The reconcile transaction's preparation (`transact_reconciliation`, outside the lock unless preparation fell back under it) calls `complete_reconciliation_plan`, which calls `derive_merge_extents`. That delegates to:

```rust
fn derive_merge_extents_with_observer(
    reservations: &RetainedReservationSet,
    snapshot: &RepositorySnapshot,
    planned: &[JournalOperation],
    git_cost: &mut MergeExtentGitCost,
    observe: impl Fn(&Reservation, &RetainedReservationSet, &RepositorySnapshot,
                     &[JournalOperation], &mut MergeExtentGitCost)
        -> Result<HolderMergeProtection, String> + Sync,
) -> Result<MergeExtentReconciliation, ReservationReplayError>
```

In production the observer is `observe_merge_extent`; tests inject their own. `observe_holder_merge_extents`:

- Collects the distinct holder keys `(WorktreeId, recorded IntegrationTarget)` of non-released reservations, in first-seen order. One worktree with two targets is two keys.
- Inside `std::thread::scope`, spawns one thread per key and pushes every handle into a `Vec` before joining any.
- Gives each thread its own `MergeExtentGitCost`.
- Joins in first-seen order, sums `worktree_status_queries` and `path_queries` into the caller's counter, and re-raises an observer panic with `resume_unwind`.
- Returns a `HashMap<(WorktreeId, IntegrationTarget), Result<HolderMergeProtection, String>>`.

The fold that follows walks unreleased reservations in replay order, looks each holder up in the map, and gives each reservation its share of the observation through `reservation_merge_extent` (a failed observation becomes that reservation's own `unavailable` extent). It groups equal changed shares per holder into `HolderMergeExtentObserved`, then appends `ResolveIncursion` for incidents whose extent is now empty. The share split and its cache key are in [parallel-phases.md](parallel-phases.md).

### Reconcile failure envelope

```rust
impl ReconcileError {
    pub(crate) fn into_output(self, command_verb: CommandVerb) -> OutputEnvelope
}
```

| Failure | Answer |
| --- | --- |
| `Transaction(LockContention(path))` | The response has status `contention`, exit code 6 and empty `blocked_by` and `reservations` arrays. The timeout message names the lock path and tells the caller to retry. |
| `RewriteSubjectChanged` | `contention` |
| `Git`, `WorktreeRegistry`, `MissingReadinessFact` | `ledger_unreadable`, exit 4 |
| `Config`, `Ledger` | `ledger_error` |
| `Replay` | `replay_failure` |
| `CorrectableInput` | `invalid_input` |

The hook's contention presentation leads with "cargo-berth rejected this edit because another cargo-berth operation still holds the ledger lock."

### Files

- `crates/cargo-berth/src/verb/check.rs`: `execute`, `decide`, `CheckDecision`, `MergeObservationRequirement`, `reconcile_and_retry`, `check_repository_observation`, the fast return.
- `crates/cargo-berth/src/git/snapshot.rs`: `RepositorySnapshot`, `fresh_observation`, the merge-pair and trunk-ancestry caches, and one merge-tree session per checkout.
- `crates/cargo-berth/src/reservation/containment.rs`: `ActingHeadContainment::observe_for_edit`.
- `crates/cargo-berth/src/verb/claim/acquisition.rs`: `CheckReservationSelection`, `CheckAcquisitionDecision`, `selected_reservation_check_acquisition`, and the shared `partition_first_touch_protected_scopes`, `already_held_acquisition` and `first_touch_acquisition`.
- `crates/cargo-berth/src/ledger/handle.rs`: `Ledger::with_validated_reservation_facts`.
- `crates/cargo-berth/src/reconcile.rs`: `reconcile_for_check`, `derive_merge_extents[_with_observer]`, `observe_holder_merge_extents`, `MergeExtentGitCost`, `ReconcileError::into_output`.
- `crates/cargo-berth/src/output.rs`: `clear_check`, `contention`.
- `crates/cargo-berth/src/hook/pre_tool_use.rs`: the Claude Code caller and its exit-code mapping.

## Invariants

- The fast path appends no journal records and takes no ledger mutation lock. It checks the selection and marker before publication. A read-only replay can also rewrite the replay checkpoint.
- Both paths use the same helpers for the held answer. A concurrent change can prevent marker publication on the fast path.
- The fast path answers only with no conflict, a reservation selected through an existing mapping or a matching explicit id, and the run's active reservations in this worktree covering every exact-file scope. Every other case takes the locked path.
- Any selection that would create or move a session mapping goes through the lock; remapping is a durable write.
- `CheckInputs::read` resolves the caller on each pass. Reconciliation and acquisition resolve it again. A session mapping outranks `CARGO_BERTH_RUN` and the marker. Identity validation runs before the fast path.
- The fast-path outcome is a type (`CheckAcquisitionDecision`), not a flag.
- Concurrency does not change reconcile output: the same journal operations in the same order with the same JSON, and git cost counts equal to the serial sum. Holder dedup stays keyed on `(worktree, recorded target)` in first-seen order.
- Every observer starts before any is joined. A lazy spawn/join iterator runs them one at a time.
- A reconcile failure in `check` answers with its own envelope, never as an overlap with no holder.
- One check owns one `RepositorySnapshot`. Each merge pair without a saved answer, each trunk history read and each checkout's `git merge-tree --stdin` session start at most once in it. Later passes refresh only mutable facts: status, HEAD and the worktree list.
- No test may take a second.

## Calibration and gotchas

- **Concurrent Git pipe creation.** Holder observation runs Git on several threads at once. Close-on-exec closes a descriptor at exec, not at fork. A child forked on one thread while another thread sets up its pipes holds a copy of that pipe's writer until it runs exec, or for its whole life if it is a persistent reader such as `cat-file`. The reader of that pipe then does not see EOF after its own child exits.
  - `git/spawn_lock.rs` owns the one process-wide spawn lock (`PROCESS_SPAWN`, `with_spawn_lock`). Every product start takes it for pipe creation and spawn: `git/command.rs`, `git/child.rs`, and the detached managed-hook refresh in `cli.rs`.
  - `git/installation.rs` runs the installation-configuration probe as a bounded child inside the lock, once per process, and passes the file to `gix::open_opts`. `gix` starts no probe of its own. `git/read.rs` also calls `gix::open_opts` inside the lock.
  - The unit tests mount `tests/support/fixtures/unit.rs`. The integration roots mount `tests/support/fixtures/mod.rs` through `tests/support/mod.rs`. Both Git modules mount `command_deadline.rs`, `spawn_observation.rs` and `test_process_group.rs` as siblings.
  - Each process uses one `PROCESS_SPAWN` lock in `git/spawn_lock.rs`. The unit wrapper `command::with_spawn_lock` calls the observer in `spawn_observation.rs`. Integration tests use the observer directly. Only the unit Git module imports `SpawnContention` and `observe_spawn_contention`.
  - Collection releases the lock before it waits for output. After the child exits, `git/child.rs` stops the child's process group and polls the kept pipe read ends (`rustix::event::poll`, zero timeout). Pipe EOF is a kernel fact, so a slow drain thread loses no output. A writer that is still open fails the command with "child exited with inherited pipe writers still open"; a descendant that closed its pipes is not an error. A process that left the group can still hold a pipe after the stop. The read then ends at the time limit of the command, with an error that names the command and the held pipe. The exit and the read share this limit (`ChildProcess::output_deadline`). The error text of a failed `merge-tree` session is different (`MergeTreeProcess::error_text`). The time limit of its read is 250 ms (`PIPE_EOF_DEADLINE`) if a writer remains or the check for writers fails, and `GIT_COMMAND_DEADLINE` if no writer remains. At this limit, the error gives the exit status.
  - `git fetch` (`git/remote.rs`) is the exception. It can end while its transport child, `git upload-pack` or `ssh`, still holds an output pipe. The exit code and the text of `git fetch` are then complete. The fetch passes `ChildProcess::stop` as `after_exit`. This stops the process group, reads the pipes, and accepts the answer with no added wait.
  - Tests: `installation_probe_seals_its_pipes_before_another_git_child_starts` (`git/read.rs`) pauses the probe and checks that another Git spawn cannot pass it. `fixture_commands_cannot_spawn_during_another_commands_pipe_setup` (`tests/temporary_directories.rs`) checks the same for fixture starts. `exited_child_output_survives_a_delayed_drain` and `exited_child_output_ignores_descendants_that_closed_their_pipes` (`git/child_tests.rs`) cover the EOF check. `a_fetch_answer_does_not_depend_on_a_child_that_outlives_git` (`git/remote.rs`) covers the fetch. `a_writer_outside_the_group_cannot_hold_the_command_past_its_deadline` (`git/child_tests.rs`) covers a held pipe.
- **Product-cost regressions count work.** `src/test_work.rs` has test-only, per-thread counters at the operations themselves: scope keys, pairwise comparisons, incursion reservation scans, ancestry-parent reads, history object decodes, history reads, mutation-lock attempts and mutation-lock waits. The retention, antichain, batched reachability and lock tests bound those counts, not elapsed time. `queued_writer_acquires_without_a_retry_sleep_after_release` (`ledger/lock.rs`) asserts one try-lock and one kernel-queued wait (`MutationLockRequest::{Granted, Queued}`). `check_reuses_merge_pairs_across_decision_passes` (`verb/check.rs`) asserts that a second decision pass starts no merge-tree query. Lock-contention, concurrent-progress and process-cleanup deadlines still test their own behavior.
- **Fixture isolation.** The caller selects disk or memory through `TMPDIR` (List 6634). The scripts use `/tmp` if `TMPDIR` is empty or unset. They keep a supplied `CARGO_BERTH_FIXTURE_ROOT`. Otherwise each run builds its templates in a new private directory (List 6136). A separate process removes only that directory when nextest, the standalone wrapper or the direct test process ends. `prepare_fixture_build` builds shared Git seeds in the cache. `tests/setup-recorded-templates.sh` builds recorded templates there. Each test restores private files, an index, and refs under the cache's `private` directory by default. Each test runs the commands it checks. The seed isolation test changes one copy's staged content and branch tip. It verifies that the other copy keeps its original state.
- **Process starts.** No check counts process starts for the complete suite. The build log records the time for each test. See **Product-cost regressions count work** above for the counters in `src/test_work.rs`.
  - When `gix` can read exact commit objects, commit history (`git/history.rs`) or paths in the merge result tree, those reads start no process. Replacement refs, shallow boundaries and legacy grafts require a Git child for history reads (`GitReadRequirement::HistoryOverrides`). The Git batch reader handles revision expressions such as `HEAD~1`.
  - These tests in `tests/gate.rs` count all Git starts for one operation.
    - `multi_ref_transactions_evaluate_only_the_trunk_update`
    - `git_hook_post_commit_reservation_cardinality_is_fixed`
    - `git_hook_post_commit_attributed_path_and_commit_cardinality_is_fixed`
    - the `git_hook_post_commit_with_*_runs_no_log` tests
  - Other tests in `tests/gate.rs` count starts of specific Git commands.
    - `pending_rewrite_board_shares_its_object_reader_with_reconciliation` and `pending_rewrite_gate_shares_its_object_reader_with_preflight` count `cat-file` and `worktree` starts.
    - `retention_ref_transactions_have_constant_git_invocations_across_cardinalities`, `claim_writes_the_recorded_head_in_process` and `claim_uses_git_when_gix_cannot_lock_packed_refs` count `update-ref` starts.
    - `batched_git_path_distinguishes_spawn_failure_from_completed_failure` counts `diff-tree` starts.
    - `incursion_report_survives_origin_classification_failure` counts `for-each-ref` starts for origin classification.
    - `managed_hook_decides_without_starting_helper_processes` checks when the hook starts `show-ref` once and when it starts no Git process.
- **Lock diagnostics.** On macOS, cargo-berth scans for lock holders once per Git lock refusal and saves the result. It uses `libproc` in the same process.
- **Timings and limits.**
  - The lock deadline is `MUTATING_VERB_CONTENTION_TOLERANCE` = 60 s. `MutationLock::request` tries the lock once; when it is held, one helper thread queues a blocking `File::lock` in the kernel, so the wait does not poll.
  - The edit hook's limit and the seat launcher's check limit (`CHECK_TIMEOUT_SECONDS` in `phase_reservation.py`) are 25 s, so a request now reaches the caller's limit before the lock deadline.
  - At a load average near 30 each holder's `git status` costs about 10 ms, so the concurrency gain shows only under heavier load.
  - Concurrency launches up to one `git status` per live holder key at once, about 20 processes in hana.
- **Remaining costs.** The fast path decodes the checkpoint parts that the edit needs. A synthetic repository with a 77 MB journal and a 50 MB `replay-checkpoint.json` gave these peak values: an edit of a held path 36 MB, a Bash hook with no change 36 MB, a Bash hook with a changed held file 58–81 MB, a first-touch claim about 163 MB. A new incursion loads the small state two times, with a peak of 86–88 MB. A rebuild without a usable checkpoint used 505 MB and 5 s with a 301 MB journal, in one process. A request that compares commits keeps one ancestor set for each tip. Each set holds one bit for each commit of the history that the request loaded. The fast path also pays for `PathCase::read` and head-containment reads, which touch git only when a foreign holder keeps keyed committed protection.
- **Stale holder state.** The fast path trusts retained foreign protection. If a foreign worktree dirtied a held path since the last reconcile, this edit does not see it; the next reconcile finds it, and resolving it falls to the foreign holder as an incursion. A Bash call with a valid quiet note does not reconcile, so the note can delay that reconcile by up to five minutes. "The quiet note" in [worktree-coordination.md](worktree-coordination.md) gives an example with two units that hold one file.
- The fast path reports `published` for a matching marker or after both syncs for a new write. A sync failure reports `unavailable` with a diagnostic. The session index uses its own publication lock to preserve concurrent updates.
- **Sibling coverage answers with the caller's reservation.** A path held by a same-run sibling answers `already_held` naming the caller's mapped reservation, not the sibling, as the locked path does.
- Sibling coverage for an unmapped session reports `left_unmapped`. A mapped session reports `already_held` under its selected reservation. A plan shrink hold leaves the reservation unmapped and reports `left_unmapped` when a harness session exists.
- **Explicit selections.**
  - An explicit `--reservation` naming the session's mapped id takes the fast path.
  - With a harness session present, an explicit id that would create or move the mapping locks.
  - With no harness session id, any eligible explicit id takes the fast path, since there is no mapping to move.
- **Released mapping.** A released session mapping is not a locked-path case: identity validation answers exit 5 before any lock.
- **Other declines.** The fast path also declines when `repository_trunk()` fails to parse, and when a tree request is only partly covered; the tree case widens under the lock.
- **A lock deadline hides real conflicts.** A check whose lock-free snapshot showed a real conflict answers `contention` at the lock deadline, not `blocked_by_overlap`.
- **Git failure fails open.** A reconcile git failure (missing git, broken marker) answers `ledger_unreadable`, exit 4, which the Claude Code hook renders as fail-open with a notice.
- **Clippy.** `needless_collect` rejects the `map(spawn).collect()` form, so the spawn loop pushes handles into a `Vec` explicitly.
- **Held-lock fixture.** The test holds `.git/cargo-berth/mutation.lock` until the command exits. In debug builds, `CARGO_BERTH_TEST_LOCK_CONTENTION_TOLERANCE_MS` can shorten the lock timeout.
  - The tests check the response and read the lock records after the command exits. `CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH` records the timeout for each queued wait. Its `.acquisitions` sibling records each lock attempt.
  - In `tests/lifecycle.rs`, fast checks and stale session mapping rejections must record zero lock attempts. The held-path check must also give the same response as the check with the lock free.
  - Contended commands must record one lock attempt and one queued wait. Lifecycle uses 50 ms for `init`, `release`, and most contended checks. The unheld-path check uses 100 ms.
  - In `tests/liveness.rs`, the competing `claim` and `identity clear-session` must report contention after one 300 ms wait.
  - The contended tests also check that elapsed time reaches the configured timeout. Scheduling delays can only increase that time.
- **Locked references.** A check with the lock free is not a locked reference, because the fast path answers first whenever it applies. A locked reference needs a state the fast path declines.
  - `fast_path_envelope_equals_the_locked_already_held_answer` gets its locked `already_held` from an explicit `--reservation` for a session not yet mapped, which must lock to publish the mapping.
  - The repeat under the held lock must equal it field for field, with journal and mappings unchanged.
- **Contended controls.** `assert_check_contention` pins status `contention`, exit 6, verb `check`, empty `blocked_by` and `reservations`, and the busy diagnostic, for the unheld control, the partial tree, the unmapped session, the explicit remap and the envelope reference.
- **Concurrency proof.** `merge_extent_observations_run_concurrently_in_holder_order` uses three holder keys plus a sibling sharing one key. The three observers meet at a `Barrier::new(3)` inside an injected observer, and the result is received with a 400 ms timeout; a serial run would deadlock at the barrier and fail at the timeout. It also checks sibling grouping, operation order and summed costs (3 status, 6 path).
- **Equivalence proof.** `concurrent_merge_extents_match_serial_targets_and_unavailable_holder` builds a real Git fixture with `merge_extent_comparison_fixture` (two holders on one worktree with different targets, plus one unavailable holder) and compares the concurrent output with `serial_merge_extent_reference`, which calls the real `observe_merge_extent` serially. Operations JSON, observed holder extents, and costs all match.
- **Hook tests.**
  - The held-edit hook test supplies the session id in the payload. It checks for silent success and zero lock attempts while the test holds the lock.
  - The reconciliation contention test checks one 5 ms wait each for `check` and the hook. It checks that the refusal omits the holder and overlap.
  - `run_contended_hook` checks one 25 ms wait while the test holds the lock. Its callers check the response for each hook event.
  - The tests read `CARGO_BERTH_TEST_MUTATION_LOCK_READY_PATH` and its `.acquisitions` sibling after the hook exits. The assertions use the recorded timeout and lock attempts.
  - Nextest setup prepares the held edit, busy ledger, and unborn repository fixtures. The tests run the commands that produce the checked responses.

## Why

- The fast path decides held coverage from the snapshot. This avoids waiting for another session's reconciliation to release the ledger mutation lock.
- **A sibling-held path counts as held.** Drift treats a run's active reservations in one worktree as one party. Restricting the fast path to the selected reservation's own scopes was ruled out: the locked answer is identical, and the restriction would slow sibling-held edits.
- A command that creates or changes a mapping takes the ledger mutation lock. The fast path republishes only the confirmed selection.
- **Observe holders together.** The `git status` calls are independent per holder key and were the largest share of the time under the lock. Running them concurrently shortens the lock hold without changing what is recorded.
- **Observe outside the lock, validate at publish.** Preparing observation outside the lock shortens the hold; publication checks the journal and session-mapping versions, and repeated invalidation falls back to preparing under the lock. This shortens lock holds, not the caller's wait: request latency still includes the observation itself.
- **Busy answers as busy.** Reporting a reconcile failure as `blocked_by_overlap` with no holder sent the caller to resolve an overlap that did not exist. `contention`, exit 6, tells it to retry.
- **One fix point.** Both harnesses reach `check::execute`, so a change there covers Claude Code and Codex.

## Lock-hold measurements on the Mac

Each value is the longest mutation-lock hold in one command, from 20 samples per path and side at load below 10. The p95 is the nearest-rank percentile. "Before" is a tree whose writes held the lock for their whole preparation. Each "after" p95 is below 100 ms. Use the same six paths and the same sample rule to measure a change to the lock path.

| Path | Side | Samples | Median (ms) | p95 (ms) | Maximum (ms) | Load range | Expected decision |
|---|---|---:|---:|---:|---:|---|---|
| repair | before | 20 | 5498.762 | 8650.217 | 8772.874 | 2.768–9.518 | Exit 0; success |
| repair | after | 20 | 5.972 | 7.518 | 7.729 | 2.961–7.541 | Exit 0; success |
| reconcile | before | 20 | 8726.289 | 13238.593 | 16550.776 | 2.604–7.184 | Exit 0; success |
| reconcile | after | 20 | 25.889 | 33.458 | 51.062 | 1.453–9.398 | Exit 0; success |
| claim | before | 20 | 3584.033 | 5400.983 | 7373.506 | 2.555–9.800 | Exit 0; success |
| claim | after | 20 | 20.573 | 27.461 | 31.683 | 1.530–9.401 | Exit 0; success |
| post-tool-use | before | 20 | 2935.513 | 4505.761 | 4529.078 | 2.555–7.931 | Exit 0; success |
| post-tool-use | after | 20 | 20.673 | 29.381 | 46.813 | 1.487–9.209 | Exit 0; success |
| release | before | 20 | 3119.932 | 4330.964 | 18480.283 | 2.670–7.937 | Exit 0; success |
| release | after | 20 | 33.312 | 49.213 | 50.611 | 1.487–9.192 | Exit 0; success |
| gate | before | 20 | 4119.927 | 5939.525 | 6252.985 | 3.045–7.937 | Exit 0; observe-only refusal, five held reservations |
| gate | after | 20 | 22.741 | 35.000 | 41.006 | 1.487–9.329 | Exit 0; observe-only refusal, five held reservations |
