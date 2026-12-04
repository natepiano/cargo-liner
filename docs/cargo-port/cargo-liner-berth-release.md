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

**Depends on:** Phase 1

#### Work Order

**Goal:** `cargo-berth release` checkpoints a clean import of landed trunk work (F025), and hana inspectors P17 releases or its refusal is proved correct. Release never checkpoints a claimed edit on an unclaimed path (F023 stays refused).

**Spec:**

1. **Reproduce hana inspectors P17 first.** On the Phase 1 build, fusion P1, errors P11, P20 and tint, and research Margins release; only P17 still refuses (hana, 17:39 EST). For P17, record the baseline binary (Phase 1, main `5ea83374c`), the exact command, the refs, the checkout identity and the journal prefix. Replay it in an isolated fixture. Classify it as correctly refused or defective before any source change. If defective, fix it by the Phase 1 rules and give its function, file, line and refusing value.
   - inspectors P17: `01a1e7d2` and `01a1f5ac` (active), `01a1dd1d` (outstanding), in `/home/natepiano/worktrees/hana/inspectors/p17`. HEAD moved from `c18e8a96c2` to `41f662b317`; release exits 5 on the Phase 1 binary. Records and board JSON: `/session/hana/claude-1000/-home-natepiano-worktrees-hana-hana-worktree/439f9cfc-4aef-41ce-931a-c7abac39327e/scratchpad/berth_refusals/`.
2. **F025 (blocker, from the Phase 1 closure review): attribute each merge change to a parent.** `unlanded_commit_paths_fit` (`crates/cargo-berth/src/git/paths.rs:69`) requires both merge replays to pass. History: from one base, local `main` edits unowned `src/a.rs`; `origin/main` renames it to `other/a.rs`; the phase edits only `phase.rs` and merges both. The no-renames replay reports an unowned modify/delete conflict, so release refuses. Expected: release exits 0, `checkpointed`, with the exact tip in the journal. Rules:
   - Define attribution for each parent of each merge. Carry it through successive merges, renames, and the excluded histories of the start `S` and the landed tips `L`.
   - A diff against the second parent includes inherited first-parent content (this can bring back F021). A global set of edited paths misses the F023 destination and loses which branch supplied an edit. Use neither as the rule.
   - Keep the normal replay. It catches unowned conflicts, for example both parents renaming one file to different paths. Keep conflict ownership separate from content attribution: F022 is inherited content outside the range.
   - Merge messages are conflict evidence only. A missing rename message does not prove that no path moved.
   - Let each replay compute its own virtual base for criss-cross history.
   - Keep the `RequireOwnership` entry conditions in `prove_checkout_scopes` (`phase_boundary/checkpoint.rs:208`), with the separate rules for lone claims and foreign pending work.
3. **F026 (minor): Git 2.42 gate.** `crates/cargo-berth/src/git/reachability.rs:779` passes `-Xno-renames` to `git merge-tree`. Git 2.42 rejects it, so a clean trunk merge fails the proof. On Git 2.42, release either checkpoints safely or refuses with a message that names the detected Git version; a refusal records no checkpoint and no release. Keep `BranchMergeSession` (`git/reachability.rs:698`) on its current invocation for its other callers. Keep the F023 refusal on supported Git. Run the check with a Git 2.42 binary (for example from a pinned nixpkgs revision), not the system Git (2.54). Put it first on `PATH` for the test.
4. **Typed proof result.** Today `unlanded_commit_paths_fit` returns `false` for both an ownership refusal and a Git failure, and `release.rs:681` maps every proof failure to `AmbiguousCheckpoint`. Return a typed result with three refusals: unsupported Git, unavailable evidence, and ownership refusal. Use named states for new parent evidence. If the `prove_checkout_scopes` interface changes, replace its bare `Option<&Reservation>` with a named type.
5. **Fixture rows.** Expected outcomes:

   | Row | Outcome |
   |---|---|
   | F019: clean trunk merge | accept: exit 0, `checkpointed` |
   | F021: side merge before the claim | accept: exit 0, `checkpointed` |
   | F022: discarded inherited work | refuse: exit 5, `no_facts`, claim stays active |
   | F023: phase edit moves outside ownership | refuse: exit 5, `no_facts`, claim stays active |
   | F025: clean import of landed local and upstream trunk work | accept: exit 0, `checkpointed`, exact tip in the journal |
   | Trunk-only rename, no phase edit | accept |
   | Group member release | accept: exit 0, `checkpointed`, exact tip in the journal |
   | Criss-cross merge with a rename | accept when the phase wrote only owned paths; refuse when a claimed edit lands on an unowned path |
   | Pre-start phase rename: before `S` the phase renames unowned `old/a.rs` to `new/a.rs`; after `S` trunk edits `old/a.rs` and the phase merges it | accept: the range wrote no content at `new/a.rs` |

   Each refusal row selects `RequireOwnership` through a group member or a qualifying later claim. The proof evidence needs no new command and no new journal field.
6. **Already fixed by Phase 1, kept as regression rows.** F005 (local trunk counts when its upstream lags, `phase_boundary/checkpoint.rs:83`; row `lifecycle.rs:4948`). F006 (the final `.phase-` suffix parse, `session/mod.rs:62`; row `lifecycle.rs:5180`). No source task.
7. **One refusal names every unfitting path.** Source: showrunner ruling, 2026-12-02 17:59 EST (P17 needed three widen rounds). A release ownership refusal lists every unfitting path in the range at once: each claimed-edit path, merge-conflict path and rename destination that no group claim owns, with its commit, its check, and the claim or widen command that fixes it. Keep it in the existing refusal JSON payload; add no verb. The other refusal kinds (unsupported Git, unavailable evidence) keep their own message.

**Files:**
- `crates/cargo-berth/src/git/paths.rs` — per-parent attribution in the commit path proof.
- `crates/cargo-berth/src/git/reachability.rs` — the merge replays and the Git version gate.
- `crates/cargo-berth/src/reservation/phase_boundary/` — the typed proof result and the entry conditions.
- `crates/cargo-berth/src/verb/release.rs` — map each proof refusal to its message.
- `crates/cargo-berth/tests/support/integration_templates.rs` — fixture histories.
- `crates/cargo-berth/tests/recorded_templates.rs` — the template hub.
- `crates/cargo-berth/tests/lifecycle.rs` — the binary rows.
- `docs/cargo-berth/as-built/phase-reservations.md` — the attribution rule and its limits.

**Workers:** 1 writer + 1 tester.
- `impl` — the diagnosis, the release source, the as-built doc, `integration_templates.rs`, and the `recorded_templates.rs` hub (hub owner).
- `test` — `lifecycle.rs`, the baseline and repaired binary checks, the Git 2.42 check, and the timing checks.

**Acceptance gate:**
- `bash ~/.claude/scripts/direct/verify.sh test cargo-berth` and `bash ~/.claude/scripts/direct/verify.sh lint cargo-berth` pass.
- Each new or changed test runs in under 1 s when timed alone at normal load. A combined run does not prove this.
- Every row in Spec item 5 has its stated outcome.
- The Git 2.42 check gives a safe checkpoint or the named-version refusal.
- The phase report gives the P17 class on the Phase 1 build and its outcome on the Phase 4 build.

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
