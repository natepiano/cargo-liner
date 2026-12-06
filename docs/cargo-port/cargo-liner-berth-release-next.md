# berth-release — next items

Items for a later berth-release plan. Each item came from Phase 4 and was approved by the showrunner.

## Git 2.42 release check and the fixture hook hang

- **Problem:** the Phase 4 release tests never ran under Git 2.42. Template setup times out on a fixture `git commit` ("protected predecessor"). A plain Git 2.42 commit with no hooks takes 0.002 s.
- **Likely cause:** each fixture commit runs the managed hook, which runs cargo-berth. Under Git 2.42 the hook or its Git call does not finish.
- **Scope:** low. natedev and the Mac both run Git 2.54. The release proof needs Git 2.39 (merge-tree --stdin) and refuses an older Git with its version.
- **Next test:** run one template commit under Git 2.42 with `GIT_TRACE2`. Find the child process that waits.
- **Check:** `first_release_checkpoints_the_next_phase_after_the_previous_tip_lands`, `first_release_refuses_a_path_outside_all_group_scopes` and `first_release_checkpoints_phases_of_one_base_without_a_director_claim` pass with `/nix/store/zrs710jpfn7ngy5z4c6rrwwjq33b2a0y-git-2.42.0/bin` first on PATH.
