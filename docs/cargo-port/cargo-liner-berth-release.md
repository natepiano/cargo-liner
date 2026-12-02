# berth-release

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** `cargo-berth release` records a checkpoint for a member of a shared reservation group, and `resolve --integrated-as` accepts an active reservation whose work the merge branch already holds.

> **As-built disposition: amend** — `docs/cargo-berth/as-built/phase-reservations.md` (release boundary rules), `docs/cargo-berth/as-built/worktree-coordination.md` and `docs/cargo-berth/as-built/operations.md` (`resolve --integrated-as`).

## Delegation Context

- **Project:** `cargo-berth` (`crates/cargo-berth`) — reserves file scopes for parallel phases across git worktrees and records each phase's checkpoint, release and integration in one journal per repository. `cargo-berth-test-support` (`crates/cargo-berth-test-support`) holds the fixtures that the integration tests share.
- **Project started:** 2026-12-02T11:14:43.420+00:00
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

**Depends on:** none

#### Work Order

**Goal:** `cargo-berth release` records a checkpoint for the case 1, 2, 3 and 4 reservations instead of exiting 5, and the phase report names the function and value that refused in each case.

**Spec:**

Order of work. For each case:

1. Build the smallest history that gives the case's refusal on today's code. Use `IntegrationRepository` from `cargo-berth-test-support` and a `LedgerTemplate` in `tests/support/integration_templates.rs`. Template names: `LONE_PHASE_AFTER_TARGET_MERGES` (case 1), `DIRECTOR_AND_PHASE_ON_TARGET` (case 2), `DIRECTOR_PLAN_AND_PHASE_CHECKPOINT` (case 3), `PHASES_OF_ONE_BASE_MIXED_WORK` (case 4). Give each claim the session id of its case: the director claim `<base>`, the phase claim `<base>.phase-<n>`.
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
4. **Case 4 — hana praxis P8 (release).** Source: showrunner, 2026-12-02 06:21 EST.
   - Reservations `01a1fa52-0b62-7d12-9dee-82f331623ece` (session `0edf4098-5129-49ec-8a1d-d9b105c7e5d9.phase-8`) and `01a1fa52-284b-7c10-82c9-d4eb0927b0e4` (session `0edf4098….phase-10`), claimed 8 s apart on 2026-11-20. A third claim of the same base, `01a1fa52-327a-7f62-9104-b5f50b51c345` (session `0edf4098….phase-11`), is in the same worktree; the refusal needs it (the shared-start guard finds P10 while it reads P11).
   - Both claims: worktree id `01a1e697-168d-7043-b9a5-9fa76144f3b9` (`/home/natepiano/worktrees/hana/praxis/worktree`), phase start head `e638319283`. No director claim of that base is in the group.
   - The WIP commits since the phase start mix P8 and P10 paths. P8 checkpoint `52ea1038ae` is pushed.
   - `release 0b62… --json` exits 5, `no_facts`, "Cannot prove a separate checkpoint". Output: `/session/hana_catalyst-spacetime-praxis/run/d6dcbe51-e8b9-48e3-9e15-5105d86f4b99/phases/8/release.json`.
5. **Case 5 — cargo-liner tonnage phase 3 (release).** Source: tonnage unit, 2026-12-02 09:07 EST.
   - Group `reservation_shares`: `01a23542-b5ca-7071-90fc-a4465e4a98b6` (phase 2, outstanding, protected tip `260709bcd`) and `01a235af-e2be-7e20-b316-e513d3485cd1` (phase 3, active, phase start `c343d7bce`). Same worktree, same base session.
   - The target `main` (`1ef61d004`, the phase 2 merge) reaches `260709bcd`. Phase 3 edits many phase 2 paths.
   - `release 01a235af… --json` exits 5, "Cannot prove a separate checkpoint". Output: `/session/worktree-8/claude-1000/-home-natepiano-worktrees-cargo-liner-tonnage-worktree/7fd6889c-889f-45d3-8a50-88ba068e7e5f/scratchpad/berth_release_case4_output.json`.
   - Expected: an outstanding claim whose protected tip its own target reaches has no pending work. Release of phase 3 exits 0, `checkpointed`. A recorded checkpoint that only trunk reaches stays pending work.
6. **Case 6 — hana spacetime-server P15 (release).** Source: showrunner, 2026-12-02 09:57 EST.
   - Group `reservation_shares`: `01a235a6-5b6f-72c0-a1a0-9465341f9172` (edit-hook claim on the plan doc, session `0474e8ba-…`) and `01a235a6-7866-7603-ad7b-c011d0457bda` (phase claim, session `0474e8ba-….phase-15.phase-15`).
   - The doubled suffix comes from `~/.claude/scripts/direct/phase_reservation.py:407`: `phase_session_id` appends `.phase-15` to a `CLAUDE_CODE_SESSION_ID` that already ends in `.phase-15`. The showrunner sent that fix to sdlc (09:59 EST).
   - cargo-berth does not change for doubled ids. No parser rule. With correct ids, the existing test `first_release_checkpoints_a_phase_commit_that_updates_the_director_plan` covers this shape.

Fix rules:

1. **Group.** Claims in one worktree whose session ids have the same base form one group. A director claim has the session id `<base>`; a phase claim has `<base>.phase-<label>` (`session::PHASE_SESSION_INFIX`). A director claim is not necessary: two phase claims of one base form a group (case 4). Read session ids from the claim journal events. Claims of another session in the same worktree are not group members; today's rules for them do not change. Source: showrunner, accepted 2026-12-02.
2. **Range.** In `same_checkout_checkpoint_tip` (`phase_boundary.rs:63`), a group member is not `earlier`, `later` or `shared_start` work, and its pending tip is not work to exclude. The release does not try to separate a group member's commits by scope. The member's checkpoint range is its claim start to the tip that today's rules give with the group members left out.
3. **Proof.** Each path of each commit in that range that the target does not reach must be in the scope of the releasing reservation or of a group member. A path outside each group scope still refuses with `AmbiguousCheckpoint`.
4. **Each member.** When one group member already has a protected tip, a later release of another member gives that member its own tip by the same rule. Two members can record the same protected tip.
5. **Other causes.** Fix each cause that the diagnosis names but rules 1–4 do not cover (case 1 is a lone claim), at the function the diagnosis names. Keep the protection for commits of a live claim of another worktree. A commit that the target or the repository trunk head already reaches is never phase work (case 4: sync merges bring trunk commits that the target does not reach; director call, 2026-12-02).
6. **Docs.** Change the "Scopes split a shared start" bullet in `docs/cargo-berth/as-built/phase-reservations.md` (:242) to state the group rule. Do this in the same commit.

Expected outcomes of the case tests:
- Case 3: `release` exits 0, status `checkpointed`, protected tip = the checkpoint commit.
- Case 2: `release` exits 0, status `released`, protected tip = the head; the target already holds it.
- Case 1: `release` exits 0, status `checkpointed`, protected tip = the checkpoint commit.
- Case 4: `release` of the first phase claim exits 0, status `checkpointed`, protected tip = its checkpoint commit, although earlier commits in its range hold paths of both claims and a sync merge brings trunk commits that the target does not reach. Then the second phase claim's release records its own checkpoint. The live praxis range also holds `6419fb8ed5`, with 14 paths outside each group scope; release keeps refusing those until praxis adds them to a group reservation.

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

### Phase 4 — Release proof accepts clean landed imports and the hana releases that still refuse  · status: todo

**Depends on:** Phase 1

#### Work Order

**Goal:** `cargo-berth release` checkpoints a clean import of landed trunk work (F025) and each hana case below that still refuses after Phase 1. Release never checkpoints a claimed edit on an unclaimed path (F023 stays refused).

**Spec:**

1. **F025 (blocker, from the Phase 1 closure review).** `crates/cargo-berth/src/git/paths.rs:118` requires both merge replays to pass. History: from one base, local `main` edits unowned `src/a.rs`; `origin/main` renames it to `other/a.rs`; the phase edits only `phase.rs` and merges both. The no-renames replay reports an unowned modify/delete conflict, so release refuses. Expected: release exits 0, `checkpointed`. Astra's notes on attribution per parent: `/tmp/claude/astra/20261202T185859Z-2435825/review.md` items 2 and 4.
2. **F026 (minor).** `crates/cargo-berth/src/git/reachability.rs:779` passes `-Xno-renames` to `git merge-tree`. Git 2.42 rejects it, so a clean trunk merge fails the proof. Remove the need, or refuse with a message that names the Git version.
3. **hana cases (refused before Phase 1).** Replay each against the Phase 1 build. A case that still refuses gets its function, file, line and refusing value, a fixture, and a fix by the Phase 1 rules.
   - fusion P1: `01a22f67` and `01a22ad1-36e1` in one checkout, HEAD `b95dd9ebc901`. Records: `/session/worktree-3/run/67128948-6a55-4b85-aadf-db80afbf64dd/berth-release-p1/README.txt`.
   - errors P22: `01a23454` and `01a23425`, checkout removed. Records: `/session/hana_catalyst-errors/run/a14ea863-3acc-4120-ad9d-0e0f30714f41/berth_release_p22/README.md`.
   - inspectors P17: `01a1e7d2` and `01a1f5ac` (active), `01a1dd1d` (outstanding), HEAD `c18e8a96c2` in `/home/natepiano/worktrees/hana/inspectors/p17`. Records: `/session/hana/claude-1000/-home-natepiano-worktrees-hana-hana-worktree/439f9cfc-4aef-41ce-931a-c7abac39327e/scratchpad/berth_refusals/README.md`.
   - research Margins: `01a231ce`, tip `e3eb554191`, start `bddad46e0b`. Records: the P17 folder above.
4. **Phase 1 minors carried here.** F005 (`verb/release.rs:677`: the landed test uses the upstream tip, which can lag local trunk). F006 (`phase_session_base` splits at the first `.phase-` infix; parse in the session module).
5. Add fixture rows for a criss-cross merge with a rename and for the documented pre-start phase rename.

**Files:** `crates/cargo-berth/src/git/paths.rs`, `crates/cargo-berth/src/git/reachability.rs`, `crates/cargo-berth/src/reservation/phase_boundary/`, `crates/cargo-berth/src/verb/release.rs`, `crates/cargo-berth/src/session/mod.rs`, `crates/cargo-berth/tests/support/integration_templates.rs`, `crates/cargo-berth/tests/recorded_templates.rs`, `crates/cargo-berth/tests/lifecycle.rs`, `docs/cargo-berth/as-built/phase-reservations.md`.

**Workers:** 1 writer + 1 tester, as in Phase 1.

**Acceptance gate:**
- `bash ~/.claude/scripts/direct/verify.sh test cargo-berth` and `bash ~/.claude/scripts/direct/verify.sh lint cargo-berth` pass. Each new test runs in under 1 s.
- The F025 row checkpoints; the F023 and F022 rows still refuse.
- The phase report gives each hana case's outcome on the Phase 4 build.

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
