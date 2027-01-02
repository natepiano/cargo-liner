# cargo-berth operations

Identity resolution, bypass auditing, recovery from a damaged ledger, and journal
compaction.
Reach for this when something has gone wrong or when wiring `cargo-berth` into
a harness.

For what the tool is and how to use it, see the [README](../../../crates/cargo-berth/README.md).

## Worktree enrollment

Run `cargo berth init` from any worktree to set up the ledger and hooks, then
enroll live worktrees with existing work and no reservation history. The
configuration lives at the main worktree's `.claude/config/berth.toml`. That file
supplies every setting for every worktree. A linked worktree reads its own file only
if the main file is missing. To change a limit, edit the main file. An existing main
file is kept. When the main file is missing and `init` runs in a linked worktree with
its own valid file, all settings of that file go into the new main file. Without a
linked file, the defaults are written. If the linked file is invalid, `init` fails and
writes no main file. An uncommitted configuration file at that path, untracked
or tracked and modified, is excluded from enrollment and merge-extent
observations; committed changes to it still count.

Every plain `init` ensures `/.claude/config/berth.toml` appears once in the
common Git directory's `info/exclude`, creating `info/` when absent. An existing
entry with or without the leading `/` is preserved. This keeps the untracked
configuration out of `git status` in every worktree without moving or changing
the file; tracked configurations remain visible. Run `init` again in a
repository initialized by an older version to add the exclude entry.

Enrollment reserves the exact file paths merging the branch into its recorded target would
change or conflict on, plus its staged, unstaged, and untracked paths. Locked worktrees are eligible. Existing reservations, including
ended ones, prevent a worktree from being enrolled again. Re-run `init` after
adding a worktree with commits, before its first edit, or after fixing a failed
candidate. Enrollment at later hook contacts is not automatic.

The report gives each unresolved enrollment overlap's reservation ids, shared
paths, and two runnable `sequence` commands. Run the order you intend, with a
useful `--why` explanation. Editing remains authorized on both sides; the
overlap holds integration until sequenced (reported in observe mode, rejected
in enforce mode). Re-running `init` repeats unresolved pairs even after an
endpoint ends. Enrollment runs end through the usual checkpoint and release
workflow, or automatically when their checkout is clean with no remaining
branch change at a commit their recorded target contains.

Failures name the worktree root and include a diagnostic. Other candidates
continue:

| Reason | Recovery |
| --- | --- |
| `operation_in_progress` | Finish or abort the rebase, merge, cherry-pick, or revert, then retry. |
| `no_merge_base` | Ensure `HEAD` and the selected target branch resolve to commits with a shared ancestor, then retry. |
| `git_failure` | Repair the Git command failure shown in the diagnostic, then retry. |
| `unavailable` | Restore access to the registered worktree, or remove its unused entry as described below. |
| `reservation_limit_reached` | Retry `init` when a reservation ends. Exit code 1 indicates that the limit blocked enrollment. |
| `record_too_large` | Reduce the work footprint before retrying; enrollment does not split a claim across journal records. |

An unfinished worktree removal can leave an entry in `.git/worktrees` with a
name such as `.removing-123-0123`. This name is not valid in a Git reference.
While the entry exists, each command that reads the worktree list starts at least one
more Git command. `init` reports the entry as `unavailable` and names its folder.
`init` selects these entries only by their name, so it also reports a removal that
is in progress. During a removal, the folder of the worktree can be absent for a
short time only.

To remove an unused worktree entry:

1. Run `git worktree prune --dry-run --verbose`.
2. Make sure that no worktree removal is in progress. `git worktree prune`
   removes each entry that the dry run names.
3. If it names only unused entries, run `git worktree prune`.
4. If it names an entry in use, do not run `git worktree prune`. When two
   entries have the same path, Git keeps only the entry whose name sorts first.
   This can remove the entry of a new checkout.
5. If it does not name the unused entry, `git worktree prune` cannot remove
   that entry.
6. In the cases of steps 4 and 5, examine the entries. The `.git` file of a
   checkout names the entry in use. If it names a folder that does not exist, an
   entry with the path of that checkout can hold its `HEAD` and index. Do not
   remove that entry before you save the work of the checkout. Remove only the
   unused entry folder.

`release` gives the same advice when it cannot confirm that a holder is absent.

Enrollment writes the run marker in each enrolled checkout entry.
It keeps the session mapping of the calling harness. An unmapped session
there joins through the marker and reuses the reservation for covered edits.

## Integration targets

Ordering edges use the shared target when both reservations are judged at the
same branch. Across targets, they hold the successor until the predecessor's
work reaches the repository trunk, unless the successor has already
incorporated it. After trunk receives the predecessor, the successor must
still incorporate that work. In enforce mode, a proposed update to any live
integration target that brings in a held successor is rejected by the
reference-transaction gate. An order across targets holds the successor when the
proposed tip contains its released work without the predecessor, also when the
`HEAD` of its worktree already contains the predecessor. One move is exempt: when the repository trunk moves
to a commit that its upstream already contains, the gate clears the move,
reports the entering holds as observed, and needs no permit
([worktree-coordination.md](worktree-coordination.md) owns the gate).
Board instructions and gate recovery name the shared target for a same-target
edge and the repository trunk for an edge across targets. Across targets, both also
name the step after a squash or a rebase of the predecessor's target. That step merges
that target and the successor's target into the successor's worktree, then lands its
`HEAD`.


Reconciliation judges each reservation at its recorded target. If an unreleased lane's non-trunk target ref disappears, the `target_missing` alert supplies `cargo-berth retarget <id> --target <branch>` and the board shows that target's commit as `"unresolved"`. Until the reservation is retargeted, the alert persists and reconciliation judges that reservation at the repository trunk. A released lane keeps its proof if its target branch is later deleted; lost evidence is reported only if the proving commits leave history and fail revalidation on two passes. This report ends 24 hours after the release, with the exceptions below. A deleted target remains in `gate-targets` while unreleased reservations record it, so a prepared update recreating it is judged at its proposed commit.

The lost-evidence alert covers the same 24 hours as the finished history. When a reservation was released as integrated more than 24 hours ago, the board, the hooks and the gate do not judge its proof again. The last recorded proof stays, a later trunk rewrite gives no alert, and compaction can remove the reservation. The judgment and the alert continue in these cases:

- An unfinished reservation is ordered after the released one, so it needs the proof.
- The ledger recorded the loss before the 24 hours ended. The alert stays until a user resolves it or the proof returns.
- A user named the commit with `resolve <id> --integrated-as <commit>`. This answer can be newer than the release.
- A user runs `cargo-berth release <id>` again. That command judges the proof at any age, and a loss that it finds is a recorded loss.

Active and checkpointed work keeps its evidence under judgment at any age.

`cargo-berth claim <paths> --target <local-branch>` records the integration branch for the new reservation. Without the flag, the claimant branch's `branch.<name>.cargoBerthTarget` setting in the common Git config takes precedence over the repository trunk. Detached HEAD uses the repository trunk. Explicit own-branch and unresolved targets return `invalid_input`; first touch and enrollment fall back to the trunk and report the reason in JSON.

`cargo-berth retarget <reservation> --target <local-branch>` changes an unreleased reservation's recorded target and resets its integration evidence. `init` pins old reservations that have no recorded target to the current repository trunk once; repeated `init` does not append another pin. Reconciliation and release judge each reservation at its recorded target; the reference-transaction gate judges every live target and the repository trunk. A malformed `--target` names why it is not a local branch, while a well-formed branch without a ref reports that it does not resolve.

A `release` never changes the recorded target. If only the trunk has the work, merge the work into the recorded target when other units still need protection. The message also gives the `retarget` command unless the claim branch is the trunk. A change of the target to the trunk followed by release ends file protection for units that merge into the recorded target. The setting `branch.<name>.cargoBerthTarget` can cause such a target. The message then names the setting, because new claims on that branch also use its target. See [Open release](diagnostics.md#open-release-list-6298).

A target branch with an upstream proves integration only through the upstream's commit. A local merge that is not pushed therefore stays `not_integrated`, and the reservation does not settle until the push. A configured upstream that cannot be read is unavailable evidence; it never falls back to the local branch. A target with no upstream keeps the local branch as its proof.

### Upstream reads

The local copy of an upstream can be old. Before cargo-berth ends a reservation
as merged, it fetches the upstream of the target branch. The reservation ends
only when the fetched upstream contains the work.

- A `claim`, a `release` and a hand-run `board` fetch.
- They fetch only when the local data shows a merged reservation on a branch
  with a remote upstream. Without one, they do not use the network.
- A `release` also fetches for its own reservation when only the local target
  branch has the saved commit. The push can be on the remote already.
- That `release` does not fetch when the holder has an uncommitted change of a
  file of the reservation. It also does not fetch when the `HEAD` of the holder
  is not the saved commit, because a new checkpoint must not need a network.
- Each pass reads each branch that needs confirmation once. A `release` that
  saves a checkpoint makes two passes.
  Reads of different branches run at the same time. The command tries once more
  if another command holds the lock of the same tracking ref.
- The fetch does not hold the journal lock. Other agents do not wait for it.
- All remote reads of one pass share one limit of 5 seconds. The second try
  is in this limit.
- A read never waits for a password or a passphrase. It fails.
- The fetch changes only the remote-tracking ref of the target branch.
- At the limit, cargo-berth first asks Git to stop, so that Git removes its lock
  files. If Git does not stop in 250 ms, cargo-berth kills it.
- A cold gpg-agent can make the fetch wait for the full limit. Each typed command
  with a waiting merge then takes 5 seconds longer for each pass, until the agent
  is warm.

A merge that someone makes on the remote, for example with a pull request, is not
in the local data. If the local target branch also does not have the work,
cargo-berth finds the merge only after you run `git fetch`.

A target branch can follow a remote branch that no fetch refspec of the remote
copies. cargo-berth then uses the copy `<remote>/<name>`. A plain `git fetch` does
not update that copy, so each message gives the full fetch command. A target branch
that follows an address and not a named remote counts as a branch with no upstream.

These callers do not fetch: `check`, `drift`, `sequence`, `retarget`, `renew`,
`resolve` (also with `--integrated-as`), all hooks, the gate, the refresh of an open
terminal board, and the recovery of a full reservation ledger. A `release` with
`--keep-work` or `--abandon` does not fetch, because it claims no merge. Their
reconciliation does not end a reservation as merged when its target has a remote
upstream. The next hand-run `board`, `claim` or `release` can end it. The explicit
`resolve --integrated-as` can also end it, from the local copy of the upstream.

If the target branch has no upstream, the local branch supplies the answer.
When a hand-run `board`, a `claim` or a `release` ends a reservation on such a
branch, the answer adds this line:

```text
Branch <name> has no upstream. cargo-berth compared with the local branch only.
```

Two target branches have no upstream today: `cargo-liner-merges-integration`
(cargo-liner) and `init/catalyst` (Hana). On these branches, a local merge that
is not pushed ends a reservation. An upstream that is a local branch also needs
no fetch, and the answer adds no line.

If the fetch fails, the merged reservation stays open. `board` and `claim` give
their usual answer and exit code, and add this line:

```text
Cannot read the branch <name> from <remote>. Merged reservations on it stay open for now. When Git can read the remote, run `cargo-berth board`. Cause: <Git error>
```

A `release <id>` of that reservation keeps it open. This is also the answer when
the holder is absent, or when only the release itself can prove the merge:

```text
Cannot read the branch <name> from <remote>. Reservation <id> stays open. When Git can read the remote, run `cargo-berth release <id>` again. Cause: <Git error>
[exit 8]
```

If only the local target has the saved work, the message also names the push.
A successful read of another target does not clear this failure.

If the remote deleted the target branch, a second try cannot help. The answer names
the commands that end the wait:

```text
No branch <name> exists on <remote>. Reservation <id> stays open. If the work goes to a different branch, run `cargo-berth retarget <id> --target <branch>`. If the work landed, run `cargo-berth resolve <id> --integrated-as <commit>`.
[exit 8]
```

A `release` of a different reservation gives its usual answer and adds the same
line as `board`. A terminal board prints these lines after it closes.

A stale reservation with no changed path, or an orphan with no unmerged path, is
also in this group if its holder committed work. This includes work from before
the claim that the target did not contain at the claim. The target then contains
that work, so `board` or `claim` reads the branch before it ends the reservation.

With `CARGO_BERTH_NO_REMOTE_READ=1`, no command fetches. A command uses only the
local copy of the upstream, and a reservation that needs a read stays open:

```text
The merge into the branch <name> is not confirmed, because CARGO_BERTH_NO_REMOTE_READ=1 permits no remote read. Merged reservations on it stay open for now. To confirm the merge, run `cargo-berth board` without that variable.
```

If the local copy does not have the merge, a `release` with this variable stays
`outstanding` and names the push ([Open release](diagnostics.md#open-release-list-6298)).

The local copy of the upstream also decides which paths a reservation protects.
A merge that is only in the local target branch therefore keeps its files
reserved. When the merged work is a commit of the holder, a refused `check`,
`claim` or edit adds the reason:

```text
Reservation <id>: the local branch <name> contains this work, but <remote>/<name> is not confirmed to contain it. Push <name>. If <remote> already has the merge, run `git fetch <remote>`. Then try again.
```

The text gives the configured name of the remote. The name of the copy comes
from the fetch refspec, so it can start with a different name.

If this repository has no copy of the remote branch, the answer is:

```text
Reservation <id>: a merge into <name> is not confirmed, because this repository has no copy of <remote>/<name>. Run `git fetch <remote>`, then try again.
```

After the push or the fetch, the files are free without an additional command.

The refusal has neither line when one of the requested files that the
reservation blocks has an uncommitted or untracked change in the holder's
worktree. A push or a fetch is then not sufficient. A change in a different file
does not remove the line. A holder with no commit after its claim also gets no
line. The refusal always names the reservation that holds the files.

Known limits:

- When a holder has no commit after its claim, the line is also absent for a file
  of the unpushed commits below its claim, although a push frees that file.
- When a holder moves forward to a newer unpushed target commit, the push line can
  appear without a commit of the holder, because Git does not show who
  made the commits.
- When the holder has a later commit that the local target branch does not
  contain, the push line is absent for each file, although a push can free some
  of them.
- When a checkpointed holder makes a later commit on its claim branch and then
  changes to a branch without the checkpoint, the push line can appear, although
  a push does not free the files of the later commit.
- A remote can lose a commit after this repository read it, for example through a
  force push. The local copy still contains the commit until the next fetch.
  Until then, the files of that work are free.

For a released reservation, the repository trunk can independently prove integration when the recorded target does not resolve. Reconciliation checks whether the trunk contains the protected tip. A positive ancestry check prevents the lost evidence alert. A missing upstream never makes the local target branch a source of proof.

For `resolve <id> --integrated-as <commit>`, the target proof commit must reach
the named commit. See [Recovery](#recovery) for active reservations without a checkpoint.

With a checkpoint, the named commit must contain the protected tip or the complete
change to the protected files. Automatic release uses the same comparison.
For a rewritten change, Git must replay the whole change without a conflict or
a difference in those files. The target commits that brought the work must
follow each other among commits that changed those files. The check ignores
target commits that the protected tip already contains. It also ignores a
target merge if the protected tip contains all parents after the first.
The check compares the complete history in two cases: all these commits are
ignored, or the target needs no other copy of the work.
An omitted merge is a merge that Git leaves out of its list, because its files are
equal to those of one parent. If the copies stay separate, the check can exclude
omitted merges that brought no copy. This requires a known copy on the target.
Replays from the shared history must also find no missing work.

If the named commit lacks work, name a target commit that carries all the work.
For an outstanding reservation, the refusal offers `--retire-orphan` only
when cargo-berth verifies that the holder is absent. For a released reservation
with lost evidence, the refusal always offers `--retire-orphan`.

Drift compares committed incursion origins with the acting session
reservation's target. If the session has no mapped reservation, drift uses
each reporting reservation's target. Drift reports commits on that target as
upstream history.

A present target other than the trunk needs a cover at the tip that cargo-berth judges.
A live reservation in the target checkout can supply the cover if it targets the parent branch.
Otherwise reconciliation claims the changed paths or confirms that the checkout has no changes.
Both cases require a fresh observation at the judged tip.
Plain `release` checks the cover again before it records integration in the transaction.
If the proof uses a different tip, run `cargo-berth release <id>` again to check the new tip.
The alert `target_uncovered` lists only reservations that a missing cover prevents this pass or release from ending.
The alert omits unfinished reservations that only share the target.
The board, `claim` and a full `check` can show waits of other worktrees.
The Bash hook shows an alert only if the invoking worktree holds a listed reservation.
A session opening can also show alerts for locked holders or reservations without a live holder.
When a full ledger forces a command to end old reservations first, the answer shows only the reconciliation alerts from that pass.
The next full pass gives the complete list.
For a deleted target, cargo-berth reports `target_missing` and judges the work against the trunk.

### Migrate a uniform integration trunk to per-branch targets

Run these steps once. In the hana repository, `init/catalyst` currently names the integration branch (checked out in `hana_catalyst`) and `main` (checked out in the main worktree, `hana`) is the intended repository trunk.

1. In any worktree, while `.claude/config/berth.toml` still names `init/catalyst`, run `cargo-berth init`. This pins every existing reservation, including released ones, to `init/catalyst`.
2. Run `git config branch.<lane>.cargoBerthTarget init/catalyst` for each lane that merges into `init/catalyst`, such as `tool-based-ui-geometry-material` and `tool-based-ui-trunk`. A lane stacked on another lane names that lane instead: `tool-based-ui-material` merges into `tool-based-ui-geometry-material`.
3. Set `trunk = "main"` in `.claude/config/berth.toml` and commit it on `main` and `init/catalyst`. Only the main worktree's copy supplies the repository trunk.
4. Run `cargo-berth retarget <id> --target main` for any live reservation in the main worktree or the `hana_catalyst` worktree.
5. Run `cargo-berth board --json`. The lanes should target `init/catalyst` (or their parent lane); the reservation in the `hana_catalyst` worktree should target `main`, carry `init/catalyst`'s diff as its extent, and cover it without blocking those lanes. Reconciliation creates that cover if step 4 left no live reservation there.
6. Run `cargo-berth init` again. The managed reference-transaction hook carries the trunk it was installed with, so this reinstalls it with `main` and rewrites `.git/cargo-berth/gate-targets` from live journal state.

Step 1 must precede step 3. Changing the trunk before the pin re-judges released lanes against `main` and raises lost-evidence alerts for their former integration proofs.

## Harness identity

`session-identities.json` sits beside the journal and maps a harness session id
to one coordination run and one active reservation. The process names its
harness session in one of three ways:

- A `cargo-berth hook` process takes it from the payload's `session_id` alone.
  A payload without a usable one selects no session and never reads the
  environment, which belongs to whichever session launched the hook.
- A managed git hook process — the `reference-transaction` gate, its
  `__refresh-managed-hook-after-trunk-deletion` worker, and post-commit
  `drift` — reads `CARGO_BERTH_SESSION_ID` alone. Git hands its hooks the
  environment of whichever process ran git, so a Claude Code session that runs
  `git merge` or `git commit` would otherwise make the gate judge the landing,
  or drift widen for the commit, as that session's own command. An unset or
  unusable value selects no session.
- Any other command reads `CARGO_BERTH_SESSION_ID`, then
  `CLAUDE_CODE_SESSION_ID` when the first is unset. Claude Code sets
  `CLAUDE_CODE_SESSION_ID` to the id its hook payloads carry as `session_id`,
  so a claim a Claude Code session runs directly maps under the key its edit
  hooks read. A set but unusable `CARGO_BERTH_SESSION_ID` selects no session;
  it does not fall back to `CLAUDE_CODE_SESSION_ID`.

A later claim in the same harness session replaces the earlier reservation
mapping. Journal records keep the harness session id, so the mapping can be
rebuilt. A command that ends after it writes the journal, for example at a time
limit, leaves the mapping behind. The next command or hook reads the journal
records that the mapping does not hold yet, so the session finds its
reservation. This does not work for a mapping that is deleted or damaged, or
after a compaction replaced the journal. The next command that changes a
selection rebuilds that mapping. Until then, use `CARGO_BERTH_RUN` and an
explicit reservation id. It also does not work for a direct command that widens
a reservation of another session. The journal has no record of that selection.
If that command ends before it writes the mapping, name the reservation id.

Edit authorization resolves in this exact order:

1. The harness session id, selected as above, through `session-identities.json`.
2. The explicit `CARGO_BERTH_RUN` environment override.
3. The `cargo-berth-run-id` file in the Git administrative directory of the checkout.
4. Only if that file is absent, the `run-<worktree-id>` file in the shared checkout entry.
5. If both files are absent, check Git again for a write by an older program.
6. An unidentified result if Git still has no marker.

The shared Git directory holds the entry under `cargo-berth/main-worktree/`
or `cargo-berth/checkouts/<birth-seconds>-<nanoseconds>-<inode>/`. Both files contain one run ID.
The worktree ID prevents a new checkout with the same name from using an old run.

A malformed or unreadable Git marker stops the search.
Install 27 writes the Git marker.
The new program also writes it when install 27 cannot reach the entry through the link.

While install 27 and the new program can both run, do not rename a Git registration directory.
Before you reuse an old checkout name, complete one pass with the new program after removal.
Run `cargo-berth board --json` and repair any `checkout_repair_failed` alert first.
Install 27 can follow an old link and overwrite another checkout’s entry.
Its reservations stay open.

### Daily test run on the Mac

Some faults occur only on macOS. An example is the birth time of a file.
On each day on which a cargo-berth change comes on main, run all cargo-berth tests one time on the Mac.

1. Wait for the last cargo-berth landing on main that day.
2. Look for a merge group that ran all cargo-berth tests on the Mac for the exact commit of that landing.
   If that run passed, it counts as the run of the day. Stop here.
3. If there is no such run, start one through the build queue. If the Mac is off, the run waits.
4. If the run fails, tell the unit of the change, its showrunner and the producer at once.

No landing waits for this run. Install no cargo-berth program while the run is missing or red.

### Install the new program

Use Bash on Linux and macOS.
Stop if a command fails, except for the first open run check in step 2.
Set `live` and `new` to the absolute paths of the installed and new programs.
Use the revision of the installed program. The example uses install 27.

1. Save the installed program before replacement. Use a new backup path.

   ```bash
   live="$HOME/.cargo/bin/cargo-berth"
   new=/absolute/path/to/new/cargo-berth
   rev=9fd44be0915fc95dd133a2353ad7f2b8823737db
   saved="$live.$rev"
   if [[ -e "$saved" || -L "$saved" ]]; then
     printf 'Stop the installation. The backup path already exists: %s\n' "$saved" >&2
     false
   else
     cp -p "$live" "$saved"
   fi
   ```

   Continue only if the backup succeeds.

2. Run the open run check below for each repository.
   Before installation, an install 27 Git marker can give a `STOP` row and exit code 3.
   This result alone does not stop the installation.
   Stop if the final count line is missing or if `not readable` exceeds zero.
3. Save the rows and the last line.
4. Copy the new program to a temporary file in the same directory.
5. Replace the installed program with one rename.
6. Immediately save the process IDs.
7. Wait for those processes to end. Ignore later processes.

   ```bash
   (
     set -e
     tmp=$(mktemp "$live.XXXXXXXX")
     cp -p "$new" "$tmp"
     mv -f "$tmp" "$live"
     pids=$(pgrep -x cargo-berth) || [ "$?" -eq 1 ]
     while [ -n "$pids" ]; do
       remaining=
       for pid in $pids; do
         if ps -o pid= -p "$pid" >/dev/null; then
           remaining="$remaining $pid"
         fi
       done
       pids=$remaining
       if [ -n "$pids" ]; then sleep 0.2; fi
     done
   )
   ```

8. Run the first complete pass in each repository.

   During sorting, the pass can move `identity.json` to the archive if a hold remains for an absent checkout.
   It can then remove the old folder.
   The first pass publishes or syncs checkout identities in parallel.
   For a checkout with a Git identity, the pass waits for the parallel operations before it removes the old identity folder.
   It then restores links.
   A pass with pending migrations syncs each required shared folder once.
   It then moves run markers and removes Git identities in parallel.
   It reuses a matching marker copy and skips deferred checkouts.
   Up to 32 checkouts can share disk sync time while the pass holds the ledger lock.

   We estimate that the same disk ran about 11 times faster during the parallel pass.
   We based this estimate on the median time that a claim held the ledger lock.
   The median fell from 195.695 ms to 17.715 ms.
   Both passes processed the same 165 checkouts and 60 run markers.
   The serial pass took 25.7 s at 50 ms per sync.
   On Jan 1, 2027, the parallel pass took 0.37 s.
   At the slower disk speed, we estimate 1.5 to 1.7 s for the parallel pass.
   The goal for the first pass is 5 s. The code does not stop the pass at 5 s.

   The Git gate stops after 10 s. If it stops during the `prepared` phase, the agent's Git command fails.
   The agent loses no work. If the gate runs the pass, the pass stops with the gate.
   After a gate timeout, use these steps.

   1. If another process runs the pass, wait for it to finish.
   2. Run `cargo-berth board --json` in either case.
   3. Check the board for `checkout_repair_failed` alerts.
   4. Look at the branch. If the gate stopped after the `committed` phase started, Git already moved it. Do not repeat the command.
   5. In other cases, retry the Git command only if the board command succeeds and shows no such alerts.

   ```bash
   if board=$("$live" board --json); then
     printf '%s\n' "$board" | jq '.payload.data.alerts.entries[] | select(.kind == "checkout_repair_failed")'
   else
     printf '%s\n' "$board" >&2
     false
   fi
   ```

9. Stop the installation for every `checkout_repair_failed` alert.
   Nobody can continue until the installation team understands each alert.
10. Repeat the open run check.
11. Compare the two counts for `no marker` and the rows for each open run.

Agent hooks can start the first pass before the old processes end.
In Hana the hooks make the first pass. The Hana showrunner runs the check.
A larger `no marker` count after installation indicates a loss.
Use the rows to find each open run that lost its marker.
Check each run separately, even when several runs share a checkout.
Verify the reservation and one of its declared files in the affected checkout.
Use a shell without a session mapping.
If both markers are absent, set `run`, `id`, and `path` from the verified reservation.
Restore the run in that checkout.

```sh
CARGO_BERTH_RUN="$run" cargo-berth check --reservation "$id" "file:$path" --json
```

If another active run has the marker, verify the intended selection before changing it.
See “Return to install 27” for conflicting markers.

#### Open run check

The script changes nothing. Run it from the repository that you want to check.
Use the same cargo-liner checkout for both checks.

```sh
CARGO_LINER_ROOT=/absolute/path/to/cargo-liner
common=$(git rev-parse --path-format=absolute --git-common-dir)
python3 "$CARGO_LINER_ROOT/crates/cargo-berth/scripts/check_holders.py" "$common"
```

The script writes one JSON row per open reservation to standard output.
The last line goes to standard error.

```text
open runs N, without a marker M: no marker A, another run has the marker B, absent checkout C, not readable D
```

- N counts open runs. M counts open runs without their own marker and equals A + B + C + D.
- A counts runs in readable checkouts where no open run has a marker.
- B counts runs where another open run in the checkout has the marker.
- C counts runs with an absent checkout.
- D counts runs where the script cannot read the checkout or its records.

A `STOP` row reports a rollback problem. Before migration, a Git marker can cause this result.
Check the reason in each row. Resolve read errors before you compare counts.

### Locked selection and publication

Claims, enrollment, covers and locked checks publish the selected run N in the entry first.
The main checkout needs no link.
For a linked checkout, install 27 reads the entry through `worktrees/<name>`.
A locked command tries to create a missing link.
It leaves a real install 27 directory in place.
The next complete pass sorts the files, keeps existing entry files and installs the link.
A pass with pending migrations syncs each required shared directory once.
If the pass removes an ended or malformed Git marker, the next pass removes the Git identity.

Both programs must recover the same checkout ID for this table to apply.
See the whole-second warning in “Return to install 27”.
The first six rows assume a matching link or the main checkout.
The complete pass column assumes that migration can proceed.
The first five rows apply only to readable files and absent markers.
The sixth row also applies when only the entry marker is unreadable.
The last row applies whenever the link still fails.

| Git marker | Entry marker | Complete pass | Locked selection of N |
|---|---|---|---|
| Absent | Any | Keep an active marker. | Publish N in the entry. |
| Active O | Absent or inactive | Copy O to the entry, then remove Git O. | Publish N, then remove Git O. |
| Active O | O | Sync and verify O before removal. | Publish N, then remove Git O. |
| Active O | Different active B | Keep both and report `checkout_repair_failed`. Git selects O. | Publish N, then remove Git O. |
| Ended O or invalid text | Active B or absent | Sweep Git O and keep B if present. | Publish N, then remove the Git marker. |
| Unreadable file | Any (or reverse the two columns) | Keep the unreadable marker and report `checkout_repair_failed`. | A claim with `--run N` or the first mapped edit publishes N and reports `published`. |
| Any, including absent | Any, with no working link | Keep the active Git marker until the link works. | Publish N in the entry, then publish N in Git. |

A regular file at the link path also gives `checkout_repair_failed`.
Save that file elsewhere and repeat the complete pass.

1. Prepare the entry identity if necessary.
2. Write N to a temporary file in the entry and sync the file.
3. Publish the entry marker and sync the entry directory.
   A claim uses a rename. A cover that finds no marker uses a hard link.
4. Check the link for a linked checkout.
   If the path is empty, try to install the link.
5. Check the Git marker again after entry publication.
   Verify the Git directory before changing its marker.
   With a working link or in the main checkout, remove the Git marker if present.
   Otherwise write N to a temporary file in Git, sync the file and rename it over the marker.
6. Sync the Git directory after the change.
7. After removal, check the entry again.
   If the marker disappeared, create it with a hard link that preserves any competing marker.

A link failure alone does not stop the command.
A failed Git write or removal reports incomplete publication.
If the Git identity and the entry identity differ, run the complete pass before another selection.

This table also requires both programs to recover the same checkout ID.
See the whole-second warning in “Return to install 27”.
A blocked link without a Git identity can stop install 27 before run selection.

| Last completed step before a stop | New program | Install 27 |
|---|---|---|
| Entry preparation or temporary write | Previous selection | Previous selection |
| Entry publication with Git O still present | O | O |
| Entry publication without Git O | N | N through a working link, otherwise the previous selection or no run |
| Link creation without Git O | N | N |
| Git removal with the entry intact | N | N |
| Git replacement with N | N | N |

A machine crash before a directory sync can undo its last change.
If both runs remain active, O keeps priority only while the Git marker names O.
A complete pass keeps both active markers in that case. A plain claim can select O again.
After Git removal, both programs select N through the intact entry and a working link.
Repeat the command that selects N to complete the move.
Verify that it publishes the marker. A claim with no new scope can return `NoScopeAdded` without publication.

Only the complete pass copies an active Git run.
It verifies the identity and registration before the copy.
It syncs the entry file and directory, then reads the entry again.
It verifies the registration and Git contents through the open directory before removal.
After removal and sync, it checks the entry once.
If install 27 removed the entry, the pass restores the run with a hard link that cannot replace another file.

Retirement reads the entry first, then Git. It attempts a rename only if the marker names the released run.
A write between the read and rename can put another run's marker in the retirement file.
Retirement tries to restore the marker. It keeps a replacement file that already occupies the path.
A stop or an error can hide the detached marker. Use the restore command below.

A new cover can reuse a run with an active reservation in this checkout.
If Git names a known run without active work here, the cover checks the entry for an active run.
If the entry is missing, the cover checks Git again in case a publisher moved the marker.
Only a Git marker lets a cover reuse a run without retained history.
After 24 hours, compaction can remove the last record of an ended run and make it look unused.
An unreadable marker stops cover selection.
If no run qualifies, reconciliation creates a cover run.
Before publication, the cover checks the marker again under the lock.
It keeps another active local run’s marker and the new cover record.
If the cover finds no marker, a held check can create one before the hard link.
The cover then keeps the marker from the held check.

The sweep leaves an unreadable run marker in place.
A locked `claim --run N` or the first edit of a mapped session replaces an unreadable entry file.
With a working link, it removes an unreadable Git marker after publication.
The command reports `published` when it succeeds.
The board shows `checkout_repair_failed` with the path.
Other checkouts can continue.
Restore access or restore the marker from a verified backup.
Run `cargo-berth board --json` again.

A sweep keeps an active marker when it can verify the checkout.
If the identity is missing, the sweep removes only a readable Git marker.
If the program cannot verify the identity, the sweep keeps both markers.

A held check with an existing identity takes no ledger lock.
Before the first pass, a held check writes only the entry.
It records the marker when it identifies the caller.
It skips publication if the session index reports another selection.

- If the first read names the selected run, the check reads again without a write.
- If Git names another run or either marker is unreadable, the check reports `unavailable`.
- Otherwise the check writes and syncs a temporary file in the entry before the second read.
- If the second read names the selected run, the check reports `published` and keeps the marker.
- If both reads find no marker, the check creates the entry marker with a hard link.
  If another writer creates it first, the check reads again. Only the selected run gives `published`.
- If both reads find the same other entry marker, the check replaces it by rename.
- If the marker changes to another run or disappears, the check reports `unavailable`. The held answer stays valid.

List 7622 tracks the races below. Install 27 has the same gap between the last read and the rename in Git.
A locked claim can also replace a marker that a held check restores during the claim.

Start command 1 first.
Session `s` selects run A. Its only active reservation `R` declares `held.txt`.
Use `CARGO_BERTH_SESSION_ID=s` for the check and release of A.
Run B also has active work here. The entry names B unless the row specifies a different state.
For the install 27 row, the link works and the entry marker is absent or names A.
Use a separate shell without a session mapping for the claim. Replace C with a valid run ID.

| Command 1 | Command 2 | Order | Result |
|---|---|---|---|
| `cargo-berth check file:held.txt --json` | `cargo-berth release R --abandon --why finished --json` | Release finishes after session publication and before the second read. Both reads find no marker. | The check restores released A. |
| Same check | Same release | Release finishes after session publication and before the second read. Both reads find active B. | Release preserves B. The check replaces B with released A. |
| Same check | Same release | Both reads find A. Release removes A after the second read. | The check leaves A absent. |
| Same check | A held check or plain claim for B, or a new cover C | Both reads find no marker. Command 2 publishes before the link. | The check preserves B or C. |
| Same check | `cargo-berth claim --run C file:other.txt --json` | Both reads find B. The claim publishes C before the rename. | A replaces C. |
| Install 27 runs the same check | The new program runs a complete pass or publishes A under the lock in the affected checkout. | Install 27 writes Git A and syncs the directory. The new program removes Git A, syncs Git and checks the entry before install 27 removes it. | The old check can remove the last marker. R stays active. Restore A with `CARGO_BERTH_RUN=A cargo-berth check --reservation R file:held.txt --json` without a session. |
| Restore A without a session | Same release | Release finishes after the reservation read and before the second marker read. Both reads find no marker or both find B. | The check restores released A, even over B. |

The held check can report `clear`, `already_held` and `published`.
A later check that uses released A reports `invalid_input` and `stale_marker_run` with exit code 5.
An active replacement can select the wrong run without warning.
Run `cargo-berth board --json` before another edit.
Verify the active reservation and restore its marker as described below. Never reuse a released reservation.

An unreadable marker stops a plain claim or check that needs it to select a run.
If the marker is missing, an open reservation alone cannot identify the caller.
Without a session mapping or an explicit run, the caller stays unidentified.
cargo-berth never guesses the run from the ledger.
A plain claim can start a second run.

Before rollback, follow “Return to install 27”.
An unreadable entry can hide the run marker.
If the checkout identity is unreadable, repair it first as described under “Damaged checkout entry”.
Before the first complete pass, an install 27 checkout can lack the new entry directory.
The restore command then reports `unavailable`. Run `cargo-berth board --json` first.
If the checkout still has its original ID, restore the missing run marker with these steps.

1. Verify the original run A and active reservation ID.
2. Choose a file that the reservation itself declares. A file that only drift added can cause a `Widen` record.
3. Use a shell without a conflicting session mapping in that checkout.
4. Run `CARGO_BERTH_RUN=<run> cargo-berth check --reservation <id> file:<path> --json`.
5. Verify `already_held`, the original reservation ID and run, and `published` for the marker.
6. Run `cargo-berth board --json` after the restore.

If the entry names active N, a successful restore replaces N with A.
If Git names N, follow the locked selection procedure under “Return to install 27”.
A claim for a file that the reservation already declares can return `NoScopeAdded` without publishing.
Use explicit run and reservation IDs for N.
If N presented its identity, the check refuses the restore. Finish N or move its work to another checkout before you retry.

`CARGO_BERTH_RUN` therefore outranks the marker, but not a valid session
mapping. A successful command can still report that its mapping was not
published:

```text
Claimed 1 reservation scope(s) as 01a036fe-9e14-74b2-9985-be69adb82532, but the harness session mapping could not be published: Cannot replace the file at /repo/.git/cargo-berth/session-identities.json: Is a directory (os error 21). Later session-keyed drift checks may require an explicit coordination run and reservation.
```

The claim is durable. Supply its run and reservation explicitly afterwards. A
mapping that points at a reservation no longer active gets a different error:

```text
harness session mapping for coordination run 01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b no longer names an active reservation in this worktree
[exit 5]
```

Remove or repair the stale session mapping, set `CARGO_BERTH_RUN` to the named
run, and pass `--reservation <id>` where the verb accepts it. Recovery is
explicit; the command never retries under a different identity silently.

## One coordination run per worktree

A worktree admits one coordination run at a time. A caller that presents its own
run identity — through `CARGO_BERTH_RUN`, since a live session mapping outranks
it — in a checkout where another presented run already holds an active
reservation is refused the ability to take or widen a reservation there, at
`claim`, at the pre-edit hook, and at post-commit drift. On the post-commit path
the response has `status = "scope_acquisition_refused"` and exit 5 — the run
observed and recorded everything it found, and was refused only its acquisition.
It names the incumbent reservation and offers one runnable repair:

```text
cargo-berth release <incumbent-reservation-id> --json
```

Run it in the occupied worktree. It checkpoints the incumbent out of `Active`,
which is the state the refusal names. A marker sweep does not repair this: the
sweep preserves every marker whose run still holds an active reservation, so it
returns the caller to the same refusal. When the incumbent is still working, the
remedy is a separate checkout, and no command performs it.

The refusal withholds acquisition and nothing else. Post-commit drift observes,
classifies, and records first, so a refused invocation still reports what its
commit did — including an incursion into paths another reservation holds — and
then reports that it may take nothing here. A run that presents no identity is
never refused, so an existing repository never meets this rule as a lockout.

## Bypass audit

`CARGO_BERTH_BYPASS=1` permits a gated target update no matter what other gate input is
broken. The override is tested before the tool reads the config, journal, or Git
evidence. The tool records an audit fact in the journal when writable, or writes
a pending marker for a later session to recover. The fact names
`CARGO_BERTH_BYPASS=1` and when it was taken. It has no reason and names no
specific hold that it skipped, because nothing else had been read yet. If
neither destination is writable, the tool warns and still permits the update.
The committed `reference-transaction` hook also writes pending markers of
`kind = "branch_rewrite"` under the same file naming to carry a rewrite map to
the next reconciliation; those never count or report as bypasses.

With `CARGO_BERTH_BYPASS=1`, the pre-edit wrapper skips the engine.
It tries to write a pending marker with `action` set to `editing`.
If the write succeeds, a later reconciliation tries to import the marker into the journal.
When you run the edit hook directly, it skips the check and reports the audit result in `additionalContext`.
The direct hook gives no permission decision or reason.
The user line reports the bypass even if the audit write fails. Only `additionalContext` reports that failure.
If the edit check fails open, only `additionalContext` gives the cause when the engine knows it.

Without a bypass, `hook pre-tool-use` allows writes to Git metadata such as
`.git/info/exclude` without a reservation or a journal entry. Inside the
worktree, the hook refuses direct edits to `.git/cargo-berth` with exit 2.
Use cargo-berth commands to change those files.

## Engine upgrades

Install the new binary once. The installer needs no repository list.
Each enrolled repository prepares itself on the first engine call after a version change.
All worktrees share the result through the common Git directory.

The engine prepares the replay checkpoint and refreshes both managed hooks before the gate timer starts.
The first call can take longer than the gate deadline if it must replay the full journal.
Other calls wait for that preparation.
The engine preserves unmanaged hooks.
If preparation or verification fails, the command continues under its usual rules.
The next call retries the repair.

## Recovery

Plain `init` and the recovery commands have these effects.

- Plain `cargo berth init` creates the ledger and main worktree configuration if necessary.
  It adds the configuration to the common Git `info/exclude` file.
  It prepares the checkpoint and installs both managed hooks.
  It preserves unmanaged hooks and enrolls existing work as described under
  [Worktree enrollment](#worktree-enrollment).
- `cargo berth init --repair-projection` rebuilds `reservations.json` from
  journal truth and deletes `replay-checkpoint.json`, so the journal replays
  from byte 0, and `journal-compaction-refused.json`, so the next transaction
  past the threshold compacts again. It changes no journal record and loses
  nothing.
- `cargo berth init --compact-journal` removes the merge extent observations
  that later observations supersede from the journal, as described under
  [Journal compaction](#journal-compaction). It installs nothing.
- `cargo berth init --reinitialize-after-review` is the confirmed recovery for
  a corrupt journal. It replaces journal history and the projection after the
  user has reviewed the lost order, deletes `replay-checkpoint.json`, and
  clears `gate-targets` from the empty replay. Reservations, ordering, answers, releases, incursions, and bypass
  audit facts in that journal are lost.

The projection-only branch reports:

```text
Rebuilt reservations.json from journal truth without changing the journal.
```

A confirmed reinitialization reports exactly how much journal material was
discarded and how many pending bypass markers remain reportable, for example:

```text
Reinitialized cargo-berth after confirmed order review; discarded 45 journal bytes across 1 complete record(s). 0 environment bypass marker(s) remain reportable.
```

A ledger I/O error gives the operation, path and cause. For example, an identity read can report the following message.

```text
cargo-berth check failed. Cannot read the repository identity at /repo/.git/cargo-berth/repo-instance-id: Permission denied (os error 13). Check the repository and ledger with `cargo-berth board --json`.
```

A malformed record can produce this message.

```text
cargo-berth init failed. journal replay failed: journal record 1 is corrupt at /ledger/journal.ndjson: missing field `event_id` at line 1 column 44. Preserve journal.ndjson. Verify the journal with a compatible cargo-berth version. Run `cargo-berth board --json`.
[exit 4]
```

An unsupported schema version can produce this message.

```text
cargo-berth init failed. journal replay failed: journal schema version 2 is unsupported at /ledger/journal.ndjson. Preserve journal.ndjson. Verify the journal with a compatible cargo-berth version. Run `cargo-berth board --json`.
[exit 4]
```

Upgrade `cargo-berth` for an unsupported schema version. Keep the journal.

An outstanding reservation needs no command once its work reaches its
recorded target (the target's upstream, when one is configured). For a target
with a remote upstream, a hand-run `board`, a `claim` or a `release` settles it
after a fetch ([Upstream reads](#upstream-reads)). For other targets, each
reconciliation can settle it, also from `check`, the post-Bash hook or the
prepared gate. Settlement occurs when git proves the whole scoped
phase is on that branch's current tip and the reservation's own merge extent is
empty, including after a rebase, amend, or reset. That extent holds the dirty,
untracked, or unmerged paths in its checkout that the reservation declares,
plus those no other unreleased reservation of the same worktree and target
declares; [parallel-phases.md](parallel-phases.md) covers phases that share a
worktree. At a present non-trunk target settlement also waits for the target's
cover, as above. After the merge, one `release` answers `released`. While files
differ, `release` answers `outstanding`. The message names the branch and the
commit that judge the reservation. It also names the pending paths of the
reservation and the number of other files that differ. Then it gives the reason and the next step
([Open release](diagnostics.md#open-release-list-6298)). In the JSON answer,
`pending_paths` lists all these files.

Automatic retirement requires a clean observation with the same commit at the holder HEAD and the judged target tip.
The claim branch must have no unmerged path. If the branch is gone, the last recorded
head takes its place. If the branch or that head has unmerged paths, the
reservation keeps protecting them. If no head is recorded, or Git no longer has
that commit, the reservation stays open.
Without a cover, the target must add no change to the trunk in the reserved files.
If the target and trunk tips match, any pass can retire an eligible orphan.
Otherwise, only a direct `board`, a board refresh or recovery of a full ledger compares the tips.
Other passes keep the orphan open without a `target_uncovered` alert for this wait.
If an orphan with a clean, empty observation blocks a claim, check or edit, the refusal names `cargo-berth board`.
The board checks whether the orphan can retire. Unmerged work keeps its protection.
A failed comparison keeps the orphan open.
Even an orphan without commits waits if another commit changed its reserved file on the target and the trunk lacks that change.
For an active orphan without a checkpoint, `release <id>` after a merge requires the trunk as the target.
Use `resolve <id> --retire-orphan --why <reason>` after you confirm that the work landed or is unnecessary.
Use `resolve <id> --recovered` in a new worktree to recover the work.
After successful recovery, a target failure in `MergeExtentUnavailable` can still include instructions to recover or retire the former orphan.
Ignore those instructions and check the target failure.
The check misses work on a branch other than the claim branch.

After its release, a reservation can also stay open for a file that it does not
hold. The released commit can have such a file. If the release accepts the file, the
reservation stays open until the target has it. This is true also when a different
reservation holds the file. It is also true after an amend or a squash that adds the
file later, and after a rebase that puts a later commit with the file below the
released commit. A rebase does not add the files of a commit that only other
reservations of the worktree protect. The answer of `release` names each accepted
file that the target does not have. When the files are there, run `cargo-berth release <id>`.
Each file can land in its own commit. If the owner dropped the work, run
`cargo-berth release <id> --abandon --why <why>`.

After a rewrite, the reservation can wait before it moves to the new commits. Its
old commit stays protected. There are two usual causes:

- One command compares one rewrite for each target commit. If a rebase rewrites
  the commits of several reservations, the others wait for the next commands. A
  `release` moves its own reservation first. If it says that the reservation did
  not move, run the same command again. A reservation moves over one rewrite for each
  command. If the next answer names the same protected tip, Git cannot compare the
  commits. To end the reservation, use the command with `--keep-work` below.
- A file name that is not valid, for example with a backslash, stops the move
  until you correct it. `release` names the file and the ref that keeps the new
  commit. Put the commits directly on the protected commit with a different name
  for the file, and run `release <id>` again. To end the reservation, run
  `cargo-berth release <id> --keep-work --why <why>`. Other reservations still
  end by themselves.

If Git cannot read the new commits, `release` names that cause. If Git cannot read
their history, `release` names only your HEAD and the protected commit, with the
commands that you can use.

A live holder can change to a different branch before its claim branch is on the
target. The unmerged paths of the reservation on the claim branch then stay in
its merge extent. `check`, `claim` and the edit hook refuse them to other
worktrees, and the reservation stays open until the target has them. The
`merge_extent` of the board row names that tip and its paths in `left_branch`.
`release` makes the checkpoint at the tip of the claim branch. If the holder
also has unmerged commits on its new branch, the work of both branches stays
protected until the target has it. The checkpoint is then at the current commit,
or at the tip of the claim branch if that branch has all the unmerged paths, for
example when both branches change one file. Git maintenance keeps only the commit
that Berth names in its own references, so keep both branches until the merge.
Unmerged paths outside the reservation do not count, because another holder can
use the branch. Work that the current commit of the holder also has does not
count, for example after a cherry-pick.

If the target got that work as different commits, and later changed the same
lines, Git finds a conflict and the paths stay. Delete the claim branch to end
the wait. This is the decision of the holder: an active reservation then ends,
and its record says `integrated`, although no command proved the merge.

Only the claim branch is read. In these cases, the work that the holder left is
not found, and the reservation then ends as merged:

- The claim branch was moved to a different commit, for example with
  `git reset --hard`, `git switch -C`, or a delete and a new branch.
- The claim branch was deleted while its holder was live.
- The claim branch was renamed, for example with `git branch -m`, and the holder
  then changed to a different commit.
- The commits were made on a second branch and not on the claim branch, and the
  holder then changed to a third commit.
- The claim was made on a detached HEAD, and the holder then changed to a
  different commit.

A rebase or an amend moves a branch in the same way, so the last recorded head
cannot prove that work is lost.

An outstanding orphan with no checkout cannot be observed, so it never settles
on its own. When the target has its saved commit and its last recorded commit,
`cargo-berth release <id>` ends it. Each session can run this command from each
worktree. Git must not list the worktree, and nothing must be at its recorded
path.
Its notice names the dispositions that fit it and the observed tip of the
branch it is judged at.

A reservation is stale after 24 hours with no owner activity. Reconciliation can
release it as `unchanged_scopes` when the live holder and the target have no
differences in the reserved paths. Commits
since the merge base, staged, unstaged, and untracked paths (both sides of a
rename) count as differences. A failed Git read keeps the reservation. An
unmerged path in these scopes on the claim branch also keeps it. An outstanding
reservation also stays while the target does not have the work of its protected
commit. This work is in the reserved files and in the files that the checkpoint
accepted. The reservation also stays after someone deletes or resets the claim
branch. The target has the work when its content is the same. If the content is
different, the target must contain the protected commit. A commit in its history
with the same change, for example a squash, is also sufficient. A later change
of the target thus does not keep the reservation. A reservation that waits for
an upstream read also stays open. This scan runs on a hand-run `board`, and when
a `claim`, `check`, or first-touch claim reaches `maximum_reservations`: the
scan runs first, and the claim then retries once. An outstanding reservation
with an empty merge extent stays open but does not use a slot. The extent is
empty when Git shows no unmerged work of the reservation in the holder worktree
or on the claim branch. Hook-driven boards do not scan. The disposition cancels
the reservation's ordering constraints and claims no integration.

For each readable live checkout and target, the scan keeps the last reservation
that protects a committed change the target lacks. It counts reservations that
this pass will end as closed. An ordinary reservation also protects files outside
the reserved paths. A plan hold protects only its plan files. The scan checks
each reservation for work on a claim branch that the holder left. This includes
later commits to files that a checkpoint accepted. A forgotten branch can keep
a reservation open until the target receives the work or someone releases it.

Uncommitted changes and untracked files outside the reserved paths alone do
not need protection. If every remaining protected file has a local change,
the scan compares the committed files at the target, the holder and their
merge base. It starts no Git process and needs no saved merge answer for this
comparison. If the read fails or needs Git, the scan keeps the reservation
and checks again on the next pass. A rename, conflicting edits or multiple
merge bases can delay release indefinitely.

After a squash, the comparison needs readable history and one merge base.
A local edit alone does not prevent release if all three trees contain
the regular file and the holder entry matches the base.
An untracked file can delay release when the holder tree differs from
both the target tree and the merge base tree.
The same limit applies to missing entries, symbolic links and submodules.

Shallow repositories and replaced commits can require Git for history reads.
When these reads need Git and the commits differ, the scan keeps the last
reservation that protects a dirty file.
The board explains why the reservation stays open and gives the owner a
`release --keep-work` command for the live checkout.

When history reads need Git, a checkpoint with uncommitted work and a live
ordering successor can add one `git rev-list` call.

The usual rules still apply if the scan cannot read the checkout. The owner
can end the reservation in these cases.

- If the checkout is gone and the work is no longer needed, run
  `cargo-berth resolve <id> --retire-orphan --why <reason>`.
- If the branch is gone and the checkout remains, run
  `cargo-berth release <id> --keep-work --why <reason>` to keep the work.

When the scan cannot verify the saved work on the target, `board`, `claim` and `check` give this notice.

```text
Reservation <id> had no owner activity for 24 hours, but it stays open. cargo-berth cannot prove that refs/heads/<target> has the work of its protected commit <oid>. When the work is there, run `cargo-berth release <id>`. If a commit of the target has the work of all files of the reservation, run `cargo-berth resolve <id> --integrated-as <commit>`. If the owner dropped the work, or if later work replaced it and each file of the reservation is on the target with its final content, run `cargo-berth release <id> --abandon --why <why>`. This command ends the protection of all files of the reservation.
```

### Checkout identities

The ledger resides in `<common Git directory>/cargo-berth/`.
The main checkout uses `main-worktree/identity.json`.
A linked checkout uses `checkouts/<birth-seconds>-<nanoseconds>-<inode>/identity.json`.
One metadata read of `commondir` gives its birth time, inode and modification time.
The directory name uses the birth time with nine digits for nanoseconds. The JSON mark still uses the modification time.
A different JSON mark stops lookup.
If the file has more than one hard link, cargo-berth checks the other registrations in this repository.
If two registrations share `commondir`, a plain write keeps the link.

1. Save the text of `commondir` in the new checkout.
2. Remove that file from the new checkout.
3. Create it again with the same text.

The new checkout gets a new identity if it has no Git identity.
If you copied `cargo-berth-worktree-id`, follow the duplicate ID procedure below.
A hard link outside the registrations causes no error.
A missing birth time or a time at or before the start of 1970 UTC stops lookup.
cargo-berth reports the path and cannot work on this disk.
On Linux, programs cannot set the birth time or preserve it on a new file.
On macOS, programs can set it. A clone or a `ditto` copy can preserve it.
A false match also requires the same inode number.
On macOS, a modification time of `commondir` before its birth time also moves the birth time. Git does not set such a time.
If a person sets it, no working file or commit is lost.

- If the new birth time is after the start of 1970 UTC, a checkout without a matching entry or Git identity gets a new identity.
  The board can show the `holder_without_checkout` alert for its open reservation.
  Use the recovery steps under “Repository copies” in that checkout.
- If the new birth time is at or before the start of 1970 UTC, cargo-berth reports “No birth time” for the file.
  Save the text of `commondir`, remove the file and create it again with the same text. Then continue as above.

The reader checks the registration, then Git, then the entry, then Git again.
It checks the registration again before it accepts a Git identity.
Only creation needs the ledger lock for identity lookup.
If the registration changes during the wait, run the command again.

A complete pass checks the real install 27 directories and entries without registrations.
A failed Git identity read stops linked migration only while an old folder or archive exists.
In that case, the pass leaves these folders unchanged.
The filename or `identity.json` identifies the owner.
The pass moves files to the entry of the Git owner. A readable regular file at the destination takes priority.
Without a Git owner, the pass saves files for open reservations under `checkouts/<identity>/`.
It removes files of other known owners.
For a damaged or unreadable `identity.json` in `worktrees/<name>`, the pass uses the matching registration's unique Git ID.
It sorts markers and Bash files by the ID in each filename.
It removes the damaged record only after it saves and syncs the new identity.
Without a registration or Git ID, the pass keeps the whole damaged folder.
It also keeps the folder if `identity.json` is not a regular file.
Until repair, the pass keeps each file owner's Git ID and active Git marker.
Repair the folder before another claim or locked edit.
Either action can publish a marker in the entry and cause the next repair to discard the folder’s marker.
Other checkouts migrate in the same pass unless a Git identity read fails.
The board reports `checkout_repair_failed` for the damaged folder.
That folder alone cannot identify the holder for a `holder_without_checkout` alert.
A separate valid archive can identify the holder.
Compare the folder in `checkout_repair_failed` with the open reservations on the board.
Remove the folder only when no reservation needs it.
Without `identity.json`, the pass still uses filenames.
It removes unidentified files with the folder when no file must stay.
It repairs relative links at `worktrees/<name>` for install 27 and removes stale links even for checkouts without identities.
The pass moves the old files before it publishes or syncs the identity of each entry that it migrates.
It syncs the shared directories before it verifies the link, entry and Git identity.
If the pass cannot read an old entry, it keeps the entry and continues with the others.
The board reports each failure with its path. These failures do not change the decision or exit code of a command.
If a transfer from a real install 27 folder fails, the pass keeps every linked Git identity for the next pass.
A shared sync failure keeps all Git identities. The next pass retries incomplete moves.
The sweep keeps registered entries and open holders.
A failed registration or entry listing stops the linked marker sweep.
If the whole repair pass fails, the board shows `checkout_repair_failed` and omits `holder_without_checkout`.
Repair that failure first.
The pass can still publish a cover marker if it verifies the checkout.
Otherwise the cover can remain without a marker.
A held check can restore the marker automatically when it identifies the caller.
Other callers must use the restore procedure under “Install the new program”.
The sweep checks the registration before it examines the entry marker.
Git marker cleanup and Git identity removal use the same directory descriptor as their registration check.
A directory rename cannot redirect these operations.

A new registration name keeps the same entry.
The journal retains the old Git directory name.
An open holder at the same root shows `unknown` because the owner check still requires that name.

A complete pass also moves an idle `cargo-berth-bash.json` to `<entry>/bash-<identity>.json`.
If the rename fails, the hook uses the old file while it exists.

If two registrations use one ID, the pass keeps both Git identities and markers.
A locked claim can still move its marker from Git to the entry.
The `checkout_repair_failed` alert lists the identity files.
Identify the copy before you change any file.
In the copy’s Git directory only, remove `cargo-berth-run-id` and `cargo-berth-bash.json` if present.
Remove only the identity files that the alert identifies for removal in the copy.
Keep records with a different ID. Keep unreadable records and restore access.
Run `cargo-berth board --json` in the copy. Verify its identity.
The original keeps its reservations.

### Repository copies

Restore the ledger folder as a whole. A partial restore can separate a reservation from its checkout identity.

A rename or a move on the same disk is not a copy.
A copy keeps the main identity and any Git identities.
For an independent main checkout, save the ledger before you remove any marker.
After you verify that the copy needs no inherited run, remove both possible markers from the copy only.

- `.git/cargo-berth/main-worktree/run-<identity>` for the ID in `main-worktree/identity.json`
- `.git/cargo-berth-run-id` if present

Keep the identity and journal together. Removing a marker does not release a reservation.

A linked checkout without a matching entry or Git identity receives a new identity.
Preserved modification times and links cannot transfer an identity.
An open reservation keeps its holder until recovery. The same rule applies when a tool replaces `commondir`.
The `holder_without_checkout` alert requires a possible replacement for the missing holder.
A registered checkout must match the recorded branch, path, or Git registration name (`worktrees/<name>`).
The checkout's HEAD must equal or descend from the reservation's last recorded commit.
If Git cannot confirm this, the checkout does not qualify.
The recovery message names the qualifying checkout. Removal alone gives no such alert.

1. Run `cargo-berth board --json`.
2. Match the old checkout and the reservation to the surviving work.
3. Verify the branch and the commits in Git.

On Hana, the producer and the showrunner decide after the Git proof. In other repositories, the showrunner decides.
After a copy to another disk, check each open reservation of a linked checkout.
Verify that the replacement checkout contains all the work of the reservation, including uncommitted edits.
If it does not, restore the old checkout.
If it does, run this command there.

```sh
cargo-berth resolve <id> --recovered
```

After an amend or a rebase, the board cannot name the restored checkout, so run the same command there for the reservation.

After a copy, cargo-berth automatically releases a missing holder’s reservation if the last observation showed no work.

Check the new holder and the active run before you resume work.

### Return to install 27

Keep the same restrictions on Git directory names during rollback.
Install 27 follows the links for fractional marks.
**Stop if an active checkout has a whole-second mark and no Git identity.**
Install 27 assigns a new ID in that case. The reservation keeps the previous holder.

Use one Bash shell on natedev with Python 3, GNU stat and jq.
Stop on any error, unreadable path or unexplained difference.
A `STOP` row with `conflict` set to true permits only the selection in step 5.

1. Stop commands and hooks. Repeat `ps -C cargo-berth -o pid,args` until no process remains.
2. Set `CARGO_LINER_ROOT` to the absolute path of the cargo-liner checkout.
   Check access. Run the complete pass only if `find` prints nothing.

```bash
CARGO_LINER_ROOT=/absolute/path/to/cargo-liner
common=$(git rev-parse --path-format=absolute --git-common-dir)
ledger="$common/cargo-berth"
if blocked=$(find "$ledger" \( ! -readable -o \( -type d ! -executable \) \) -print) &&
   [[ -z "$blocked" ]]; then
  cargo-berth board --json
else
  printf 'STOP. Check access.\n%s\n' "$blocked" >&2
fi
```

3. Repair any entry failures. Run the board again if a Git identity remains after a sweep.
4. Define and run this read-only check. It reads each claim actor and applies later holder changes in journal order.
   The board can show `unknown` for a previously renamed registration, but the link, identity and marker prove ownership for install 27.

```bash
check_holders() {
  python3 "$CARGO_LINER_ROOT/crates/cargo-berth/scripts/check_holders.py" "$common"
}
check_holders
```

5. Continue to step 6 only for exit code 0. Every row then shows `OK`.
   Exit code 2 indicates active marker conflicts. Use selection only for rows with `conflict` set to true.
   Exit code 3 indicates another failure. Stop and repair it before selection.
   If `conflict` is false and both markers are absent, verify `identity_match` first.
   For a matching identity, use the restore command under “Install the new program”.
   Repeat step 4 after the restore. Stop for any other failure without a conflict.
   For selection, both markers must name different active runs in the same checkout.
   Resolve one checkout at a time. Repeat step 4 after each selection.
   If another active run blocks the claim, stop and ask its holder to finish or move work to another checkout.
   Ask the holder to identify the intended row and a new, uncovered file that the work needs.
   Stop if either answer remains uncertain. The claim widens that reservation.
   Run this command in the checkout from the selected row. Repeat the check after selection.

```bash
read -r -p 'Selected reservation ID: ' reservation
read -r -p 'Selected run ID: ' run
read -r -p 'New relative file path: ' path
(
  set -euo pipefail
  result=$(env -u CARGO_BERTH_SESSION_ID -u CLAUDE_CODE_SESSION_ID -u CARGO_BERTH_RUN \
    cargo-berth claim --run "$run" --reservation "$reservation" "file:$path" --json)
  jq -e --arg r "$reservation" --arg run "$run" '
    .payload.data.acquisition | .reservation_id == $r and .coordination_run_id == $run
    and .marker_publication.status == "published"' <<<"$result"
  { check_holders || test "$?" -eq 2; } | jq -se --arg r "$reservation" --arg run "$run" '
    any(.[]; .reservation == $r and .git == null and .entry == $run and .result == "OK")'
)
```

6. Save the verified report and backup before replacement. This block stops before replacement if any row shows `STOP`.
   **Use the archive for reading only. Never restore `worktrees/` from it.**
   Extraction creates new `commondir` files with new birth times and inodes.
   The entries then no longer match.
   If the saved program is absent, the block builds install 27 from the specified revision in `CARGO_LINER_ROOT`.

```bash
backup=$(mktemp -d "$HOME/berth.XXXXXXXX") || exit 1
printf 'Backup directory %s\n' "$backup"
(
  set -euo pipefail
  check_holders | tee "$backup/before"
  paths=(cargo-berth)
  if [[ -d "$common/worktrees" ]]; then paths+=(worktrees); fi
  tar -C "$common" -czf "$backup/ledger.tar.gz" "${paths[@]}"
  rev=9fd44be0915fc95dd133a2353ad7f2b8823737db
  saved=/session/worktree-29/unit/way_back/cargo-berth.${rev:0:9}
  live="$HOME/.cargo/bin/cargo-berth"
  if [[ -x "$saved" ]]; then
    expected=e0ab86b9c7eccc7d1d92ba0457e12103c3b4b1b179b6ba061860acf5760e8fa9
  else
    cargo install --locked --git "file://${CARGO_LINER_ROOT:?}" --rev "$rev" --root "$backup" cargo-berth
    saved="$backup/bin/cargo-berth"
    expected=$(sha256sum "$saved" | cut -d ' ' -f 1)
  fi
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]]
  printf '%s  %s\n' "$expected" "$saved" | sha256sum --check -
  tmp=$(mktemp "$live.XXXXXXXX")
  trap 'rm -f -- "$tmp"' EXIT
  cp -p -- "$saved" "$tmp"
  cmp -- "$saved" "$tmp"
  mv -fT -- "$tmp" "$live"
  printf '%s  %s\n' "$expected" "$live" | sha256sum --check -
)
```

7. Repeat `ps -C cargo-berth -o pid,args` until no previous process remains.
   Run the first complete pass with install 27. Resume work only if the comparison succeeds without differences.

```bash
(
  set -euo pipefail
  "$HOME/.cargo/bin/cargo-berth" board --json
  check_holders | tee "$backup/after"
  diff -u "$backup/before" "$backup/after"
)
```

Install 27 restores the Git file. On return, the new program uses that Git identity.
If the identity changed, recover the original reservation with `cargo-berth resolve <id> --recovered` in the checkout that contains the work.
Programs before the entry reader can assign another identity.
Use them only on repositories that still have the original Git files.

### First Bash call after a way back

Install 27 reads and updates the same Bash baseline through a working link when the identity stays the same.
An earlier Git-only reader, a changed identity or a missing link can leave a missing or stale baseline.
The first comparison can miss a rewrite after `--keep-work` or report a rewrite that did not occur.

### Damaged checkout entry

The error names the entry, `identity.json` or `commondir`.
If the entry is a symbolic link, remove only the link. Restore the real directory from a verified backup.
Restore access before you retry. Preserve the time and inode of `commondir`.
After repository discovery, an edit hook reports an identity read failure without a permission decision.

1. Save the journal and all available identity files before repair.
2. If only the modification time of `commondir` changed, restore it from `identity.json` and continue at step 6.
   Use `mark.Linked.seconds` and `mark.Linked.nanoseconds`. For `mark.LinkedWholeSecond`, use its `seconds` and `0`.
   Replace `<registration>` with the Git registration directory. This command preserves the birth time and inode on Linux and macOS.

   ```text
   python3 -c 'import os, sys; p, s, n = sys.argv[1:]; os.utime(p, ns=(os.stat(p).st_atime_ns, int(s) * 10**9 + int(n)))' "<registration>/commondir" <seconds> <nanoseconds>
   ```

3. If a file occupies the entry directory, save it elsewhere and restore the directory.
4. If Git has the correct ID, save the damaged record elsewhere and run `cargo-berth board`.
5. If the Git file is absent, restore the matching entry from a verified copy.
6. Verify that the entry contains the correct ID and the Git identity file is gone.
7. Check the holder ID and run with `cargo-berth board --json`.

A successful board command can still use the Git identity when migration fails.

If neither source proves the ID, save the evidence outside the ledger before you retry.
The pass preserves unregistered folders with a damaged identity record.
It can remove a folder without that record.
Removing the only entry can give the checkout a new identity and leave its reservations open.

### Saved work without a cover

A claim, a widening, an edit check or a Bash hook can warn about work on a target without a confirmed cover.
The warning changes no decision. The edit hook sends the full notice in `additionalContext` without a permission decision.
For a clear edit, `systemMessage` lists each distinct summary once, in order, with one summary per line.
A file warning says “cargo-berth found a possible conflict with saved work.”
A failed comparison says “cargo-berth could not compare the target with the trunk.”

The check considers other worktrees with open reservations on a target other than the trunk.
It includes holders whose worktrees no longer exist. A holder need not wait for a cover to qualify.

- The file must match the request and the reservation's landing scopes.
- The holder's merge extent must leave the file unprotected.
- A merge of the target into the trunk must change the file or cause a conflict.
- A merge into your HEAD must also change the file or cause a conflict. If that comparison fails, the trunk result suffices.
- For an active reservation, the check excludes the file only if both commits contain the same entry at that path.
  It compares the phase start with the target tip. Both the object ID and the mode must match.
  A missing entry or a read failure keeps the warning. A checkpoint needs no phase start comparison.

Another reservation or unrelated changes in the holder worktree do not hide the file.
The target can move after a merge, squash or cherry-pick. A later difference can cause a warning even if the trunk received the original work.

You get one warning for each active reservation that meets these conditions for the file.
Two reservations in one worktree can therefore give two warnings for the same change.
A file warning says that cargo-berth could not confirm a cover.
The cover can be absent, pending or unreadable.
The Bash hook keeps the heading of an earlier notice in the same answer, such as a widening notice.
It adds the warnings to the detail.
Without an earlier notice, any file warning gives the saved work heading, even when a failed comparison comes first.
If the hook reports only failed comparisons, the heading reports the failure.

Each warning names up to three files.
The repository records each named file for your worktree, the reservation and the target for 24 hours.
“And N more” leaves those other files eligible. The next matching check names the next files only if it checks them again.
If the trunk comparison fails, the warning gives the error once per worktree, reservation and target in 24 hours.
A saved failure can hide file names for up to one hour for the same commits and settings.
The error notice does not suppress a later file warning.

The comparison has these limits.

- Another branch can change a reserved file after the phase start. The holder can also receive that change through a fast-forward merge.
  The warning can name the wrong source. The file and the risk still apply.
- If the target already had a change before a claim or a retarget, the warning can name an idle holder.
- A file that the holder committed before the claim gives no warning if its entry still matches the phase start.
- A rename on the trunk can redirect a warning to the new name.
  A rename on your branch can hide a warning when the trunk and HEAD comparisons return different names.

The time of the check also matters.

- A first Bash write can acquire a reservation after the file check. A later Bash check can give the first warning.
- An edit of a file you already hold can skip the check unless the edit must settle a recorded conflict.
- Bash checks open reservations for committed changes and dirty files that your target lacks.
  An unreadable extent can omit files outside the protection that the holder retains.
- A commit without a reservation needs a later reservation and another check before a warning can appear.
- When an uncommitted change stops protecting the file, a quiet answer can delay the warning for up to five minutes.
- A commit outside the agent's Bash tool needs another check.

### Stale work on an uncovered target

Here the trunk is `main`. The stale scan checks the reserved files and the files that the checkpoint accepted.
A partial merge keeps the reservation open if the target still adds a change to any of these files.
A holder reset does not change this check. A failed comparison keeps the reservation open.
An outstanding reservation with an empty merge extent lets other worktrees claim the files.

The board lists the waiting reservations in `target_uncovered`. Use the step for the cause that the board gives.

- The target owner must register a worktree if the target has none.
- The checkout owner must publish or update the branch if its HEAD differs from the judged tip.
- The repository owner must correct the reported setting or comparison error.
- The repository owner must fetch the missing upstream ref or correct the upstream setting.

Run `cargo-berth board --json` again. A complete observation can supply the cover.
An active orphan can retire without a cover when the target adds no change to the trunk in its reserved files.
The last complete observation must show a clean holder at the same commit as its target.
The branch must have no unmerged work.
An orphan with a checkpoint needs `release` or an explicit decision.
For a removed holder, `release` checks later commits and retained work before it reports a missing cover.

Other ways to end the wait include these actions.

- Merge the remaining work into `main`. The stale scan can end a live reservation without a cover when no change remains in those files.
- If you delete or rename the target, cargo-berth uses `main` when the old
  name is absent. The reservation can end when `main` has the work.
- Use `cargo-berth retarget <id> --target <branch>` to select another branch.
  You cannot select the original claim branch, even when it is `main`.
  Run `cargo-berth release <id>` when the target has the work and any required cover.

These explicit decisions need no cover.

- Use `cargo-berth resolve <id> --integrated-as <commit>` when the commit proves integration.
- Use `cargo-berth resolve <id> --abandon --why <text>` for work that the owner discarded.
- Use `cargo-berth resolve <id> --retire-orphan --why <text>` after you confirm that the orphan can retire.

Two explicit forms of `release` end an active or outstanding reservation without a cover.

- `release <id> --keep-work --why <text>` records `kept_on_branch` for work
  that the owner keeps for a later phase. The claim branch can be absent.
  When cargo-berth knows the holder's HEAD, `refs/cargo-berth/kept-work/<id>` keeps the tip.
  With an unknown HEAD, cargo-berth creates no such ref.
  The protected commit and each recorded commit keep a ref until the kept tip
  contains them or the target has them.
  When cargo-berth knows the holder's HEAD, it warns if the claim branch can have other work of the reservation.
  With an unknown HEAD, it gives no branch warning.
  Keep the claim branch until the integration target has the work.
- `release <id> --abandon --why <text>` records `abandoned` for work that the owner
  dropped. It is also for work that later work replaced, when each file of the
  reservation is on the target with its final content.

Both stop blocking, free a `maximum_reservations` slot, and cancel the
reservation's ordering constraints. Neither claims integration.

`resolve` records one of these explicit decisions for what reconciliation
cannot prove:

- `--recovered` rebinds a reservation to the worktree running the command.
- `--integrated-as <target-oid>` records a verified integration commit reachable
  from the reservation's target proof commit. For an active reservation without
  a checkpoint, the commit must also be on the repository trunk and contain any
  existing claim branch tip. For a live holder, the commit must contain the
  holder's current HEAD. The holder's scopes must be clear of staged, unstaged,
  and untracked changes. This check uses the current path of a verified worktree
  that moved. A rename across a scope boundary counts as a change. A changed HEAD
  during the check, a locked worktree, or an unverifiable registration requires
  a checkpoint. For a verified absent holder, the commit must contain the last
  recorded clean work head. If the holder left its claim branch with unmerged
  work, the commit must also contain the recorded tip of that branch, also after
  a delete of the branch. A `release` for an absent holder without a checkpoint
  has the same rule. With a checkpoint, a `release` needs the saved commit on
  the target, and also each later commit of the claim branch and of the last
  record that changes a reserved file.
- `--abandon --why <text>` records deliberate abandonment, the same
  disposition as `release --abandon`.
- `--retire-orphan --why <text>` is the only confirmed orphan-retirement route,
  and its disposition stays distinct from abandonment after replay. On a
  released reservation whose integration evidence is lost, it replaces the
  `integrated` or `rewritten_integration` disposition with `retired_orphan`
  for work that landed where git cannot match it, such as a reworked squash or
  a branch other than the integration target; the lost-evidence alert then
  stops. Any other released reservation is already resolved.
- `--incursion <incident-id>` answers the named outstanding incursion. The
  positional reservation may be any reservation of the incident's run in its
  worktree, since drift reports the incident under each of them.

`renew <reservation-id>` refreshes freshness without changing scopes, ordering
edges, or lifecycle.

Every mutating verb appends its journal record before attempting its Git side
effects. A command can therefore say that a ref write or marker retirement
failed after the checkpoint or release was already durable. The work did
happen; rerun the command or let the next reconciliation repair the Git side
effect. Do not repeat the underlying work.

Exit 6 is the opposite: another mutation held the lock until the command's
sixty-second wait was exhausted, so nothing was decided. Run the command again by
hand. Do not wrap it in another retry loop that multiplies the already-spent
wait.

### Kept commits

When a reservation ends, `cargo-berth` keeps a ref for each of its commits that
has no proof on the target. If no branch has such a commit, the owner gets one
message with the commit and the commands. A later `board` or `release` by hand
removes the ref after the target has the work. A `claim` gives no such proof. If a
saved reservation refuses a `claim`, the message names the command that gives its
proof: `cargo-berth release <id>`.

- List the kept commits: `git for-each-ref refs/cargo-berth/kept-work/`.
- Get a commit back: `git branch <name> <commit>`.
- Drop a commit: `git update-ref -d <ref>`. The message and the list give the
  name of the ref. Git records no reason for the drop.

A name without a commit, `refs/cargo-berth/kept-work/<id>`, comes from
`release --keep-work`. The other commits of that reservation are then below
`refs/cargo-berth/heads/<id>/`. Do not delete a ref below `heads/` of an open
reservation. `--abandon` and `--retire-orphan` keep no ref.

If Git cannot write the ref, the reservation does not end. Correct the cause that
the message names. Then run the command again. The rules and the cost are in
[worktree-coordination.md](worktree-coordination.md#kept-commits).

### Known limit: a write during a drift check

A drift check reads Git first and then waits for the ledger lock. It can remove
a drift-added file that another process of the worktree changes in that time.
The next drift check sees the change and adds the file again. When another
worktree claimed the file in between, that check reports the conflict. No file
content changes and no work is lost.

## Journal compaction

Reconciliation journals a merge extent observation whenever a reservation's
share of its holder checkout's merge extent changes. Reservations of one holder
whose shares are equal share one record, and each record replaces the extent
recorded for every reservation it names. Once later observations have replaced an observation for
every reservation it names, compaction removes it. Compaction also removes
finished history older than 24 hours that no retained fact still needs. Every
other record stays, byte for byte and in order.

Compaction runs on its own after an ordinary mutating command when a rewrite can
free 16 MiB or more. The count includes superseded observations and expired
finished history; the expiry check runs at most once per minute. The hooks
and `drift` do not compact. The next ordinary command does it. A rewrite waits
at most 250 ms for the ledger lock. If it cannot publish, or if the command is
killed during the compaction, the next try waits 10 minutes. A failed automatic
compaction never fails the command that triggered it, and the journal stays
unchanged.

`cargo berth init --compact-journal [--json]` compacts on demand, whatever the
amount superseded. It reports envelope status `journal_compacted` (exit 0) and
`payload.kind = "journal_compaction"`:

```text
Compacted the journal: removed 14054 superseded or expired record(s) (124768811 bytes); 8052 record(s) (9130711 bytes) remain.
```

or, when nothing can be removed:

```text
The journal holds no superseded observation or expired, unreferenced history; it is unchanged.
```

The payload of `--json` also has `operations`: the removed and the remaining
records and bytes of each journal operation, with the operation that has the most
bytes first.

Each complete compaction plan, automatic or on demand, replaces
`journal-operations.json` beside the journal with the same counts. If another file
replaced the journal that the plan read, the plan stores no counts. A refused plan
keeps the earlier file. `init --reinitialize-after-review` removes it. To see
which records make the journal large, read that file:

```sh
jq . "$(git rev-parse --git-common-dir)/cargo-berth/journal-operations.json"
```

`planned_at` is the time of the plan. `rewrite` is `started` when the plan
started a rewrite. It does not prove that the rewrite replaced the journal: a held
lock, two replays that do not agree, or a file error can still stop it. The next
complete plan writes the file again. `rewrite` is `too_few_bytes` when the journal stayed
as it was. `removed` then shows what a rewrite could remove. Records that a
command appended after the plan are not in the counts. No command reads the file.

`kept_history` shows which rule keeps the records that stay. A reservation that a
rule keeps is a root, and the rule is its cause. The causes have this order:

| Cause | Rule |
| --- | --- |
| `active` | The reservation is active. |
| `outstanding` | A checkpoint waits for its integration, or an orphan alert can need it. |
| `recently_finished` | The reservation finished at most 24 hours ago. |
| `open_incursion` | An incident without a resolution names the reservation. |
| `unproven_integration` | The evidence of the release is lost, not integrated or not readable. |
| `kept_work` | The release kept work that cannot expire. |
| `final_record` | The last record names the reservation. This record keeps the generation. |
| `session_receipt` | A rebind receipt or a phase delegation names the reservation. |
| `last_selection` | The reservation is the last selection of a session. |

Only `recently_finished` has a time limit.

Each cause gets the kept records that its roots reach, but only the records that no
earlier cause has. A record is `direct` when it names its root. It is `chained`
when it does not name its root. Other records then connect a reservation that it
names to the root. A `chained` record can also name a different root, also an
`active` one. This occurs when an earlier root, by cause and then by id, reached
another reservation of the record. `without_reservation` counts the kept records
that name no reservation of the journal. Thus each kept record is in exactly one
count, and this check gives `true`:

```sh
jq '(.kept_history | .without_reservation.bytes + ([.causes[] | .direct.bytes + .chained.bytes] | add))
    == ([.operations[].remaining.bytes] | add // 0)' \
  "$(git rev-parse --git-common-dir)/cargo-berth/journal-operations.json"
```

`largest_roots` names at most 10 roots by reservation id and cause, the root that
keeps the most bytes first. Each entry has the keys `cause`, `reservation_id`,
`direct` and `chained`. `direct` and `chained` each have `records` and `bytes`. The
counts hold no file name and no message text.

The bytes of a cause are not all removable when that cause ends, because a later
cause can also keep them. The same is true for one root. The count of
`last_selection` is the smallest number of bytes that become removable without that
rule. For example, a superseded observation can stay only because it records the end
of a selection. An earlier cause, for example `recently_finished`, can count that
observation.

Compaction writes the kept records to its own `journal.ndjson.compact.tmp.<uuid>`
file, holds a lock on it, replays it, and replaces the journal only when both
replays agree. A compaction that does not publish deletes its file. A file left
by an interrupted process is removed by a later compaction once it is 24 hours
old and no process holds its lock. Anything
other than agreement is a refusal that leaves the journal unchanged:

```text
cargo-berth init failed. journal compaction refused for /ledger/journal.ndjson: the compacted journal replays differently from the original journal. The journal is unchanged. Check the original journal with `cargo-berth board --json` before you retry compaction.
[exit 4]
```

The other refusal causes are a record reservation replay rejects, a record that
names another repository, and bytes after the journal's final newline. The
first two are journal damage, handled under [Recovery](#recovery); the last is
repaired by the next mutating command, which truncates an incomplete final
record.

After upgrading, a ledger with a large journal pays once. The first mutating
command that is not a hook or `drift` compacts the journal: a 134 MB journal became
9.1 MB, with 14,054 records removed, in several seconds spent by that one
command.
Running `init --compact-journal` right after the upgrade pays the same cost at
a moment you choose.

A failed automatic compaction writes `journal-compaction-refused.json` beside
the journal: the journal file's device and inode, its length then as
`end_offset`, and the `cause`. While it names the current journal file,
automatic compaction waits until 16 MiB more is appended, so a defect costs one
attempt per 16 MiB instead of one per command. Read `cause` to see why. The
marker clears itself on the next successful compaction; `init
--repair-projection` deletes it, and `init --compact-journal` ignores it. After you
delete it, the next automatic try can still wait until 10 minutes after the start
of the refused try.

Tools that read `journal.ndjson` directly identify records by `event_id`, which
compaction never changes. Line numbers and byte offsets change, the file gets a
new inode, and `journal_byte_offset` in `board --json` can drop.
