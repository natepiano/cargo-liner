# Failure messages

## Release with incomplete evidence (List 3093)

Git can prove ancestry while Berth cannot verify the remaining edits.
When Git still lists the holder worktree but its folder is unavailable, `release` reports the recorded path.
It gives the same answer when Git does not list the worktree but something is at the recorded path. If the folder is there, `git worktree repair <path>` can restore its registration.
When both are gone, see [Release after the worktree is removed](#release-after-the-worktree-is-removed-list-6218).

```text
Reservation <id> remains outstanding. Berth cannot derive the merge extent because the holder worktree <path> is unavailable. Berth cannot verify its remaining edits. Restore access to the holder worktree. Run `cargo-berth release <id>` again.
```

For both outstanding and previously released reservations, the object reader must confirm a missing ID before Berth recommends recovery.

```text
Git object <oid> is missing. Restore the missing Git objects.
```

For other Git failures, Berth gives the error or names the check that failed.
The message adds “No Git object is known to be missing.”

An `integrate` refusal and the trunk gate name the check that failed for an order (List 6282).
For the predecessor, they record only that Berth cannot verify it, not why. That text names no missing object. It gives the command that reads the cause.
When a saved predecessor commit is gone, the board tells the reader to repair it, also after an earlier negative check.

```text
Berth cannot verify reservation <predecessor> against <target>. Run `cargo-berth release <predecessor>` to read the cause and its repair. After the repair, run `cargo-berth integrate <id>`.
```

An order between two targets also needs the `HEAD` of the successor's worktree. Four texts name a fault of that comparison:

```text
Berth cannot compare reservation <predecessor> with the `HEAD` of the worktree that holds reservation <id>. Make sure that `git log -1` works in that worktree. Then run `cargo-berth integrate <id>`.
Berth finds no worktree that holds reservation <id>. First, land <predecessor target> on <trunk>. Then make a worktree for the branch of reservation <id>, and run `cargo-berth resolve <id> --recovered` in it. Then run `cargo-berth integrate <id>` there.
Git lists a worktree at the recorded folder of reservation <id>, but Berth cannot verify that it holds the reservation. First, restore access to that folder. Then run `cargo-berth integrate <id>` in it. If a different worktree uses that folder, land <predecessor target> on <trunk>. Then run `cargo-berth resolve <id> --recovered` in a worktree for the branch of reservation <id>.
Git could not compare reservation <predecessor> with the work of reservation <id>. Run `cargo-berth integrate <id>` again. If the comparison fails again, land <predecessor target> on <trunk>.
```

The last text also applies when the gate cannot find out if the proposed tip has the two reservations.

If the predecessor's target is the trunk, the landing step is `run cargo-berth integrate <predecessor>`.

When Git cannot read a branch that orders the two reservations, the text names that branch:

```text
Berth cannot read branch <branch>, which orders these reservations. Run `git log -1 refs/heads/<branch>` to read the cause. Repair that branch, then run `cargo-berth integrate <id>`.
```

## Open release (List 6298)

The first pass saves or replaces the checkpoint. It lists differences without judging integration.
For example, it can report “Files that differ from main (12345678): a.rs, b.rs.”
The second pass checks integration. The target can move between these passes.
If the recorded target is missing, Berth tries to compare the checkpoint with the trunk.
If the comparison leaves the reservation open, the comparison message names the trunk and its commit.
The last complete reconciliation supplies the alerts, including `target_missing` when applicable.

- A successful release gives the usual proof and exit 0.
- An open reservation keeps the checkpoint payload and exit 8. “The checkpoint is saved.” precedes the comparison below.
- A failed comparison with a known open reservation keeps the checkpoint payload and exit 8. “cargo-berth could not find out if the integration target has the work of the checkpoint.” precedes the cause and the next command.

The answer includes each distinct notice about kept work and local releases from both passes.
The last complete reconciliation supplies failed remote reads, alerts and the maintenance result.
When the target has the work but lacks a cover, the answer gives the cause and the next command.
The target owner must register a missing checkout. The checkout owner must publish or update a branch at a different tip.
After the owner corrects the problem, run `cargo-berth release <id>` for your outstanding reservation.
The answer removes the ID of an ended reservation from waiting alerts, even when the second pass fails.
An alert for lost integration evidence can still name a reservation that ended before the command.
For a shared upstream failure, the notice for the other reservations names the branch.
If the second pass fails without a reservation state, `release` reads the journal without the mutation lock.
A successful end after the checkpoint gives `ended_now` and exit 0.
Lost integration evidence keeps exit 2 and the recovery instructions.
The success message starts with “Reservation <id> ended while this release ran.” It then gives the disposition. For `object_unknown`, it also gives the failed check and the recovery step.
If the read fails, the answer gives `unknown` and the exit code of the failure.
A busy ledger gives “The ledger lock is busy.” and the command to repeat.

If new commits move the checkpoint during the second pass, the message says “New commits arrived. cargo-berth did not compare the new checkpoint.”
Run `cargo-berth release <id>` again.

A `release` with `payload.data.status` `outstanding` and exit code 8 starts with the branch and the commit that judge the reservation. A reservation whose worktree is removed has [its own texts](#release-after-the-worktree-is-removed-list-6218).
`<ref>` is the ref that supplies the proof, for example `origin/main`. A commit in these texts has 8 characters.

```text
Reservation <id> remains outstanding: its recorded target is <branch>, judged at <ref> (<commit>).
Reservation <id> remains outstanding. Its recorded target <branch> does not exist, so <ref> at <commit> judges it.
```

Then the message lists the files that the reservation holds or accepted. It gives the other files only as a number, because the holder cannot land them with this reservation.
`pending_paths` in the JSON answer lists all files. The protection does not change.

```text
Pending paths: <paths>. <count> other files differ between <ref> and the holder worktree.
```

The table lists the texts that give the reason and the next step. `<target>` is the branch that judges the reservation.
If the next release can move the reservation to its rewritten commits, the message omits all texts in the table. The rewrite notice then gives the only next step.
The message still names accepted files that the target lacks or that Git cannot verify.
It omits the commands for those files until the reservation moves to the rewritten commits.

| State | Text |
|---|---|
| The target does not have the saved work. The holder worktree still exists and has an uncommitted change to a file of the reservation. | "Commit the change. Merge the work into <target>. Then run `cargo-berth release <id>`." |
| The target does not have the work. | "Merge the work into <target>. Then run `cargo-berth release <id>`." |
| The target has the work of the saved commit, and a file of the reservation differs. | "<target> has the work of the saved commit <commit>, but not the later work. Commit and merge the later work into <target>. Then run `cargo-berth release <id>`." |
| The target has the work of the saved commit, and only other files differ. | "<target> has the work of the saved commit <commit>. Only files outside this reservation differ, and they keep it open. Run `cargo-berth release <id> --json` to list them in `pending_paths`. When <target> and the holder worktree agree on these files, run `cargo-berth release <id>`." |
| Only the local target branch has the work, also through a squash. | "Reservation <id>: the local branch <target> contains this work, but <copy> is not confirmed to contain it. Push <target>. If <remote> already has the merge, run `git fetch <remote>`. Then try again." |
| The trunk has the work, but the recorded target does not. | "The trunk <trunk> contains this work, but the recorded target <target> does not. Choose one. (1) If units that merge into <target> still need protection, merge the work into <target>. Then run `cargo-berth release <id>`. (2) Run `cargo-berth retarget <id> --target <trunk>`. Then run `cargo-berth release <id>`. Choice 2 ends protection of these files for units that merge into <target>." |
| Only the local trunk has the work. | "The local trunk <trunk> contains this work, but <copy> is not confirmed to contain it. The recorded target <target> does not contain it. Choose one. (1) If units that merge into <target> still need protection, merge the work into <target>. Then run `cargo-berth release <id>`. (2) Push <trunk>. Then run `cargo-berth retarget <id> --target <trunk>`. Then run `cargo-berth release <id>`. Choice 2 ends protection of these files for units that merge into <target>." |
| The trunk has the work, and it is the claim branch. | "The trunk <trunk> contains this work, but the recorded target <target> does not. Merge the work into <target>. Then run `cargo-berth release <id>`." |
| Only the local trunk has the work, and it is the claim branch. | "The local trunk <trunk> contains this work, but the recorded target <target> does not. Merge the work into <target>. Then run `cargo-berth release <id>`." |
| This repository has no copy of the remote branch of the target. | "Reservation <id>: a merge into <target> is not confirmed, because this repository has no copy of <copy>. Run `git fetch <remote>`, then try again." |
| Git cannot judge the saved commit and gives a cause. | The message gives the cause and the retry command. If replay fails, it also names the failed Git command and the `--keep-work` command. |
| Git cannot judge the saved commit and gives no cause. | "Integrate the pending changes. Run `cargo-berth release <id>`." |

If the setting of the claim branch names the recorded target, a text with the `retarget` command ends with this sentence:

```text
The setting `branch.<name>.cargoBerthTarget` is <target>, so new claims on this branch also use <target>.
```

`evidence_revalidated` with `not_integrated` says that the reservation stays open and the target lacks the protected tip.
It names the files that the target lacks or that Git cannot verify.
A notice about a protected tip that the reservation keeps can add its own command.
The first applicable rule selects among the other steps.

1. If the next release can move the protected tip, the rewrite notice asks for another release.
2. If the holder worktree still exists and the last observation shows an uncommitted change in the reservation, the notice asks for a commit.
3. If the local target has the work and the local copy of its upstream lacks it, the notice asks for a push.
   If the remote already has the merge, the notice asks for a fetch instead.
   Otherwise, if the trunk has the work, the notice gives two choices. Merge into the recorded target or change the target to the trunk.
   If the claim branch is the trunk, the notice gives only the merge into the recorded target.
   This rule also applies after removal of the holder worktree.
4. Without such a notice, the message gives `integrate` and the alternatives `resolve --integrated-as` and `release --abandon`.

For an open reservation, `evidence_revalidated` with `object_unknown` gives exit 9.
If the protected commit is missing, `release` creates no retention ref for it.
It omits the notice about a missing upstream copy. Reconciliation can maintain other refs.
Otherwise it gives that notice when the upstream copy is missing.

If only the local target branch has the saved commit, `release` can read the remote before it answers. [Upstream reads](operations.md#upstream-reads) gives the conditions. If that read fails, the exit code is 8. If the command saved no checkpoint, `payload.data.status` is `target_unread`. The cause is:

```text
Cannot read the branch <branch> from <remote>. Reservation <id> stays open. When Git can read the remote, run `cargo-berth release <id>` again. Cause: <detail>
```

If only the local target has the saved work, the message also gives the push instruction from the table.

With `CARGO_BERTH_NO_REMOTE_READ=1` there is no such read. The status stays `outstanding`, and the message gives the text for the local target branch.

A `release` does not end a reservation because the trunk has the work. If other units still need protection, merge the work into the recorded target. A change of the target to the trunk followed by release ends that protection.

## Release after the worktree is removed (List 6218)

This applies to a reservation with a checkpoint. Git must not list the holder worktree, also not as prunable, and nothing must be at its recorded path.
Any session can run `release` from any worktree. Berth checks the saved commit, later work and `kept` paths.
A squash or a rebase can give the target the work of the saved commit.
The target must have the work of the saved commit.
The target must also have all later work within the reservation.
Berth must find no `kept` paths.
If these conditions hold, the reservation ends with exit 0 once Berth has any required cover and remote confirmation.
If the target lacks the work of the saved commit, the reservation stays open with exit 8, and the message names the commit.

The claim branch can have later commits on reserved files that the target does not have. The reservation then stays open with exit 8:

```text
Reservation <id> remains outstanding; refs/heads/<target> has the work of the saved commit <oid>, but not the later work of refs/heads/<branch>. Pending paths: <paths>. Integrate refs/heads/<branch>. Run `cargo-berth release <id>`.
```

`release` also reads the last commit that the journal records for the holder. This finds later work on a second branch, on a detached HEAD, or on a claim branch that was deleted or made again. The message then names `commit <oid>` and not a branch.
If an amend or a rebase replaced that commit and the target has different content, the reservation also stays open. `cargo-berth resolve <id> --integrated-as <oid>` records the commit that has the work.
`cargo-berth` keeps the recorded commit at `refs/cargo-berth/heads/<id>/<commit>`, so a garbage collection does not delete it. After the end of the reservation, the ref is `refs/cargo-berth/kept-work/<id>/<commit>` until the target has the work. After `--keep-work`, the ref can stay below `heads/`. If that ref is lost and Git has no object for the commit, `release` gives exit 9. The same `resolve` command ends this case too, because it compares only the saved commit with `<oid>`.
A later commit that no `cargo-berth` command recorded and that the claim branch does not have is not found.
A squash or a rebase in the history of the target is accepted, also when the target changed the same files later.

If the target has the work of the saved commit, Berth finds no later commit and `kept` lists paths, the reservation stays open with exit 9.

```text
Reservation <id> remains outstanding. The holder worktree <path> is gone. An earlier comparison found work in <paths> that the recorded commits do not explain. Recover surviving work with `cargo-berth resolve <id> --recovered` from a replacement worktree that contains this work. If the owner confirms the work landed or is not needed, run `cargo-berth resolve <id> --retire-orphan --why <reason>`.
```

If the last read of the worktree found uncommitted files, the message has one more line. These files do not keep the reservation open. This is intended, because their folder is gone:

```text
At the last read, the removed worktree <path> had uncommitted changes in: <paths>.
```

## Active reservation without a checkpoint (List 3093)

An absent holder needs a clean recorded HEAD for a checkpoint.
If the last observation includes pending paths, `release` and `resolve --integrated-as` return `invalid_input` with exit 5.
Berth counts tracked and untracked paths.

```text
Cannot checkpoint reservation <id>. No record confirms a clean HEAD for the holder at <path>. The last observation recorded <count> pending paths. Recover surviving work with `cargo-berth resolve <id> --recovered` from a replacement worktree that contains this work. If the owner confirms the work landed or is not needed, run `cargo-berth resolve <id> --retire-orphan --why <reason>`.
```

Without an observation, Berth says “Berth has no record of the pending path count.”
If `kept` lists paths, Berth adds the earlier comparison message after the path count, even for zero pending paths.
Recovery transfers the active reservation. Retirement ends it.

If the holder is present, the checkpoint refusal for `resolve --integrated-as` still gives the release command.
The same applies to a clean recorded HEAD without `kept` paths.

```text
Reservation <id> needs a protected checkpoint. Run `cargo-berth release <id>`.
```

## Release refusal for a merge-base error (List 2975)

`release` compares the requesting reservation's commit with the holder's commit.
If Git cannot read the merge bases, the release still fails.
Only a missing holder commit adds the command for the holder's owner.
The owner must confirm that both the worktree and the branch are gone before retirement.
Other merge-base failures omit the command.

For example, Git cannot find commit `B` for holder `H` during a release request for `R`.

```text
Cannot read the merge bases of A and B (holder reservation H) for requesting reservation R: git merge-base at /repo exited 128: fatal: Not a valid commit name B. The reservation remains active. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve H --retire-orphan --why <why>`.
```

## Message audit for List 2783

| Site | Missing information | Message now names |
| --- | --- | --- |
| `git/checkpoint_evidence.rs` | Git stderr could expose credentials and had no limit. | The Git command and exit status. The diagnostic redacts URL credentials and limits stderr to 1,024 bytes, including the truncation marker. |
| `git/paths.rs`, `revision_parents` | A failed Git query appeared as shared work. | The failed parent walk, the tip, and the Git diagnostic. |
| `git/paths.rs`, `require_checkpoint_ancestry` | The message called the commits first and second. | The tip and the ancestor by object ID. |
| `git/paths.rs`, `commit_range_touches_only` | A failed Git query appeared as a scope mismatch. | Both ends of the range and the Git diagnostic. |
| `reservation/phase_boundary/checkpoint.rs`, `later_claim_owns_suffix` | The caller lost the reason for a failed ancestry or path read. | The protected reservation, the failed read, and its commits or path. |
| `reservation/phase_boundary/checkpoint.rs`, `range_touches_only` | An invalid path appeared as a scope mismatch. | The escaped path and its decoding or scope error. |
| `verb/release/mod.rs`, `ReleaseError::Checkpoint` | The main message omitted unowned paths and shared work with reservations that did not have an open owner. | Each unowned path and commit. Each shared commit and reservation. |
| `git/reachability.rs`, `MergeTreeProcess::merge` | A silent failure in the path comparison produced an empty diagnostic. | The `merge-tree` exit status when Git writes no stderr, or when another process holds the stderr pipe for more than 250 ms (`PIPE_EOF_DEADLINE`). |
| `reconcile.rs`, `observe_merge_extent` | A merge path error did not identify the commit pair. | The source commit, the destination commit, and the error. |
| `hook/pre_tool_use.rs`, `execute` and `resolve_named_edit_target` | Directory and repository errors omitted the supplied path. | The repository working directory, hook working directory, or edit path that failed. |
| `hook/pre_tool_use.rs`, `ResolvedEditTarget::Ledger` | The hook reported an invalid reservation scope for a ledger edit. | The resolved path and an instruction to use cargo-berth commands. |
| `hook/pre_tool_use.rs`, `place_in_repository` and `repository_relative_edit_target` | The ancestor or Unicode error omitted the edit path. | The supplied path or its repository-relative form. |
| `hook/post_tool_use.rs`, `PostToolUseObservationError::answer` | The directory entry error omitted the supplied directory and the operating system error. | The directory and the error from entering it. |
| `gate/install.rs`, `ManagedHook::script` | The post-commit warning omitted the selected executable and its status. | The executable path and the status if the executable returns one. |
| `gate/decision.rs`, `skipped_holds` | The empty hold set refusal omitted the reservation. | The reservation that has no integration hold to force. |
| `config.rs`, `ConfigError::Io` | The I/O error omitted the operation and path. | The operation, the config or Git excludes path, and the filesystem error. |
| `ledger/error.rs`, `InvalidGitDirectoryFile` and `InvalidCommonDirectoryFile` | The malformed locator message omitted its file. | The locator file and the missing Git directory entry. |
| `recovery.rs`, `RecoveryRejection::message` | The refusal omitted the reservation, holder, recorded path, or integration commit under review. | The affected reservation and the facts for the failed recovery check. |

## Where failed checks go

1. A clean negative result from `checkout_imported_linear_candidate` keeps the shared-work finding. An unavailable parent walk reaches the release refusal with its Git diagnostic.
2. A different claim start, an empty suffix, or a negative ancestry answer keeps the previous merge extent without a warning. Failed reads also keep the extent and print the cause to stderr.
3. A path read or parse error used to leave the same merge extent or protected tip in place without a diagnostic. Reconciliation and resnapshot now print the reason to stderr.

## Merge-tree error consumers

- Checkpoint replay reports the merge and its two parents. This applies to the original parents and the inherited parents.
- `BranchMergeSession::paths` returns the error and resets the process. The snapshot caches that error for the pair. The next independent pair can start a new process.
- Worktree enrollment reports the commit pair with the error. Merge extent observation reports the pair with the error and keeps the last protection.
- The edit disjointness check, holder containment check, and plan shrink check treat a failed query as unavailable evidence. Their decisions use the failure result without interpreting its stderr.

## Test isolation

The nextest wrapper uses the test scratch root as `HOME` and `XDG_CONFIG_HOME`. The template builder uses a private directory.

Both scripts clear inherited Git config overrides. Their private homes hide global config. They set `GIT_CONFIG_SYSTEM=/dev/null` for Git and gix.
The installation probe keeps this path. When a hook sets `GIT_DIR`, the reader denies gix access to all `GIT_` variables.
The reader reads `GIT_CONFIG_SYSTEM` itself and passes the exact path `/dev/null` to `Options::system_config_path`.
Other system config paths still require Git when the reader clears checkout selectors.

The Git read routing tests give their child a private home. A test shim applies config isolation when it starts Git. This lets the tests select the read route.

The template setup reports a home cleanup error. It preserves a failing builder's exit status.

## Follow-up audit

| Site | Message now names |
| --- | --- |
| `ledger/error.rs` | The discovery directory, the administrative directories, the invalid Git path, or the worktree and recorded holder ID. |
| `gate/error.rs` | The directory where the reference-transaction hook ran. |
| `git/error.rs` | The target whose history is empty. |
| `ledger/identity.rs` | The journal path, recorded repository ID and expected repository ID. |
| `worktree/identity.rs` | The path that failed canonical root validation. |
| `gate/permit.rs` | The journal and pending marker errors when both bypass audit writes fail. |
| `reconcile.rs`, `merge_extent.failure` | The unavailable integration target or holder worktree, or the holder worktree whose HEAD changed during the read. The same failure text appears in the journal and board JSON. |
| `worktree/liveness.rs` | The repository whose registry observer stopped or whose worktree list lacks a root. |

Cargo-berth redacts URL credentials in Git stderr before it writes diagnostic text.
It checks each URL, including each URL in a comma-separated list.
For `ssh`, `git+ssh`, `ssh+git`, and `user@host:path`, it keeps the user name and replaces the password with `***`.
For all other schemes, including HTTP, HTTPS, FTP, and FTPS, it replaces all user-info before `@` with `***`.
It preserves plain URLs and limits the redacted stderr to 1,024 bytes, including the truncation marker.

### Ledger and release failures

- Journal, projection and mutation lock I/O errors name the operation, path and cause. A failed rename names the destination.
- If the system cannot resolve the current directory, the command reports the operation and cause without a path.
- Checkpoint and resnapshot messages name the worktree and explain why cargo-berth cannot list pending paths.

Journal and projection file errors omit the replay and validation prefixes.
A UDP bind failure names the local socket. A send failure names the destination.
Hook installation errors name the operation and the file or directory.
Git process I/O errors name the subcommand and working directory for regular and drift queries.
This includes the installation probe and the persistent `cat-file`, `merge-tree` and `update-ref` processes.
Timeouts omit revision and path arguments.
A `GitError::CommandFailed` message gives the subcommand, working directory and bounded stderr.
A failed read from standard input identifies the Git reference transaction.

The checkpoint uses the path policy error's operation, configuration path and cause.
The liveness test checks staged non-UTF-8 paths on all supported systems.
Linux also checks an untracked non-UTF-8 path. macOS rejects that file name with `EILSEQ`.

## Command diagnostics for List 2783

- Repository reads identify the directory and the failed Git operation.
- Configuration errors identify the file and the invalid line, key or value.
- Release and resolution messages describe the outcome. They include the recorded reason or commit when available.
- Reservation and ordering replay errors use the original journal path. Replay hooks show the journal path without adding a field to the JSON payload. Reconciliation does not search for the worktree again.
- Drift errors identify the reader and directory. The parser escapes unsupported path bytes. Phase history errors describe the HEAD state.
- Compaction refusals identify the journal and explain why it remains unchanged.
- Claim errors name the HEAD file, trunk configuration file or worktree root and the invalid value.
- Invalid administrative locators identify the worktree’s .git file.
- A proposed cycle names the edge that closes it.
- Command tests check the journal path during reservation replay and the lock path when the gate deadline expires.
- Git output errors name the command and directory for invalid UTF-8, object IDs, reservation paths and scoped history records.
- In-process reads mark the equivalent Git query with `(in-process)`. Direct reads of `MERGE_HEAD` name the file.
