# berth-release

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** `cargo-berth release` records a checkpoint for a member of a shared reservation group, and `resolve --integrated-as` accepts an active reservation whose work the merge branch already holds.

> **As-built disposition: amend** — `docs/cargo-berth/as-built/phase-reservations.md` (release boundary rules), `docs/cargo-berth/as-built/worktree-coordination.md` and `docs/cargo-berth/as-built/operations.md` (`resolve --integrated-as`).

## Delegation Context

- **Project:** `cargo-berth` (`crates/cargo-berth`) — reserves file scopes for parallel phases across git worktrees and records each phase's checkpoint, release and integration in one journal per repository. `cargo-berth-test-support` (`crates/cargo-berth-test-support`) holds the fixtures that the integration tests share.
- **Project started:** 2026-12-02T11:14:43.420+00:00
- **Stack:** Rust edition 2024, toolchain 1.100.1 (`rust-toolchain.toml`). `serde`, `serde_json`, `schemars`. Git runs as child processes through `crates/cargo-berth/src/git/`.
- **Layout:**
  - `crates/cargo-berth/src/verb/release.rs` — the `release` verb.
  - `crates/cargo-berth/src/reservation/phase_boundary/` — which commits belong to which claim: `checkpoint.rs` (the checkpoint proof) and `phase_group.rs` (the group and its scope proof).
  - `crates/cargo-berth/src/recovery.rs` and `crates/cargo-berth/src/reservation/absent_holder.rs` — `resolve`.
  - `crates/cargo-berth/src/session/mod.rs` — session ids and the `.phase-` infix.
  - `crates/cargo-berth/tests/` — integration tests; `tests/support/` holds their templates.
  - `crates/cargo-berth-test-support/src/`, `crates/cargo-berth-test-support/fixtures/` — shared fixtures.
  - `docs/cargo-berth/as-built/` — as-built docs.
- **Key files:**
  - `crates/cargo-berth/src/verb/release.rs` — `execute`, `release_reconciled_request`, `release_error_output` (the refusal text at :264–268), `checkpoint_operation` (:655, maps `AmbiguousCheckpoint` at :681 and :688).
  - `crates/cargo-berth/src/reservation/phase_boundary/checkpoint.rs` — `first_checkpoint_tip` (:44), `same_checkout_checkpoint_tip` (:114), `prove_checkout_scopes` (:208), `sibling_activity` (:257), `split_shared_start` (:292), `commit_owner` (:329), `excludes_earlier_work` (:362), `later_claim_owns_suffix` (:383), `checkout_ranges_are_disjoint` (:458), `excludes_claim_work` (:540), `PendingWork` (:568), `other_checkout_claims` (:684).
  - `crates/cargo-berth/src/reservation/phase_boundary/phase_group.rs` — `PhaseGroup` (:20), `PhaseCheckpointRange` (:28), `CheckpointScopeProof` (:35).
  - `crates/cargo-berth/src/recovery.rs` — `validate_recovery_request` (:606), `validate_absent_holder_integration` (:662), `rewritten_integration_operation` (:803), `RecoveryRejection::CheckpointRequired` text (:1298).
  - `crates/cargo-berth/src/reservation/absent_holder.rs` — `AbsentHolderIntegration::verify` (:50), `AbsentHolderIntegrationReason` (:73), `RecordedWorkHead` (:79).
  - `crates/cargo-berth/src/reservation/merge_extent.rs` — `HolderMergeExtentCoverage::ReservationShares` (:40), the reservations that share one holder worktree. Read only.
  - `crates/cargo-berth/src/reconcile.rs` — `holder_group` and the share split (:3043–3053). Read only.
  - `crates/cargo-berth/src/session/mod.rs` — `PHASE_SESSION_INFIX` (`".phase-"`, :59).
  - `crates/cargo-berth/tests/lifecycle.rs` — release tests: `checkpoint_fixture` (:5585), the shared-start tests (:4810–4848), the earlier-claim tests (:4852–4880).
  - `crates/cargo-berth/tests/liveness.rs` — `resolve --integrated-as` tests: `checkpoint_free_integration_refuses_a_live_holder` (:2350), `..._at_a_moved_path` (:2358), `..._an_unverifiable_registration` (:2376), `assert_checkpoint_free_refusal` (:2449).
  - `crates/cargo-berth/tests/support/integration_templates.rs` — `LedgerTemplate` constants, for example `ACTIVE_WITH_SHARED_PHASE_START` (:445).
  - `crates/cargo-berth/tests/support/absent_holder_templates.rs` — `CLEAN_MERGED_HOLDER` and the other holder templates.
  - `crates/cargo-berth/tests/recorded_templates.rs` — registers each template that a test binary builds once (`ACTIVE_WITH_SHARED_PHASE_START` at :39 and :381).
  - `crates/cargo-berth/tests/reader_compat.rs` — older journals must still replay.
  - `crates/cargo-berth-test-support/src/integration_repository.rs` — `IntegrationRepository`, a repository whose lanes target an `integration` branch.
  - `docs/cargo-berth/as-built/phase-reservations.md` — :242 "Scopes split a shared start" rule.
  - `docs/cargo-berth/as-built/worktree-coordination.md` — dispositions without a checkpoint (:300), live-holder rule (:559).
  - `docs/cargo-berth/as-built/operations.md` — `resolve --integrated-as` (:88, :307).
  - `crates/cargo-mend/src/fixes/prefer_module_import/support.rs` — `module_resolution`, `resolves_to_module` (:141), `declares_module` (:170), `reexports_module`. Phase 3.
  - `crates/cargo-mend/tests/diagnostics/prefer_module_import.rs` — prefer-module-import fixture tests. Phase 3.
- **Test lanes:** `cargo-mend` → `crates/cargo-mend/tests/` (Phase 3). `cargo-berth` → `crates/cargo-berth/tests/`. `cargo-berth-test-support` → none (its fixtures serve the `cargo-berth` tests).
- **Build:** `bash ~/.claude/scripts/direct/verify.sh check cargo-berth`
- **Test:** `bash ~/.claude/scripts/direct/verify.sh test cargo-berth`
- **Lint:** `bash ~/.claude/scripts/direct/verify.sh lint cargo-berth`
- **Invariants:**
  - Do not run a cargo-berth verb that can write a journal (`claim`, `check`, `release`, `resolve`, `renew`, `widen`, `answer`, `board`) in `/home/natepiano/rust/hana`, a hana worktree, `/home/natepiano/rust/cargo-liner`, or another unit's worktree. Read those journals with `jq` and their history with read-only git commands. Source: director rule; those ledgers hold live production state.
  - Fix each defect where it lives in `crates/cargo-berth/src`. A test or a fixture never works around it. Source: user rule ("Where a fix goes").
  - Each test runs in under 1 s at normal load. Build each template repository once per test binary through `RepositoryTemplate` and register it in `recorded_templates.rs`. Source: user rule.
  - An older journal must still replay. A new serialized variant gets a `reader_compat.rs` case. Source: existing reader-compatibility tests.
  - A release keeps each refusal that protects the commits of a live claim of another worktree, unless the Phase 1 diagnosis names that refusal as a case cause. Source: director rule.
  - No checkpoint holds a test that asserts a refusal named as a defect. Write each case test first, see it fail for the named cause, then fix. Source: showrunner, 2026-12-02 06:12 EST.
  - The unit does not merge. The showrunner merges, installs cargo-berth on natedev and the Mac, then tells hana and tonnage. Each checkpoint notice goes to the showrunner. Source: showrunner brief, 2026-12-02.

## Phases

### Phase 1 — Release records a checkpoint for each member of a shared group  · status: done

#### As-built

- Claims in one worktree whose session ids have the same base (`<base>` or `<base>.phase-<label>`) form one group. A director claim is not necessary. `phase_session_base` (`session/mod.rs`) takes the base before the last `.phase-` suffix.
- In the same-checkout checkpoint rule, a group member is not earlier, later or shared-start work, and its pending tip is not work to exclude. Each member gets its own checkpoint range and protected tip; two members can record the same tip.
- Group releases use `RequireOwnership`: each path that the target and the repository trunk do not reach must be in the scope of the releasing claim or a group member. Landed history is the target plus the local trunk and its upstream.
- The ownership proof reads ordinary commits with one `git log --no-renames`. It replays each merge from its own parents with `git merge-tree --write-tree` twice: once normally, once with `-Xno-renames`. Both replays must show no unowned conflict and no unowned difference from the recorded merge.
- A path outside every group scope, a rename that carries a claimed edit to an unowned path (F023), and discarded inherited work (F022) refuse with exit 5, `no_facts`, and the claim stays active.
- Claims of other base sessions in the same worktree keep the earlier rules.

**Files:**
- `crates/cargo-berth/src/reservation/phase_boundary/` — `checkpoint.rs` (the checkpoint proof), `phase_group.rs` (`PhaseGroup`, `PhaseCheckpointRange`, `CheckpointScopeProof`), `mod.rs`.
- `crates/cargo-berth/src/git/paths.rs` — `unlanded_commit_paths_fit`, the per-commit ownership proof.
- `crates/cargo-berth/src/git/reachability.rs` — the merge replays.
- `crates/cargo-berth/src/verb/release.rs` — maps a proof failure to `AmbiguousCheckpoint`.
- `crates/cargo-berth/tests/support/integration_templates.rs`, `crates/cargo-berth/tests/recorded_templates.rs`, `crates/cargo-berth/tests/lifecycle.rs` — group templates and release rows (F019, F021 accept; F022, F023 refuse).
- `docs/cargo-berth/as-built/phase-reservations.md` — the group rule.

**Binds later work:** Release proof accepts clean landed imports keeps the F019 and F021 accept rows and the F022 and F023 refuse rows.

**Gotchas:**
- A clean Git rename can move a claimed edit to an unowned path with no conflict; only the no-renames replay sees it.
- The no-renames replay falsely refuses a clean import of an edit and a rename of one landed file (F025).
- `git merge-tree -X` needs a Git newer than 2.42 (F026).
- A release needs the installed cargo-berth to carry the rule it uses; an older binary refuses the release.

**Ruled out:** merge messages as a rename map (a clean one-side rename emits no message); a no-renames replay in place of the normal replay (it loses rename-conflict protection).

### Phase 4 — Release proof accepts clean landed imports and the hana releases that still refuse  · status: done

#### As-built

- `unlanded_commit_paths_fit` returns `Result<(), CheckpointRefusal>`. It checks commits outside the phase start and landed tips, including edits that later commits revert.
- Merge proof compares a replay of the real parents with a replay of each parent's inherited tree. Each replay computes its own virtual base. Inherited trees carry landed imports and pre-start renames through later merges. A rename that moves a phase edit outside the group scopes still blocks release.
- `PhaseGroup` uses each reservation's latest claim or explicit session selection in the worktree. Reservations with the same base session share scopes, including the director's selected reservation.
- `CheckpointRefusal` distinguishes `UnsupportedGit`, `UnavailableEvidence`, and `Ownership`. The `checkpoint_ownership` array lists all path findings with their commit, check, and recovery command.
- A `protected_by_other_work` finding gives the protecting reservation's `release --keep-work` command. A `foreign_work` finding names the reservation and shared unlanded commit. The hana inspectors P17 fixture reports that refusal.

**Files:**

- `crates/cargo-berth/src/git/paths.rs` — Commit path proof and inherited trees.
- `crates/cargo-berth/src/git/reachability.rs` — Merge replay and Git version check.
- `crates/cargo-berth/src/reservation/phase_boundary/` — Checkpoint ranges, group scopes, and comparison with other claims.
- `crates/cargo-berth/src/verb/release.rs` and `crates/cargo-berth/src/output.rs` — Recovery commands and typed refusal output.
- `crates/cargo-berth/tests/lifecycle.rs` — Release tests for merge attribution, group scopes, and refusal evidence.
- `crates/cargo-berth/tests/recorded_templates.rs` and `crates/cargo-berth/tests/support/integration_templates.rs` — Recorded release histories.
- `docs/cargo-berth/as-built/phase-reservations.md` and `docs/cargo-berth/generated/output-contract.json` — Proof rules and JSON schema.

**Gotchas:** The proof needs Git 2.39 for `merge-tree --stdin`. Older Git versions produce a refusal that names the version. The managed fixture hook can time out on Git 2.42.

**Ruled out:** A replay with rename detection disabled, a diff against the second parent, and one set of edited paths for the full range.

### Phase 2 — resolve --integrated-as accepts an active reservation whose work the target holds  · status: done

#### As-built

- `cargo-berth resolve <id> --integrated-as <commit>` releases an active reservation with no checkpoint when its live holder is clean on the scoped paths and the commit contains the holder's HEAD. The journal records `integrate_absent_holder` with reason `holder_head_integrated` and `HolderIntegration` evidence. `CleanHolderHead` is constructed only by observation.
- Recovery observes the holder again on each attempt, also on the last attempt under the ledger lock. It reads HEAD from Git again after status.
- A changed HEAD, a scoped change in the working tree, or a rename across a scope boundary refuses with `CheckpointRequired`. An unverifiable or locked registration also refuses. A Git read failure returns `RecoveryRejection::Git`.
- Scope membership compares Git path bytes, so a non-UTF-8 path outside every scope does not refuse.
- `FOLD_FORMAT_VERSION` is 10. Replay rejects an older fold cache and rebuilds it from the journal.

**Files:**
- `crates/cargo-berth/src/recovery.rs` — `validate_absent_holder_integration`, run per attempt; error mapping.
- `crates/cargo-berth/src/reservation/absent_holder.rs` — `HolderIntegration`, `CleanHolderHead`, the live-holder scope check through `HolderScopeChanges::for_scopes`.
- `crates/cargo-berth/src/reservation/retention.rs` — replay validates the recorded head.
- `crates/cargo-berth/src/scope/{mod,antichain}.rs` — byte-path scope membership.
- `crates/cargo-berth/src/git/{object,refs}.rs` — direct HEAD object read.
- `crates/cargo-berth/src/ledger/constants.rs` — fold format 10.
- `crates/cargo-berth/tests/liveness.rs` — accept rows for clean live holders (recorded and moved paths), the advanced-HEAD row, the non-UTF-8 row, the refusal rows.
- `crates/cargo-berth/tests/reader_compat.rs` — the `holder_head_integrated` replay case.
- `docs/cargo-berth/as-built/operations.md`, `docs/cargo-berth/as-built/worktree-coordination.md` — the accepted live holder.

**Gotchas:**
- Reconciliation runs before validation and can journal a new clean HEAD. A test of a moved live HEAD needs a sibling claim to keep the reservation active.
- The Rust module is still `absent_holder`, while its evidence type is `HolderIntegration`. Journal names are unchanged.

### Phase 3 — cargo mend finishes on a function re-exported under its module's name  · status: done

#### As-built

- `prefer_module_import` resolves module paths with `ModuleResolver`. Candidate sets per `ModuleBinding { parent, name }` only grow. A pass repeats only when a binding that it read gains candidates. Resolution ends because candidates come from the finite set of declared modules.
- A function or type that a re-export names is `ModuleResolution::NotModule`. A re-export of a module resolves to that module.
- Names compare by their unraw form (`r#outer` matches `outer`). The result does not depend on the lookup order.
- `cargo mend --fix` rewrites `use super::reachability::reachability;` to `use super::reachability;` and the call to `reachability::reachability(...)`. It keeps the type import.

**Files:**
- `crates/cargo-mend/src/fixes/prefer_module_import/support.rs` — `ModuleResolver`, `ModuleResolutionPass`; unit tests for raw identifiers, chained re-exports and lookup order.
- `crates/cargo-mend/tests/diagnostics/prefer_module_import.rs` — fixture test for a function re-exported under its module's name.

**Gotchas:**
- A conditional alias chain is the cost case. Each binding resolves once per pass, or time grows without bound.
- Agents cannot run raw cargo. A smoke run of a built cargo-mend binary goes through `copies.py run`.

**Ruled out:** a depth limit or a visited set of growing paths to stop the recursion — a longer path hides the cycle.

## Source

Showrunner brief (cargo-liner), 2026-12-02 05:59 EST. These are the showrunner's words, from hana's and tonnage's reports. "All are in a reservation_shares group" is not true for case 1: no group names its reservation.

Fix cargo-berth release for shared reservation groups (crates/cargo-berth/src/verb/release.rs:267, "Cannot prove a separate checkpoint"). Handler phases 69, 70, 71 and 06596e0cc fixed earlier cases; these cases still fail on main (installed cargo-berth is from after e3a68e335).

Cases:
1. hana errors P11: reservation 01a2240b-bf18-7a00-8d7e-27bcdded40a0, checkpoint 191a8fbc4a on branch errors-p11 (pushed, not on main). release exits 5; state checkpoint_committed_awaiting_release_confirmation. Release fails before the merge.
2. hana errors p22: reservations 01a23454-eb84-7d83-af51-fd1c8c949727 and 01a23425-4f1f-7990-b970-13bc8363f026, tree /home/natepiano/worktrees/hana/errors/p22, HEAD 097f5ef76b (an ancestor of main e34047d883). release exits 5 no_facts. resolve --integrated-as refuses: "the reservation must have a protected checkpoint first". JSON: /session/hana_catalyst-errors/run/a14ea863-3acc-4120-ad9d-0e0f30714f41/phases/22/release2_01a23454.json
3. tonnage shared-start case (ask the tonnage unit for its reservation id and output).
All are in a reservation_shares group.

Do this:
1. Reproduce each case with a cargo-berth-test-support fixture. Name the function and the value that refuses.
2. Fix the cause in cargo-berth. release must prove a checkpoint for a member of a shared group. resolve --integrated-as must accept work that is already an ancestor of the merge branch.
3. Checkpoint with the regression tests. I merge and install cargo-berth on natedev and the Mac, then tell hana and tonnage.
Workaround until the fix: resolve --retire-orphan after the work is on main.

Case 3 data from the tonnage unit, 2026-12-02 06:01 EST: reservations 01a23402-7196-7ad2-9dcf-ab1e20662cfe (crate files, Cargo.lock) and 01a233ff-cbdb-74c3-954e-42d7bb6087f0 (only docs/cargo-port/cargo-liner-tonnage.md); command `cargo-berth release 01a23402-7196-7ad2-9dcf-ab1e20662cfe --json` in /home/natepiano/worktrees/cargo-liner/tonnage/worktree, exit 5; JSON /session/worktree-8/claude-1000/-home-natepiano-worktrees-cargo-liner-tonnage-worktree/7fd6889c-889f-45d3-8a50-88ba068e7e5f/scratchpad/berth_release_case_output.json; HEAD at the release was checkpoint 59fd2bcf3232d65513588cc8bd051aea30e38dd1, which holds paths of both reservations. Resolution used: resolve --retire-orphan on 01a233ff, then release 01a23402 returned checkpointed at 59fd2bcf3.
