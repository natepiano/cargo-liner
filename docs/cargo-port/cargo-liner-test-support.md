# Remove the test support crates (List 5854)

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** Delete `cargo-berth-test-support` and `census-test-support`. Each crate owns the test help that it uses.

> **As-built disposition: amend** — `docs/cargo-berth/as-built/check-under-load.md`, `docs/cargo-berth/as-built/hook-cost.md`, `docs/cargo-berth/as-built/test-git-and-discovery.md`, `docs/cargo-handler/as-built/startup.md`

## Delegation Context

- **Project:** cargo-liner workspace — the test help of `cargo-style`, `cargo-berth`, `cargo-handler` and `cargo-tile`
- **Project started:** 2026-12-22T04:58:48.644+00:00
- **Stack:** Rust 2024, `std::process`, `tempfile`, `nix` 0.29, cargo-nextest
- **Layout:** `crates/cargo-style/{src,tests}`, `crates/cargo-berth/{src,tests}`, `crates/tui_pane/src`, `crates/cargo-handler/src/census`, `crates/cargo-tile/src/census`
- **Key files:** `crates/cargo-style/src/next/decision_staff.rs` — the pattern for file-backed output and the timed wait; `crates/cargo-berth-test-support/src/lib.rs` — the interface that goes; `crates/tui_pane/src/support/contrast.rs` — the form of a test feature
- **Test lanes:** `crates/cargo-style/tests`, `crates/cargo-berth/tests`, `crates/tui_pane/tests`; cargo-handler and cargo-tile use unit tests here
- **Build:** `bash ~/.claude/scripts/direct/verify.sh check [<pkg>]`
- **Test:** `bash ~/.claude/scripts/direct/verify.sh test [<pkg>[,<pkg>...]]`
- **Lint:** `bash ~/.claude/scripts/direct/verify.sh lint [<pkg>]`
- **Invariants:**
  - Copy no source lines from one crate to another (nate: small runner, no copy; List 5854 order).
  - Add no third-party crate, and no `rustix` line in cargo-style (List 5854 order).
  - Change no cargo-berth behavior, and add no public test name there (List 5854 order; morty's yes).
  - Only `[dev-dependencies]` lines turn on `census-test` (nate, Dec 22 11:04 +07).
  - Release nothing. `tui_pane` is a published crate (List 5854 order).
  - Leave the files of an open style branch to its writer (List 5854 order).
  - Base: main `008441385`, which holds List 5903. Phase 1 has its own checkpoint and merge, because later work on tui_pane waits for it (showrunner, Dec 22 11:59 +07).

## Phases

### Phase 1 — The census helper lives in tui_pane behind census-test  · status: done

#### Work Order

**Goal:** cargo-handler and cargo-tile tests use `tui_pane::StdinEchoExecutable`, and `census-test-support` is gone.

**Spec:**
- Move `crates/census-test-support/src/lib.rs` with `git mv` to `crates/tui_pane/src/support/stdin_echo_executable.rs`. Keep the type, its three methods and their behavior.
- Add the feature `census-test = []` to `crates/tui_pane/Cargo.toml`. It is not in `default`.
- Gate `mod support` in `lib.rs` with `any(test, feature = "contrast-test", feature = "census-test")`. In `support/mod.rs`, gate `contrast` with `any(test, feature = "contrast-test")` and the new module with `feature = "census-test"`.
- In `lib.rs`, add `#[cfg(feature = "census-test")] #[doc(hidden)] pub use support::StdinEchoExecutable;`. `support/mod.rs` keeps the module private and re-exports the type. This is the one new public name.
- In cargo-handler and cargo-tile, change the `[dev-dependencies]` line of `tui_pane` to `features = ["census-test", "contrast-test"]` and remove the `census-test-support` line. Leave the `[dependencies]` lines of `tui_pane` as they are.
- Remove the workspace dependency and the package. Update `Cargo.lock` through the build.

**Files:**
- `crates/census-test-support/Cargo.toml` — deleted
- `crates/census-test-support/src/lib.rs` — moved
- `crates/tui_pane/src/support/stdin_echo_executable.rs` — the moved helper
- `crates/tui_pane/src/support/mod.rs` — module gates
- `crates/tui_pane/src/lib.rs` — gate and hidden export
- `crates/tui_pane/Cargo.toml` — the feature
- `crates/cargo-handler/Cargo.toml` — dev-dependency lines
- `crates/cargo-handler/src/census/scan.rs` — two paths
- `crates/cargo-tile/Cargo.toml` — dev-dependency lines
- `crates/cargo-tile/src/census/refresh_worker_tests.rs` — one path
- `Cargo.toml` — workspace dependency removed
- `Cargo.lock` — package removed
- `docs/cargo-handler/as-built/startup.md` — the new location of the helper

**Workers:** 1 writer — the move is one small change and nothing splits
- `impl` — all files; hub: `crates/tui_pane/src/lib.rs`

**State:** none

**Constraints from prior phases:**

**Acceptance gate:**
- `verify.sh check tui_pane --features census-test` and `verify.sh check tui_pane` pass, so the feature builds alone and the crate builds without it.
- `verify.sh test tui_pane,cargo-handler,cargo-tile` passes on natedev and on the Mac. The Mac run proves the signed copy of `/bin/cat`.
- Test-only proof, on the checkpoint commit:
  1. `git grep -n census-test -- '*.toml'` shows the definition in tui_pane and two lines, both under `[dev-dependencies]`.
  2. `cargo tree --workspace -e features,no-dev` has no `census-test` line. `cargo tree -p cargo-handler -e features` and `cargo tree -p cargo-tile -e features` each have one, so the search can find it.
  3. The programs from `verify.sh build cargo-handler` and `verify.sh build cargo-tile` do not hold the text `census exec fixture`. The test programs of both crates hold it.

### Phase 2 — cargo-style has its own test runner  · status: done

#### Work Order

**Goal:** A small runner in cargo-style starts, feeds, limits and stops test children, and the free test files use it.

**Spec:**
- Move the wait loop of `decision_staff.rs` (`StaffChild`, `wait_for_staff`) to `crates/cargo-style/src/child_wait.rs` with general names. `decision_staff.rs` calls it. Behavior does not change. This is the one shared wait loop, so the runner needs no second one.
- Write `crates/cargo-style/src/test_process.rs`, about 165 lines. `main.rs` mounts it under `#[cfg(test)]`; an integration root mounts it and `child_wait.rs` with `#[path]`. Its interface:
  - `TestProcess::start(&mut std::process::Command) -> io::Result<TestProcess>`: a new process group, stdin as a pipe, stdout and stderr to two `tempfile::tempfile()` files, one mutex around the spawn.
  - `id(&self) -> u32`, `wait_with_output(self)`, `output_with_input(self, &[u8])`, each with the 30 s limit.
  - `output(&mut Command)` and `output_within(&mut Command, Duration)`: start and collect in one call.
  - `git_command() -> Command`: `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CONFIG_NOSYSTEM=1`, `gc.auto=0` and `maintenance.auto=false` through `GIT_CONFIG_COUNT`.
  - `private_directory(prefix: &str) -> TempDir`: mode 0700, removed on drop, in the system temporary folder. The path is canonical, because the macOS temporary folder is behind a link.
- After the child exits or reaches its limit, stop the group with `nix::sys::signal::killpg`, reap the direct child, then read both files. A normal exit reaps the child before the signal. This is accepted: a group with a live member keeps its ID, and the system gives out process IDs in sequence, so an empty group's ID does not return in that interval. `nix` has no `waitid` on macOS, and cargo-style gets no `rustix` line. A limit returns an `io::ErrorKind::TimedOut` error that names the program. Drop does the same stop and reap.
- Write the input on a detached thread. Nothing joins it, because a descendant in another process group can hold stdin past the limit. A closed input pipe is not an error: a child can exit before it reads all input.
- Add `nix = { workspace = true, features = ["signal"] }` under `[dev-dependencies]`. cargo-style has `nix` today, so no new crate enters.
- Tests use `std::process::Command` as the builder and never call its `output`, `status` or `spawn` directly.
- Write the checks in `crates/cargo-style/src/test_process_tests.rs`, mounted from `main.rs` only, so each check registers once. No check sleeps for more than a fraction of a second.
- Write the code from this Spec. Do not take lines from `cargo-berth` or `cargo-berth-test-support`.
- Keep the `cargo-berth-test-support` dev-dependency. The files of Phase 3 still use it.

**Files:**
- `crates/cargo-style/src/child_wait.rs` — the wait loop, moved
- `crates/cargo-style/src/next/decision_staff.rs` — calls the moved loop
- `crates/cargo-style/src/test_process.rs` — the runner
- `crates/cargo-style/src/test_process_tests.rs` — its checks
- `crates/cargo-style/src/main.rs` — three module lines
- `crates/cargo-style/Cargo.toml` — one dev-dependency line
- `crates/cargo-style/src/binding/scope_tests.rs` — uses the runner
- `crates/cargo-style/src/fact_store/store.rs` — uses the runner
- `crates/cargo-style/src/footprint/reservations_tests.rs` — uses the runner
- `crates/cargo-style/src/history_reader.rs` — uses the runner
- `crates/cargo-style/src/next/sync_tests.rs` — uses the runner
- `crates/cargo-style/src/proposal_withdrawal.rs` — uses the runner
- `crates/cargo-style/src/rename_applied/applied_reader.rs` — uses the runner
- `crates/cargo-style/tests/coverage.rs` — uses the runner
- `crates/cargo-style/tests/ticket_extension.rs` — uses the runner
- `crates/cargo-style/tests/version.rs` — uses the runner

**Workers:** 1 writer + 1 tester — the runner and its callers are one chain; the checks come from the Spec
- `impl` — all files except the checks; hub: `crates/cargo-style/src/main.rs`
- `test` — `crates/cargo-style/src/test_process_tests.rs`: a limit stops the group and names the program; a descendant that holds the output does not block; 1 MiB of input with both outputs; an early exit with unread input; two children started before either is collected; drop stops the group; the folder has mode 0700 and goes on drop

**State:** none

**Constraints from prior phases:** None. This phase and Phase 1 share no file.

**Acceptance gate:**
- `verify.sh test cargo-style` passes on natedev and on the Mac.
- `git grep -n rustix -- crates/cargo-style` is empty, and `Cargo.lock` gains no package.
- The test count of cargo-style falls by none, and the new checks register once each.

### Phase 3 — The last cargo-style tests leave cargo-berth-test-support  · status: todo

#### Work Order

**Goal:** No cargo-style file names `cargo-berth-test-support`.

**Spec:**
- Start when the style branches r1691rest, l113h, l113e and s5 are on main. The showrunner reports each one. They change `tests/ticket.rs`, `src/finding_source.rs` and `src/binding/applied/mod.rs`.
- `tests/ticket.rs` passes a `FixtureCommand` to `tests/support/process.rs`. That file and `tests/support/git_command.rs` serve almost all other test roots. One change therefore moves all of them.
- Delete `tests/support/process.rs`. Its callers use `test_process`. Keep `TestResult` in `tests/support/mod.rs` or beside its users.
- `next_directory` in `tests/next.rs` keeps its `/dev/shm` choice and uses `private_directory` for the other case.
- The builders in `tests/support/parity_checkout.rs` and `tests/support/fixed.rs` return a `Command`. Their callers in `src/footprint/reservations_tests.rs` and `tests/coverage.rs` then use the runner, not `Command::output`.
- Remove the `cargo-berth-test-support` line from `Cargo.toml`.

**Files:**
- `crates/cargo-style/Cargo.toml` — dev-dependency removed
- `Cargo.lock` — edge removed
- `crates/cargo-style/tests/sites_prefilter.rs` — mounts the runner
- `crates/cargo-style/tests/sites_source.rs` — mounts the runner
- `crates/cargo-style/tests/sites_structure.rs` — mounts the runner
- `crates/cargo-style/tests/sites_types.rs` — mounts the runner
- `crates/cargo-style/tests/support/mod.rs` — module links
- `crates/cargo-style/src/binding/applied/mod.rs` — uses the runner
- `crates/cargo-style/src/finding_source.rs` — uses the runner
- `crates/cargo-style/src/footprint/reservations_tests.rs` — one call uses the runner
- `crates/cargo-style/tests/coverage.rs` — one call uses the runner
- `crates/cargo-style/tests/declaration_reading.rs` — uses the runner
- `crates/cargo-style/tests/fact_store.rs` — uses the runner
- `crates/cargo-style/tests/finding_anchor.rs` — uses the runner
- `crates/cargo-style/tests/finding_withdrawal.rs` — uses the runner
- `crates/cargo-style/tests/footprint.rs` — uses the runner
- `crates/cargo-style/tests/lint_records.rs` — uses the runner
- `crates/cargo-style/tests/next.rs` — uses the runner
- `crates/cargo-style/tests/original_site.rs` — uses the runner
- `crates/cargo-style/tests/outside_rename.rs` — uses the runner
- `crates/cargo-style/tests/proposal_withdrawal.rs` — uses the runner
- `crates/cargo-style/tests/queue.rs` — uses the runner
- `crates/cargo-style/tests/rename_admission.rs` — uses the runner
- `crates/cargo-style/tests/rename_applied.rs` — uses the runner
- `crates/cargo-style/tests/same_declaration.rs` — uses the runner
- `crates/cargo-style/tests/sites.rs` — uses the runner
- `crates/cargo-style/tests/sites/parity.rs` — uses the runner
- `crates/cargo-style/tests/support/anchored_renames.rs` — uses the runner
- `crates/cargo-style/tests/support/bulk.rs` — uses the runner
- `crates/cargo-style/tests/support/fixed.rs` — uses the runner
- `crates/cargo-style/tests/support/git_command.rs` — uses the runner
- `crates/cargo-style/tests/support/parity.rs` — uses the runner
- `crates/cargo-style/tests/support/parity_checkout.rs` — uses the runner
- `crates/cargo-style/tests/support/process.rs` — uses the runner
- `crates/cargo-style/tests/support/test_files.rs` — uses the runner
- `crates/cargo-style/tests/support/ticket_proofs.rs` — uses the runner
- `crates/cargo-style/tests/support/yield_couplings.rs` — uses the runner
- `crates/cargo-style/tests/support/yield_decisions.rs` — uses the runner
- `crates/cargo-style/tests/ticket.rs` — uses the runner
- `crates/cargo-style/tests/ticket_work.rs` — uses the runner

**Workers:** 1 writer — the shared support files tie the roots together
- `impl` — all files; hub: `crates/cargo-style/tests/support/mod.rs`

**State:** none

**Constraints from prior phases:** The runner is `crates/cargo-style/src/test_process.rs`. It needs `child_wait.rs` mounted beside it.

**Acceptance gate:**
- `verify.sh test cargo-style` passes on natedev and on the Mac, with the same test names as before the phase.
- `git grep -nE 'cargo.berth.test.support' -- crates/cargo-style` is empty.

### Phase 4 — cargo-berth owns its fixtures and cargo-berth-test-support is gone  · status: todo

#### Work Order

**Goal:** The fixtures are test code of cargo-berth, no source link crosses a package boundary for them, and the package is deleted.

**Spec:**
- Move `crates/cargo-berth-test-support/src` to `crates/cargo-berth/tests/support/fixtures` with `git mv`, and its three `fixtures` files to `crates/cargo-berth/tests/fixtures`. `lib.rs` becomes `mod.rs`.
- The three links to `child.rs`, `spawn_lock.rs` and `constants/child.rs` (List 5845 step 2b) go. In the unit-test build, the fixtures use the `git` modules of the crate and their one spawn lock. An integration root mounts the same product files with `#[path]` inside the package.
- `src/main.rs` mounts the fixtures under `#[cfg(test)]`. Twenty integration roots mount them; `process_start_budget.rs` does not. One `dead_code` attribute and one `unused_imports` attribute at each mount kind cover partial use.
- Move the seven direct checks outside the tree that each root includes, so each registers once.
- `git/command.rs` in the test build uses the local spawn observation. Keep the lock proof in `src/git/read.rs`.
- In `.config/nextest.toml`, the scratch wrapper and the slow-timeout filter become `package(cargo-berth)`.
- Correct both `--exact` self-calls (`repository_template.rs`, `git_driver/mod.rs`) to the new test names.
- Product code changes only in `#[cfg(test)]` parts and in the comments that name the old crate.
- Start after Phase 3 is on main. The branches style-skip2774 and style-split2775 are dead: List 3108 replaced both. Do not land their changes and do not delete them (style, Dec 22).
- Send the showrunner the change of the crate name in `~/.claude/scripts/feature_log/feature_log.py:103` and `~/.claude/docs/as-built/feature-log.md:38`. Do not edit `~/.claude`.

**Files:**
- `Cargo.toml` — workspace dependency removed
- `Cargo.lock` — package removed
- `.config/nextest.toml` — two filters
- `crates/cargo-berth/Cargo.toml` — dev-dependencies of the fixtures
- `crates/cargo-berth/src/main.rs` — test mounts
- `crates/cargo-berth/src/git/mod.rs` — the local lock
- `crates/cargo-berth/src/git/child.rs` — comment
- `crates/cargo-berth/src/git/spawn_lock.rs` — comment
- `crates/cargo-berth/src/git/constants/child.rs` — comment
- `crates/cargo-berth/tests/check-test-scratch.sh` — script path
- `crates/cargo-berth/tests/setup-recorded-templates.sh` — script path
- `docs/cargo-berth/as-built/check-under-load.md` — new location
- `docs/cargo-berth/as-built/hook-cost.md` — new location
- `docs/cargo-berth/as-built/test-git-and-discovery.md` — new location
- `docs/cargo-port/cargo-liner-handler.md` — current location beside lines 1420 and 1429
- `crates/cargo-berth/src/board/test_support.rs` — uses the local fixtures
- `crates/cargo-berth/src/gate/install.rs` — uses the local fixtures
- `crates/cargo-berth/src/gate/permit.rs` — uses the local fixtures
- `crates/cargo-berth/src/gate/rewrite.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/command.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/fixture.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/patch.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/reachability.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/read.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/refs/mod.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/constants.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/engine.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/handle.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/lock.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/test_support.rs` — uses the local fixtures
- `crates/cargo-berth/src/reconcile.rs` — uses the local fixtures
- `crates/cargo-berth/src/reservation/containment.rs` — uses the local fixtures
- `crates/cargo-berth/src/verb/board.rs` — uses the local fixtures
- `crates/cargo-berth/src/verb/check.rs` — uses the local fixtures
- `crates/cargo-berth/src/verb/release/checkpoint_ownership_tests.rs` — uses the local fixtures
- `crates/cargo-berth/src/verb/release/mod.rs` — uses the local fixtures
- `crates/cargo-berth/src/worktree/liveness.rs` — uses the local fixtures
- `crates/cargo-berth/tests/answers.rs` — uses the local fixtures
- `crates/cargo-berth/tests/board.rs` — uses the local fixtures
- `crates/cargo-berth/tests/checkpoint_groups.rs` — uses the local fixtures
- `crates/cargo-berth/tests/compaction.rs` — uses the local fixtures
- `crates/cargo-berth/tests/drift.rs` — uses the local fixtures
- `crates/cargo-berth/tests/edges.rs` — uses the local fixtures
- `crates/cargo-berth/tests/engine_instructions.rs` — uses the local fixtures
- `crates/cargo-berth/tests/fixture_storage.rs` — uses the local fixtures
- `crates/cargo-berth/tests/front_end_corpus.rs` — uses the local fixtures
- `crates/cargo-berth/tests/gate.rs` — uses the local fixtures
- `crates/cargo-berth/tests/hooks.rs` — uses the local fixtures
- `crates/cargo-berth/tests/ledger.rs` — uses the local fixtures
- `crates/cargo-berth/tests/lifecycle.rs` — uses the local fixtures
- `crates/cargo-berth/tests/liveness.rs` — uses the local fixtures
- `crates/cargo-berth/tests/overlap.rs` — uses the local fixtures
- `crates/cargo-berth/tests/parallel_phases.rs` — uses the local fixtures
- `crates/cargo-berth/tests/presentation.rs` — uses the local fixtures
- `crates/cargo-berth/tests/reader_compat.rs` — uses the local fixtures
- `crates/cargo-berth/tests/recorded_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/absent_holder_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/answers_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/board_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/compaction_fixture.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/covered_branch_template.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/drift_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/drift_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/edges_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/edges_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/engine_instruction_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/gate_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/gate_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/held_mutation_lock.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/history_restore.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/hook_evidence_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/hook_repository.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/integration_parent_reservations.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/integration_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/ledger_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/lifecycle_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/liveness_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/ordered_target_pair_template.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/overlap_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/parallel_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/pending_rewrite_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/presentation_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/proof_subject_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/reader_compat_hooks.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/reanchoring.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/reanchoring_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/recorded_history.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/split_rebase.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/successor_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/target_rebase_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/temporary_directories.rs` — uses the local fixtures
- `crates/cargo-berth-test-support/Cargo.toml` — moved or deleted
- `crates/cargo-berth-test-support/fixtures/active_phase_claim.rs` — moved or deleted
- `crates/cargo-berth-test-support/fixtures/prepared_lock_tests.rs` — moved or deleted
- `crates/cargo-berth-test-support/fixtures/shared_phase_checkpoint.json` — moved or deleted
- `crates/cargo-berth-test-support/src/berth_command.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/command_deadline.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/constants.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/directory_snapshot.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/fixture-storage.sh` — moved or deleted
- `crates/cargo-berth-test-support/src/fixture_command.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/fixture_directory.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/git_driver/history.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/git_driver/mod.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/git_trace.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/hook_command.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/hook_history.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/integration_repository.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/journal_records.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/lib.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/recorded_history.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/repository_template.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/scratch_repository.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/spawn_observation.rs` — moved or deleted
- `crates/cargo-berth-test-support/src/test_process_group.rs` — moved or deleted

**Workers:** 2 writers — the unit-test side and the integration side
- `impl` — `crates/cargo-berth/src`, the moved fixtures, manifests and `.config/nextest.toml`; hub: `crates/cargo-berth/src/main.rs`
- `test` — opens as impl: `crates/cargo-berth/tests` roots, `tests/support`, scripts and documents

**State:** none

**Constraints from prior phases:** Phase 3 removed the last user outside cargo-berth.

**Acceptance gate:**
- `verify.sh test cargo-berth` passes on natedev and on the Mac. The seven fixture checks, the four child checks and the lock proof each register once.
- The list of cargo-berth test names before and after differs only by the moved checks.
- `git diff` of `crates/cargo-berth/src` shows no change outside test code and comments.
- `git grep -nE 'cargo.berth.test.support' -- crates .config Cargo.toml Cargo.lock` shows only the synthetic name in `crates/cargo-port/src/tui/finder/pane.rs`.
- No `#[path]` or `include!` outside cargo-berth names a cargo-berth file.
