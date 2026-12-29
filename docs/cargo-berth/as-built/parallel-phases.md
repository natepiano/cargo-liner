# cargo-berth: parallel phases in one worktree

## What it is

Two or more phases in one coordination run can hold paths in the same worktree.
Each phase has its own work name and reservation.
Cargo-berth judges each reservation's merge extent and integration on its own paths.
After a sibling merges the shared checkpoint, a phase stays outstanding while its own paths are dirty or unmerged.
After the phase merges and its paths are clean, one `release` call returns `released`.

## How it works

### Incursions across phase history

A phase's committed range can contain work merged from its integration target. Incursion authorship excludes commits reachable from the local target or its upstream ref already available locally; no fetch occurs. An absent upstream or unavailable upstream object falls back to the local target alone. Committed-only paths carried entirely by those commits raise no incursion. History is also read for paths that are both committed and dirty, while present working-tree writes still count as writes.

Committed write selection (`CommittedWriteSelection`, `src/drift/selection.rs`, built in `src/drift/writes.rs`) applies the same rule before classification. It keeps only paths from commits outside the history of every recorded integration target, the repository trunk and child targets alike, at their local tips and available upstreams. A fast-forward onto integrated commits is therefore not a write. A merge of a branch that is not a recorded target is judged by `PhaseCommitOrigin`, read from first-parent ancestry in the parent graph reconciliation already reads: `UnitWritten`, `ReceivedFromMergeBranch` or `Unclassified`. Paths only the merged side brings in are received, not written, for both write selection and incursion provenance. A conflict resolution or another hand change written in the merge commit stays a unit write, a file equal to Git's own merge of the two parents is not a write, work that enters with the merge being judged now is judged at its post-commit boundary, where the finished work of a checkpointed reservation raises no incursion, and unknown ancestry stays conservative.

This authorship filter does not choose the commit that proves integration. Release and settlement read the target's integration proof commit: its upstream when one is configured, else the local branch ([rebase-settlement.md](rebase-settlement.md)).

Each incident records coverage evidence per entered path. Known entering commits form a non-empty set: once answered, the same commits stay answered as holders or sibling reservations join, and only a new entering commit reopens that path. Working-tree writes and unavailable history have distinct evidence variants. A working-tree answer covers the first commit recording the answered write; two or more entering commits reopen the path. Records from either earlier journal layout retain their holder-subset coverage rule. Coverage is shared only by reservations of the same run and worktree, so `resolve --every-incursion` answers the run's recorded backlog for the next hook check too.

### Each reservation's share of the worktree observation (`crates/cargo-berth/src/reconcile.rs`)

- `derive_merge_extents` calls `derive_merge_extents_with_observer`, whose observer can be swapped out in unit tests. `observe_holder_merge_extents` observes once per holder key `(WorktreeId, IntegrationTarget)`, using the first unreleased reservation it finds for that key. All keys are observed at the same time under `std::thread::scope`.
- `reject_moved_holders` runs after the last file read. It reads the HEAD of each worktree again with one registry read and no Git process for each holder. If the HEAD of a holder changed, a commit came between the read of its HEAD and the read of its files. Its observation then fails with `MergeExtent::holder_moved`: the reservation, its orders and its last extent stay, and the next command reads the holder again. In the same command, `check` and `claim` read the requested files of this holder one more time ([hook-cost.md](hook-cost.md#the-second-read-of-a-holder)). A failed observation ends no reservation: settlement, a merged run, an incursion resolution and a target cover need an extent from this pass, and `append_stale_unchanged_releases` accepts only holders with one.
- `observe_merge_extent` builds the holder's complete surface. It takes `RepositorySnapshot::unmerged_branch_paths(root, trunk, head)`, the paths a merge of `head` into the judged target's proof commit would change or conflict on, so a change the target made after the branch point never enters the extent. It adds the tracked and untracked dirty paths from `drift::observe_merge_working_tree`. Every path becomes a `ScopeKind::File` scope.
- `holder_group(reservation, reservations, snapshot) -> Vec<&Reservation>` returns the unreleased reservations that share the reservation's worktree and recorded target, the reservation itself included.
- `reservation_merge_extent(reservation, reservations, snapshot, extent) -> MergeExtent` splits a `MergeExtent::Protected` observation into shares. A reservation keeps a path when its own scopes contain it (`scope.contains(path, PathCase::Sensitive)`), or when no member of the holder group contains it. The result goes through `MergeExtent::derived`, so an empty share becomes `MergeExtent::Empty` under the same key. Observations that are not `Protected` pass through unchanged. A failed observation becomes each reservation's own `merge_extent().unavailable(failure)`.
- Journaling skips a reservation whose new share equals its stored extent. Reservations whose share changed get one `JournalOperation::HolderMergeExtentObserved` per distinct (holder, extent) pair; siblings share a record only when their shares are equal.

**Cache coverage key** (`crates/cargo-berth/src/reservation/merge_extent.rs`). `MergeExtentKey { trunk, head, working_tree, reservation_group, left_branch }` carries `left_branch: Option<LeftClaimBranch>` for the paths of a reservation on a claim branch that the holder left. An extent with `left_branch` never answers from the cache, because the branch can move. The key also carries `reservation_group: HolderMergeExtentCoverage`, which has two variants:

- `FullHolder` is the default. It covers a lone reservation or a legacy record, and `skip_serializing_if` leaves it out of the JSON.
- `ReservationShares { reservation_ids }` holds the group's ids, sorted.

On a cache hit, every group member's stored extent `matches_key`. The code then rebuilds the holder surface from the union of the members' `Protected` scopes and splits it again under the current declarations. When a sibling joins, leaves (release or abandon) or is retargeted, the id list changes, the key misses, and Git is queried again.

### The integration judgment (`crates/cargo-berth/src/reservation/evidence.rs`)

```rust
pub(crate) fn judge_integration(
    evidence: &IntegrationEvidenceStatus,
    extent: &MergeExtent,
) -> ReservationIntegrationJudgment
```

`ReservationIntegrationJudgment` has these variants:

- `Integrated { trunk_oid, proof, witness }`
- `Outstanding { pending_paths: Vec<ReservationScopePath>, evidence: PendingIntegrationEvidence }`
- `NotIntegrated`
- `TrunkRewritten`
- `ObjectUnknown`

`PendingIntegrationEvidence` is `Unproven`, `TrunkRewritten` or `ObjectUnknown`.

Rules, applied in order:

1. If the extent is `Protected`, the result is `Outstanding` and `pending_paths` holds the extent's scopes. This holds whatever the evidence says, including `Integrated`, which maps to `Unproven`.
2. Otherwise, evidence of `TrunkRewritten` or `ObjectUnknown` passes through as that variant.
3. An extent that is `NotDerived` or `Unavailable` gives `ObjectUnknown`.
4. Only an `Empty` extent passes `Integrated` or `NotIntegrated` through.

`evidence_status()` maps the judgment back onto the existing `IntegrationEvidenceStatus` vocabulary: `Outstanding/Unproven` becomes `NotIntegrated`. `integration_status` and `outstanding_integration_status` compute committed-work evidence from protected-tip ancestry or scoped patch equivalence; the judgment combines that evidence with the live extent.

Callers:

- **reconcile.rs.** `complete_reconciliation_plan` runs these steps in order: `append_cover_claims`, `derive_merge_extents`, `judge_live_integration`, `append_evidence_operations`, `append_settlement_operations`, `append_merged_run_endings` (only under `MergedRunEndings::End`), `append_orphan_retirements`, then `append_stale_unchanged_releases` (only under `StaleScopeReleases::Observe`; see [rebase-settlement.md](rebase-settlement.md)).
  - `judge_live_integration` judges each `Outstanding` repository snapshot again against the planned extent, or the stored one if none is planned. It rewrites a non-orphan snapshot's `integration_status` so board and hook readers agree with the journal. It leaves an orphaned snapshot's `integration_status` untouched, so the protected-tip ancestry or scoped-work proof reaches the orphan alert through `OrphanIntegrationEvidence::from(&snapshot.evidence)`: an orphan whose work landed on trunk gets the `VerifyResolvedTrunk` suggestion, and one whose work did not land keeps the unproven alert. For every snapshot, orphans included, it then replaces any planned `ReconciledEvidence` for that id with the full judgment, adding one only when the result differs from the materialized status. The orphan's journal judgment against its unavailable extent therefore stays conservative, and the orphan cannot settle automatically.
  - `settlement_selection` returns `Release` only when all three hold: the lifecycle is `Outstanding`, the judgment is `Integrated`, and its `trunk_oid` equals the resolved actual target tip. A missing cover holds the selected reservation and adds its ID to the alert. Otherwise, `append_settlement_operations` asks `TargetUpstreams::confirm_merge` ([rebase-settlement.md](rebase-settlement.md#upstream-confirmation)). A `ProtectedTipAncestor` proof becomes `Integrated`. `ScopedPatchEquivalent` and `RewrittenWitnessAncestor` become `RewrittenIntegration(witness.resolve(trunk))`. After the confirmation, it appends `EvidenceRevalidated` and `Release` with source `Reconciliation`.
  - `append_merged_run_endings` handles an active run that did work, has an `Empty` extent, and has a head that is an ancestor of trunk. If the holder went to a commit that is not the tip of its claim branch, `observe_left_work` adds the unmerged paths of the reservation on that branch to its extent, so the extent is not `Empty`. A missing cover holds the integrated run and adds its ID to the alert. With a cover when required, it appends `Checkpoint`, `EvidenceRevalidated` and `Release` only when `judge_integration` returns `Integrated` and `TargetUpstreams::confirm_merge` returns `Confirmed`.
- **`verb/release/mod.rs`.** `outstanding_operation` calls it (see below).

### One-call integrated release (`crates/cargo-berth/src/verb/release/mod.rs`, `crates/cargo-berth/src/verb/release/removed_holder.rs`, `crates/cargo-berth/src/ledger/handle.rs`)

`execute` calls `release` once. If the pass saves a checkpoint or replaces one, `execute` calls `release` once more.
This also applies when Git cannot list the pending paths.
The first pass finishes its writes and releases the ledger lock before the second pass starts.
If the command stops here, a later `release` can use the saved checkpoint.
The second pass reads the ledger again, reconciles, reads the remote if necessary and checks the work.
It tries each mutation lock once without a wait.

See [Open release](diagnostics.md#open-release-list-6298) for the answers and exit codes.
An explicit disposition or a pass that saves no checkpoint takes one pass.

Each bare `release` pass calls `reconcile_for_release`, which can read the upstream.
A failed read gives `release_target_unread` for that pass.
A release with `--keep-work` or `--abandon` calls `reconcile::reconcile`, which reads no remote.
If Git refuses a commit ref for an open reservation, the pass stops after step 1.
Otherwise `release_reconciled_request` checks in this order.

1. If this reconcile settled the id, it answers `Released` with that disposition.
2. A `--keep-work` or `--abandon` request goes straight to `execute_release` with `AnyRetainedLifecycle` and judges no integration ([rebase-settlement.md](rebase-settlement.md)).
3. If the evidence is integrated but the cover is missing, it answers `TargetUncovered`.
4. If a reservation with a checkpoint was already released and the evidence changed, it answers `EvidenceRevalidated`. A verified integration without a checkpoint continues to step 5, which answers `AlreadySettled`.
5. Otherwise it runs `execute_release` under the ledger lock. It tries `ActiveCheckpointOnly` first, and retries with `AnyRetainedLifecycle` on `RequiresReconcileFirst`.

For a present non-trunk target, `require_release_cover` checks the commit in the transaction evidence before the release.
A deferred comparison or a change of tip cannot bypass this check.
A missing cover gives the same `TargetUncovered` answer as step 3.

`validate_release_transaction` can reject a release before it appends an operation. If the reservation ended before and the journal needs no record (`ReleasePlan::AlreadyEnded`), it returns `CommittedActionValidation::AlreadySatisfied` and appends nothing. Each other accepted release returns `CommittedActionValidation::AppendWithPrerequisites { prerequisites: Vec<JournalOperation>, operation: Box<JournalOperation>, action }`. The ledger handle appends the prerequisites and the operation in that order in one transaction. It merges their session-mapping publication results before the committed action runs.

`operation_for_state` uses the share from `reservation.merge_extent()` for pending paths. Reconciliation records that share before the release.

- **Active reservation.** `checkpoint_operation` uses the first checkpoint proof before it appends a `Checkpoint` operation. Group members can record the same protected tip. A proof refusal leaves the reservation active. On success the payload seed is `Checkpointed` with `pending_paths: ReleaseRepositoryContext::pending_paths`, which reads the merge extent. See [Release beside an active sibling](phase-reservations.md#release-beside-an-active-sibling).
- **Outstanding reservation: `outstanding_operation`.** If the materialized evidence is integrated, it uses `revalidate_proven_integration`; otherwise `outstanding_integration_status`. An unreadable current trunk gives `ObjectUnknown` evidence. If the merge extent is unavailable and the holder worktree is gone (`holder_worktree_is_removed`), `removed_holder_operation` ends the read here, as the next section states. Otherwise it calls `judge_integration`, so `ObjectUnknown` evidence against a `Protected` extent still answers `outstanding` with pending paths:
  - `Integrated`: `integrated_release_operation` builds the `Release` with disposition `Integrated` and `RetainProtectedTip` for an `EvaluatedTrunk` witness, or `RewrittenIntegration` and `RetainIntegrationWitness` for a `Historical` witness. An `EvidenceRevalidated { status: judgment.evidence_status(), .. }` prerequisite is pushed ahead of it. The answer is `released`.
  - `Outstanding { pending_paths }`: if the evidence is not `ObjectUnknown`, the call comes from the holder worktree, and HEAD has moved past the protected tip, it runs `resnapshot_operation`, whose seed derives `ReleasePendingPaths` from the stored extent. `later_checkpoint` decides if the tip moves ([phase-reservations.md](phase-reservations.md)). Otherwise `judged_evidence_operation` appends `EvidenceRevalidated` with the payload `Outstanding { pending_files, judged_branch, reason }`. If the next release can move the reservation to its rewritten commits, the rewrite notice gives the only next step. The message still names accepted files without giving commands for them. Otherwise, `open_reason` (`verb/release/open_reason.rs`) selects the reason and the next step from the evidence for the protected tip ([Open release](diagnostics.md#open-release-list-6298)).
  - `NotIntegrated`, `TrunkRewritten` or `ObjectUnknown`: it resnapshots if the materialized evidence was not integrated, the call comes from the holder worktree, the evidence is `NotIntegrated` or `TrunkRewritten`, and HEAD moved. This fallback goes through the same `resnapshot_operation`, so an `Unavailable` or `NotDerived` extent answers `ResnapshottedPendingPathsUnavailable`, never an empty list. Otherwise it answers `evidence_revalidated`.
- **Released reservation: `released_evidence_plan`** answers `AlreadySettled`. It revalidates an integration disposition and appends the evidence. For each other disposition, and for each reservation that ended without a checkpoint, `ReleasePlan::AlreadyEnded` appends nothing. A verified integration without a checkpoint reports the evidence that the reconciliation recorded.

**Removed holder worktree: `removed_holder_operation`.** `holder_worktree_is_removed` needs the proof that an absent holder without a checkpoint also needs: `reservation_holder_presence` answers `Absent`, and nothing is at the recorded path. A folder at that path, a prunable registration of the holder, or a replacement checkout keeps exit 9. The merge extent does not decide, because no known folder can hold edits. The caller does not decide either: each session can end the reservation from each worktree. `removed_holder_evidence` also accepts the commit that the reconciliation of the same command found in the history of the target (`ObservedIntegration`), because the journal does not keep that proof for a removed worktree. Integrated evidence for the protected tip ends the reservation, unless `later_work` finds reserved files that were changed after that tip and that the target does not have. It reads the claim branch and each commit that the last recorded observation names. The recorded commit counts also when the claim branch was deleted or made again, or when the holder used a second branch or a detached HEAD. The answer is then `outstanding` with these files as `pending_paths`. All other evidence goes to `evidence_operation` unchanged. For `not_integrated` evidence, `ReleaseNotice::UnconfirmedWork` names the local target branch or the trunk that has the work. For `object_unknown` evidence, it names the fetch when the copy of the remote branch is missing. `ReleaseNotice::UncommittedPathsOfRemovedWorktree` adds the uncommitted files of the last observation to the message. These files do not keep the reservation open. That is intended, because their folder is gone.

`OutputEnvelope::release_in_state` selects the exit code from `FinishedRelease`: 0 for `EndedNow` and `AlreadyEnded`, 8 for `Open`, and 9 for `Unjudged`. `FinishedRelease` has no value for a release that failed. A reservation that ended and lost its integration evidence keeps exit code 2. `execute` gives the state `Unknown` to each failure that names no state. See [Release outcomes](json-contract.md#release-outcomes).

`evidence_revalidated` is therefore the answer only when the evidence changes without settling the reservation and the merge extent names no pending path. For `not_integrated`, the payload has `pending_paths`: the reserved or accepted files that the target does not have or can lack (`UnlandedAcceptedFiles`, over `landing_scopes`). If Git cannot compare the files, the payload omits `pending_paths`. The message of the answer names these files, the protected tip and the target.

`ReleasePayloadSeed::next_step` selects the source of the next step.
For `not_integrated`, a `KeptTip` notice can add its own command.
If `NextReleaseMoves` or `UnconfirmedWork` gives the next step, the file list gives no commands.
When `UnconfirmedWork` names the trunk as the branch with the work, it normally offers two target choices.
If the claim branch is the trunk, the notice asks only for a merge into the recorded target.
Without `NextReleaseMoves` or `UnconfirmedWork`, the message names the following commands.

- `integrate <id>` integrates the work.
- `resolve <id> --integrated-as <commit>` identifies a different commit that contains the work.
- `release <id> --abandon --why <why>` ends protection when the owner dropped the work.
  It also applies when later work replaced it and the target has the final content of each file.

The last two commands can still apply after the user follows a notice.

### Pending paths in release answers (`crates/cargo-berth/src/output.rs`)

`ReleasePendingPaths` carries observed files (`PendingFiles`) or an unavailable result with the holder worktree path and a cause. A `Protected` extent supplies its paths. An `Empty` extent supplies an empty list. A `NotDerived` extent reports that the ledger has no observation. A holder with unmerged commits on its claim branch and on a new branch has a `Protected` extent, which supplies the paths of both. An `Unavailable` extent reports the observation failure. Both checkpoint and resnapshot use this result to build the release message. `PendingFiles` separates the files that the reservation holds or accepted from the other files. The message lists the first group and gives the number of the second group. The `pending_paths` member lists both groups.

| `ReleasePayload` variant | `payload.data.status` | envelope `status` | `pending_paths` | message |
|---|---|---|---|---|
| `Checkpointed` | `checkpointed` | `outstanding` | yes, possibly `[]` | `checkpoint_release_message`: "Reservation <id> is outstanding at protected tip <tip>." When files of the reservation differ, it adds "Files that differ from <ref> (<commit>): a, b." Then it gives the number of other files that differ. "The checkpoint is saved." precedes the comparison or the cause of failure. |
| `CheckpointedPendingPathsUnavailable` | `checkpointed_pending_paths_unavailable` | `outstanding` | member absent | "Reservation <id> is outstanding at protected tip <tip>. The checkpoint is saved. Cannot list pending paths for worktree <path> because <cause>. Restore access to the worktree. Run `cargo-berth release <id>`." |
| `Outstanding` | `outstanding` | `outstanding` | yes | "Reservation <id> remains outstanding: its recorded target is <branch>, judged at <ref> (<commit>). Pending paths: <paths>." Then it gives the number of other files, the reason and the next step. [Open release](diagnostics.md#open-release-list-6298) has all texts. |
| `Resnapshotted` | `resnapshotted` | `outstanding` | yes, possibly `[]` | "Reservation <id> now retains protected tip <tip>." The paths and the number of other files follow as for `Checkpointed`. "The checkpoint is saved." precedes the comparison or the cause of failure. |
| `ResnapshottedPendingPathsUnavailable` | `resnapshotted_pending_paths_unavailable` | `outstanding` | member absent | "Reservation <id> now retains protected tip <tip>. The checkpoint is saved. Cannot list pending paths for worktree <path> because <cause>. Restore access to the worktree. Run `cargo-berth release <id>`." |
| `EvidenceRevalidated` | `evidence_revalidated` | from the evidence | for `not_integrated` only; member absent when Git cannot compare the files | the text for the evidence, plus the files that the target does not have or can lack |

On both checkpoint variants, `message_with_session_mapping_publication` appends the session-mapping note after the pending-path clause. `crates/cargo-berth/generated/output-contract.json` is generated from the DTO schemas in the test binary (`src/output_contract.rs`), and tests require an exact byte match, so any payload change means regenerating it.

### Board Overview Reservations table (`crates/cargo-berth/src/board/rows.rs`, `crates/cargo-berth/src/board/tui.rs`)

- `BoardReservationSnapshot` carries `session: BoardReservationSession` under `#[serde(skip)]`. The variants are `Mapped { primary: HarnessSessionId, aliases: Vec<HarnessSessionId> }`, `RunOnly(CoordinationRunId)` and `Unavailable` (the `Default`).
- `board_reservation_sessions(repository_root, reservations) -> HashMap<ReservationId, BoardReservationSession>` reads `session::phase_reservation_sessions(ledger_directory, run)` once per coordination run and caches it per run. The first label is `primary` and the rest are `aliases`. In `board_reservation_snapshots`, a reservation without a mapping falls back to `RunOnly(actor.run)`. A failed `WorktreeContext::discover` or store read also ends at `RunOnly`.
- `overview_cells() -> [String; 5]` fills ID, Session, Stage, Blocking and Race paths:
  - Session shows the full primary name and each full alias.
    The fallback is `run <short>` or `unavailable`.
  - Stage is `active`, `outstanding` or `released`.
  - Blocking is `blocking` or `clear`.
  - Race paths are the `RaceExtent::Editing` scopes joined with ", ", or `(ended)`.
  - Session labels and paths are passed through `escape_debug`.
- `overview_short_id` keeps the last group of a run or reservation UUID.
- `overview_reservation_table(model)` collects rows from `ready_now`, `waiting` and `unconstrained_reservations`, drops `BoardReservationVisibility::ResolvedAudit` (terminal) rows, then sorts and dedups by id, so a waiting reservation with several holds appears once. Columns are padded by Unicode width under the title "Reservations". An empty table gets a "no reservations" row.
- `BoardPaneDocuments::from_model` makes the Reservations table the entire Overview document. It removes `journal_position`, `recovered_bypasses_this_invocation`, `integration_order`, `targets`, and `git_cost` by name before assigning the remaining fields to panes, and removes each section's nested `journal_position`. Unassigned fields still fail document construction; `board --json` retains every field.
- `event_loop` polls events until a monotonic one-second deadline and checks that deadline even under sustained input. `ReconciledBoardSource` owns the invocation directory; its position read uses `Ledger::current_journal_position` without reconciliation. Only a changed journal rebuilds through reconciliation and `BoardModel::build`. The application publishes documents and their position together after a successful rebuild, preserving pane selection and clamping each pane's scroll offsets when it is drawn. A failure keeps the last good board and position, displays the failure in the status line, and retries at the next check.

## Invariants

- **Journal replay of existing ledgers is unchanged.** New behavior comes only from live observation and release decisions. `reservation_group` defaults to `FullHolder` and is omitted when it is `FullHolder`, so old `MergeExtentKey` records replay and re-serialize byte-identically. The judgment writes through `evidence_status()` into the existing `IntegrationEvidenceStatus` vocabulary; there is no new journal status.
- **A lone reservation keeps its prior merge extent.** A group of one gets the `FullHolder` key, and the split keeps every path (`a_lone_phase_extent_contains_the_whole_worktree_surface`). Its integration also requires that whole-worktree extent to be empty. Integrated checkpoint work with later unclaimed commits or dirt stays outstanding and names those paths (`release_keeps_unclaimed_later_branch_work_outstanding`, `rebased_integrated_checkpoint_retains_unclaimed_dirt` in `tests/lifecycle.rs`).
- **Integration that requires clean own paths is a type, not a caller flag.** `ReservationIntegrationJudgment::Integrated` comes only from `judge_integration` with an `Empty` extent. Release, `settlement_selection`, `append_merged_run_endings` and `judge_live_integration` all match on the judgment. No path may release or settle on `IntegrationEvidenceStatus::Integrated` alone.
- **The journal never records `integrated` evidence for a reservation whose extent is `Protected`.** Its judgment is `Outstanding`, which records as `not_integrated`, `trunk_rewritten` or `object_unknown`.
- **Unclaimed observed paths belong to every sibling's share.** When a sibling departs (abandon, retarget), its paths return to the remaining shares (`abandoning_…` and `retargeting_a_sibling_restores_its_unclaimed_paths_to_the_remaining_extent`).
- **An integrated release appends `EvidenceRevalidated` and then `Release` in one locked transaction**, in that replay order (`release_records_a_budget_deferred_proof_before_its_integrated_disposition`). A revalidation that does not settle appends no `Release` (`stored_integrated_evidence_is_revalidated_before_release`).
- **Pending paths are named only from an observed extent.** An unobserved extent is its own payload variant with no `pending_paths` member.
- **The Overview table and the Reservations pane are built from the same `BoardReservationSnapshot` rows.** Session identity is display-only and never serialized.

Key end-to-end tests:

- `tests/parallel_phases.rs`:
  - `parallel_phases_release_in_one_call_after_their_own_work_is_clean_and_merged`
  - `parallel_phase_merge_extents_contain_only_each_phases_own_paths`
  - `unclaimed_dirty_paths_belong_to_both_live_phase_extents`
  - `reconciliation_keeps_a_checkpoint_outstanding_while_its_own_path_is_{dirty,unmerged}`
  - `patch_equivalent_own_paths_settle_without_adopting_unmerged_sibling_work`
- `tests/hooks.rs`: `pre_tool_use_names_only_the_outstanding_phases_pending_path_after_a_sibling_merges`
- `tests/board.rs`:
  - `board_names_an_outstanding_phases_dirty_paths_after_its_sibling_settles`
  - `release_names_pending_paths_when_trunk_was_rewritten`
  - `…_when_integration_objects_are_unknown`
  - `release_reports_unavailable_pending_paths_after_a_trunk_rewrite`
  - `an_orphan_whose_work_landed_suggests_verifying_resolved_trunk`
  - `an_orphan_whose_work_did_not_land_keeps_the_unproven_alert`
- `src/board/tui.rs` unit tests:
  - `overview_distinguishes_sibling_phase_sessions_in_one_run`
  - `overview_phase_session_and_alias_leave_race_paths_visible_at_100_columns`
  - `refresh_renders_a_new_reservation_in_overview_and_reservations`
  - `pane_documents_omit_raw_diagnostics_and_nested_positions`
  - `every_model_fact_is_reachable_through_exact_pane_documents`
  - `failed_refresh_keeps_rows_and_position_and_retries`
  - `refresh_preserves_pane_selection_and_clamps_every_scroll_offset`
  - `unchanged_journal_position_skips_model_reconciliation`
  - `sustained_input_refreshes_at_the_monotonic_deadline`

## Calibration / gotchas

- **Missing holder worktree.** While Git lists the worktree or its recorded folder exists, Git ancestry alone cannot settle a checkpoint. Berth asks the user to restore access to the holder worktree. When both are gone, `release` judges the protected tip. If the extent has `kept` scopes, `release` keeps the reservation open even when the target contains the tip. The `object_unknown` status alone does not prove that Git lacks an object.

- **Only a fresh `MergeExtent::Protected` names pending paths.** A `NotDerived` or `Unavailable` extent, even one that retains `Empty` evidence, judges as `ObjectUnknown`, or `TrunkRewritten` when the evidence says so. It never reports a clean phase and never reaches `Outstanding` (`unobserved_and_unavailable_extents_do_not_report_pending_paths`).
- **Release judges against the stored extent.** It is correct only because the reconciliation at the start of each `release` pass has just written a fresh share to the journal. A release path that skips that reconcile would judge against a stale share.
- **An unclaimed dirty or committed file keeps every sibling's extent non-empty**, so every sibling stays outstanding until someone claims, commits or reverts it.
- **Share membership uses `PathCase::Sensitive`.**
- **A cache hit still runs `git status` every pass.** The cache skips only the unmerged-branch path query. Any change in group membership forces the full query.
- **With siblings, expect several `HolderMergeExtentObserved` records per holder per pass**, one per distinct changed share.
- **A checkout-less orphan never settles on its own.** With no checkout its extent is `Unavailable`, so the journal's judgment is `ObjectUnknown` and it stays outstanding until `release` or `resolve`, even when its work reached trunk. Its repository snapshot keeps the committed-work proof, so the board row's `integration_evidence` reads `integrated` when the work is in trunk, while `lifecycle.stage` stays `outstanding`, and the extent reads `unavailable`. A `release` then ends it, and the `orphaned_outstanding` alert stops (`release_ends_an_orphan_without_a_fresh_merge_extent` in `tests/liveness.rs`). Landed work suggests `VerifyResolvedTrunk`; work not shown to have landed keeps the unproven alert.
- **Session column fallbacks.** A board deserialized from JSON has no session identity and shows `unavailable`. A failed session-store read shows `run <short>`.
- **Raw diagnostics belong to `board --json`.** The Overview is only a table; `reassembled_model_value` reconstructs the other model fields directly from the five JSON pane documents, without splitting Overview text.
- **An unchanged journal does not refresh repository observations.** The live terminal checks a journal movement stamp (`JournalPosition`) rather than reconciling on every tick. A failed rebuild retains the old position so the next check retries.
- **Ruled out: an empty `pending_paths` list for an unavailable extent.** It would read as nothing pending; `CheckpointedPendingPathsUnavailable` and `ResnapshottedPendingPathsUnavailable` exist instead.

## Why

- **The worktree is observed once per `(worktree, target)` and split afterwards.** Each holder costs one `git status` and one unmerged-path query however many siblings it has, and the split itself is pure and needs no Git.
- **Unclaimed observed paths go to every sibling** so that work nobody claimed stays protected and keeps the worktree's reservations outstanding until it is accounted for. This is the conservative choice; the alternative would let unclaimed work leave protection when one sibling settles.
- **A lone reservation keeps the whole surface.** With no sibling to separate from, everything in the worktree is its work, which matches the extent it had before.
- **Group coverage is part of the cache key** because a share depends on who else is in the group. Trunk, HEAD and the working tree can all stay the same while a sibling leaves, and a reused share would then hide the departed sibling's paths.
- **There is one judgment function** so that release and reconcile settlement cannot disagree about whether a reservation settles. Returning a type, not exposing a flag, means no caller can release without the clean-extent check.
- **Integrated evidence and the `Release` go into one transaction** because the evidence must come before the release in replay order, and one transaction lets a post-merge release finish in one call.
- **An unavailable extent gets its own payload variant** because an empty `pending_paths` list would read as nothing pending. The distinct `checkpointed_pending_paths_unavailable` and `resnapshotted_pending_paths_unavailable` statuses keep the envelope `outstanding` while saying that the paths are unknown. An observed empty list omits the pending-path clause from the message.
- **The Overview table reuses `BoardReservationSnapshot` rows** so that its cells cannot drift from the Reservations pane and JSON. Session labels stay out of serialization because they are a display aid read from the session store, not ledger state.

## Journalled session selection

The journal records the harness session that acquires a reservation. An
explicit selection adds `select_session_reservation` when it changes the
selection. Clearing it adds `clear_session_selection`. These operations leave
ownership unchanged. Session index recovery uses journal facts and preserves
valid legacy entries. It uses each record's session identity.

Replay reads legacy `rebind_session_reservation` and
`delegate_phase_reservation` records. A rebind receipt updates the session
mapping during replay.
