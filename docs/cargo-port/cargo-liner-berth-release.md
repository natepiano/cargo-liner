# berth-release

## Source

2026-12-02 05:59 EST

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
