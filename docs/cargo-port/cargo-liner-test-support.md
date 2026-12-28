# Remove the test support crates (List 5854)

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** Delete `cargo-berth-test-support` and `census-test-support`. Each crate owns the test help that it uses.

> **As-built disposition: amend** — `docs/cargo-berth/as-built/check-under-load.md`, `docs/cargo-berth/as-built/hook-cost.md`, `docs/cargo-berth/as-built/test-git-and-discovery.md`, `docs/cargo-handler/as-built/startup.md`

## Delegation Context

- **Project:** cargo-liner workspace — the test help of `cargo-style`, `cargo-berth`, `cargo-handler` and `cargo-tile`
- **Project started:** 2026-12-22T04:58:48.644+00:00
- **Stack:** Rust 2024, `std::process`, `tempfile`, `nix` 0.29, cargo-nextest
- **Layout:** `crates/cargo-style/{src,tests}`, `crates/cargo-berth/{src,tests}`, `crates/tui_pane/src`, `crates/cargo-handler/src/census`, `crates/cargo-tile/src/census`
- **Key files:** `crates/cargo-style/src/next/decision_staff.rs` — the pattern for file-backed output and the timed wait; `crates/cargo-berth/tests/support/fixtures/mod.rs` — the interface of the cargo-berth fixtures, which was `crates/cargo-berth-test-support/src/lib.rs`; `crates/tui_pane/src/support/contrast.rs` — the form of a test feature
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

#### As-built

- `tui_pane::StdinEchoExecutable` is the shared test helper for a process that changes its program and keeps its process ID. It is behind the feature `census-test` and hidden from the docs.
- The feature is not in `default`. Only the `[dev-dependencies]` lines of cargo-handler and cargo-tile turn it on, so no shipped program holds the helper.
- `support/mod.rs` keeps the module private and re-exports the type.
- The package `census-test-support` is gone.

**Files:**
- `crates/tui_pane/src/support/stdin_echo_executable.rs` — the helper
- `crates/tui_pane/src/support/mod.rs`, `crates/tui_pane/src/lib.rs` — the gates and the re-export
- `crates/tui_pane/Cargo.toml` — the feature
- `docs/cargo-handler/as-built/startup.md` — the location of the helper

**Gotchas:** On macOS the helper runs a signed copy of `/bin/cat`, so a change of the helper needs a Mac test run.

### Phase 2 — cargo-style has its own test runner  · status: done

#### As-built

- `child_wait.rs` holds the one timed wait loop: `wait_for_exit`, `read_output` and `ChildWait`. The staff snapshot in `decision_staff.rs` and the test runner both use it.
- `test_process.rs` is the test runner: `TestProcess` with `start`, `id` and `output_with_input`, and the functions `output`, `output_within`, `git_command` and `private_directory`.
- Each test child has its own process group and writes its output to files. The default limit is 30 s. At the limit, the runner stops the group and returns a `TimedOut` error that names the program. Drop also stops the group.
- `test_process_tests.rs` holds the checks. Only `main.rs` mounts it, so each check registers once.

**Files:**
- `crates/cargo-style/src/child_wait.rs` — the wait loop
- `crates/cargo-style/src/test_process.rs` — the runner
- `crates/cargo-style/src/test_process_tests.rs` — its checks

**Binds later work:** An integration root mounts `child_wait.rs` and `test_process.rs` with `#[path]`. Tests build a `std::process::Command` and never call its `output`, `status` or `spawn`.

**Gotchas:**
- Nothing joins the input thread, because a descendant in another process group can hold stdin open past the limit.
- A normal exit reaps the child before the group signal. A group with a live member keeps its ID, and process IDs are given in sequence, so the ID does not return in that interval.
- `private_directory` returns a canonical path, because the macOS temporary folder is behind a link.

**Ruled out:** A signal before the reap: `nix` has no `waitid` on macOS, and cargo-style gets no `rustix` line.

### Phase 3 — The last cargo-style tests leave cargo-berth-test-support  · status: done

#### Work Order

**Goal:** No cargo-style file names `cargo-berth-test-support`.

**Spec:**
- Start when the style branches r1691rest, l113h, l113e and s5 are on main. The showrunner reports each one. They change `tests/ticket.rs`, `src/finding_source.rs` and `src/binding/applied/mod.rs`.
- Before this phase, `tests/ticket.rs` passed a `FixtureCommand` to `tests/support/process.rs`. That file and `tests/support/git_command.rs` served almost all other test roots. One change therefore moves all of them.
- Delete `tests/support/process.rs`. Its callers use `test_process`. Keep `TestResult` in `tests/support/mod.rs` or beside its users.
- `tests/next.rs` mounts `tests/support/parity.rs`, runs its commands with the runner and uses `private_directory`.
- The builder in `tests/support/fixed.rs` returns a `Command`. Its callers in `src/footprint/reservations_tests.rs` and `tests/coverage.rs` then use the runner, not `Command::output`.
- The runner stops a descendant that survives its parent. The call succeeds. The old `output` call returned an error.
- Remove the `cargo-berth-test-support` line from `Cargo.toml`.

**Files:**
- `crates/cargo-style/src/binding/applied/mod.rs` — uses the runner
- `crates/cargo-style/src/finding_source.rs` — uses the runner
- `crates/cargo-style/src/footprint/footprint_reader.rs` — uses `private_directory`
- `crates/cargo-style/src/footprint/reservations_tests.rs` — uses the runner
- `crates/cargo-style/src/queue/selection.rs` — uses `private_directory`
- `crates/cargo-style/src/test_process.rs` — the runner; a caller can give it a file for stderr
- `crates/cargo-style/src/test_process_tests.rs` — the runner tests
- `crates/cargo-style/tests/coverage.rs` — uses the runner
- `crates/cargo-style/tests/declaration_reading.rs` — uses the runner
- `crates/cargo-style/tests/fact_store.rs` — uses the runner
- `crates/cargo-style/tests/finding_anchor.rs` — uses the runner
- `crates/cargo-style/tests/finding_withdrawal.rs` — uses the runner
- `crates/cargo-style/tests/footprint.rs` — uses the runner
- `crates/cargo-style/tests/ledger_guards.rs` — uses the runner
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
- `crates/cargo-style/tests/sites_structure.rs` — uses the runner
- `crates/cargo-style/tests/support/anchored_renames.rs` — uses the runner
- `crates/cargo-style/tests/support/bulk.rs` — uses the runner
- `crates/cargo-style/tests/support/fixed.rs` — uses the runner
- `crates/cargo-style/tests/support/git_command.rs` — uses the runner
- `crates/cargo-style/tests/support/host.rs` — uses the runner
- `crates/cargo-style/tests/support/mod.rs` — module links
- `crates/cargo-style/tests/support/parity.rs` — uses the runner
- `crates/cargo-style/tests/support/process.rs` — deleted
- `crates/cargo-style/tests/support/test_files.rs` — uses the runner
- `crates/cargo-style/tests/support/test_result.rs` — new; the shared result type
- `crates/cargo-style/tests/support/ticket_proofs.rs` — uses the runner
- `crates/cargo-style/tests/support/ticket_writer.rs` — uses the runner
- `crates/cargo-style/tests/support/yield_couplings.rs` — uses the runner
- `crates/cargo-style/tests/support/yield_decisions.rs` — uses the runner
- `crates/cargo-style/tests/ticket.rs` — uses the runner
- `crates/cargo-style/tests/ticket_work.rs` — uses the runner
- `crates/cargo-style/Cargo.toml` — dev-dependency removed
- `Cargo.lock` — edge removed

**Workers:** 1 writer — the shared support files tie the roots together
- `impl` — all files; hub: `crates/cargo-style/tests/support/mod.rs`

**State:** none

**Constraints from prior phases:**
- The runner is `crates/cargo-style/src/test_process.rs`. An integration root mounts `child_wait.rs` and `test_process.rs` with `#[path]`, and puts `#[expect(dead_code, reason = "…")]` on the runner when it uses only part of it. `tests/version.rs` shows the form.
- Interface: `output(&mut Command)`, `output_within(&mut Command, Duration)`, `TestProcess::start(&mut Command)` with `id()` and `output_with_input(&[u8])`, `git_command()`, `private_directory(prefix)`. All commands are `std::process::Command`.
- The default limit is 30 s. A caller that needs a different limit uses `output_within`.
- `git_command` sets `GIT_CONFIG_COUNT=2`. A caller that adds config through the environment must raise the count and keep both entries.
- `private_directory` returns a canonical path.

**Acceptance gate:**
- `verify.sh test cargo-style` passes on natedev and on the Mac, with the same test names as before the phase.
- `git grep -nE 'cargo.berth.test.support' -- crates/cargo-style` is empty.

### Phase 4 — cargo-berth owns its fixtures and cargo-berth-test-support is gone  · status: done

#### Work Order

**Goal:** The fixtures are test code of cargo-berth, no source link crosses a package boundary for them, and the package was deleted.

**Spec:**
- The fixtures moved from `crates/cargo-berth-test-support/src` to `crates/cargo-berth/tests/support/fixtures`. `lib.rs` became `mod.rs`. Its three `fixtures` files moved to `crates/cargo-berth/tests/fixtures`.
- The unit tests use the crate's Git modules. Each integration root mounts `child.rs` and `spawn_lock.rs` through `tests/support/mod.rs`. The support module includes `constants/child.rs`. Each process has one spawn lock. Only the unit tests mount `src/git/child_tests.rs`.
- Under `#[cfg(test)]`, `src/main.rs` mounts `tests/support/fixtures/shared/mod.rs` as `fixtures`. The 19 integration roots use `mod support;`. Their `fixtures/mod.rs` declares `mod shared;` and the integration modules. It exports the names that the roots use.
- Each fixture module declaration permits `clippy::expect_used` only if its file or a child calls `.expect()`.
- The unit mounts have no lint expectations. In `tests/support/mod.rs`, the inner `dead_code` expectation covers unused fixture methods and Git child helpers. The outer `unused_imports` expectation covers only `mod fixtures`.
- Both Git mounts use `command_deadline.rs` and `test_process_group.rs`. Only `support::git` adds `child_mut`, `wait_with_output` and `fixture_output_with_deadline`.
- Move the seven direct checks outside the tree that each root includes, so each registers once.
- `git/command.rs` in the test build uses the local spawn observation. Keep the lock proof in `src/git/read.rs`.
- In `.config/nextest.toml`, the scratch wrapper and the slow-timeout filter become `package(cargo-berth)`.
- Use the new test names for the `--exact` calls in `tests/temporary_directories.rs`.
- Product code changes only in `#[cfg(test)]` parts and in the comments that name the old crate.
- Start after Phase 3 is on main. The branches style-skip2774 and style-split2775 are dead: List 3108 replaced both. Do not land their changes and do not delete them (style, Dec 22).
- Send the showrunner the change of the crate name in `~/.claude/scripts/feature_log/feature_log.py:103` and `~/.claude/docs/as-built/feature-log.md:38`. Do not edit `~/.claude`.

**Files:**
- `.config/nextest.toml` — two filters
- `Cargo.lock` — package removed
- `Cargo.toml` — workspace dependency removed
- `crates/cargo-berth-test-support/Cargo.toml` — deleted
- `crates/cargo-berth/Cargo.toml` — dev-dependencies of the fixtures
- `crates/cargo-berth/src/board/test_support.rs` — uses the local fixtures
- `crates/cargo-berth/src/gate/install.rs` — uses the local fixtures
- `crates/cargo-berth/src/gate/permit.rs` — uses the local fixtures
- `crates/cargo-berth/src/gate/rewrite.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/child.rs` — comment; its tests moved to `child_tests.rs`
- `crates/cargo-berth/src/git/child_tests.rs` — new; the tests of `child.rs`, only in the unit-test build
- `crates/cargo-berth/src/git/command.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/constants/child.rs` — comment
- `crates/cargo-berth/src/git/fixture.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/mod.rs` — the unit mounts for child checks, deadlines and process groups
- `crates/cargo-berth/src/git/patch.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/reachability.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/read.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/refs/mod.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/remote.rs` — uses the local fixtures
- `crates/cargo-berth/src/git/spawn_lock.rs` — comment
- `crates/cargo-berth/src/hook/bash_observation.rs` — uses the local fixtures
- `crates/cargo-berth/src/hook/state_digest.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/compaction/operation_records.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/constants.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/engine.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/handle.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/lock.rs` — uses the local fixtures
- `crates/cargo-berth/src/ledger/test_support.rs` — uses the local fixtures
- `crates/cargo-berth/src/main.rs` — test mounts
- `crates/cargo-berth/src/reconcile.rs` — uses the local fixtures
- `crates/cargo-berth/src/reservation/containment.rs` — uses the local fixtures
- `crates/cargo-berth/src/target_upstreams.rs` — uses the local fixtures
- `crates/cargo-berth/src/verb/board.rs` — uses the local fixtures
- `crates/cargo-berth/src/verb/check.rs` — uses the local fixtures
- `crates/cargo-berth/src/verb/release/checkpoint_ownership_tests.rs` — uses the local fixtures
- `crates/cargo-berth/src/verb/release/mod.rs` — uses the local fixtures
- `crates/cargo-berth/src/worktree/enrollment.rs` — uses the local fixtures
- `crates/cargo-berth/src/worktree/liveness.rs` — uses the local fixtures
- `crates/cargo-berth/tests/answers.rs` — uses the local fixtures
- `crates/cargo-berth/tests/board.rs` — uses the local fixtures
- `crates/cargo-berth/tests/check-test-scratch.sh` — script path
- `crates/cargo-berth/tests/checkpoint_groups.rs` — uses the local fixtures
- `crates/cargo-berth/tests/compaction.rs` — uses the local fixtures
- `crates/cargo-berth/tests/drift.rs` — uses the local fixtures
- `crates/cargo-berth/tests/edges.rs` — uses the local fixtures
- `crates/cargo-berth/tests/engine_instructions.rs` — uses the local fixtures
- `crates/cargo-berth/tests/fixtures/active_phase_claim.rs` — moved from `cargo-berth-test-support/fixtures/active_phase_claim.rs`
- `crates/cargo-berth/tests/fixtures/prepared_lock_tests.rs` — moved from `cargo-berth-test-support/fixtures/prepared_lock_tests.rs`
- `crates/cargo-berth/tests/fixtures/shared_phase_checkpoint.json` — moved from `cargo-berth-test-support/fixtures/shared_phase_checkpoint.json`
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
- `crates/cargo-berth/tests/setup-recorded-templates.sh` — script path
- `crates/cargo-berth/tests/support/absent_holder_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/answers_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/board_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/checkpoint_group_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/compaction_fixture.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/covered_branch_template.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/drift_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/drift_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/edges_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/edges_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/engine_instruction_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/fixtures/shared/berth_command.rs` — new place of the command fixture
- `crates/cargo-berth/tests/support/fixtures/command_deadline.rs` — moved from `cargo-berth-test-support/src/command_deadline.rs`
- `crates/cargo-berth/tests/support/fixtures/shared/constants.rs` — moved from `cargo-berth-test-support/src/constants.rs`
- `crates/cargo-berth/tests/support/fixtures/shared/directory_snapshot.rs` — moved from `cargo-berth-test-support/src/directory_snapshot.rs`
- `crates/cargo-berth/tests/support/fixtures/fixture-storage.sh` — moved from `cargo-berth-test-support/src/fixture-storage.sh`
- `crates/cargo-berth/tests/support/fixtures/shared/fixture_cache.rs` — moved from `cargo-berth-test-support/src/fixture_cache.rs`
- `crates/cargo-berth/tests/support/fixtures/shared/fixture_command.rs` — moved from `cargo-berth-test-support/src/fixture_command.rs`
- `crates/cargo-berth/tests/support/fixtures/shared/fixture_directory.rs` — moved from `cargo-berth-test-support/src/fixture_directory.rs`
- `crates/cargo-berth/tests/support/fixtures/integration_driver/history.rs` — moved from `cargo-berth-test-support/src/git_driver/history.rs`
- `crates/cargo-berth/tests/support/fixtures/shared/git_driver.rs` — moved from `cargo-berth-test-support/src/git_driver/mod.rs`
- `crates/cargo-berth/tests/support/fixtures/shared/git_trace.rs` — moved from `cargo-berth-test-support/src/git_trace.rs`
- `crates/cargo-berth/tests/support/fixtures/hook_command.rs` — moved from `cargo-berth-test-support/src/hook_command.rs`
- `crates/cargo-berth/tests/support/fixtures/hook_history.rs` — moved from `cargo-berth-test-support/src/hook_history.rs`
- `crates/cargo-berth/tests/support/fixtures/integration_driver/{mod,output}.rs` — Git output and reference reads for integration tests
- `crates/cargo-berth/tests/support/fixtures/integration_command.rs` — integration commands and shell scripts
- `crates/cargo-berth/tests/support/fixtures/integration_constants.rs` — constants for integration tests
- `crates/cargo-berth/tests/support/fixtures/shared/exit_code.rs` — exit code checks
- `crates/cargo-berth/tests/support/fixtures/shared/repository_seed.rs` — shared Git seeds
- `crates/cargo-berth/tests/support/fixtures/shared/mod.rs` — exports for unit and integration tests
- `crates/cargo-berth/tests/support/fixtures/integration_repository.rs` — moved from `cargo-berth-test-support/src/integration_repository.rs`
- `crates/cargo-berth/tests/support/fixtures/journal_records.rs` — moved from `cargo-berth-test-support/src/journal_records.rs`
- `crates/cargo-berth/tests/support/fixtures/mod.rs` — moved from `cargo-berth-test-support/src/lib.rs`
- `crates/cargo-berth/tests/support/fixtures/recorded_history.rs` — moved from `cargo-berth-test-support/src/recorded_history.rs`
- `crates/cargo-berth/tests/support/fixtures/repository_template.rs` — moved from `cargo-berth-test-support/src/repository_template.rs`
- `crates/cargo-berth/tests/support/fixtures/shared/scratch_repository.rs` — moved from `cargo-berth-test-support/src/scratch_repository.rs`
- `crates/cargo-berth/tests/support/fixtures/spawn_observation.rs` — moved from `cargo-berth-test-support/src/spawn_observation.rs`
- `crates/cargo-berth/tests/support/fixtures/test_process_group.rs` — moved from `cargo-berth-test-support/src/test_process_group.rs`
- `crates/cargo-berth/tests/support/gate_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/gate_mode.rs` — uses the local fixtures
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
- `crates/cargo-berth/tests/support/mod.rs` — new; the one mount of the fixtures and of the Git files for the integration roots
- `crates/cargo-berth/tests/support/ordered_target_pair_template.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/overlap_fixtures.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/parallel_templates.rs` — uses the local fixtures
- `crates/cargo-berth/tests/support/pause_pipe.rs` — uses the local fixtures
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
- `crates/cargo-berth/tests/temporary_directories.rs` — uses the local fixtures; holds the seven moved checks
- `docs/cargo-berth/as-built/check-under-load.md` — new location
- `docs/cargo-berth/as-built/hook-cost.md` — new location
- `docs/cargo-berth/as-built/test-git-and-discovery.md` — new location
- `docs/cargo-port/cargo-liner-handler.md` — current location beside lines 1420 and 1429
- `docs/cargo-port/cargo-liner-test-support.md` — this plan
- `docs/cargo-port/cargo-liner-berth-release-next.md` — new place of one child test

**Workers:** 2 writers — the unit-test side and the integration side
- `impl` — `crates/cargo-berth/src`, the moved fixtures, manifests and `.config/nextest.toml`; hub: `crates/cargo-berth/src/main.rs`
- `test` — opens as impl: `crates/cargo-berth/tests` roots, `tests/support`, scripts and documents

**State:** none

**Constraints from prior phases:** Phase 3 removed the last user outside cargo-berth.

**Acceptance gate:**
- `verify.sh test cargo-berth` passes on natedev and on the Mac. The seven fixture checks, the nine child checks and the lock proof each register once.
- The list of cargo-berth test names before and after differs only by the moved checks and the nine second registrations of the child tests, which are gone.
- `git diff` of `crates/cargo-berth/src` shows no change outside test code and comments.
- `git grep -nE 'cargo.berth.test.support' -- crates .config Cargo.toml Cargo.lock` shows only the synthetic name in `crates/cargo-port/src/tui/finder/pane.rs`.
- No `#[path]` or `include!` outside cargo-berth names a cargo-berth file.
