# berth-release — next items

Items for a later berth-release plan. Each item came from Phase 4 and was approved by the showrunner.

## Git 2.42 release check and the fixture hook hang

- **Problem:** the Phase 4 release tests never ran under Git 2.42. Template setup times out on a fixture `git commit` ("protected predecessor"). A plain Git 2.42 commit with no hooks takes 0.002 s.
- **Likely cause:** each fixture commit runs the managed hook, which runs cargo-berth. Under Git 2.42 the hook or its Git call does not finish.
- **Scope:** low. natedev and the Mac both run Git 2.54. The release proof needs Git 2.39 (merge-tree --stdin) and refuses an older Git with its version.
- **Next test:** run one template commit under Git 2.42 with `GIT_TRACE2`. Find the child process that waits.
- **Check:** `first_release_checkpoints_the_next_phase_after_the_previous_tip_lands`, `first_release_refuses_a_path_outside_all_group_scopes` and `first_release_checkpoints_phases_of_one_base_without_a_director_claim` pass with `/nix/store/zrs710jpfn7ngy5z4c6rrwwjq33b2a0y-git-2.42.0/bin` first on PATH.

## Inherited replay refuses a clean merge after a landed rename

- **Problem:** The inherited replay removes phase edits from the merge parents but keeps them in the merge base. If only that replay conflicts at an unowned rename destination, release refuses with a `merge_conflict` path entry.
- **Where:** `record_merge_paths` in `crates/cargo-berth/src/git/paths.rs`.
- **Scope:** low. The error is a refusal, never a wrong checkpoint. It needs a side branch that reverts a phase edit.
- **Check:** a lifecycle test with a landed rename and a successive clean merge. Release checkpoints.

## Move `ForeignCheckpointWork` out of the Git path module

- **Problem:** `ForeignCheckpointWork` is reservation evidence, but it lives in `crates/cargo-berth/src/git/paths.rs:120`.
- **Change:** move the type to `reservation/phase_boundary`, with the code that uses it.

## Split the checkpoint replay out of `paths.rs`

- **Problem:** `crates/cargo-berth/src/git/paths.rs` holds the checkpoint replay together with the range and incursion queries.
- **Change:** move the checkpoint replay and its types into a focused module.

## Defect: `exited_child_output_ignores_descendants_that_closed_their_pipes` fails intermittently

- **Test:** `cargo-berth::bin/cargo-berth git::child::tests::exited_child_output_ignores_descendants_that_closed_their_pipes` (`crates/cargo-berth/src/git/child_tests.rs`).
- **Seen:** 2026-12-05, Phase 4 round 2, run `20261205T125038-453329-b289` on natedev. 1546 of 1547 tests passed. The next run passed with no code change in the Git module.
- **Error:** `Error: Custom { kind: Other, error: "/bin/sh -c ready=$(sleep 30 >/dev/null 2>&1 & printf ready); test \"$ready\" = ready; printf stdout; printf stderr >&2: child exited with inherited pipe writers still open; terminated the process group before collecting output EOF" }`
- **Meaning:** the test starts a descendant that closes its pipes. After the child exited, the child code still saw an open pipe writer. The cause is not known.
- **Next test:** run the test alone in a loop under load. Record which process holds the writer when it fails.
- **Check:** the test passes in 200 repeated runs under full-suite load.
