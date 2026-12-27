# cargo-berth: one reservation per phase

## What it is

One unit director can run several phases in one worktree.
The phases share one coordination run.
Each phase has its own work name, reservation and checkpoint.
An overlap refusal names the holder's run.
An ambiguous edit names each candidate reservation and its sessions.

## How it works

### The caller pattern

- Open the phase with
  `~/.claude/scripts/lib/py ~/.claude/scripts/direct/phase_reservation.py claim --session-dir <unit-run-directory> --phase <work-id> --repo <worktree>`.
  The caller gives cargo-berth the stored work name in `CARGO_BERTH_SESSION_ID`
  when it claims and checks paths.
- Answer an overlap for one phase: `cargo-berth claim <paths> --reservation <id> --before <holder> --overlap-why "<why>"`. In place of `--before`, the answer can be `--after`, `--defer` or `--override`.
- Checkpoint one phase: `cargo-berth drift --full --reservation <id>`, then release it. The phase's merge extent and integration are judged on its own paths: `release` answers `outstanding` with the pending paths while its share of the worktree holds work, and `released` in one call once its work is merged and clean. [parallel-phases.md](parallel-phases.md) covers the share split, the judgment and the board's Overview table.
- The director's own Bash calls go through the post-tool-use hook, which never widens one phase with another phase's files.

The director skills (`/unit:direct`, `/unit:checkpoint`) carry this pattern; the crate only supplies the selections below.

### Identity

New work names use `<unit>.<YYYY-MM-DD>.<HH:MM:SS>` with the UTC start time.
The unit part is the text before the fixed 20-character timestamp suffix.
A unit name can contain dots.
If there is no timestamp suffix, `unit_part` takes the text before the
last `.phase-` in a legacy `<session>.phase-<label>` name.
A name with neither form is its own unit part.
A plain session ID (a UUID) names no unit.

`ledger::resolve_identity` resolves the run once per invocation: session mapping, then `CARGO_BERTH_RUN`, then the worktree's coordination-run marker. A phase session id that has no mapping yet falls through to the marker, so it resolves to the director's run. That is what puts every phase reservation in the same run.

### Bare `check`: mapping, else a new reservation

`CheckArguments::into_check_request` (`src/cli.rs`) maps a bare `check` to
`CheckReservationSelection::SessionMappingOrNew`. It maps
`check --reservation <id>` to `Explicit(id)`. The native pre-tool-use hook uses
`EditHook` with the session name in its payload.

```rust
// src/verb/claim/acquisition.rs
pub(crate) enum CheckReservationSelection {
    EditHook,                     // native pre-tool-use hook
    SessionMappingOrSingleActive, // post-write acquisition
    SessionMappingOrNew,          // bare check
    Explicit(ReservationId),      // check --reservation
}
```

Under the ledger lock, `select_first_touch_reservation_reuse` reads `FirstTouchSessionReservationMapping` (`src/session/mod.rs`) and decides:

| Selection | Mapping state | Result |
| --- | --- | --- |
| `Explicit(id)` | any | `from_explicit_selection`; an id not active for the acting run and worktree is `IneligibleExplicitReservation` |
| any | `Mapped` to an active reservation of the acting run | that reservation (`from_locked_session_mapping`) |
| `SessionMappingOrNew` | `AvailableSessionWithoutMapping` | `append_unheld_first_touch_scopes`: a new reservation in the acting run |
| any other | `AvailableSessionWithoutMapping` or `HarnessSessionUnavailable` | `from_unmapped_active_run_reservations`: none opens one, one is reused, several is `ambiguous_active_run_reservations` |

A mapping that names another run falls through to the unmapped rule, so it never redirects a widen onto that run's reservation.

### Sibling-held paths

`partition_first_touch_protected_scopes` treats every active reservation of the same run and worktree as one party: a path any sibling declares is covered and is never added to a second reservation. `append_unheld_first_touch_scopes` applies it to a new phase:

- `sibling_held_scopes` lists, per sibling, the requested paths it already holds. They come back as `acquisition.already_held: Vec<SiblingHeldScopes { reservation_id, scopes }>` (absent when empty), and the message names them.
- The residual paths become the new reservation (`FirstTouchReservationReuse::AppendRequired`, appended by `append_first_touch_claim`).
- When siblings hold every path, the check reports `already_held` under the sibling holding the first requested path, appends nothing, and returns `AlreadyHeldSessionMapping::PreserveUnmappedSession`. The publication is `SessionIdentityMappingPublication::LeftUnmapped` (`{"status": "left_unmapped"}`), so a later bare check under that session still opens new work.
- A mapped or explicit selection whose paths are all held uses `PublishSelectedReservation`: it maps the session to the selected reservation and reports `published`.
- If the snapshot shows no conflict and selection requires no remap, `check` reports `already_held` without the ledger mutation lock. It durably republishes the marker and any required mapping. See [check-under-load.md](check-under-load.md).

When opening a phase meets `maximum_reservations`, `ClaimCapacityRecovery` first runs one capacity reconciliation that releases stale reservations with no change left (`unchanged_scopes`, [rebase-settlement.md](rebase-settlement.md)), and the first touch retries once. `reservation_limit_reached` counts each reservation that is not terminal (`Reservation::is_terminal`). An outstanding reservation with an empty merge extent stays open but is terminal in this sense, so it does not count. If the ledger is still full, the check returns `CheckPayload::ReservationLimitReached { maximum }` through `OutputEnvelope::check_reservation_limit_reached`: status `reservation_limit_reached`, exit 1, no claim, no mapping.

### Post-tool-use drift: only the sole candidate

`post_tool_use_drift_request` (`src/hook/post_tool_use.rs`) builds a request only for a `BashLaunch::Foreground` call. A background launch (`tool_input.run_in_background`, or a non-empty `tool_response.backgroundTaskId`) records nothing, and the next hook observes its writes. A foreground request runs cheap drift as `EveryActiveForPostCommit { widening: PostCommitWideningSelection::SoleRunCandidate }`.

```rust
// src/drift/selection.rs
pub(crate) enum PostCommitWideningSelection {
    Explicit(ReservationId),
    SessionMappingOrSingleCandidate, // explicit drift, post-commit drift
    SoleRunCandidate,                // post-tool-use hook
}
```

`resolve_post_commit` builds the candidates: active reservations of the acting run in the worktree. `SoleRunCandidate` ignores the session mapping. With one candidate it widens that one; with none it widens nothing; with several, unheld changed paths come back as `DriftPathAttributionOutcome::Ambiguous` naming the candidate ids. `SessionMappingOrSingleCandidate` first takes the mapped reservation when it is a candidate, so a phase session running `drift` attributes its own files.

A path a sibling already holds is `DriftBlockingCoverage::NoForeignStanding` in `drift_coverage_probe`, so drift never widens one phase onto a path the other declared.

### Full drift after a merge

In the target checkout, drift checks a cover through `covered_path_contribution` before it applies the ordinary rule.
For an ordinary new holder, full drift checks each live or protected tip separately.
One tip's first-parent line must contain all remaining file commits that the lane received outside the target.
The unique merge base of `HEAD` and that tip must also be on that first-parent line.
The file at `HEAD` must match the object ID and mode at that base.
A branch rewrite can cause a false stop.
So can a holder that merges the target or the lane before the first drift.
The [Drift section of worktree coordination](worktree-coordination.md#drift) explains how drift checks the commits for that file.

### Checkpoint drift beside a released sibling

A full checkpoint drift for phase B can see phase A's last commit inside B's phase range after A checkpointed and released. `WideningAdmission::admit` (`src/drift/widening.rs`) keeps B from adopting those paths: a committed-only path widens only when the HEAD commit introduced it and the full comparison does not end at the protected checkpoint of another reservation of the same run and worktree (`ComparisonEnd::SiblingCheckpoint`, from `ObservedDriftChanges::compares_to_checkpoint`, `src/drift/observation.rs`). Dirty edits to those paths, and later commits that change them, still widen B.

For a committed-only path that HEAD introduced, `WideningAdmission::admit` also excludes the path when all three conditions hold.

- An open reservation in another worktree declares the path.
- The newest HEAD reflog entry shows that the acting worktree received HEAD by fast-forward during a merge or pull.
- HEAD lies on the first-parent line of the holder's claim branch, including its tip.

Drift reads the reflog and the live branch before it takes the lock.
It can use the live tip before any command records the holder's commit.
If evidence is missing, drift keeps the previous decision.
The usual widening rules still apply to uncommitted edits and later local commits.

For work from a commit before HEAD, `WideningAdmission::admit` returns `CommittedEarlier` only if no open reservation declares the path.
This rule applies even when HEAD already contains the holder's work.
A reservation is open when `Reservation::is_terminal` returns false.
Released reservations and checkpoints that protect nothing do not count as open.
These earlier paths widen no reservation.
`DriftReport::unreserved_files` collects the `CommittedEarlier` paths, and the drift message names them.
`ReservationDriftResult::Unchanged` can therefore include a message about unreserved files.
The paths do not appear in the JSON payload or change the exit code or hook answer.

### Release beside an active sibling

`PhaseGroup` (`src/reservation/phase_boundary/phase_group.rs`) groups claims in one worktree when they share a unit part.
For each claim, it uses the session recorded at the claim and the session from its latest explicit selection, if present.
A director's selection can add a shared unit part.
Two claims that have only plain session IDs, at the claim and at the selection, are one group when they also share a run.
The journal must record the session that made each of the two claims. Without that record, the claim can be of another unit, so only a selection by the same session puts it in the group.
Thus a new session of a unit can release its work when an older session of that unit reserved one of the files.
A claim that has only plain session IDs also joins a claim of a named unit when they share a run and the same Claude Code session made both.
The proof is the `CLAUDE_CODE_SESSION_ID` input in the record of the named claim: it must equal a plain session ID of the other claim.
Thus a phase that claimed under its work name can release a commit that also holds later claims under the plain session ID of the same agent.
Two named units stay separate groups, also when the same Claude Code session claimed for both.

`first_checkpoint` (`src/reservation/phase_boundary/checkpoint.rs`) selects the tip that a first release protects. It also returns the files that the reservation does not hold and the proof accepted. A file that another member of the `PhaseGroup` or a sibling with the same claim head holds is one of these files. Each proof names these files. The range can have no bound from another claim, for example when a unit is alone in its worktree. `PhaseGroup::unreserved_paths` then reads one `git log` of the first-parent commits of the range. It leaves out the commits that the target, the local trunk or the trunk upstream reaches. It is possible that the first of these commits does not continue from the start of the range. If a commit then changed a file outside the scopes, the release refuses. It names the commit and the file, because the file can be work of another unit. The message first says to keep a branch on HEAD, because a rewrite can remove the last ref of a commit. A root commit in the range counts, compared with the empty tree. `prove_checkpoint_tip` uses claim heads to select the range. It skips group members when it selects a boundary or checks for pending work. Each group member records its own checkpoint and can record the same protected tip as another member.

- A later claim outside the group supplies the boundary. Release uses the combined group scopes before that boundary. After the boundary, the later claim must own each changed path and the path must be outside the group scopes.
- `prove_checkout_scopes` requires ownership for a phase group, a later claim, or an earlier checkpoint that landed on its own target. The ownership proof uses the combined scopes. It excludes commits that the phase start, the target, the local trunk, or the trunk upstream reaches.
- When ownership is required and no other unit can own work in the range, the proof is `AcceptOwnLine`. It accepts a file outside the combined scopes when a first-parent commit of the range changed it and no earlier claim protects it. `OwnLine` reads these commits only when a file is outside the scopes. The line counts only when it continues from the claim start. Thus the release refuses a commit that a merge commit brought from a branch that did not land, and a merge that drops target work. A fast-forward or a reset to another branch puts the commits of that branch on the line. The graph does not show who made a commit, so the release accepts these commits as commits of the unit and names their files.
- The proof is `RequireOwnership` when another unit has an open claim in the worktree that is not dormant (`OutsideClaimWork::Open`). A claim that starts at HEAD also counts.
- Each claim of another unit that ended after the claim of the reservation goes into `OutsideClaimWork::Ended`. The disposition makes no difference. `OwnLine` accepts no file until `prove_ended_work` proves that the work of each of these claims is on the target of the reservation. Without a proof, it returns the cause (`UnprovedEndedWork`): the work is not on the target, berth recorded no commit, Git does not have a commit, or Git failed. The target of the ended claim can be a different branch, so its own landing is not a proof. The proof is the commit that recorded a rewritten landing or unchanged scopes. For other claims it is the saved commit: the kept tip, the protected checkpoint, or the last HEAD that berth recorded for the claim. A claim without such a commit blocks. In addition, each other recorded commit of the claim must have no more work. These commits are the checkpoint, the last HEAD and the tip of a left claim branch. `Reservation::paths_after_saved_commit` compares only the files of the claim, so a squash or a rebase of this work counts. When the target changed the same lines later, `prove_saved_work` accepts the older commit of the target that first had the work. A later commit of another unit in the last HEAD does not block. A claim that ended with `--abandon` or `--retire-orphan` and has no checkpoint uses the last recorded HEAD. berth does not see a commit that the unit made after that record without the Git hooks.
- Compaction can remove an ended claim 24 hours after its end. After that, the claim does not block the file. This is true for `--abandon` and `--retire-orphan`. A `--keep-work` claim with a tip that did not land stays, and it continues to block.
- An ownership refusal names each claim that prevented the acceptance of a path (`BlockingCheckpointClaim`): the open claims of other units in the worktree, or the ended claims without a proof that their work is on the target. For an ended claim, the message gives the cause and a next command. `OutsideClaimWork::name_in` adds these claims after the proof refused, and it repeats the proof for each ended claim. After a Git failure, one more object read finds the commit that Git does not have. The names are only in the message, not in `payload.checkpoint_ownership`.
- `with_other_holders` finds each other open reservation that holds an accepted file. The holder can be of another worktree. It can also be a dormant reservation, a member of the `PhaseGroup` or a sibling with the same claim head in this worktree. The release message names the files, these holders and the next command. The release does not change these reservations.
- An accepted file stays protected until it is on the target. The `checkpoint` record keeps the name of each accepted file (`accepted_files`), also when a different reservation holds the file. A deleted file counts, and a renamed file counts with both names. `Reservation::landing_scopes` adds these files to the reserved scopes for each proof that compares content with the target. Thus a squash or a cherry-pick without one of these files does not end the reservation. `ProvedCheckpoint::widen_for_unheld_files` also adds each file that no other reservation holds to the scopes, with a `widen` record of cause `drift`. A file that another reservation holds gets no `widen` record, because its holder keeps it. If a request overlaps only an accepted file of a holder, the refusal message names the file and `cargo-berth release <id>`, which frees it after the landing.
- `later_checkpoint` selects the tip of a second release, from the protected tip through HEAD. `LaterCheckpoint::Moves` protects the new tip, and the `resnapshot` record names each new accepted file. `LaterCheckpoint::Stays` keeps the old tip when a commit can be work of another claim. It stays if the commits do not continue from the protected tip. It stays if a live claim of this worktree with a different start holds a changed file. It stays if a live claim of this worktree is open and a changed file is outside the scopes. It stays if a commit that the target does not reach is shared with pending work of another worktree. It also stays if the commits changed no file. When live claims with the same start hold a changed file, `own_later_work` uses `split_shared_start` from the protected tip, and the new tip is the last commit of the reservation. Here a member of the `PhaseGroup` counts as a sibling. The tip stays if the split refuses a commit or the reservation has no new commit. A second release examines the later commits when the target does not have the protected tip. It also examines them when the protected tip is the start of the claim, because that tip protects no work. If the target has the work of the protected tip, the tip stays (`ProtectedTipState::Landed`). The reservation can still be open for a later change of its files. The second release then only names the later changes without protection. If HEAD does not contain a landed tip, for example after a rebase, the release gives no notice. A claim of another worktree that only holds a changed file does not stop the move. `UnprotectedLaterFiles` then gives each changed file that has no protection to the message, in the text and in the JSON output. A reserved file and an accepted file of the reservation count too. A file that is equal on the target, or equal at the protected tip of a sibling, is not named. The command agrees with the holder of the file. For an active claim of this worktree it is `release <claim>`. This is true only if no commit between the protected tip and the start of that claim changed a file of the claim. For each other file it is `claim --head <protected tip> --path <file>`. If berth cannot read a commit, the old tip also stays, and the message names the cause. If HEAD does not contain the protected tip, `later_checkpoint` does not run. The message names HEAD, the protected tip and the next command (`separate_head_notice`) if HEAD has commits that did not land and the protected tip does not contain HEAD. It first says to keep a branch on HEAD, because a rewrite can remove the last ref of a commit. cargo-berth can have no ref for the commits of a detached HEAD. If a rewrite waits, `waiting_rewrite_notice` names the cause. One pass compares one rewrite for each target commit, and a `release` compares its own reservation first. If the rewrite needs only a later pass, the message says to run `release <id>` again and does not name HEAD. If Git cannot read its files or a file name is not valid, the message names that cause, the ref of the new commit and the next command. If Git cannot read the history of the rewrite, only `separate_head_notice` applies.
- An open release with accepted files compares each of these files with the target (`UnlandedAcceptedFiles`). With the evidence `not_integrated`, it compares the reserved files too, and `pending_paths` of the answer has the same files as the message: the files that the target does not have or can lack. A file without a net change in the released commits is not named. The message names the files that the target does not have. When the content on the target is different or Git cannot compare it, the message tells the user to check the file. The message then names two commands one time (`unproved_work_exits`). `resolve <id> --integrated-as <commit>` is for a commit of the target that has the work of all files. `release <id> --abandon --why <why>` is for work that the owner dropped. It is also for work that later work replaced, when each file of the reservation is on the target with its final content. It ends the protection of all files of the reservation.
- After a rebase, `compare_mapped_phase` compares the scopes without the accepted files (`Reservation::scopes_without_accepted_files`). `git::rewritten_accepted_files` then examines each accepted file. It replays the change of each file whose content is different at the new tip, also when the new range changes the file. The checkpoint moves to the rewritten commits in only two cases (`compare_changing_commits`). The new tip contains the change, or the change conflicts and the user resolved the conflict. This last case has three conditions. The new base has other content than the old base. The new range changes the file. It does this in no fewer commits than the old range. A skipped commit makes this number smaller. Two commits that the user joined also do. After a conflict, the number of commits does not prove that the full change stays. The checkpoint also moves when the user skips one commit and splits another, or when a resolution keeps only a part of the change. Then no message names the lost part. If the checkpoint cannot move, the old checkpoint stays, and the next release names the file. If the checkpoint moves, `rewritten_checkpoint` gives each file of the new range that the reservation does not hold, and the `resnapshot` record names it in `accepted_files`. If the rebase put a later commit with such a file below the new range, the checkpoint starts before that commit. A commit of only sibling reservations of the worktree does not count, because these reservations protect it (`sibling_commits`). In each other commit, the list includes files that another reservation holds. This record makes no `widen` record.
- `ExcludeEarlierWork` checks for overlap with earlier claims when only earlier unsettled work affects the range. It accepts each other file outside the scopes. Release allows overlap with the scopes of an earlier claim whose checkpoint landed. It still protects paths that a renewed earlier claim in the same session can hold.
- If siblings outside the group have the same claim head, `split_shared_start` examines the first-parent commits that the target does not reach. In a merge of one commit that the target reaches, `CommitPaths::phase_work` keeps only the files that differ from Git's own merge of the parents. A merge with no such file and a commit without a file need no owner. If Git cannot repeat the merge, every file of the merge counts. If Git cannot tell if the target reaches the merged commit, the release refuses and states that Git error. A merge keeps all its files when the target does not reach each merged commit. If such a merge changes no file, the release refuses and names the merge. The message first says to land the merged branch with a merge commit or a fast-forward, because the target then reaches each merged commit. For a branch that cannot land, the message says to keep a branch on each merged commit before a rewrite removes the merge. A merge of more than two parents also keeps all its files, because berth does not repeat it. It needs no owner when it changes no file and the target reaches each merged commit. A submodule change counts as a file, also when the Git configuration hides it (`GIT_IGNORE_NO_SUBMODULES_ARG`). The comparison of the released work with the target uses the same argument. Each commit must fit the combined group scopes or the scopes of one sibling. A commit belongs to each side whose file it changes, also when all its files fit only one side. Then each of these claims protects it, and `PhaseCheckpointRange::shared_start` lets the ownership proof accept the siblings' files. The checkpoint of the reservation keeps the names of these files in `accepted_files`. Between the reservation and each sibling, the commits of only the earlier claim must come before those of only the later one. The tip is the last commit of the reservation, and commits without a file after it can follow. Thus the range can contain a previous commit of only a sibling, but no claim waits for a later one. When the tip is before HEAD and the target branch is missing, `require_target_of_split` refuses, because the split needs the target. The message gives the `retarget` command. With an earlier sibling, the range starts before the first commit of the reservation. If the reservation has no commit that is not on the target, the tip is the last commit after the start that the target has and that changes a file of the combined group scopes (`last_landed_work`). Without such a commit, the range is empty at the start of the claim. In both cases, the release waits for no sibling. The number of siblings has no limit. Release refuses a commit that fits no side, and it names each sibling that holds a file of this commit. It also refuses interleaved work, a sibling with the same claim time, or a separate later claim.
- A dormant sibling is skipped (`sibling_activity`). It has no claim, widen or renew after the releasing claim, the session that claimed it now selects the releasing reservation, and no session selects it (`session::claim_handoff`). A claim made outside a session has no owner, so it is never dormant.

`unlanded_commit_paths_fit` returns `Result<Vec<ReservationScopePath>, CheckpointRefusal>`: the accepted paths that the reservation does not hold. It checks commits that the checkpoint tip reaches, excluding the history of the phase start and the landed tips. One `git log --no-renames` lists changes against each ordinary commit's parent. The list includes edits that later commits revert and all paths in root commits.

For a two-parent merge, `merge-tree --write-tree` first replays the real parents. The ownership proof checks each reported conflict path and every change from the expected tree.

The proof also keeps an inherited tree for each parent. A parent reached by the phase start or a landed tip keeps its full tree. An ordinary commit keeps its parent's inherited tree. A merge replays both inherited trees to carry imports into later merges. Git uses temporary parent commits with the real parent commits as ancestors. Each replay computes its own virtual base from the same history.

The proof compares the real replay with the inherited replay. Every path that depends on work inside the range must fit the scopes. This detects a trunk rename that carries a phase edit outside the scopes. A pre-start phase rename and edits from landed parents remain in the inherited trees. Release can accept the effects of those imports outside the scopes.

Release refuses when Git cannot replay the merge, conflict evidence is incomplete, or a merge of more than two parents changes files. The proof reads such a merge without file changes as one two-parent merge after the other, each with the tree of the first parent. Release reports a `merge_conflict` path entry for a conflict outside the scopes in the inherited replay. The proof uses merge messages only for conflict evidence. It writes temporary Git objects without changing refs or the index.

`CheckpointRefusal` distinguishes `UnsupportedGit`, `UnavailableEvidence`, and `Ownership`. Each refusal leaves the reservation active. An ownership refusal reports its findings in `payload.checkpoint_ownership`. Each path entry names the commit, the check, the path, and a recovery command. Different checks can report the same path. When several claims protect a path, each claim has its own entry. A `foreign_work` entry names the other reservation and one shared unlanded commit.

A `protected_by_other_work` entry names the protecting reservation in `reservation_id`. For a renewed claim in the same phase group, `--keep-work` clears the path protection. The group excludes its own members from the shared commit check. Outside the group, `--keep-work` can record the same commit that the next checkpoint must exclude. In that case, the command shows the commit with `git show --stat`. When older open claims protect every path and no steps can separate a shared commit, the command is the release command for the refused reservation. Other path entries give a command to request scope under the normal overlap rules. A path that starts with a hyphen uses `--path=<path>`.

The steps name the branch that judges the checkpoint. If the target branch is missing, the steps name the repository trunk. Automatic recovery requires one nonempty ordinary commit at HEAD directly above the checkpoint start. The new branch keeps the same tree. The original branch keeps its tip. Run the commands in this worktree with no uncommitted changes.

- When active claims share a start, each changed path must belong to exactly one side for a split. Several other claims can be one side only when the same paths separate the reservation from each of them. Check for changes with `git status --short`. The restore steps overwrite uncommitted changes even in files outside the commit. The steps use `git restore` with literal pathspecs and `git commit -C` to create two commits in claim order. The other claim stays active.
- When the split cannot work, the steps use `git cherry-pick -x` only if the phase group permits the replay. A group with other members must own every path. Only the holder of an active protecting claim can approve and run the first step with `--keep-work`. Wait for that step to succeed. For a closed claim, the steps start with the branch switch.
- When no steps apply and an older open claim outside the phase group protects every unowned path, `OlderClaimWork` writes the message. It names each older claim with its phase, each path and each commit one time. A scope request cannot make this release pass, so the step is `cargo-berth release <id>` when the commits are on the target. The `check` value of each finding does not change.
- For a merge or another range that the steps cannot isolate, the message asks the user to review ownership and rebuild the changes.

An ownership proof accepts a range of empty commits. An exclusion-only proof needs at least one changed path when the start differs from the tip. Both proofs accept a range whose start is its tip.

### Release beside a claim in another worktree

After it selects the tip, `first_checkpoint` runs the scope proof. It then checks each active claim and each claim with pending work in another worktree. `foreign_checkpoint_work` checks for shared unlanded commits. For a Git-reported head, it skips commits that the target, local trunk, or trunk upstream reaches. For a recorded tip, it skips commits that the target of the release or a proved landed checkpoint reaches. For an outstanding checkpoint, it also skips commits that the target of that checkpoint reaches (`RecordedWorkAtTarget::shared_with`). An outstanding checkpoint stays pending until its own target reaches it. The release does not change the lifecycle or the protected tip of that checkpoint. A kept release can protect commits that reached trunk and still need to reach the target. Release refuses when the candidate range shares pending work with the other claim. The claim's tip comes from its worktree liveness.

An ownership refusal reports any path findings from the scope proof together with the shared work findings. If the scope proof returns unavailable evidence, a shared commit with an open reservation can still cause an ownership refusal. The releasing reservation's target must not reach that commit.

| Liveness | Tip |
| --- | --- |
| `Live` | Use the HEAD that Git reports. Without a resolved HEAD, the first checkpoint uses the same path proof as for `Unknown`. |
| `Unavailable` | Use the HEAD that Git reports for the locked checkout. Without a resolved HEAD, refuse the checkpoint. |
| `OrphanCandidate`, `Orphaned` | `recorded_claim_tip`: the head of the last successful merge extent observation (`MergeExtent::last_observed_key`), else the claim start |
| `Unknown` | `recorded_claim_tip` if Git proves the exact registration was replaced. Without that proof, the first checkpoint can proceed if no unlanded commit touches the holder's reserved files or folders. An overlap or a failed path check causes refusal. |

For a live holder without a resolved HEAD or an unknown holder, the path proof checks each unlanded commit. A refusal names the first overlapping path and the commit that changes it. A later commit that restores the path does not remove the overlap. The user can restore access to the holder's worktree. With the holder's agreement, the user can instead remove the changes to that path from each unlanded commit. If the path check fails, the refusal gives the cause. The refusal ends with the command to retry the release. Without a resolved HEAD, a locked holder blocks the first checkpoint. Both live and locked holders without a resolved HEAD block a resnapshot. These refusals tell the user to restore the checkpoint evidence.

A claim without a checkout adds no commits, so its recorded tip is its last work. A claim start as tip has no work in the range.

A released claim with pending work gives its pending tip (`PendingWork`). A kept release gives its kept tip. A legacy kept release that recorded no tip (`KeptWork::Unknown`) gives `recorded_claim_tip`. Its claim made no berth record after that head, so the head is its last known work.

`git::checkout_imported_linear_candidate` can prove that another worktree imported the candidate commits. The candidate's first-parent commits from the claim start form one chain. The target, local trunk, or trunk upstream must reach each other parent of a candidate merge. At least one foreign merge takes a candidate commit as a parent after its first parent. The foreign history cannot have a candidate commit as a first parent.

### `claim --reservation`: answer for one phase

`ClaimArguments` carries `--reservation`, which clap makes conflict with `--target`, `--head`, `--why`, `--plan` and `--phase`. `ClaimRequest.reservation_selection` is:

```rust
pub(crate) enum ClaimReservationSelection {
    NewReservation,           // ordinary claim, unchanged
    Existing(ReservationId),  // claim --reservation <id>
}
```

`claim::acquire` sends `Existing` to `acquire_named` in `src/verb/claim/acquisition.rs`:

- `validate_named` selects with the same `from_explicit_selection` rule as `check --reservation`. An unknown, inactive, foreign-run or foreign-worktree id is `ClaimRejection::IneligibleExplicitReservation` (`invalid_input`, exit 5) and changes neither the journal nor the mapping.
- Conflicts come from `conflicts_for_claim`. `authorization` binds the answer through `bind_claim_authorization` with an `OrderingContext` whose `requester` is `Existing(id)`, so `replaced_orderings` (`--replace`) considers only edges incident on the selected reservation. `--defer`, and a conflict answered by the repository's `default_answer`, bind through `bind_answer_authorizations`.
- `coverage` adds only paths neither the selected reservation nor an active sibling holds, and reports sibling coverage in `already_held`.
- `mutation` chooses the journal record:

| Answer | Paths to add | Record | `acquisition.kind` | Envelope status |
| --- | --- | --- | --- | --- |
| none, `--before`, `--after`, `--override` | some | `Widen { cause: Explicit { reason: "claim --reservation" } }` | `widened` | `widened` |
| existing `--before`/`--after` with every scope already approved | none | no append | `already_held` | `answered` |
| none, `--before`, `--after`, `--override`, otherwise | none | `Answer { reservation_id: Some(id) }` | `already_held` | `answered` |
| `--defer` or default answer | any | `Answer { reservation_id: Some(id) }` | `answered` | `answered` |

- The selected reservation keeps its recorded target, phase-start head, purpose and plan/phase. Widening needs no reservation slot, so it succeeds at `maximum_reservations`.
- The record size check counts only `CallerJournalInput` (`src/ledger/record_size.rs`), the part the caller supplied, against the 16384-byte limit. The derived holder authorizations of an `Answer` on a `tree:` scope count only against the 4 MiB derived-record limit, so a named claim in a crate with many holders is not refused for its size.
- `consume` publishes the selected reservation to the session mapping for `already_held` and `answered` results itself, because `apply_journal_event` publishes nothing for an `Answer` event; a `Widen` publishes through the journal event as usual.
- A repeated `--before` or `--after` reuses the existing directed edge through `SequenceWithExistingEdges`. Its holder bindings distinguish `ExistingEdge` from `NewEdge`; reused edges keep their identity, direction and original reason, and authorize the newly approved scopes. Replay adds only new edges, and only those count toward the edge limit. The board records an answer row for each holder's new scopes against its bound edge.
- A named claim reuses an existing answer when its edges cover the requested paths. It journals a selection only if the session changes reservations. Opposite-direction answers retain the contradiction and `--replace` rules. The `sequence` verb still refuses duplicate endpoints.

Replay binds an `Answer` event's authorizations to its `reservation_id`, and the board's replaced-edge view (`replaced_edges`, `src/board/answers.rs`) reads `Answer` events through `reservation_answers`.

Without `--reservation`, a permissive claim opens a new reservation and an ordinary `--defer` binds to the run's oldest active reservation in the worktree.

### Overlap refusal text

`overlap_holder_description` (`src/output.rs`) builds the message of a blocked `check` or `claim`; `blocked_message` appends the first-touch disposition after it. Each holder's coordination run sits beside its reservation id:

- One holder: `Reservation <H> (coordination run <run>) on <branch> (<source>, <purpose>) holds paths that overlap the requested paths; reduce the requested scopes or coordinate with the holder, then retry.`
- Several holders: `<n> reservations hold paths that overlap the requested paths: reservation <H> (coordination run <run>) on <branch> (<source>, <purpose>); …; reduce the requested scopes or coordinate with the holders, then retry.` Entries are joined by `; `.

A blocked `claim` adds one paragraph for each holder with a saved checkpoint that did not land (`with_waiting_proofs`, `IntegrationProofState::Waits`): "The proof of reservation <H> waits. When the integration target has its work, run `cargo-berth release <H>`. That command ends the reservation, or it tells why the reservation stays open." `waiting_proof_step` (`src/alert.rs`) gives the command, also to the `target_uncovered` alert. A `check` does not have this paragraph, and no JSON field has the state.

`ReservationConflict.holder_run_id` supplies the run. The README's collision example carries the same text.

### Incomplete overlap answer

`bind_claim_authorization` (permissive answers) and `bind_answer_authorizations` (`--defer` and the default answer) in `src/verb/claim/authorization.rs` compare the holders an answer names with the conflicts recomputed under the ledger lock. When the sets differ and some holder still overlaps, the claim is refused as `ClaimRejection::IncompleteAnswer`, carrying an `IncompleteClaimAnswerRejection` (`src/verb/claim/incomplete_answer.rs`). This holds for a plain claim and for `claim --reservation`. An answer whose holders no longer overlap at all stays `invalid_input`.

`OutputEnvelope::blocked_claim_with_answer_recovery` (`src/output.rs`) keeps the `blocked_claim` contract: status `blocked_by_overlap`, exit 1, `blocked_by` and the `ClaimPayload::Blocked` payload. Its `message` is the repair text, with the paragraph for each holder whose proof waits; the presentation detail is that text, then `claim_holder_facts`, then `overlap_answer_chooser`, so the configured chooser guidance follows the holder facts. The repair text, ids comma-joined in wire order:

- Some holder left unnamed: `The answer names <named> but not <unnamed>, which also holds paths that overlap the requested paths; one claim answers every holder.` (`hold` when several are unnamed).
- Every current holder named, plus ids that no longer overlap: `The answer names <named>, including reservations that no longer overlap the requested paths; one claim answers every holder.`
- Each named id that no longer overlaps appends `<id> no longer overlaps the requested paths, so the command leaves it out.`
- Then `` Run: `<command>` ``. A `--override` while more than one holder overlaps gets `--override settles one holder; narrow the requested scopes until one holder remains, or answer every holder with --before, --after or --defer.` and the command `cargo-berth board --json` to inspect the holders. A stale `--override` with one current holder gets a command for that holder. The rules for an unnamed holder below select its flag, so the flag is `--override` when no recorded answer names the holder.

`complete_command` builds the claim to copy:

```text
cargo-berth claim <paths> <selectors> <named flags> <unnamed flags> --overlap-why=<quoted> [--replace] [--json] [-- <paths>]
```

- Each named holder that still overlaps keeps its own flag, in wire order. `IncompleteClaimAnswer::unnamed_flag` selects the flag of each unnamed holder. The first rule that applies is used:
  1. An edge joins the holder and one of the claimant's own reservations (`OrderingContext::requesters`): the holder gets the direction of that edge. Edges in both directions give `--before-or-after`.
  2. A different recorded answer joins the holder and the worktree: the holder gets `--before-or-after`. Such an answer is a deferral, an override, an answer without a reservation, or an edge of another reservation of the worktree. The default answer `first_ready` records an override, so it gives no direction.
  3. No recorded answer names the holder: the holder gets `--before-or-after`. The order that the caller gave for a named holder is not an order for this holder. A refused `--override` answer has no order, so this holder gets `--override`.
- `--before-or-after` is a place for a choice, not a flag. The caller replaces it with `--before` or `--after`. It has no shell characters, and `cargo-berth` refuses an unknown flag. An unchanged copy of the command thus fails, records nothing and makes no file.
- A refused `--defer` answer gives `--defer` for each unnamed holder, also when an order is recorded. One claim cannot mix `--defer` with an order.
- The command keeps `--replace` only when one of its flags contradicts an edge of the claimant's own reservations (`RecordedOrdering::is_contradicted_by`). A claim with `--replace` that contradicts no edge is `invalid_input`. A `--before-or-after` for a holder with edges in both directions keeps `--replace`, because each choice contradicts one edge.
- `RecordedOrderings` (`src/answer/suggested_ordering.rs`) holds one `RecordedOrdering` for each holder: `Directed` and `BothWays` for the first rule, `Undirected` for the second rule, and `Unanswered` for the third rule. `OrderingContext::recorded_orderings` makes it from the journal state that the transaction appends to or that refuses the answer. `OutputEnvelope::answered` uses the same data for the claim that it prints, and gives `--before-or-after` when no recorded answer names the holder.
- The non-answer parts come from `ClaimRecoveryCommand` (`src/verb/claim/recovery_command.rs`), which `ClaimArguments::answer_recovery` (`src/cli.rs`) captures from clap's parsed values before `into_claim_request` consumes them. Process argv is never read. It keeps the paths, the selectors in the order `--reservation`, `--target`, `--why`, `--plan`, `--phase`, `--run`, `--head`, and `--json`. It also keeps `--replace` for the rule above.
- Every value is quoted with `coordination_identity::shell_quote`. A selector value starting with `-` prints as `--flag=<quoted>`; when any path starts with `-`, every path moves after a trailing `--`. The reason always prints as `--overlap-why=<quoted>`.

### Ambiguous edit

With several active reservations and no selecting mapping, `from_unmapped_active_run_reservations` (`src/verb/claim/acquisition.rs`) calls `session::phase_reservation_sessions` under the selection's ledger lock. It reads the session store and groups the acting run's mappings by reservation. Each candidate becomes a `PhaseReservationCandidate` (`src/verb/claim/phase_candidate.rs`), rendered as:

- `` `<id>` (session <sid>) ``
- `` `<id>` (sessions <sid>, <sid>, …) ``, sorted and deduplicated
- `` `<id>` (no session) ``
- `` `<id>` `` bare, when the store cannot be read or decoded; `(no session)` would claim more than an unread store shows. A missing store reads as no mappings.

`OutputEnvelope::ambiguous_active_run_reservations` lists the candidate reservations and the work-start command for the checkout.
To select a candidate for the edit, run `cargo-berth check --reservation <reservation-id> --path <path>`.
The edit hook lists one check command per candidate and fills in the edit scope.
The response has status `ambiguous_active_run_reservations` and exit code 1.
The `candidate_reservation_ids` field and the envelope's `reservations` field list the IDs.

### Key files

| File | Role |
| --- | --- |
| `src/cli.rs` | bare `check` selection; `--reservation` on `claim`; `ClaimArguments::answer_recovery` |
| `src/verb/claim/request.rs` | `ClaimReservationSelection` |
| `src/verb/claim/acquisition.rs` | `CheckReservationSelection`, `ReservationAcquisition`, `SiblingHeldScopes`, `append_unheld_first_touch_scopes`, `partition_first_touch_protected_scopes`, `AlreadyHeldSessionMapping` |
| `src/verb/claim/acquisition.rs` | named claim: `acquire_named`, `validate_named`, coverage, mutation, `consume_named` |
| `src/verb/claim/phase_candidate.rs` | `PhaseReservationCandidate`: ambiguity candidates and their session labels |
| `src/verb/claim/incomplete_answer.rs` | `IncompleteClaimAnswerRejection`: the incomplete-answer refusal |
| `src/verb/claim/recovery_command.rs` | `ClaimRecoveryCommand`: renders the claim to copy |
| `src/answer/suggested_ordering.rs` | `SuggestedOrdering`, `RecordedOrdering`, `RecordedOrderings`: the order that a printed command gives each holder |
| `src/session/mod.rs` | `FirstTouchSessionReservationMapping`, `SessionIdentityMappingPublication::LeftUnmapped`, `apply_journal_event`, `phase_reservation_sessions`, `claim_handoff` |
| `src/drift/selection.rs`, `src/hook/post_tool_use.rs` | `SoleRunCandidate` |
| `src/drift/classification.rs`, `src/drift/observation.rs` | released-sibling checkpoint guard |
| `src/reservation/phase_boundary/checkpoint.rs`, `src/git/paths.rs` | Select the release boundary, check which claim owns each path, and check for pending work in other worktrees. |
| `src/reservation/phase_boundary/phase_group.rs` | `PhaseGroup`, `PhaseCheckpointRange`, and `CheckpointScopeProof`. |
| `src/reservation/phase_boundary/own_line.rs` | `OwnLine`: the first-parent commits of a `PhaseCheckpointRange`. |
| `src/reservation/phase_boundary/unprotected_files.rs`, `src/verb/release/kept_tip.rs` | `UnprotectedLaterFiles`: the later changes without protection when the tip stays, and the text for them. |
| `src/git/accepted_files.rs` | `UnlandedAcceptedFiles` and `rewritten_accepted_files`: compare the accepted files with the target and with a rewritten tip. `has_same_content`: compare scopes between two commits. |
| `src/git/reachability.rs`, `src/verb/release/mod.rs` | Replay merges, check the Git version, and render refusal messages and recovery commands. |
| `src/reservation/merge_extent.rs` | `MergeExtent::last_observed_key` |
| `src/edge/graph.rs` | `bind_claim_sequence`, `recorded_ordering` |
| `src/output.rs` | `overlap_holder_description`, `selected_claim`, `check_reservation_limit_reached`, `blocked_claim_with_answer_recovery`, `ambiguous_active_run_reservations` |
| `tests/parallel_phases.rs` | two-phase end-to-end, `left_unmapped`, sibling coverage, limit, released-sibling checkpoint, named claims |
| `tests/hooks.rs`, `tests/lifecycle.rs`, `tests/overlap.rs` | hook selection, single-phase lifecycle, refusal text, ambiguity session labels |
| `tests/answers.rs` | incomplete answers: before, defer, named phase, mixed, recorded orders, `--replace`, chooser after holder facts |

`tests/parallel_phases.rs` holds the shared helpers `initialized_repository`, `run_berth_with_session`, `run_post_tool_use`, `open_phase`, `phase_board`, `session_mappings`, `SESSION_MAPPING_PATH` and `CONFIGURATION_PATH`.

## Invariants

- A bare `check` under a usable, unmapped session id never joins an existing reservation; it opens a new one in the acting run or reports `already_held` and stays unmapped. A `check` with no usable session id still joins the run's only active reservation.
- The native edit hook uses `EditHook`. It can use an active reservation in the issuing worktree that already holds the edit.
- A path an active reservation of the same run and worktree declares is never added to a sibling, by `check`, named `claim` or drift.
- `left_unmapped` writes no mapping. A fresh session whose paths siblings already hold must stay free to open its own reservation later.
- The post-tool-use hook never reads the session mapping to choose a widening target. Explicit drift and post-commit drift keep honoring it, so a phase session can attribute its own files (`session_mapping_attributes_post_commit_widening_with_two_active_reservations` in `tests/drift.rs` pins this).
- A mapping naming another run never redirects a widen.
- A named claim never changes the selected reservation's target, phase-start head, purpose or plan/phase, and touches no sibling's edges.
- A refused named claim (ineligible id, duplicate edge) writes no journal record and moves no mapping.
- A blocked overlap message names each holder's run beside the holder's id, and never names the requester's run.
- An incomplete answer keeps `blocked_by_overlap`, exit 1 and the blocked payload, writes no journal record and moves no mapping.
- The claim to copy is rendered from `ClaimArguments::answer_recovery`, never from process argv.
- An unreadable session store leaves ambiguity candidates bare; only a read store can say `(no session)`.
- At a shared start outside the group, each commit that changes a file must fit the scopes of at least one side. A release never answers `integrated` for a commit that changes a file of the claim and is not on the target. A selected sibling outside the group stays eligible to protect work.
- `already_held` on the wire is additive and absent when empty; `answered` and `left_unmapped` are values in `crates/cargo-berth/generated/output-contract.json`.

## Gotchas

- Checkpoint merge replay needs Git 2.39 for `merge-tree --stdin`. The refusal names the Git version when it is too old. The managed fixture hook can time out on Git 2.42.
- Replay rejects a `DuplicateEdge` (`EdgeReplayError::DuplicateEdge`). A named claim must refuse a repeated edge before writing the journal; a record that slipped through would make the journal unreplayable.
- The director's real session gets mapped whenever a `Widen` or `Claim` is applied under it, including the post-tool-use hook's sole-candidate widen. That mapping does not steer the post-tool-use hook, but a hand-run bare `drift` under `CLAUDE_CODE_SESSION_ID` and the edit hook still follow it. A director names the reservation with `--reservation` instead of relying on its own session.
- With two phases active and the director's session unmapped, an Edit or Write under that session gets `ambiguous_active_run_reservations` from the edit hook; the refusal labels each candidate with its sessions and names `cargo-berth check --reservation <reservation-id> <path>...`.
- A selector value with a leading hyphen must use the `--flag=value` form; clap rejects it space-separated. The claim to copy prints such values that way.
- A plan shrink hold ends when the target has the plan file, also when a commit of that file has other files that did not land (`merged_run_integration`). This is deliberate. The hold reserves one file for a worktree without an active phase, and the other files need their own claims. A file without a claim has no protection. The end of the hold changes no branch, and it keeps a ref to each commit without a proof on the target ([Kept commits](worktree-coordination.md#kept-commits)). The commits thus stay in Git if the user then deletes the branch. This end of the hold writes a `checkpoint` record without `accepted_files`. A `release <id>` before the landing makes a usual checkpoint, which can accept files.
- When siblings hold every requested path, `left_unmapped` accompanies `already_held` under the sibling that holds the first path. The `already_held` entries name the other siblings. A plan shrink claim can append a hold and report `left_unmapped`.
- Timing under load misleads. Hook-band tests swing from about 0.3 s to 2–3 s, and the overlap message tests from under 0.1 s alone to 1.5–3.3 s in a loaded full run, unchanged tests included. Time a test alone before calling it slow. Named-claim fixtures run in at most 0.566 s.

## Why

- **The stored work name identifies the phase.** Separate names give phases in one run separate reservations and checkpoints.
- **Bare `check` uses the work name to open a separate reservation.** With no usable session, it can join the only active reservation.
- **A new phase takes only free paths.** Reusing `partition_first_touch_protected_scopes` keeps one owner per path within a run. Overlapping phases are ordered through overlap answers, not by giving both phases the path.
- **`left_unmapped` instead of mapping to the sibling.** Mapping a fresh phase session onto the sibling that holds its paths would make its next check widen that sibling and tie the new phase's paths to the sibling's checkpoint.
- **The post-tool-use hook ignores the mapping.** It runs under the director's real session, which gets mapped as soon as any widen lands under it; following the mapping would widen that one phase with every unheld changed path even with another active. Reporting ambiguity names the candidates and moves nothing. Explicit and post-commit drift keep the mapping because there the session is the phase session naming its phase.
- **A released claim keeps its checkpoint.** Release excludes pending work from a claim outside the phase group.
- **A sibling its owner left holds no new work.** A claim skips paths that a sibling already holds, so a later phase can edit those paths under the sibling's cover. When the session that owned the sibling moved to the later phase, and the sibling had no activity after that, each later edit is work of the later phase.
- **`claim --reservation` exists** because an ordinary permissive claim opens a new reservation and an ordinary `--defer` binds to the oldest active reservation, so with two phases active neither could attach an answer to the phase that needs it.
- A bound `answer` can record its session selection in `selected_session`. Replay applies the selection without changing ownership.
- **The holder's run sits beside the holder's id.** A run placed after "for" (`holds overlapping paths for <run>`) reads as the requester's run.
- **One claim answers every holder.** An answer must name exactly the holders that overlap, so a claim split per holder is refused each time; the refusal prints the complete claim instead of listing what was missing.
- **The claim to copy comes from parsed values.** Argv carries the caller's incomplete flags and spelling; the typed snapshot lets the command replace the answer flags and quote every value.
- **Ruled out: deduplicating repeated edges on a plain claim.** Each plain claim opens a distinct reservation, so its edge has a new endpoint and no duplicate arises; only the named claim can repeat a pair.
- **Ruled out: making the post-tool-use hook choose among phases.** The hook runs under the director's real session and carries no phase identity, so no rule there can tell which phase wrote a file; the director names the reservation instead.
