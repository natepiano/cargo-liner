# berth-release

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** `cargo-berth release` records a checkpoint for a member of a shared reservation group, and `resolve --integrated-as` accepts an active reservation whose work the merge branch already holds.

> **As-built disposition: amend** — `docs/cargo-berth/as-built/phase-reservations.md` (release boundary rules), `docs/cargo-berth/as-built/worktree-coordination.md` and `docs/cargo-berth/as-built/operations.md` (`resolve --integrated-as`).

## Delegation Context

- **Project:** `cargo-berth` (`crates/cargo-berth`) — reserves file scopes for parallel phases across git worktrees and records each phase's checkpoint, release and integration in one journal per repository. `cargo-berth-test-support` (`crates/cargo-berth-test-support`) holds the fixtures that the integration tests share.
- **Stack:** Rust edition 2024, toolchain 1.100.1 (`rust-toolchain.toml`). `serde`, `serde_json`, `schemars`. Git runs as child processes through `crates/cargo-berth/src/git/`.
- **Layout:**
  - `crates/cargo-berth/src/verb/release.rs` — the `release` verb.
  - `crates/cargo-berth/src/reservation/phase_boundary.rs` — which commits belong to which claim.
  - `crates/cargo-berth/src/recovery.rs` and `crates/cargo-berth/src/reservation/absent_holder.rs` — `resolve`.
  - `crates/cargo-berth/src/session/mod.rs` — session ids and the `.phase-` infix.
  - `crates/cargo-berth/tests/` — integration tests; `tests/support/` holds their templates.
  - `crates/cargo-berth-test-support/src/`, `crates/cargo-berth-test-support/fixtures/` — shared fixtures.
  - `docs/cargo-berth/as-built/` — as-built docs.
- **Key files:**
  - `crates/cargo-berth/src/verb/release.rs` — `execute`, `release_reconciled_request`, `release_error_output` (the refusal text at :264–268), `checkpoint_operation` (:652, maps `AmbiguousCheckpoint` at :676 and :683).
  - `crates/cargo-berth/src/reservation/phase_boundary.rs` — `first_checkpoint_tip` (:36), `same_checkout_checkpoint_tip` (:63), `sibling_activity` (:186), `split_shared_start` (:221), `commit_owner` (:258), `excludes_earlier_work` (:277), `later_claim_owns_suffix` (:303), `checkout_ranges_are_disjoint` (:366), `excludes_claim_work` (:427), `PendingWork` (:446), `other_checkout_claims` (:500).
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
- **Test lanes:** `cargo-berth` → `crates/cargo-berth/tests/`. `cargo-berth-test-support` → none (its fixtures serve the `cargo-berth` tests).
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

### Phase 1 — Release records a checkpoint for each member of a shared group  · status: todo

**Depends on:** none

#### Work Order

**Goal:** `cargo-berth release` records a checkpoint for the case 1, 2 and 3 reservations instead of exiting 5, and the phase report names the function and value that refused in each case.

**Spec:**

Order of work. For each case:

1. Build the smallest history that gives the case's refusal on today's code. Use `IntegrationRepository` from `cargo-berth-test-support` and a `LedgerTemplate` in `tests/support/integration_templates.rs`. Template names: `LONE_PHASE_AFTER_TARGET_MERGES` (case 1), `DIRECTOR_AND_PHASE_ON_TARGET` (case 2), `DIRECTOR_PLAN_AND_PHASE_CHECKPOINT` (case 3). Give each claim the session id of its case: the director claim `<base>`, the phase claim `<base>.phase-<n>`.
2. Write the case test with the expected outcome below. Run it and see it fail on today's code.
3. Find the refusing function and value with temporary traces. Remove each trace before the phase ends.
4. Fix the cause by the rules below. See the test pass.
5. Write in the phase report: the function, the file and line, and the value that refused (for example "`commit_owner` returns `Err(AmbiguousCheckpoint)`: commit `<id>` holds `docs/…` and `crates/…`; each claim's scope holds only part").

Case facts (from the journals and git history on 2026-12-02):

1. **Case 1 — hana errors P11 (release).**
   - Reservation `01a2240b-bf18-7a00-8d7e-27bcdded40a0`, session `70f44494-9d6b-48ea-8231-2870af189ac1.phase-11`, worktree `/home/natepiano/worktrees/hana/errors/p11` (worktree id `01a2240b-ba97-71a3-8bc7-c15e8d9334cd`), branch `errors-p11`, target `refs/heads/init/catalyst` (the repository trunk, called "main" by the units).
   - Claim head `4a7191f484`. It is the only claim of that worktree, and no `reservation_group` in the hana journal names it.
   - Checkpoint `191a8fbc4a` (HEAD now) is not on the target. Its range holds `a98aa21974c` (the phase 22 shrink, `docs/hana/hana-errors.md`; only `errors-p11` holds it) and merges of target commits (`449fde342d2`, `18df8763e49`).
   - `191a8fbc4a` also changes `docs/hana/hana-errors.md`, `crates/hana/src/persistence.rs`, `crates/hana/src/hardware/camera.rs` and `crates/hana/src/video_plane/label.rs`. Foreign claims hold these paths: `01a1f4c5-cc6c-7963-ae56-0318e19c76c4` (director session `70f44494…`, outstanding since 2026-11-22) and `01a2255f-b5d1-73b3-ae53-9ef4a82d65c1` (session `….phase-20`, active, worktree `/home/natepiano/worktrees/hana/errors/p20`).
   - `release` exits 5 with "Cannot prove a separate checkpoint". The session state is `checkpoint_committed_awaiting_release_confirmation`.
   - Suspects (not proved): `first_checkpoint_tip` → `checkout_ranges_are_disjoint`. That function returns `false` for a foreign claim whose checkout is `WorktreeLiveness::Unknown` or has `WorktreeHead::Unavailable`. It also returns `false` when a foreign claim's range shares a commit with the candidate range.
2. **Case 2 — hana errors p22 (release and resolve).**
   - Reservations `01a23425-4f1f-7990-b970-13bc8363f026` (director session `70f44494…`, claimed 2026-12-02T00:26:31Z, scope `crates/hana/src/persistence.rs`) and `01a23454-eb84-7d83-af51-fd1c8c949727` (session `70f44494….phase-22`, claimed 01:18:30Z, scopes `crates/hana/src/tool/command_palette/mod.rs`, `docs/hana/hana-errors.md`).
   - Both claims: worktree `/home/natepiano/worktrees/hana/errors/p22` (now removed), claim head `3554b1ed34`, target `refs/heads/init/catalyst`. The journal names both in one `reservation_shares` group.
   - One commit, `097f5ef76b`, holds the paths of both claims. `init/catalyst` reached it at 04:38 EST (fast-forward to `e34047d883`).
   - `release 01a23454… --json` exits 5 with payload `no_facts`. Output: `/session/hana_catalyst-errors/run/a14ea863-3acc-4120-ad9d-0e0f30714f41/phases/22/release2_01a23454.json`.
   - `resolve --integrated-as` refuses with `RecoveryRejection::CheckpointRequired`. The holder checkout was live and clean at `097f5ef76b`. The existing test `checkpoint_free_integration_refuses_a_live_holder` (`liveness.rs:2350`) asserts this refusal; confirm that it is the same path (`validate_absent_holder_integration` → `AbsentHolderIntegration::verify`, `holder_presence` not `Absent`). If it is the same, that test is the case 2 resolve reproduction. Phase 2 changes it.
   - Both reservations were retired with `--retire-orphan` at 04:43 EST, and the p22 worktree is gone. Reproduce case 2 only in a fixture. Source: showrunner, 2026-12-02.
3. **Case 3 — cargo-liner tonnage phase 1 (release).**
   - Reservations `01a233ff-cbdb-74c3-954e-42d7bb6087f0` (director session `7fd6889c-889f-45d3-8a50-88ba068e7e5f`, claimed 2026-12-01T23:45:31Z at head `fac2c98bff`, scope `docs/cargo-port/cargo-liner-tonnage.md`) and `01a23402-7196-7ad2-9dcf-ab1e20662cfe` (session `7fd6889c….phase-1`, claimed 23:48:25Z at head `75721fad69`, the crate files and `Cargo.lock`).
   - Both claims: worktree `/home/natepiano/worktrees/cargo-liner/tonnage/worktree`. The journal names both in one `reservation_shares` group.
   - The checkpoint commit `59fd2bcf3` holds the crate files and `docs/cargo-port/cargo-liner-tonnage.md`.
   - `release 01a23402… --json` exited 5: `{"status":"invalid_input","message":"Cannot prove a separate checkpoint for reservation 01a23402-7196-7ad2-9dcf-ab1e20662cfe. The reservation remains active.","payload":{"kind":"no_facts","alerts":[]}}`.
   - The tonnage unit names `split_shared_start` → `commit_owner`. The claim heads differ (`fac2c98bff`, `75721fad69`), so `01a233ff` can be an `earlier` claim and the refusal can come from `excludes_earlier_work` on the plan-doc path. Prove which.

Fix rules:

1. **Group.** A director claim and its phase claims form one group when they hold the same worktree. A director claim has the session id `<base>`; a phase claim has `<base>.phase-<label>` (`session::PHASE_SESSION_INFIX`). The base is the same. Read session ids from the claim journal events. Claims of another session in the same worktree are not group members; today's rules for them do not change. Source: showrunner, accepted 2026-12-02.
2. **Range.** In `same_checkout_checkpoint_tip` (`phase_boundary.rs:63`), a group member is not `earlier`, `later` or `shared_start` work, and its pending tip is not work to exclude. The release does not try to separate a group member's commits by scope. The member's checkpoint range is its claim start to the tip that today's rules give with the group members left out.
3. **Proof.** Each path of each commit in that range that the target does not reach must be in the scope of the releasing reservation or of a group member. A path outside each group scope still refuses with `AmbiguousCheckpoint`.
4. **Each member.** When one group member already has a protected tip, a later release of another member gives that member its own tip by the same rule. Two members can record the same protected tip.
5. **Other causes.** Fix each cause that the diagnosis names but rules 1–4 do not cover (case 1 is a lone claim), at the function the diagnosis names. Keep the protection for commits of a live claim of another worktree. A commit that the target already reaches is never phase work.
6. **Docs.** Change the "Scopes split a shared start" bullet in `docs/cargo-berth/as-built/phase-reservations.md` (:242) to state the group rule. Do this in the same commit.

Expected outcomes of the case tests:
- Case 3: `release` exits 0, status `checkpointed`, protected tip = the checkpoint commit.
- Case 2: `release` exits 0, status `released`, protected tip = the head; the target already holds it.
- Case 1: `release` exits 0, status `checkpointed`, protected tip = the checkpoint commit.

Other tests:
- A group with a commit that holds a path outside each group scope still refuses.
- After a group member releases, a second member's release records its checkpoint.
- Two claims of different base sessions in one worktree keep today's outcomes. The existing tests `first_release_refuses_one_start_when_the_claims_interleave`, `first_release_refuses_one_start_when_a_commit_fits_no_claim`, `first_release_keeps_work_on_an_earlier_claim_another_session_selects` and `first_release_keeps_work_on_an_earlier_claim_renewed_after_it` stay unchanged and pass.

**Files:**
- `crates/cargo-berth/src/reservation/phase_boundary.rs` — group membership and the group range rule.
- `crates/cargo-berth/src/verb/release.rs` — only when the diagnosis places a cause here.
- `crates/cargo-berth/tests/support/integration_templates.rs` — the case templates and the templates for the other tests.
- `crates/cargo-berth/tests/recorded_templates.rs` — register the new templates.
- `crates/cargo-berth/tests/lifecycle.rs` — the case tests and the other tests, beside the shared-start tests (:4810).
- `docs/cargo-berth/as-built/phase-reservations.md` — the group rule.

**Workers:** 1 writer + 1 tester — the diagnosis and source fix split from the tests.
- `impl` — the diagnosis, `crates/cargo-berth/src/reservation/phase_boundary.rs`, `crates/cargo-berth/src/verb/release.rs`, `docs/cargo-berth/as-built/phase-reservations.md`, and the templates in `crates/cargo-berth/tests/support/integration_templates.rs`; hub: `crates/cargo-berth/tests/recorded_templates.rs` (every template registers there).
- `test` — `crates/cargo-berth/tests/lifecycle.rs`: the three case tests and the other tests, from the template names and expected outcomes above. It runs each case test on today's code first and reports its failure.

**State:** `release` appends the existing `checkpoint` and `release` journal events. No new journal event or field.

**Constraints from prior phases:**

**Acceptance gate:**
- `bash ~/.claude/scripts/direct/verify.sh test cargo-berth` passes. The three case tests assert the expected outcomes; the four named shared-start and earlier-claim tests pass unchanged. Each new test runs in under 1 s.
- `bash ~/.claude/scripts/direct/verify.sh lint cargo-berth` passes.
- The phase report names, for each case, the function, file and line, and refusing value, and the case test's failure on today's code.
- `docs/cargo-berth/as-built/phase-reservations.md` states the group rule.

### Phase 2 — resolve --integrated-as accepts an active reservation whose work the target holds  · status: todo

**Depends on:** none

#### Work Order

**Goal:** `resolve <id> --integrated-as <commit>` releases an active reservation with no checkpoint when its live holder's clean head is an ancestor of `<commit>`.

**Spec:**

1. Today `validate_absent_holder_integration` (`recovery.rs:662`) accepts only an absent holder (`AbsentHolderIntegration::verify`, `absent_holder.rs:50`). Any other holder gives `RecoveryRejection::CheckpointRequired`.
2. New rule for an active reservation with no protected checkpoint. Accept `--integrated-as <commit>` when all of these are true:
   - `<commit>` is reachable from the reservation's target. `validate_recovery_request` checks this today.
   - The holder checkout is `WorktreeLiveness::Live` with `WorktreeHead::Resolved(head)` (`WorktreeRegistry::classify`).
   - `head` is `<commit>` or an ancestor of it.
   - The holder working tree has no tracked, staged or untracked change on a path in the reservation's scopes.
   - The claim branch tip is an ancestor of `<commit>` (today's `claim_branch_at_target` check).
   - `<commit>` is an ancestor of the trunk head (today's `target_at_trunk` check).
3. Record the release with the existing `JournalOperation::IntegrateAbsentHolder` event and disposition `ReleaseDisposition::RewrittenIntegration(<commit>)`. Set `work_head` to the live `head`. Add the reason variant `AbsentHolderIntegrationReason::HolderHeadIntegrated` (serde `holder_head_integrated`): "the trunk commit contains the live holder's clean head". The absent-holder path keeps `HolderAbsentAndHeadIntegrated`.
4. This rule replaces the live-holder refusal that tile-fixes phase 58f (d50b8033d) set as a unit rule; no user source names that refusal. Source: showrunner decision, 2026-12-02.
5. Keep these refusals with `CheckpointRequired`: an unverifiable or locked registration (`checkpoint_free_integration_refuses_an_unverifiable_registration`), a head that is not an ancestor of `<commit>`, and a scoped change in the working tree.
6. Docs: in `docs/cargo-berth/as-built/operations.md` (:88 and :307) and `docs/cargo-berth/as-built/worktree-coordination.md` (:300 and :559), state that a live clean holder whose head the commit holds is accepted. Do this in the same commit.

Tests:
- Change `checkpoint_free_integration_refuses_a_live_holder` and `checkpoint_free_integration_refuses_a_live_holder_at_a_moved_path` (`liveness.rs:2350`, :2358) to assert acceptance. Rename them to state the new outcome. The journal records `integrate_absent_holder` with reason `holder_head_integrated`. The board shows the reservation `released`.
- New: a live holder with an uncommitted change on a scoped path refuses.
- New: a live holder whose head is not an ancestor of `<commit>` refuses.
- `reader_compat.rs`: a journal with the `holder_head_integrated` reason replays. A journal without it replays as before.

**Files:**
- `crates/cargo-berth/src/recovery.rs` — the live-holder branch in `validate_absent_holder_integration`.
- `crates/cargo-berth/src/reservation/absent_holder.rs` — the live-holder check and the `HolderHeadIntegrated` reason.
- `crates/cargo-berth/tests/liveness.rs` — the changed and new resolve tests.
- `crates/cargo-berth/tests/support/absent_holder_templates.rs` — templates for the new tests, when `CLEAN_MERGED_HOLDER` cannot build them.
- `crates/cargo-berth/tests/reader_compat.rs` — the replay case.
- `docs/cargo-berth/as-built/operations.md` — the accepted live holder.
- `docs/cargo-berth/as-built/worktree-coordination.md` — the accepted live holder.

**Workers:** 1 writer + 1 tester — the source fix splits from the tests.
- `impl` — `crates/cargo-berth/src/recovery.rs`, `crates/cargo-berth/src/reservation/absent_holder.rs`, `docs/cargo-berth/as-built/operations.md`, `docs/cargo-berth/as-built/worktree-coordination.md`.
- `test` — `crates/cargo-berth/tests/liveness.rs`, `crates/cargo-berth/tests/support/absent_holder_templates.rs`, `crates/cargo-berth/tests/reader_compat.rs`, from the rule and the test list above.

**State:** `resolve --integrated-as` appends an `integrate_absent_holder` journal event with the new reason `holder_head_integrated`.

**Constraints from prior phases:** The case 2 resolve refusal is `validate_absent_holder_integration` → `AbsentHolderIntegration::verify` with `holder_presence` not `Absent`; `checkpoint_free_integration_refuses_a_live_holder` asserts it today. Confirm this before the change; Phase 1's report records it when Phase 1 confirms it.

**Acceptance gate:**
- `bash ~/.claude/scripts/direct/verify.sh test cargo-berth` passes, with the changed live-holder tests, the two new refusal tests and the reader-compat case.
- `bash ~/.claude/scripts/direct/verify.sh lint cargo-berth` passes.
- The as-built docs state the live-holder rule.
- The checkpoint notice to the showrunner names each changed existing test and its base commit, for the behavior check. Source: showrunner, 2026-12-02.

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
