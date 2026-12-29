# cargo-berth: rebased branches settle their reservations

## What it is

A checkpointed (`Outstanding`) reservation protects a phase interval `phase_start_head..protected_tip` until that work reaches its recorded target. Rebasing, amending, or resetting the branch rewrites those commits, so the protected tip may no longer be an ancestor of the target. Three mechanisms let such a reservation settle without a manual resolve. Ordinary reconciliation settles an outstanding reservation on its own once git evidence proves the whole phase reached the recorded target. The committed `reference-transaction` hook captures git's rewrite map so reconciliation can move the phase anchors onto the rewritten commits. And when the proof points at a target commit older than the tip, that commit is recorded as a separate integration witness. Orphan notices also name the disposition that fits the orphan's retained work and the observed tip of the branch it is judged at.

## How it works

Reconciliation judges each reservation at its judged branch: its recorded integration target, or the repository trunk when that target ref is missing. For a lane targeting an integration branch, reaching that branch is final: settlement releases the lane there once the branch has a cover, a reservation held in that branch's checkout against the branch's own target. Until then the lane stays outstanding. The retained field name `trunk_oid` denotes the judged branch's commit in this context. That commit comes from `IntegrationProofRef` (`src/git/refs/mod.rs`) through `reservation::current_trunk`: the branch's upstream commit when an upstream is configured (`Upstream`), else the local branch (`LocalOnly`). A configured upstream that cannot be read is unavailable evidence, never the local branch, so a local merge that is not pushed stays `not_integrated`. `IntegrationProofRef` reads the local copy of the upstream. [Upstream confirmation](#upstream-confirmation) covers the fetch before a reservation ends as merged. The holder checkout is observed once per worktree and target, and each reservation's merge extent is its share of that observation ([parallel-phases.md](parallel-phases.md)), so a change unique to the integration branch does not enter the lane's extent.

For a released reservation, the repository trunk can independently prove integration when the recorded target does not resolve. Reconciliation checks whether the trunk contains the protected tip. A positive ancestry check prevents the lost evidence alert. A missing upstream never makes the local target branch a source of proof.

For a released reservation, reconciliation checks the current tip but can keep an earlier `trunk_oid` in the journal.
It skips `EvidenceRevalidated` only when both proofs are `ProtectedTipAncestor` with the same witness and only `trunk_oid` changes.
Git must confirm that the current tip descends from the stored proving commit.
A later rewrite uses that stored commit for comparison.
Retention maintenance, outstanding settlement and explicit release continue as before.

### Settlement

`build_plan` runs `complete_reconciliation_plan` (`src/reconcile.rs`) on every reconciliation: `board`, `check`, the post-Bash drift hook, the prepared gate, and the leading reconcile inside `release`. After merge extents are derived, `judge_live_integration` has judged each outstanding snapshot against its extent, and evidence is planned, `append_settlement_operations` walks every `Outstanding` reservation and asks `settlement_selection`. A selected reservation must also pass the [upstream confirmation](#upstream-confirmation):

```rust
fn settlement_selection(
    reservation: &Reservation,
    evidence: &IntegrationEvidenceStatus,
    actual_trunk: &JudgedTargetTip,
    merge_extent: &MergeExtent,
) -> SettlementSelection // Unchanged | Release(ReleaseDisposition)
```

Before asking, it skips any reservation for which `cover_is_missing(snapshot, covered_targets, id)` holds: its recorded target is a present non-trunk branch with no cover whose merge extent this pass observed at that branch's tip. A cover appended this pass counts from the next. `settlement_selection` receives `snapshot.target_for(id)` and the reservation's planned (or stored) merge extent. It releases only when `reservation::judge_integration(evidence, merge_extent)` returns `Integrated { trunk_oid, proof, witness }` and `trunk_oid` equals that resolved tip. The disposition follows the proof:

| `IntegrationProof` | `ReleaseDisposition` |
| --- | --- |
| `ProtectedTipAncestor` | `Integrated` |
| `ScopedPatchEquivalent` or `RewrittenWitnessAncestor` | `RewrittenIntegration(witness.resolve(trunk_oid))` |

After the selection, `TargetUpstreams::confirm_merge` must return `MergeConfirmation::Confirmed`. If it returns `Withheld`, the reservation stays `Outstanding` in this pass.

A settling reservation gets `EvidenceRevalidated { status }` followed by `Release`. Any earlier `EvidenceRevalidated` for that reservation in the same plan is dropped first. Settlement reads from replayed state plus this pass's evidence, so a crash between the two appends finishes on the next pass. Each settlement is reported as `ReconciledSettlement { reservation_id, disposition }` in `ReconciliationReport.settlements`. Alerts derive from post-settlement state, so a pass that settles raises no orphan alert for that reservation.

Two later steps can end reservations without a claim of integration.
Automatic orphan retirement requires a current cover for a present non-trunk target.
Without a cover, the stale scan must prove that the target adds no change to the trunk in the reserved or accepted files.
`append_orphan_retirements` retires an orphan as `RetiredOrphan` when its recorded merge extent proves nothing outstanding and its claim branch has no unmerged path. For a removed branch or a detached claim, `orphan_branch_work` compares the recorded head of the extent instead. Unmerged paths on the branch become the retained protection of the reservation. If Git gives no answer, the reservation stays and the next pass reads the branch again. Work on a branch other than the claim branch is not found. If the run did work, or its phase start was not in the target at the claim, the retirement also needs `confirm_merge`. Under `StaleScopeReleases::Observe` (a hand-run `board`, or claim capacity recovery at `maximum_reservations`), `append_stale_unchanged_releases` releases a stale reservation with a live holder as `UnchangedScopes { target_commit }` when `HolderScopeChanges` (`src/reservation/unchanged.rs`) finds no scope path changed between the holder and its judged target tip, and its merge extent protects no path in those scopes. The extent includes the unmerged paths on a claim branch that the holder left (`observe_left_work`). The target must also have the released work of an `Outstanding` reservation in all its `landing_scopes` (`target_has_released_work` in `src/reservation/phase_boundary/checkpoint.rs`). The same content is a proof. A protected commit with the content of the phase start has no work to land, so the reservation can end (List 6291). This is not a proof of the commit, which keeps its ref. In each other case, `prove_saved_work` accepts an ancestor, a scoped replay, or an older target commit from `discover_historical_integration_candidate`. Without a proof the reservation stays, and `ReconciliationReport::stale_unlanded` carries it as a `StaleUnlandedReservation`. `with_stale_unlanded_work` then adds a notice with the protected commit and the commands. Both skip a reservation the plan already releases and report through `ReconciledSettlement`. `append_stale_unchanged_releases` also skips a reservation that `TargetUpstreams::withholds` names. If the holder committed in the reserved scopes since the phase start, or if the phase start was not in the target at the claim (`target_holds_claimed_work`), it needs `confirm_merge` too, because the paths are unchanged only when the target contains that work.

A release with no later Git check (`ReleaseRevalidationSubject::None`) cancels each order that waits for the reservation. The pass then writes no successor comparison for it (`PredecessorEvidenceStanding::OrdersCancelled`). Earlier programs could write one after a release of the same pass. The replay ignores such a record (`SuccessorComparisonPredecessor::OrdersCancelled`), and a different proof subject stays an error (List 3093).

#### Upstream confirmation

The local copy of an upstream can be old. `TargetUpstreams` (`src/target_upstreams.rs`) therefore confirms the target branch before a reservation ends as merged. `append_settlement_operations`, `append_merged_run_endings`, `append_orphan_retirements` and `append_stale_unchanged_releases` call `confirm_merge`. `reconcile_with_open_ledger` also calls it for the reservation of a bare `release`, if `CARGO_BERTH_NO_REMOTE_READ` is not `1` and `remote_can_confirm_saved_work` (`src/unconfirmed_merge.rs`) returns true. Only the local target branch must then have the saved commit. The holder must have no uncommitted change of a file of the reservation. If the worktree has a `HEAD`, it must be the saved commit (List 6298):

| Target branch | Result of `confirm_merge` |
| --- | --- |
| No upstream (`LocalOnly`) | `Confirmed`. The branch goes into `local_only`. A remote branch without a fetch refspec is an upstream (`BranchUpstream::Unmapped`). |
| Upstream is a local branch | `Confirmed`. |
| Remote upstream that this call of `reconcile_with_open_ledger` fetched | `Confirmed`. |
| Remote upstream that this call of `reconcile_with_open_ledger` did not fetch | `Withheld`. The branch and the reservation go into `awaiting`. |
| No resolved branch judges the reservation | `Withheld`. |

`reconcile_with_open_ledger` fetches after its pass, without the journal lock. Under `TargetUpstreamReads::Allowed`, `read_awaited` calls `git::fetch_upstream` (`src/git/remote.rs`) once for each branch in `awaiting`, each on its own thread. If at least one fetch succeeds, one more pass runs with a fresh repository snapshot. That pass judges each reservation against the fetched commit. If no reservation waits, no fetch occurs.

`Allowed` applies to `claim`, a bare `release` and a `board` under `EngineAnswerOccasion::DirectInvocation`. All other callers use `Deferred`: `check`, `drift`, `sequence`, `retarget`, `renew`, `resolve`, a hook-run `board`, the terminal board refresh and `reconcile_for_claim_capacity`. The gate uses an empty `TargetUpstreams` and never fetches. These callers leave the reservation open when its target has a remote upstream.

`fetch_upstream` updates only the tracking ref of the branch. All remote reads in a pass share one limit of 5 seconds (`REMOTE_READ_DEADLINE` in `src/git/constants.rs`). A `release` can make two passes. Here, a pass is one call of `reconcile_with_open_ledger`. Each call starts its own `RemoteReadDeadline` at the first remote read. At the limit, `ChildProcess::wait` sends `SIGTERM` so that Git removes its lock files, then `SIGCONT` for a stopped Git, and `SIGKILL` 250 ms later. If the tracking ref is locked, `fetch_upstream` tries once more inside the same limit. `refuse_prompts` makes Git and `ssh` fail instead of a wait for a password: it adds `-oBatchMode=yes` to the `ssh` command that Git would use.

With `CARGO_BERTH_NO_REMOTE_READ=1`, `read_upstream` makes no fetch and returns `UnreadTargetReason::ReadsDisabled`. If the remote no longer has the branch, it returns `BranchMissing`; each other failure is `RemoteFailed`.

A failed fetch goes into `unread`, and the reservation stays open. `notices` gives one line for each failed fetch and for each branch in `local_only`. A hand-run `board`, `claim` and `release` add these lines to their answer; a terminal board prints them after it closes. `unconfirmed_merge` (`src/unconfirmed_merge.rs`) adds a line to a blocked `check` or `claim` when the local target branch contains the work and the local copy of the upstream does not, or when that copy does not exist. It adds no line when a requested file that the reservation blocks has an uncommitted or untracked change in the holder's worktree, or when the holder has no commit after its claim. For a checkpointed holder, the work is the protected tip, or the holder's head when the head descends from that tip. Two target branches have no upstream today: `cargo-liner-merges-integration` (cargo-liner) and `init/catalyst` (Hana).

`rebuild_settlement_retention` then clears and rebuilds the pass's retention-ref repairs and deletions, so one transaction never both updates and deletes the same ref. A settled or released reservation with no nonterminal dependent loses its ref. Otherwise the ref points at the `RewrittenIntegration` witness, or at the protected tip for other dispositions. A newly settled witness is not in the initial commit batch, so `RetentionCommitResolution::IncludeSettlementWitness` switches the post-append ref write to an unbatched `update_reservation_retention_refs`. The default `InitialObservation(ResolvedBatchCommitCandidates)` reuses the batch.

**Clean own extent.** `judge_integration` (`src/reservation/evidence.rs`) passes `Integrated` through only for an `Empty` merge extent. A `Protected` extent judges as `Outstanding { pending_paths }` whatever the evidence says, so integrated checkpoint work stays outstanding while any path in the reservation's share is dirty, untracked, or in the branch's unmerged diff against the target, including commits and edits made after the checkpoint. The share holds the observed paths the reservation's own scopes contain plus every observed path no sibling in its holder group contains; a path only a sibling claims does not hold it. A `NotDerived` or `Unavailable` extent judges as `ObjectUnknown` (or `TrunkRewritten`), so an orphan with no checkout to observe never settles. The judgment, the share split and their rules are in [parallel-phases.md](parallel-phases.md).

**Gate purposes.** `GateReconciliationPurpose::{PreparedDecision, CommittedAudit}` is passed by `src/gate/decision.rs` and `src/gate/audit.rs`. `PreparedDecision` projects actual-tip settlements with `RetainedReservationSet::with_pending_settlements(&operations)` before `observe_proposed_target` observes the proposed move of the trunk or a recorded target and builds constraints. The gate does not fetch, so its plan settles no reservation whose target has a remote upstream. `CommittedAudit` keeps the replayed lifecycles so a forced checkpoint still consumes its permit. Evidence against a proposed target never settles.

### Release verb

`release` reconciles first. An `IntegrationCheckpoint` uses `TargetUpstreamReads::Allowed`; the two explicit selections use `Deferred`, because they claim no merge. If the upstream read fails, the pass returns `OutputEnvelope::release_target_unread` with `TargetUnread { target, reason }`. The reservation stays open (`reservation_state` is `open`), and `release` returns exit code 8. If the command saved no checkpoint, the status is `target_unread`. Otherwise, the answer keeps the status of the saved checkpoint. A plain `release` can also prove a merge that the pass did not prove.
For a present non-trunk target, `require_release_cover` requires a cover at the tip in that proof. `release_operation_for_request` then rejects the append with `UnreadTargetUpstream` if `TargetUpstreams::awaits_read` names the judged branch. `release` drops the journal lock, calls `read_target` and tries once more. The same rules for status and exit code apply if this read fails. A reservation the reconcile pass settled answers `Released` with that disposition whatever the request. `ReleaseRequest.selection` is a `ReleaseSelection`: `IntegrationCheckpoint` for a bare `release`, `KeepWork(KeptWorkReason)` for `--keep-work --why`, or `Abandon(AbandonmentReason)` for `--abandon --why`. The two explicit selections skip every integration judgment below. `release_operation_for_request` appends `Release` with `KeptOnBranch(reason)` or `Abandoned(reason)`, source `Command`, and `ReleaseRetentionPlan::Preserve`, for an active or outstanding reservation; a released one is `AlreadyReleased`. For `IntegrationCheckpoint`: when the reservation's evidence is `Integrated` but `cover_is_missing` holds for it, `release` returns envelope status `outstanding` with payload `TargetUncovered { reservation_id, target }` and releases nothing. Otherwise it judges the checkpoint at the branch `IntegrationTarget::judging_branch` returns: the recorded target, or the repository trunk when that ref is missing. If the reconcile pass settled the requested reservation, the verb returns `Released { disposition, marker: AlreadyAbsent, session_mapping_publication }` with that reservation's alerts removed. Otherwise an outstanding reservation goes through `outstanding_operation`, which calls `judge_integration` against the share the leading reconcile just recorded. An `Integrated` judgment appends `EvidenceRevalidated` and then `Release` in one locked transaction (`CommittedActionValidation::AppendWithPrerequisites`), so a release after the merge answers `released` in one call. An `Outstanding` judgment answers `outstanding` (or `resnapshotted` when the holder's HEAD moved past the protected tip) and names the pending paths. A later bare call on a reservation that ended reports `AlreadySettled`. For an integration disposition, `released_evidence_plan` appends `EvidenceRevalidated`. For `Abandoned`, `RetiredOrphan`, `KeptOnBranch` and `UnchangedScopes` (`ReleaseRevalidationSubject::None`), the plan is `ReleasePlan::AlreadyEnded`: it appends nothing, and the answer has no evidence. A verified integration without a checkpoint also appends nothing. Its answer has the evidence that reconciliation recorded. If the target lost the integrated commit, the exit code is 2. A second explicit selection is refused as `AlreadyReleased`.

`ReleaseRetentionPlan` (`src/verb/release/mod.rs`) picks the ref action that runs after the append:

- `Preserve` when evidence is `ObjectUnknown`, or when an `Integrated` disposition's evidence carries a `Historical` witness.
- `RetainProtectedTip { reservation_id, protected_tip }` for ordinary checkpoints.
- `RetainIntegrationWitness { reservation_id, witness }` for `RewrittenIntegration`.

A repeated release after the witness has been collected therefore keeps later branch work intact.

For a `ProtectedTip` subject, including an outstanding checkpoint, `revalidate_proven_integration` tries a materialized `Historical` witness first, through `RewrittenIntegrationTrunkCommit::revalidate_ancestry`. A reachable witness yields `Integrated { trunk_oid: current judging-branch tip, RewrittenWitnessAncestor, same witness }`. `ObjectUnknown` stays unknown. Only `TrunkRewritten` falls back to the `PriorIntegrationStatus::Proven` current-tip replay. `integrated_release_operation` (reached only through an `Integrated` judgment, so the extent is `Empty`) maps `EvaluatedTrunk` to `Integrated` with `RetainProtectedTip`, and `Historical(w)` to `RewrittenIntegration(w)` with `RetainIntegrationWitness`.

### Integration witness distinct from evaluated trunk

`src/reservation/lifecycle.rs`:

```rust
#[serde(tag = "kind", content = "commit", rename_all = "snake_case")]
pub(crate) enum IntegrationWitness {
    #[default] EvaluatedTrunk,
    Historical(RewrittenIntegrationTrunkCommit),
}
impl IntegrationWitness {
    pub(crate) fn resolve(&self, evaluated_trunk: &GitObjectId) -> RewrittenIntegrationTrunkCommit;
}

pub(crate) enum IntegrationEvidenceStatus {
    Integrated { trunk_oid: GitObjectId, #[serde(default)] proof: IntegrationProof,
                 #[serde(default)] witness: IntegrationWitness },
    TrunkRewritten, NotIntegrated, ObjectUnknown, ..
}

impl RewrittenIntegrationTrunkCommit {
    pub(crate) fn revalidate_ancestry(
        &self, trunk: &GitObjectId, reachability: impl FnOnce(&GitObjectId) -> Reachability,
    ) -> IntegrationEvidenceStatus;
}
```

`trunk_oid` always names the judged-branch tip the evidence was evaluated against, and `witness` names the commit that contains the work. `IntegrationProof::RewrittenWitnessAncestor` (wire `rewritten_witness_ancestor`) means the judged branch contains the witness. It makes no claim about the original checkpoint. `revalidate_ancestry` issues one ancestry query and maps `Ancestor` to `Integrated { trunk, RewrittenWitnessAncestor, Historical(self) }`, `NotAncestor` to `TrunkRewritten`, and `ObjectUnknown` to `ObjectUnknown`. It never runs the scoped replay.

A released `RewrittenIntegration` reservation revalidates only through that ancestry query, in `observe_released_repository_evidence` (`src/reconcile.rs`) and in `released_evidence_plan`. In `apply_release`, replaying a `RewrittenIntegration` release keeps any existing `Integrated` status. If no `Integrated` status exists, it creates `Integrated { witness, RewrittenWitnessAncestor, Historical(witness) }`. It also advances the proof-subject revision.

Ordinary observations in `src/reservation/evidence.rs` always construct `EvaluatedTrunk`. A `Historical` witness enters evidence only through candidate certification (below) or witness revalidation.

**Successors.** `PredecessorEvidenceStanding::of` selects `SuccessorIncorporationSubject::CheckpointTip(tip)` for outstanding reservations and ordinary releases, and `RewrittenIntegrationWitness(commit)` for `RewrittenIntegration` releases. Only `CheckpointTip` enters scoped comparison. A successor whose ancestry contains the witness is fulfilled. A successor that holds only equivalent content, without the witness commit, keeps holding.

### Rewrite capture in the committed hook

`evaluate_reference_transaction` (`src/gate/reference_transaction.rs`) calls `rewrite::branch_rewrites` only in the `Committed` phase. A `BranchRewrite { reference, previous, proposed }` is a local branch update whose previous tip is not an ancestor of the proposed one.

Apply-backend rebases commit with a zero previous OID. `apply_rebase_previous_tip` (`src/gate/rewrite.rs`) recovers the previous tip only when `rebase-apply/rewritten` exists:

- **Stopped rebase** (`rebase-apply/onto` present): the tip comes from `orig-head` when `head-name` names this branch. `detached HEAD` or another branch skips the update. A `head-name` outside `refs/heads/` is an error.
- **Uninterrupted rebase**: the tip is `<ref>@{1}`, after checking that `<ref>@{0}` equals the proposed tip.

In both cases every map `old` commit must be an ancestor of the recovered tip, or capture fails.

`capture_branch_rewrites` reads the operation's map and base once through `read_rewrite_map`, which returns `RewriteBase`:

| Situation | `RewriteBase` | Pairs |
| --- | --- | --- |
| `rebase-merge/rewritten-list`, or stopped apply with `onto` | `RebaseOnto(onto)` | the map |
| `rebase-apply/rewritten` without `onto` | `RecordedDestinations` | the map |
| no map (amend, reset) | `TipReplacement` | `previous → proposed` per rewrite |

Created commits per branch come from `capture_rewrite_created_commits`, which runs `git --git-dir=<canonical admin dir> rev-list --ignore-missing <new> --not [onto] <pair.olds> <previous>`. Under `RecordedDestinations` the result is filtered to map destinations. `RewriteCreatedCommits::branch_pairs` keeps only pairs whose destination this branch created. Every event is computed before any marker is written, so a capture failure surfaces as a hook error, git completes the ref update, and no marker exists.

**Pending branch-rewrite marker** (`src/gate/permit.rs`). Markers live in the common git dir under the shared `cargo-berth-pending-bypass-<uuid>.json` naming and create-and-fsync protocol. The payload is the untagged `PendingReconciliationMarker::{BranchRewrite, EnvironmentBypass}`, and a rewrite marker carries `kind: "branch_rewrite"`:

```rust
pub(crate) struct PendingBranchRewrite {
    kind: BranchRewriteMarkerKind,
    pub(crate) pairs: Vec<RewriteMapPair>,
    pub(crate) worktree_administrative_directory: PathBuf,
    pub(crate) new_tips: Vec<GitObjectId>,              // optional on the wire
    pub(crate) created_commits: Vec<GitObjectId>,
    pub(crate) completed_subjects: Vec<CompletedRewriteSubject>, // optional on the wire
}
```

`pending_environment_bypass_count` and bypass import skip any payload whose `kind` is `branch_rewrite`, so rewrite markers never count, audit, or notify as bypasses.

**Active reservations** re-anchor in the same hook invocation from the in-memory `BranchRewriteEvent`s. `reanchor_rewritten_phases` runs its own reconciliation transaction and appends `Resnapshot { Active { claim_snapshot } }` for each `Active` reservation claimed on the rewritten branch. When no map pair touches the old phase, `active_phase_anchor` uses the patch-position anchor `git::rewritten_phase_anchor`. Otherwise it needs `map_phase_interval` to return `Mapped` and scoped replay against `MappedDestinations` to return `Equivalent`. Any other result keeps the old anchor.

### Outstanding re-anchoring from the marker

`prepare_rewrite_reconciliation(worktree_context, ledger, berth_config) -> RewriteReconciliationPreflight` runs before the ledger lock in ordinary reconciliation, the prepared gate, and the committed audit. A `release` puts the reservation that it names first (`requested`), because it judges that reservation at once. `import_rewrites` reads all markers for that reservation, and then all markers again for the other reservations. A marker is complete when no reservation waits at it or at an earlier marker. The preflight reads the folded reservation set lock-free with `Ledger::read_validated_journal`, which reads at most three times on `ProjectionError::CacheAhead` and reads again when a compaction replaced the journal. It skips a marker only when `git::WorktreeOperation::observe` on its `worktree_administrative_directory` returns `Rebase` (`rebase-merge` or `rebase-apply`). It still reads the pairs of a skipped marker, so the newest commit of that rewrite gets a ref (`unmoved_rewritten_commits`). The same observation type serves drift and enrollment, which defer for every pending operation; a pending merge, cherry-pick, or revert does not defer branch-rewrite reconciliation. A completed `--no-commit` cherry-pick or revert leaves no pending marker and is read by drift as this worktree's edit. For each remaining marker and each `Outstanding` reservation not listed in `completed_subjects` at its current proof-subject revision, the preflight does the following:

1. `gate::rewritten_first_parent_history` reads each new tip. `rewrite_judgment_history` saves the range of each candidate checkpoint. For each marker, `PendingRewrite::candidate` uses the current start and tip. If the range excludes all old commits of the marker, the result is `NotMapped`. Otherwise, `gate::rewrite_phase_commits` reads the phase in Git order. This includes a new range after a checkpoint move. If Git cannot read the phase, the result is `HistoryUnavailable`.
2. `rewrite_map::map_phase_interval(pairs, old_phase, new_history, created)` returns `PhaseRewriteMapping::{Mapped(MappedPhaseInterval { phase_start_head, protected_tip, destinations }), Refused}`. Created commits that are not pair destinations and sit directly below the first destination are absorbed into the interval (split commits), and the base walks down past them.
3. Preflight resolves each reservation's recorded target tip once per distinct branch. `mapped_phase_key` charges the comparison to that tip. If the budget has no comparison left, the move waits. `rewritten_checkpoint` then reads the new files, and only after that does `compare_mapped_phase` run. A rewrite that cannot move thus does not use the comparison of the target. `stopped_phase_outcome` compares such a rewrite with its own budget (`stopped_budget`), which also has one comparison for each target. This comparison starts at most 4 Git processes in each pass with such a rewrite, and more only for accepted files ([hook-cost.md](hook-cost.md#the-cost-of-a-stopped-rewrite)). `compare_mapped_phase` runs scoped replay with `ScopedPatchTargetHistory::MappedDestinations { commits }`. The replay uses the scopes without the accepted files, and `git::rewritten_accepted_files` then examines each accepted file. The mapped variant skips `target_scoped_change_position`: an empty destination list is `Unproven`, and a non-empty one is `Contiguous`. Shared-history and protected-change queries still run.
4. `Equivalent` appends `Resnapshot { Outstanding { protected_tip, trunk_oid, phase_start_head: Some(..), accepted_files } }`, where `trunk_oid` is the reservation target's tip. `accepted_files` names each file of the rewritten commits that the reservation does not hold (`phase_boundary::rewritten_checkpoint`). A commit of only sibling reservations does not count (`sibling_commits`). These are reservations of the same worktree that did not end. For each file of the commit, one of them holds the file and protects the commit. A commit that also has a file of this reservation, or a file without such a sibling, counts with all its files. `commits_protected_by` compares each version of the new commit with the phase of the sibling (`RewrittenPhase::versions`). A version is the new commit, one of its old commits, or the same work before or after another pending marker, because each reservation reads the markers at its own speed. For an active sibling, it compares only the new commit and its old commits. It starts one `rev-list` for each sibling that holds such a file. After the release, an amend or a squash can add a file that the reservation does not hold. A rebase can also put a later commit below the mapped interval. `rewrite_map::rewritten_commits` gives the created commits with their old commits. `gate::rewrite_commits_after` keeps those below the interval with work that was not below the old phase start. If such a commit counts and changed a file that the reservation does not hold and that is not from the target, the record names the file, and `phase_start_head` is the first parent of the oldest such commit. The range then contains each commit above it, so the target must also have the reserved files of those commits. A root commit has no parent. The record names its files, but the start does not move below it. If Git gives no answer, the budget is used, or a file name is not valid, the move waits: the old tip stays protected, and the marker stays. A later pass tries again. If `rewritten_checkpoint` refuses, the wait can stay until a person corrects the cause. `Different` records a `CompletedRewriteSubject`, also when `rewritten_checkpoint` refused. Such a rewrite does not have all the protected work, so no checkpoint can accept it, and its reservation does not wait. `Unavailable`, `HistoricalEvidenceUnavailable`, a budget deferral, unreadable history, or an unreadable target tip defers the subject and keeps the marker with its progress.

A file name that is not valid makes the move wait in each later pass. A claim of the same worktree whose start commit Git does not have can do the same.

- The wait stops only its own reservation. In each pass with a rewrite that such a cause stops (`stopped_rewrites`), `evaluate_reservation` makes no scoped comparison of the old commits. After a squash of them, an ordinary pass alone thus does not end the reservation. But the gate of a trunk update compares them and records the result, and the next pass can then end the reservation. An explicit `release <id>` has its own check and can end it. The new commit then keeps its ref, `kept-work/<id>/<commit>`. If the target gets the old commits themselves, ancestry still ends the reservation in each pass. All other reservations of the target settle as usual.
- The new commit gets a ref below `heads/<id>/` (`rewritten_commits`), also when no record names it. Each pass writes this ref before it plans an end. A rewrite that waits for the comparison of its target also gets the ref. The same is true if its history is unreadable, or if a rebase is in progress in its worktree.
- In a chain of pending rewrites, only the newest commit gets the ref. For example, one marker has `P → X1` and a later one has `X1 → Y`. The ref then holds `Y`.
- A user can amend a protected commit again after the first marker moves the checkpoint. The pass finds the second marker through the old protected tips (`replaced_protected_tips`) and their phases. An amend of a commit in a pending rewrite uses the new commits of the earlier marker. An amend of a refused rewrite uses the reservation refs (`held_commits`) and their history.
- A rewrite can drop the last commit of the phase. The pass finds the new commit through the other commits of the phase. `RewritePhase::read_all` walks each phase from its unread tips to commits that its start reaches, even after a merge of target work.
- The walk skips missing tips. A missing start or a failed walk leaves that phase with its recorded tips, held commits and commits the pass already judged. Other phases continue. If the repository requires Git, the pass retries each phase separately only after a shared Git read fails.
- A parent that is not older than its child can cause extra refs. A merge from below a missing ancestor of the phase start can also cause extra refs.
- A missing phase start, a missing tip or an unreadable range can leave a new commit without a ref. The pass can miss a rewrite that drops the last commit or an amend below a ref. The waiting marker does not keep the reservation open. If Git can read the target history and the target has the protected tip, the reservation can end in that pass. A stale reservation can also end when the target has the same content in its scopes. If the target history contains the missing phase start, Git usually cannot read that history, and all reservations of that target stay open. A commit-graph file or a shallow boundary can let Git read it. After the end, a later pass can delete the marker without a `cargo-berth` ref for the new commit. A branch on that commit still holds it.
- If Git refuses the ref, this reservation stays open. The prepared gate permits the update if no other rule stops it. The command names the reservation, the lock file and the step that removes the lock. A `release` of this reservation stops with an error. A `resolve` that ends it also stops. `resolve <id> --rehome` and the answer to an incursion continue. The pass saves finished comparisons in `completed_subjects`. The next pass tries the ref again and can compare another reservation for the same target. After a split, the last matching pair can name a different commit from the mapped tip. If Git refuses the ref for that reservation, the pass omits that result. The next pass compares that subject again to recover the tip. If this marker comes first in path order, another reservation for the same target can wait until the lock clears. A new HEAD without a record has no marker. The next pass tries its ref again only while HEAD is at that commit or at a later commit on it.
- The pass keeps all markers, including the markers of later rewrites. Each pass reads the pending markers. The edit hook cannot use its short check.
- A new amend that corrects the name does not end the wait, because the first marker still names the old commit.

If neither HEAD nor the protected tip contains the other, `release <id>` names the cause and the next command (`waiting_rewrite_notice`):

- For a wait that a later pass can end, it says to run `release <id>` again. It does not tell the user to move commits. If the next release gives the same message with the same protected tip, Git cannot compare the commits, so the message also names `release <id> --keep-work --why <why>`.
- For a file name, it names the file and the ref that keeps the new commit. The user first keeps a branch on HEAD. Then the user puts the commits directly on the protected tip with a different file name and runs `release <id>` again. As an alternative, `release <id> --keep-work --why <why>` ends the reservation and keeps the work.
- If Git cannot read the history of the rewrite, there is no such notice. `separate_head_notice` names HEAD, the protected tip and the next command. It first says to keep a branch on HEAD. The same is true for a rewrite that does not have all the protected work.

Under the lock, `RewriteReconciliationPreflight::project` checks each `RewriteSubjectValidation { reservation_id, subject }` against the locked replay and then applies accepted resnapshots with `with_pending_resnapshots`, before repository observation. A changed subject rejects the transaction without appending, and `retry_rewrite_reconciliation` retries the whole attempt up to three times. Retention refs move to the accepted tips, and markers are rewritten (`update_branch_rewrite_markers`, temp file plus rename) or deleted (`delete_branch_rewrite_markers`), only in the committed action after the append succeeds.

Deferred subjects stay conservative in the gate. `DeferredRewriteIntegrationSubject.rewritten_tips` follows later markers (`follow_rewrite`), and `GateReconciliation::deferred_rewrite_enters` counts the reservation as entering the proposed target when any nominated destination becomes reachable, so ordering holds still apply.

In the committed hook, `GateReconciliation::into_committed_hook_action(additional_operations)` keeps only `Resnapshot` and the four scoped-verdict and attempt records. It appends no evidence or lifecycle operations. `CommittedHookReconciliationAction::commit` repairs refs for outstanding resnapshot tips and publishes marker progress.

`ReservationSnapshot::Outstanding.phase_start_head` is optional on the wire. Replay converts it into `PhaseStartHeadUpdate::{Preserve, Replace}`: a missing value, as in legacy records or `release`'s own resnapshot, keeps the baseline. A resnapshot advances `IntegrationProofSubjectRevision`, which clears retained verdicts.

### Historical trunk candidate

When the protected tip is not an ancestor of the judged branch's tip, the admitted scoped evaluation for a reservation is `evaluate_reservation_scoped_integration`, which calls:

```rust
fn evaluate_historical_then_current_trunk(
    target: &GitObjectId,
    discover: impl FnOnce() -> HistoricalIntegrationCandidateDiscovery,
    compare: impl FnMut(&GitObjectId) -> ScopedPatchComparison,
) -> ScopedPatchIntegrationEvaluation
```

1. `git::discover_historical_integration_candidate` in `src/git/patch.rs` finds a candidate.
   `phase_equivalent_commits` reads the matches on the target with `rev-list --cherry-mark --left-right --right-only --no-merges <tip>...<target> ^<phase_start>`.
   `PhaseStartTargetFirstParentHistories::earliest_containing_matches` in `src/git/reachability.rs` walks the first-parent chain from the oldest commit after the phase start.
   It nominates the first commit whose ancestry includes every match, including matches from merge parents.
   The walk reuses the reconciliation graph for the same target. Otherwise it reads one `target_commit_history`.
   Discovery returns `Nominated(GitObjectId)` or `NoMatch`. A missing parent link or a match the walk cannot locate gives `Unavailable`.
2. `compare_scoped_patch` checks the whole phase against the candidate first.
   After a refusal, it can check each part that the candidate does not already contain.
   Git must reproduce each separating merge in the reserved files.
   Either proof gives `Equivalent(IntegrationWitness::Historical(candidate))`.
3. Without a historical proof, reconciliation runs the same comparison against the current tip.
   If it returns `Different` after discovery or certification returned `Unavailable`, the result is `HistoricalEvidenceUnavailable`.
   All other results map directly.

See [Lifecycle and git evidence](worktree-coordination.md#lifecycle-and-git-evidence) for the rules that separate parts.

`src/reservation/evidence.rs` defines `ScopedPatchIntegrationEvaluation::{Equivalent(IntegrationWitness), Different, HistoricalEvidenceUnavailable, Unavailable}`.
`ReconciliationScopedPatchEvaluationBudget` caches this value under `ScopedPatchEvaluationKey { phase_start_head, protected_tip, target_trunk, scopes, destination }`.
Only `target_trunk`, the observed tip of the judged branch, controls admission.
All three steps share one admission per observed tip. Duplicate subjects reuse the historical witness.
`ScopedPatchComparisonDestination::{Trunk, Mapped { tip, destinations }}` gives mapped comparisons separate cache entries.
They use the same slot for the observed tip. A mapped tip never controls admission.

`scoped_patch_journal_update` records `HistoricalEvidenceUnavailable` as `ScopedPatchComparisonAttempted`. It stores no refusal in this case.
For a positive verdict it records `ScopedPatchEquivalenceChecked` with the witness.

The position check applies to the whole phase and to each part that needs replay.
`target_scoped_change_position` uses `git log --first-parent` to find commits that changed protected paths.
A parallel `git rev-list --cherry-mark --left-right` finds equivalent patches.
For two or more scoped target commits that include a merge, `git rev-list --parents` finds which merge brought each commit.
Otherwise the marks identify the target commits.

The check ignores target commits that the tip of the range contains.
It also ignores target merges if that tip contains every parent after the first.
The remaining commits that brought the work of that range must follow each other.
The check keeps all commits if none would remain or no protected patch needs a separate copy.
It also keeps all commits for a rename inside the reservation or a coverage replay that finds a change or conflict.
In these cases the check counts scoped holder merges as unmatched work.
`--cherry-mark` can omit a merge whose affected files match one parent. This is an omitted merge.
Git still lists it if the only matching parent is an excluded commit outside the merge bases and named boundaries.
The first position check counts each omitted merge as a copy.
A phase merge has a parent after the first that the protected tip reaches and the phase start does not.
A phase merge with manual edits also counts, and replay from the phase start protects each net change.
Both steps below require coverage without a change or conflict.

1. After `Separated`, exclude omitted merges that brought no known copy and compute the position again.
   This step needs a known patch copy or a phase merge.
   If a fast-forward now proves the position, keep that proof.
2. After an initial or new `Unproven`, remove phase merges from the unmatched target commits and compute the position again.
   For example, Git lists a clean phase merge as unmatched after main edits another line of the same file.
   This step requires no unmatched protected commit.
   cargo-berth checks for lost restorations only if this step gives `Contiguous`.
   A shared main commit and a phase commit outside the first-parent line of main must both change the reserved file.
   A phase merge changes a file if the result differs from any parent.
   When the holder merges main, Git can list an additional file against the second parent.
   The same can happen when the holder merges two holder branches.
   The extra check can only cause a refusal.
   The file must match at the phase start and the protected tip.
   cargo-berth replays the protected tip from each shared first-parent commit that changed a restored file.
   If the check finds a missing restoration or an unresolved conflict, it returns `Separated` and skips the check of separate files.
   If the check cannot compare the files, the comparison gives `Unavailable`.
   If the position stays `Unproven`, the check still examines separate files after a successful replay.

The copies must still follow each other. Replay from the phase start must still pass.
Ancestry proves a reachable protected tip before replay.
Otherwise, a failed replay gives `Unavailable` before any position can give a verdict or start a proof by parts.
Comparisons print nothing. Only `release` names `git merge-tree` or `git diff` when that command fails and prevents a verdict.
Run `cargo-berth release <id>` again.
If the same command fails again, run `cargo-berth release <id> --keep-work --why 'Keep the saved work'`.
This ends the reservation and keeps the work.

Main can merge the first phase commit and include the text of the second phase commit in a commit with a different patch.
If main has another unmatched commit in the same file, the check cannot identify the commit with that text.
It then gives a false refusal (`Different`).

If main merges the holder commit, reverts a line and restores it through a later merge, the result is `Equivalent`.
Main reaches the holder commit and the target tip contains the line.
If both merges bring patch copies, the result stays `Different`.
Main never reaches the holder commit, and the direct revert separates the two copies.

The check can miss a copy through another branch.
For example, branch Y merges the holder commit and then changes the same file.
Main merges Y. The protected tip does not reach the tip of Y, so the check sees no known copy.
An unrelated omitted merge can then cause a refusal.
A fast-forward can also give a false refusal.
Main takes the holder commit by fast-forward and edits another line of the same file.
An unrelated merge of that file then separates the apparent copies across the direct edit.
The fast-forward supplies no later merge parent to prove the copy.

Main can edit a file, merge a phase commit, edit the file again and merge a second phase commit.
If Git lists both merges as unmatched, the direct edit separates them after the check counts them.
This can give a false refusal even when the target contains both changes.
Main can also discard a restoration by hand in a merge or undo it after a clean merge.
A different proof can still accept either loss.

For example, the holder restores file `f` and edits file `g`.
Main merges the work and repeats the earlier edit of `f`.
These four histories can avoid the restoration check.

1. A later unrelated merge edits `g`. Git omits the merge from the patch list, so the first check counts it as a copy.
   The new target can therefore pass after the previous target failed.
2. The shared main commit that changed `f` also edited `g`. That commit alone can prove the position.
3. Main changes `f`. The holder edits `g`, merges main and restores the old text of `f` by hand.
   The holder then commits a change outside the reservation.
   Main merges the holder's merge commit and puts its own text back in `f`. Main makes no independent edit of `g`.
   Only `g` has a net change. Git can omit the main merge because it matches the holder in `g`.
   The first check counts the merge as a copy. The comparison returns `Equivalent` despite the loss in `f`.
4. Two unmatched phase merges bring changes to different files. A direct edit between them prevents a single interval.
   The position stays `Unproven`, but separate files can prove the phase.

The check also misses a restoration that main took by fast-forward if no phase commit outside that line changed the file.
A net change elsewhere in the same file excludes the file.
The target log obeys `diff.ignoreSubmodules`, so it can omit a submodule change that the phase log lists with `--ignore-submodules=none`.
Replay keeps the complete text conflict from main, so one changed line can hide the loss of a block.
If main does not reach a holder merge of main, the parts can still prove the work after the whole phase fails.

Coverage runs if the first check would ignore a shared target commit or exclude a holder merge from unmatched work.
It also runs before the check excludes an omitted merge or counts an unmatched phase merge.
One comparison runs it at most once.
It skips protected renames.
It can run even when the replay from the phase start already reports missing work.
It costs up to two extra Git processes. `git merge-tree` merges the protected tip into the target without `--merge-base`.
Git selects the real merge base. `git diff` compares the result with the target across all reservation scopes.
If this replay returns `Contained`, one `git rev-list --full-history` process lists scoped commits on the holder's branch since the phase start.
The check uses the existing target log to exclude commits on the target's first-parent line.
It keeps commits from merged branches because the target can retain a copy even after it merges a revert.
Git replays from each listed commit at a cost of up to two processes per commit.
The check stops at the first result other than `Contained`.
If Git fails, exceeds its time limit or gives unreadable output, cargo-berth stores no verdict for that comparison.
The reservation stays open and the next pass repeats the check.
For N listed commits, coverage adds up to `2 + 1 + 2N` processes per comparison.
N has no limit.
One evaluation can compare the historical candidate and then the current target.
If each list has N commits, coverage adds up to `2 × (2 + 1 + 2N)` processes.
Each comparison can also start one `git rev-list --parents`, even without a copy.
One evaluation can start up to two extra `git rev-list` processes to identify phase merges ([hook-cost.md](hook-cost.md#the-cost-of-finding-phase-merges)).

A conflict that the holder resolved earlier does not by itself make the check keep all commits.

A check that keeps all commits can still accept incomplete work.
Main can immediately copy the other work and miss a line the holder kept or restored.
One intervening commit can give the same result if the shared main commit also changed a file of the work.
`resolve --integrated-as` then accepts the state.
Automatic release keeps the reservation while a merge of the holder's current branch still changes a reserved file.
After the holder resets its branch to main, automatic release can also accept this state.
Automatic release can also accept this state when the worktree is at main and the holder deleted or renamed the claim branch or claimed with a detached `HEAD`.
The reservation then ends, and the commit with the line stays in a saved ref ([Kept commits](worktree-coordination.md#kept-commits)).
If main itself removed the line while merging the holder, the next merge cannot detect that loss.
An edit can also escape the comparison when a holder rename makes replay follow another file outside the reservation.
`resolve --integrated-as` then accepts the state.
Automatic release keeps the reservation while its merge extent names the new path outside the reservation.
If another open reservation of the holder covers that path, automatic release can also accept this state.
The reservation then ends, and the commit with the edit stays in a saved ref.
The check can also accept the work if the holder amends a commit to remove a part after main copied that commit.
In that case the target keeps the removed part.
Main can take a commit by fast-forward and its revert by fast-forward or a merge with `--no-ff`, directly or through another branch.
Main then copies the commit again.
The replay and the position check accept the text, because main made the last decision.
Even with all target commits, both release paths can accept text that main copied before the holder removed it in a later commit.
The copies can follow each other or have one commit between them.
This can happen without shared history or when one merge on main brought only part of the work.
If the holder removed a complete file change, a saved ref keeps the commit.

If replay finds no change but the position remains unclear, `separate_paths_position` can locate each file separately.
It reuses the original history and the exclusions of shared history. It finds the copies of each file separately.
A file with one target commit needs no further read.
One `git log` reads patches for all files with repeated changes.
The modes, status and hunks must match. Line numbers do not count.
The combined positions must still be consecutive.
`Reservation::landing_scopes` includes accepted files. For a mapped rebase,
`git::rewritten_accepted_files` checks them separately ([phase-reservations.md](phase-reservations.md)).

### Journal and wire compatibility

| Record or type | Addition | Absent means |
| --- | --- | --- |
| `IntegrationEvidenceStatus::Integrated` | `witness` | `evaluated_trunk` |
| `IntegrationProof` | `rewritten_witness_ancestor` | (older proofs default `protected_tip_ancestor`) |
| `scoped_patch_equivalence_checked` | `witness`, `evaluator_version`, `position_rules` | `evaluated_trunk`, `legacy`, `all_commits` |
| `successor_scoped_patch_equivalence_checked` | `evaluator_version`, `position_rules` | `legacy`, `all_commits` |
| `ReservationSnapshot::Outstanding` | `phase_start_head` | preserve baseline |
| `checkpoint` | `accepted_files` | the checkpoint contains no file outside the scopes of the reservation, or an older program wrote the record |
| `ReservationSnapshot::Outstanding` | `accepted_files` | each file of the new tip outside the scopes is already in an earlier record, or the new tip has no such file. An older program did not write this field. A program before List 6281 part 2 did not write it for a rewrite. An absent list in such a record does not prove this |
| Board orphan `resolution` | `recover_with_trunk { recovery }` | legacy `recover { flag }` still decodes |

New verdicts use `historical_candidate` and `shared_history`.
Both caches keep the evaluator version and the position rules through compaction.
Lookup reuses positive verdicts.
The restoration check changes neither version nor position rules.
An earlier positive verdict can still prove an open reservation even if a new comparison would find a loss.
It retries a refusal for the same subject and target if the evaluator version or position rules differ from the current rules.
Proof in parts has no separate rules value.
For the same protected work, reconciliation reuses a refusal that an earlier program version stored under the current rules.
The refusal stays until the target moves or you run `release` explicitly.
Reconciliation checks that Git still has the protected tip before it uses a saved refusal. A positive verdict keeps its witness.
For the same protected work, the successor check uses the waiting worktree's `HEAD` as its target.
It reuses the refusal until that `HEAD` moves, even if main moves.
The new verdict takes precedence in either journal order.
The target cache also keeps the witness so delayed settlement can release at the historical commit.

The generated contract defines `integration_witness`, `scoped_patch_evaluator_version` and `scoped_patch_position_rules`.
See [json-contract.md](json-contract.md).

### Orphan notice

`OrphanResolutionAction::new(&OrphanedOutstandingAlert, &JudgedTargetTip)` (`src/alert.rs`) uses the already-observed tip of the orphan's judged branch and the alert's `OrphanIntegrationEvidence`, which reconciliation derives from the same snapshot row (`Outstanding` with `Integrated { trunk_oid, witness }` becomes `Proven(witness.resolve(trunk_oid))`, anything else `Unproven`). `judge_live_integration` leaves an orphaned snapshot's `integration_status` as committed-work evidence computed it, so landed work arrives as `Proven` even though the orphan's unavailable extent keeps its journal judgment at `object_unknown`:

- `Recover(LostEvidenceRecovery::VerifyResolvedTrunk { trunk_oid, .. })`, for `Proven(commit)`, names that carrying commit and offers `resolve <id> --recovered` and `resolve <id> --integrated-as <commit>`.
- `Recover(NameCarryingTrunkCommit { trunk_oid, .. })`, for `Unproven` with a resolved tip, offers `--recovered`, `--retire-orphan --why <reason>`, and `--abandon --why <reason>`, and states that `trunk_oid` does not contain the protected tip. That tip is never offered as the `--integrated-as` argument, because it does not carry the work.
- `Recover(ResolveTrunkFirst { .. })`, for an `ObjectUnknown` tip, offers `--recovered` and says the branch must resolve before an integration commit can be named.
- `RetireOrAbandon` (verdict `CommitUnavailable`) offers `--retire-orphan --why <reason>` and `--abandon --why <reason>`.

`src/board/rows.rs` passes `|id| report.target_for(id).clone()` into `board_alerts(.., target_for)`, so each orphan's action uses its own judged tip. `alert::for_lost_integration_evidence` takes the same per-reservation tip. The wire adapter `BoardOrphanResolutionAction::{Recover { flag }, RetireOrAbandon { flags }, RecoverWithTrunk { recovery }}` (`src/board/alerts.rs`) emits `RecoverWithTrunk` for new alerts. SessionStart and post-tool notices render through the board model to `board_alert_detail`. `src/output.rs` has no orphan renderer.

Hook notices route these alerts through `AlertRouting` (`src/alert.rs`), built by `ReconciliationReport::alert_routing` from each reservation's journal-actor worktree and its observed liveness. A `PostToolUse` drift carries only alerts the invoking worktree holds; a `SessionStart` board's notice blocks add alerts no live worktree holds, so a lost-evidence or orphan alert whose holder is gone still reaches a session. An outstanding incursion takes the same route by its entering reservation; without a live holder it is a notice, not a stop. Hand-run verbs and the post-commit drift keep every alert.

## Invariants

- Release requires proof that the work reached the judged branch.
  Settlement at a present non-trunk target waits for that branch's cover.
  A rewrite map, a cherry-mark match, or a nominated candidate only identifies a possible location.
  Scoped replay must prove that the target contains the whole `phase_start_head..protected_tip` or each part that ancestry does not already prove.
  For proof in parts, Git must also reproduce each separating merge in the reserved files.
  Any path in the reservation's own merge extent blocks release.
- Only ordinary reconciliation settles. The committed hook appends no evidence or lifecycle records, and evidence against a proposed target never settles. Settlement requires `trunk_oid ==` the judged branch's actual tip.
- Reconciliation ends a reservation whose target has a remote upstream as merged only after the same command fetched that upstream. A failed fetch keeps it open. `resolve --integrated-as` does not fetch and reads the local copy of the upstream.
- `trunk_oid` is always the evaluated tip of the judged branch, and the released commit always comes from `witness.resolve(trunk_oid)`. Code must never read the witness from `trunk_oid` directly.
- Witness revalidation is ancestry only. A released `RewrittenIntegration` never reaches scoped replay, and only `CheckpointTip` successor subjects enter scoped comparison. Ancestry alone keeps the witness valid. Thus `recovery::verify_integration_commit_carries_work` runs `integration_status` against the named commit before `resolve --integrated-as` records it. It accepts a commit that contains the protected tip. It also accepts a commit with an equivalent of its scoped changes and of the changes in its accepted files. It refuses each other commit.
- Replay performs no git writes. Retention refs move, and rewrite markers are rewritten or deleted, only in the committed action after the append succeeds. A failed append leaves the old ref and the marker.
- Rewrite consumers use the `created_commits` and pairs stored at capture. They never reconstruct them from current refs. No consumer may assume hook stdin carries the previous tip.
- Proposed-target projection and lifecycle rules are chosen by `GateReconciliationPurpose`. `CommittedAudit` must not project settlements.
- Git work stays bounded at one cold scoped admission per observed target tip per pass. Historical discovery, certification, current-tip replay, and mapped rewrite acceptance all share that slot.
- A historical proof that could not be evaluated is never journalled as a negative verdict. It stays retryable.
- Older journal records and pending markers decode and replay unchanged. New fields are optional, and an absent field means preserve or legacy. Bytes under `tests/fixtures/reader_compat` stay unchanged.
- Rebase settlement adds variants and fields to the wire contract. `output-contract.json` matches the generator byte for byte.

## Calibration and gotchas

- If the target has no remote upstream, settlement can happen in the prepared gate or the drift hook before `board` runs. If it has one, only a hand-run `board`, a `claim` or a `release` settles. Thus "a rerun appends nothing" counts from whichever pass settled. A release loop expects `released` on the settling call.
- Every journal append republishes the session mapping, so a settled reservation's mapping entry disappears. Stale-mapping fixtures must restore stale bytes after the last append.
- Projecting settlement in the committed audit silently drops forced-permit consumption, because `entering_reservations` in `src/gate/decision.rs` filters out released reservations.
- A fixture that needs a reservation to stay outstanding after its work lands must dirty a reserved source. An orphan with no checkout never settles on its own: its extent is `unavailable`, its journal judgment is `object_unknown`, and it waits for `release` or `resolve`. Its board row and alert still show `integrated` / `VerifyResolvedTrunk` when its work landed.
- After a re-anchor, settlement needs evidence for the resnapshotted protected tip and an empty share. The holder's HEAD need not equal the protected tip.
- Share membership uses `PathCase::Sensitive`. An observed path whose case matches no declaration counts as unclaimed and stays in every sibling's share, which leans toward holding.
- Git 2.54 `--update-refs` writes each branch in its own transaction, upper branch first. Every transaction sees the same `rebase-merge/onto` and the full rewritten list, which is why pairs are filtered per branch by created commits.
- An uninterrupted apply rebase leaves only `rebase-apply/rewritten`. A stopped one also writes `onto`, `orig-head`, and `head-name`. `<ref>@{1}` silently skips a reflog gap (it only warns), so a stopped apply rebase uses `orig-head`.
- Trim only `\n` and `\r` from rebase metadata, because ref names may end in Unicode whitespace.
- Scoped replay compares the whole target tree, so every created commit must lie inside the protected interval. Otherwise a too-narrow interval is accepted. This is why `map_phase_interval` absorbs unrecorded split commits.
- Known limits: a reset between rebase steps widens the created set, which can only cause non-acceptance. `--root` rebases are refused. `branch_rewrites` discovers the worktree and reads the apply map for every zero-previous update before the enrollment check. A rebase run while the binary is missing captures no map. Squash merges still rely on the replay, with `--integrated-as` as the manual exit.
- A rebase that was never captured still settles through the historical trunk candidate, without a marker.
- `phase_equivalent_commits` is shared with `rewritten_phase_anchor`. `--right-only` is safe there only because that caller tests trunk-side membership.
- Explicit release reconciles first, which may restore cached `ScopedPatchEquivalent` evidence before the release path runs. A test of release-produced `RewrittenWitnessAncestor` has to inspect the journal after the first release.
- Witness ancestry does not prove the original checkpoint still exists, so release never recreates a retention ref to it. This is why `Preserve` is used for an `Integrated` disposition with historical evidence.
- When the nominated candidate equals the target and certification is `Different`, the same comparison runs twice.
- Changing the witness, proof, or evaluator shape requires regenerating the contract with `CARGO_BERTH_REGENERATE_OUTPUT_CONTRACT=1`, or the reproducibility test fails.

## Why

1. Automatic settlement requires both integration evidence and an empty owned extent.
   A proposed target is not proof that the actual target contains the work.
2. Ordinary reconciliation owns settlement.
   The committed hook retains the lifecycle needed to audit forced integration.
3. An integration witness names the work independently of the tip where evidence was evaluated.
   Later unrelated target commits do not change that identity.
4. Certified rewritten integration revalidates by ancestry.
   It does not require a checkpoint that retention may already have collected.
5. Commit-time rewrite capture preserves the map before Git removes its rebase state.
   Scoped replay still verifies the nominated map.
6. Historical candidate discovery chooses the earliest containing first-parent commit.
   Its endpoint is more useful than repeating a failed current-tip replay.
7. Contiguity applies to protected paths.
   Unrelated commits between protected commits do not disprove integration.
8. Evaluator versions permit reevaluation of older negative evidence while preserving valid positive evidence.
   Newer evidence must not be replaced by an older evaluator.
9. Unavailable historical proofs remain retryable attempts rather than permanent negative verdicts.
   Orphan recovery commands use the observed target when one exists.

## Reanchoring regression contract

`crates/cargo-berth/tests/support/reanchoring.rs` verifies a side branch created during a stopped apply rebase.
Only the rebased branch contributes the pending rewrite marker.
The marker retains the complete old-to-new checkpoint mapping.

`assert_reanchored_checkpoint_is_outstanding(fixture, id, trunk, rewritten_tip)` checks the accepted reconciliation.
The latest resnapshot remains Outstanding.
Its start is the trunk and its protected tip is the rewritten tip.
The retention ref keeps that same tip.
The board also reports the reservation as Outstanding.

Keep all these assertions when changing the fixture or helper.
They prevent a side-branch command from replacing checkpoint capture or releasing retained work.
The helper separates this verification from the fixture's setup without changing its result.
