# cargo-berth: post-tool-use hook cost

## Board calls that the front end can omit

After Bash, `changed_file_holders` can replace the board read for dirty paths.
The hook reuses Git status and the reservation facts. A widen supplies the final replay of its transaction.
First-touch acquisition discards the replay. The holder report adds no journal content read or replay.
The hook can read journal metadata for the report.
A later incursion check in the same call can supply the report from its snapshot.
If the report is absent, the front end still needs the board.
Before an edit, `check --accept-held` can replace the board read for files that the selected reservation already declares.
The early answer starts no Git process, takes no lock and writes nothing.
Outside a merge, the holder report starts no Git process and reads no additional configuration.
During an open merge, the report uses the target commit from reconciliation.
It reuses the worktree status when available. An uncached status can start one Git process, for example when the index has a conflict.
For staged files and one known parent, the comparison starts one `git diff --cached` process.
If the parent differs from the target tip, the comparison first starts one `git merge-base --is-ancestor` process.
An unknown target or an inconclusive ancestry check prevents the diff.
A second holder read reuses the same paths without another Git comparison.
Command startup can still save a replay checkpoint or the session index, as it can for `board`.

## What it is

`cargo-berth hook post-tool-use` runs after each completed foreground Bash call.
The hook normally runs drift.
It skips drift if it reuses a quiet answer for the same reader or cannot acquire a required ledger lock in time.
Reconciliation creates a missing worktree identity before drift observes the files.
`RepositorySnapshot::working_tree_status` keeps the status even if a parallel history read fails.

The Bash hook detects rewrites from the contents it already reads for the baseline.
The content comparison starts no Git process.
When the cheap comparison adds rewrites, drift reads and writes the fingerprint file one extra time.
This applies to first claims and to rewrites beside active claims.
Drift removes only those paths and keeps any mark for unchecked history.
Drift removes the paths before the second status read.
On an execution error, a refusal of scope acquisition or an incomplete file judgment, the hook tries to restore the prior Bash baseline.
This costs one read and one write of the baseline file under its lock. It also reads the `.git` metadata to find the repository. It starts no Git process and reads no working files.
The hook keeps the files from its last save until the check ends.
It restores only entries that still match that save. Later Edit marks take precedence over earlier marks.
A prior baseline can prove the write even without a drift fingerprint. The hook saves no quiet note for a pending retry.
If a parallel hook saves a quiet note before the restore, that note can delay the retry by up to 5 minutes.
If the process ends after it saves the baseline but before it claims the file, the baseline can hide the rewrite.
When another holder blocks a widening, drift permits scope acquisition but reports the collision.
The hook keeps the new baseline and reports the collision only once.
If the extra fingerprint write and the restore both fail, the old fingerprint can hide the rewrite.

The cheap comparison also finds a new write to a file that the old fingerprint still lists but the baseline does not.
This occurs after a failed check that saw the file clean. The hook handles this write as a rewrite, at the same cost.
A usual new file is already in the comparison, so it adds no status read and no fingerprint write.

The first call has no baseline.
A failure before the comparison keeps the old baseline, so the next complete check finds the write.
Without a prior baseline, the hook marks matching entries as `Unknown`. A full comparison can still claim free files.
If the lock, read or write fails during the restore, the hook removes the baseline without waiting.
If the restore fails, a full comparison can leave a rewrite in the fingerprint.
That fingerprint can hide the rewrite if the active claim ends before the next call.
Without a baseline, the hook cannot detect another write to a file that the fingerprint already lists.
That call saves a baseline. The next write with different contents triggers a claim if the file remains free.

When untracked paths and other changes coexist, drift reads the Git configuration to compare paths by the repository’s case policy.
Tracked changes and changes from phase commits take precedence over an untracked entry.
Before a first claim, the Bash hook compares two Git status results if the comparison leaves candidates.
Beside an active claim, a rewrite outside local reservations costs one extra Git status read per observation.
The usual call without such a rewrite needs no extra status read.
Both cheap and full comparisons check only these rewrites for restoration beside an active claim.
For each solely untracked path missing from the second result, it calls `symlink_metadata` to distinguish a vanished file from a clean file.
If any files became clean, the hook removes them from the fingerprint and updates the saved baseline once for those files.
It reads no other working files for this update.
During preparation, a post-write claim or widening calls `symlink_metadata` once per remaining free untracked candidate.
Under the lock, the ledger checks the journal and the session index first.
If both still agree, drift calls `symlink_metadata` once more per candidate until it finds a changed decision or finishes.
The metadata checks skip tracked files and start no Git process.
A changed decision causes another preparation. After eight failed attempts, the ledger runs the full preparation under the lock.
This preparation can run Git. Each request for more journal history repeats validation and the candidate reads.

When drift permits acquisition, the Bash hook removes vanished free paths and their marks from the saved baseline.
This includes an incursion that prevents fingerprint publication. The hook reads no working files again for this removal.
When direct drift publishes a fingerprint, it updates the paths in an existing baseline.
It keeps existing entries and Edit marks. It reads only new files. A cheap comparison can claim a file with unknown contents only if its entry in the fingerprint path lists changed.
A full comparison can also claim it.
If a baseline update fails, the caller discards the baseline without waiting for its lock.
A file that disappears after acquisition keeps its reservation until the usual rules remove it.

### Session selection and file ownership

`ledger::resolve_identity` checks the session index for a mapping when the caller supplies a session key.
Only an active session selection in another worktree can cause `drift_authorization` to read the index again.
It looks for exactly one active local claim by that key. Explicit selections bypass this step.

`check_bash_files` uses the dirty paths from drift and the reservations from this call’s reconciliation.
It returns an empty list if no dirty path overlaps foreign protection.
On overlap, `foreign_file_probe` checks each holder separately.
`CallerClaims::from_events` reads claim events from the same journal snapshot.
The list needs no session index, extra board read or journal replay.

### Git comparisons for the list

On a Bash read or a call without a reporting reservation, the hook compares only committed paths that overlap dirty files.
Uncommitted paths in the other worktree keep their protection without a merge.
For regular files, `dirty_file_remainders` compares object IDs and modes at both heads and their unique merge base.
Identical entries or an unchanged acting entry need no Git merge process.
If the acting commit contains the holder commit, the holder adds no work.
The holder also adds no work if its tree matches the merge base tree or the acting tree.
Otherwise, missing entries, different changes on both sides or uncertain history require the full comparison.
A directory rename can create a path that all three trees lack.
For a different target, only paths that remain after the acting HEAD comparison need a target comparison.

`LinearSearch::advance` (`git/read.rs`) follows the single parents of both commits.
The fast search stops when the lines meet, either line reaches a merge or a root, or a read fails.
If the lines meet, the search returns their common commit.
Otherwise, `SharedHistory` (`git/merge_base.rs`) reads the parent links of both commits and their ancestors.
`RepositorySnapshot` keeps these links for the call, so successful searches share one read of each commit.
If the history has no merge base or several merge bases, the comparison returns that result immediately.

A failed shared read adds no links and affects only that comparison.
If `SharedHistory` returns `UnreadableHistory`, the comparison releases the lock.
It resumes the fast search on the remaining line only if the first search stopped at a merge or a root.
It stops at a common commit, a merge, a root or a read error.
It returns the common commit if the lines meet. Otherwise, it keeps `UnreadableHistory`.
The full comparison can still use a saved merge.

`holders_with_merges_share_one_read_of_each_commit` counts the commits that `SharedHistory` reads.
The test excludes these reads.

- The fast search starts again for each holder. `a_merge_at_each_holder_stops_the_target_search` counts its reads when each holder starts at a merge.
- When `SharedHistory` finds no single base, `unmerged_branch_paths` checks ancestry before it reads saved merges.
  For N checkouts with the same common Git folder, object folder and target commit, the snapshot makes N local checks and one history walk.
  Shallow history, grafts, replacement objects or uncertain folder identities keep reads local.
  If the walk fails or needs Git, each checkout reads independently.
  The other checkouts first wait for the failed walk, so such a call can take the time of two walks.
  These checks start no Git process.
  Two measurements on natedev on December 31, 2026, release build, each with both programs in one run:
  With one linked checkout (6 groups of 5 calls, against `157296314`), a call takes 12.3 ms, before 12.0 ms, when the target is at rest. After the target moved, it takes 45.4 ms, before 45.8 ms: no clear difference.
  With 12 checkouts and a moved target (3 groups of 5 calls, against `aa4ee262a`), the median falls from 174 ms to 133 ms.

When drift has changes to classify, the list uses the containment of the complete files, not only of the dirty files.
Drift and this list compare only the holders whose protection touches a file of the comparison: a dirty file, a committed file of a reservation of this worktree, or a file that the last call changed (`ActingHeadContainment::observe_for_drift`).
A holder that is not compared keeps its complete protection. That protection touches none of these files, so it can add no alert and no refusal.
One answer improves: when Git cannot compare a holder that touches none of these files, the hook still gives `foreign_held_files`. Before, the failure made the list incomplete, and the hook left it out.
One record differs: `bind_widened_scopes` reads all scopes of the own reservation. A holder that is not compared can overlap a scope that the reservation already has, so the `widen` record can have `existing_answers_cover_every_overlap` where it had `no_conflict`. Only the added scopes decide a refusal, so no permission changes.
When a checkout has one such holder, all holders of that checkout are compared, because they share one extent.
Drift computes containment separately from the initial reservations.
Both checks share the Git cache in `RepositorySnapshot`.
A full comparison skips a merge for identical heads, a cached pair, a saved pair or a holder that the base already contains.
Otherwise, it starts `git merge-tree` or uses an existing merge process for that checkout.

### Files that leave a reservation

`UnchangedDriftFiles::find` in `drift/unchanged_files.rs` adds no Git call when no drift-added file lost its changes.
Drift checks that `HEAD` is on the branch of the claim.
It excludes files that an answer protects and checks the remaining files against the index.
If eligible files remain, drift requests one path log for them.
A file stays in the reservation if a commit changed it and a later commit restored it.
A file that a merge brought into the branch also stays.
If the phase start differs from the claim commit, drift requests a second log for any remaining candidates.
Each request starts `git log` only if drift has no usable saved reply.
`a_full_check_removes_every_restored_file_with_one_record_and_one_log` in `tests/drift.rs` counts the calls.

### Attribution of committed changes

Full drift reads the history of committed files with a foreign holder before it applies containment.
This includes the first full drift after a merge when the lane already contains the holder's work.
It also includes full drift in a target checkout that received files from a holder.
Reconciliation can first record a holder's work on a file that no holder protected at the first read.
This can start a history read during full drift after a commit.
It can also start one in the Bash hook when the fingerprint is absent, unreadable or marked for a history check.
For new holders alone, drift skips the attribution read when each phase is linear and starts at the local target without an upstream or cover.
With a usable phase start, drift reads the holder ranges and holder logs in parallel.
It requests one simplified log for files with known holders.
For new holders, it requests the full history to retain commits that a merge rejected.
Without a usable saved reply, Git runs `git log` or `git log --full-history` for the corresponding request.
Only a call with both kinds needs both logs.
They share the anchors, ranges, target membership, covers and holder chains.
If the log for new holders fails or times out, drift keeps their blockers and continues.
Known holders keep their stops, but one incident can hold evidence from both logs. A failure of the simplified log ends drift with an error.
For ordinary new holders, drift compares versions only for tips whose first-parent lines pass the commit check.
The tips share one history. A linear phase needs no merge base comparison.
The version comparison runs in process and starts no Git command.
Drift can use `git rev-list --parents` for ranges and `git rev-list` for commit origins.
It can also use `git rev-list --first-parent` for each holder's history.
Merge comparisons can use `git merge-tree` and `git diff-tree`.
The claim time check uses this history without another Git call.

Before full drift widens a reservation to a committed file, it checks if `HEAD` came by a fast-forward to the claim branch of a holder.
This check reads the reflog and the file of each claim branch in process.
It starts no Git process, except one `git rev-list --first-parent` for each interval that needs Git.

### Unit writes

A linear phase with no new integration history needs no unit log.
Other phases with no new integration history use the first-parent intervals from the HEAD graph.
Neither path reads another graph.

For other unit writes, drift reads one graph of HEAD, the integration tips and all readable starts.
It uses that graph for membership and for the log boundary.
The log excludes only history common to the first parent of HEAD and every readable start.
Integration tips affect membership only. A start beside HEAD can share a boundary with HEAD.
Drift keeps all requested paths and uses the original HEAD graph for merge attribution.
An unknown start stays unknown. It supplies no evidence of integration.
If the unit graph lacks a previously resolved start or integration tip, drift returns a missing object error.
The graph walk can still detect a damaged commit before the boundary.
A complete log can fail on a damaged older tree or invalid UTF-8 in an old file name or commit subject.
A limited log can skip these errors.

Drift reads the graph before it requests the log. A graph error stops selection.
The graph reader checks history settings on the repository it already has open.
`walk_parents` delegates to Git when parent links can differ, including for branch comparisons.
For a log boundary, Git supplies the graph with one `git rev-list` call.
This covers grafts, replacements and shallow history.
The gix reference iterator skips symbolic links under `refs/replace/`.
The reader can therefore miss a replacement that Git uses.
Git also supplies the graph when the reader must delegate, for example with `GIT_CONFIG_PARAMETERS` or SHA-256.
Drift uses the same parents for the boundary and the ranges.
Neither `diff.orderFile` nor an object directory override alone removes a boundary.
The holder and first-parent logs use the earlier HEAD graph.
The settings, grafts and refs must stay stable from the graph read through the log read.

The table counts calls to `read::open` and graph requests for one log, starting after the HEAD graph read.
It excludes other drift work. An open request can return `GitRequired` before gix opens a repository.

| Work | Opens at `9054910dd` | Opens now | Graph requests before and now |
| --- | ---: | ---: | ---: |
| Unit graph for membership and boundary | 1 | 1 | 1 |
| Reuse the HEAD graph for a holder or first-parent log | 0 | 0 | 0 |
| Check the boundary in `incursion_path_log` | 1 | 0 | 0 |
| Check for a saved reply | 1 | 1 | 0 |
| Check again before saving a successful slow reply with an initial cache key | 1 | 1 | 0 |

Add the applicable rows. A saved reply skips the last row and starts no log process.
A live query starts one `git log`. The time difference per call is not measured.

### Saved path logs

An open incursion still invalidates the drift fingerprint.
Each full drift comparison checks the incursion again.
The hook can still reuse a quiet answer for the same reader.
The rule that limits repeated notices for each reader stays the same.

`query_log` can reuse the output of `UnitWrites`, `HolderIncursions` and `ReservationRemoval`.
It checks the Git program and configuration before it reads a saved reply.
It also reads the index and the tree of `HEAD` to check for `.gitmodules`.
A copy in either place or in the working directory prevents reuse and publication.
A diff order file or a setting that berth cannot verify also prevents both operations.
Berth requires the exact section names `include` and `includeIf` for includes.
It accepts only `gitdir:`, `gitdir/i:` and `onbranch:` conditions.
In a linked worktree, either form of `gitdir` prevents reuse and publication.
Git checks the private directory of the worktree. gix checks the common directory.
In the main checkout, either form adds one input to the key for logs and merges.
This excludes answers that older versions could save from a linked worktree.
Other eligible configurations keep their saved merge keys.
Replacement refs, shallow history, grafts, object directory overrides and namespaces also prevent both operations.

Each named commit must still resolve.
When berth can prepare a saved reply, it resolves the target, each exclusion and both ends of a removal range.
It uses the full commit IDs to calculate the file name and to run Git.
The removal check supplies a branch name for the end of its range.
A changed commit ID or relevant Git setting selects the corresponding key.
Berth can reuse a valid reply for that key.
If the branch or a named commit fails to resolve, berth gives Git the original arguments and saves nothing.
Berth also skips the cache for multiple positive revisions, a two-dot range or an option with a separate value.
Git always gets the original argument order.
Berth sorts each group of consecutive exclusions only for the file name and the timing record.
The file name covers the format version, Git program, settings and each argument with its length.
This includes the full commit IDs, history mode and literal paths.
A missing older object cannot change the contents of a commit.

The history command writes to a pipe, starts no editor and prints no author.
For saved logs only, berth ignores these keys when gix takes them from the environment.

- `author.name`, `author.email`, `committer.name` and `committer.email`
- `gitoxide.commit.authorDate` and `gitoxide.commit.committerDate`
- `core.editor`, `gitoxide.editor`, `gitoxide.visual` and `gitoxide.term`

The same keys in a configuration file still count.
Berth keeps all other keys in their original order.
It omits a section if it removes all its keys.

Git can start a hook with `libexec/git-core/git` first in its search path.
For saved logs, berth uses the identity of `bin/git` from the same installation if both binaries match.
It compares the file sizes and modification times to the nanosecond.
Neither file can be a script.
These rules do not change saved merge names.

The common Git directory stores replies in `cargo-berth/history-logs/`.
Only a complete, successful log that takes at least 500 ms and returns at most 4 MiB qualifies.
Debug builds accept a shorter limit in `CARGO_BERTH_SLOW_LOG_MS`.
The settings must still match after Git finishes.
Each save replaces one file atomically.
Berth removes the oldest replies to keep at most 16 replies after each save.
Concurrent writers can briefly exceed this limit.
The next save removes any excess files.
Each save also attempts to remove temporary files named `<64 hex digits>.<uuid>.tmp` whose last modification was more than one hour ago.
A writer can still publish a younger file.
The first line holds only the SHA-256 digest of the reply.
Each read checks that digest against the remaining bytes.
A missing or damaged file sends the query to Git.
A saved reply starts no log process and adds no `git_logs` entry.

The slow call record omits each empty count field.
`log_lookups` counts all lookups by result.

- `Found` means berth used a saved reply.
- `Missing` means the file does not exist.
- `NotPossible` means berth could not select a file name.
- `FailedRead` means berth could not read the file or the reply was damaged or too large.

`log_saves` counts results only when Git takes at least the time limit.

- `Saved` means berth published the reply.
- `NotPossible` means Git failed, the reply was too large, the name was unavailable or the settings changed.
- `FailedSave` means berth could not create the directory, write the file or rename it.

Each entry in `git_logs` includes its `lookup` and `save` results.

### Saved merges

`git merge-tree` takes 0.8 to 2.7 s in a large repository. Its answer for two commits stays the same until a commit or a setting changes.
`SavedMerges` keeps successful merge results and history answers for orphans and saved work warnings in `merge-answers-v2.json` when the settings are certain.
For live holders, `RepositorySnapshot::unmerged_branch_paths` checks history first.
If the history read proves that the target contains the head, the check reads no merge settings and saves no entry.
A shallow repository can require Git even when the target contains the head.
`RepositorySnapshot::hand_merged_paths` also reads it. `drift` asks this for each merge commit that it judges, also in the call of the post-commit hook.
Even a clean two-parent merge at `HEAD` can start one `git merge-tree` comparison when the combined diff omits a queried file.
Write selection queries committed files of the phase. Incursion attribution queries committed files with a foreign holder.
A full drift run starts at most one `git diff-tree` to compare the merge with its second parent.
This check applies when the combined diff omits a possible manual change at `HEAD`.
Both checks share that result within the run.
Drift compares the merge, first parent and holder trees in process.
If the comparison with the second parent fails, drift reads the merge details in process.
Neither read starts a Git process.

Drift uses the observed graph for holder history and reads missing intervals in process.
If an interval needs Git, drift starts one `git rev-list --first-parent` for that interval.
If a claim branch needs Git, drift runs `git show-ref --exists` for that holder.
It also runs `git rev-parse` if the ref exists.
The reflog and earlier tips of a rewritten claim branch never start Git.

With no changed files, the `PostToolUse` hook asks the same question before it states a `session_worktree_mismatch` (`head_commit_record`).
The first check of a new clean merge waits for one `git merge-tree`, 0.8 to 2.7 s in a large repository and longer under load. Later calls and `drift` use the saved answer.
A merge that fails or ends at the Git limit of 30 s has no answer to save. `FailedMerges` (`git/failed_merge.rs`) keeps its commits for one hour in `merge-failures.json`, and in that time the hook states the mismatch without a new merge. Thus one slow merge costs one wait.
`drift` and the post-commit hook do not use this record. They ask Git each time. Without an answer, they count each listed file as a write. At `HEAD`, they also check omitted files against the second parent.
Without a merge commit to judge, this check starts one `git rev-list`, as before. With or without changed files, an unusual repository can also need a Git process for a reference or an object that berth cannot read in process.

With a changed file, the refused check now reads the configuration, the `HEAD` attachment, the integration references, their upstreams and the commit objects (List 6158).
It starts one `git rev-list`.
The check starts no merge comparison and saves no merge failure.
The warning reads the work name from the claim, so the name needs no additional read of the session index.

`the_hook_and_drift_share_the_merge_of_a_merge_commit` in `tests/hooks.rs` counts the merges.
The file has only the committed part. Each caller adds the changed files of the worktree after it, as before.

The key of an answer is `MergeComparison` (the two merged commits, in order, and the commit that the result is compared with) and `MergeSettings`, a digest of these inputs:

- the arguments of the merge call (`MergeTreeMessages::arguments`, which the call also uses) and `ANSWER_VERSION`, so a later version of cargo-berth that asks or reads differently does not use an old answer;
- the resolved path, size, inode and modification time of the Git program, in place of the Git version, because a version query starts a process;
- each configuration section except `branch`, `remote`, `gc` and `maintenance`, so an unknown setting also counts;
- the attribute files of the installation, the user, `info/attributes` and each folder of the index, and the index entries of `.gitattributes`.

A folder attribute file has its name relative to the checkout, so two checkouts with equal settings share an answer, also in one call.
Raise `ANSWER_VERSION` when cargo-berth can make other paths from the same merge output.
Each `SavedMerges` value reads the settings once for each of N checkouts that need them.
A command can create another `SavedMerges` value after an upstream update.

The merge has no merge base argument, so the key has none. The two commits decide the merge base.

Berth neither reuses nor saves a merge answer when any of these conditions applies.

- The repository needs Git for its reads (`read::open` gives `GitRequired`), has shallow history or uses grafts.
- An include section uses a spelling other than `include` or `includeIf`.
- An `includeIf` condition is missing or has a prefix other than `gitdir:`, `gitdir/i:` or `onbranch:`.
  Berth rejects `hasconfig:` because Git can read remote URLs from later files.
- A linked worktree has a `gitdir:` or `gitdir/i:` condition.
- The configuration specifies a merge driver, `core.attributesFile`, `attr.tree` or `merge.renormalize = true`.
  Renormalization starts filter programs.
- The environment sets `GIT_ATTR_SOURCE`, `GIT_ATTR_NOSYSTEM` or `GIT_GRAFT_FILE`.
- The index has a submodule or a sparse folder.
- The Git program is a script (`#!`) that can start any Git.
- The program is `/usr/bin/git` on macOS. It starts the Git of the selected developer tools.
- Berth cannot read an attribute file.

Before publication, berth discards new answers if the settings differ from the initial settings or the second read fails.

One input is not in the key: an untracked `.gitattributes` in a folder that the index does not have.
A search for it must read each folder of the worktree in each command, so this case stays a known limit.

A `git merge-tree --stdin` process reads its settings one time, when it starts.
All merges in a checkout come through `SavedMerges::paths`, so the settings of the key are read before the process starts.
If M checkouts add answers, `SavedMerges::drop` schedules M second reads, for N + M reads per value when all reads finish.
One checkout needs no worker. Up to eight workers take checkouts from one queue (`CONCURRENT_HOLDER_OBSERVATIONS`).
With two or more checkouts, the queue stays unread if no worker starts. A worker panic discards that worker’s results.
Only unchanged, certain settings permit a save.

The file stores each settings digest, path and ordered path list once.
Each list contains path numbers. Each answer contains a settings number, the comparison and a list number.
A command builds each list once and shares it across answers. It indexes answers by settings and comparison.
Only a request for paths copies the selected list.
An invalid number or an unreadable file gives no answers. The next successful save replaces the file.
Only when the new file is absent does a command read `merge-answers.json` for its initial answers.
The first save writes only the new file. Older programs continue to use the old file.
If the old file is nearly full and shares few paths, the first save can discard its oldest answers and cause repeated merges.
A failed merge saves nothing.
Each `SavedMerges` value writes the file at most once, when its observations end.
It reads the file again, adds its answers, writes a new file and renames it (`ledger::publication::publish_record`).
No writer waits for a lock or for a disk sync, and no reader sees a mixed file. A failed write has no effect on the check.
When two commands write at one moment, the answers of one of them can be absent. The next request to `SavedMerges::paths` for a missing answer repeats the merge.

The 1 MiB limit bounds the encoded bytes that each command reads.
The 4,096 answer limit leaves room for many worktree heads and bounds the number of answers that a command expands.
A writer moves the answers for each compared commit that it used to the end.
It keeps the newest answers first and counts each shared row once.
An answer that exceeds the byte limit alone removes no other answer.
A complete check uses the present target, so its answers stay longer than those for an old target.
`SessionStart` removes each file and each temporary file 24 hours after its last write.

Median times of 50 reads and 50 writes on natedev, release build, December 31, 2026. A read includes the index. A write includes the encoding.

| File | Answers | Read | Write |
| --- | --- | --- | --- |
| Old form, copy of the Hana file | 158 | 2.84 ms | 0.90 ms |
| New form, the same answers | 158 | 0.42 ms | 0.98 ms |
| New form, full file of 891 KB | 4,096 | 2.33 ms | 2.51 ms |

A command that saves answers reads the file a second time before it writes.

### Status of the other worktrees

A reconciliation reads the Git status of each holder worktree, because an uncommitted change protects its file.
A complete status decodes each tree of `HEAD`, reads the metadata of each tracked file and lists each folder.
A cheap comparison needs this status only for the files that it judges: its changed files, the dirty files of its own worktree and the files that active reservations hold.
The last group is necessary because the edit check permits a held file from the recorded protection and reads no status of another worktree.
The Bash call of a third worktree can be the only reconciliation before that check, so the group contains the reservations of all worktrees.
In each holder worktree, `holder_read_in_worktree` leaves out the files that only this holder reserves. It names a file one time, also when many reservations hold it.
A file of an outstanding reservation is not in the group, because the edit check of such a file reads the complete status.
`foreign_holder_read` in `drift/execution.rs` names the changed and dirty files one time in each call.
The files of the reservations come from the reservation set of the current preparation. Another process can add a claim during the call. The reconciliation then prepares again and judges the file of that claim.
`HolderMergeInputs::recorded_extent` in `reconcile.rs` uses the recorded merge extent of a holder again when all of these are true:

- each unreleased reservation of the holder records a `Protected` extent with the same key;
- the key names the current `HEAD`, the current target commit and the current reservation group;
- each reservation keeps its recorded share when the holder's surface is divided again under the current claims;
- no reservation of the holder is integrated;
- `RepositorySnapshot::file_status_at` gives each judged file its recorded state.

If the recorded state differs or the read of the selected files fails, the comparison reads the complete status.
The complete status can prove an overlap on this call. If that read also fails, reconciliation records the failed command.
A comparison also needs the complete status in these cases:

- an active reservation of a worktree other than the holder contains a folder;
- it starts at the phase start;
- the file system ignores letter case;
- the observation asks for released history. Drift then observes its files a second time, and that observation can find more files.

`status_for_files` in `git/read.rs` proves an unchanged file from its metadata, as Git does, and compares only the other files with their content and the ignore rules. If the read can need the content of a file that selects a filter driver, Git reads the status (`filter_drivers`, List 6409).
If a driver is configured and the attributes of a file are not readable, the file counts as a file with a filter driver. After such an error, each later file of the check counts as one too. An error of the status is not safe here: the holder then counts as not read, and an edit of a file that it did not reserve can pass with only an alert.
Before drift removes files from a reservation, `files_that_status_can_show` reads the metadata of each file that a status can show. It also reads the attribute files for each of them that exists, with or without a configured driver. This starts no Git process.
Metadata proves nothing for a file that changed in the second of the index file.

Known limits of the check for filter drivers:

- A file that selects a configured driver, or its attribute, can change after `filter_drivers` and before `gix` reads its status. `gix` can then start the driver, and that wait has no time limit.
- It is not proved that `gix` returns an error for a real attribute file without read permission. The tests give the decision a made error. If `gix` skips such a file without an error, `filter_drivers` sees no driver for the files below it, and `gix` can start the driver with no time limit. `files_that_status_can_show` then also sees no error, and drift can remove a changed file from a reservation.
- A file with a driver that was written in the same second as the index needs a read of its content in each status that selects it. Berth does not update the index. Thus each such status starts Git, and Git starts the driver, until another Git command updates the index.

### The second read of a holder

A full pass can have no answer about a holder: the read of its worktree failed, or its `HEAD` moved during the pass. The last extent of the holder then stays, but it does not have the new work.
`check`, `claim` and the edit hook use `unread_holder::judge`.
`drift` and the Bash hook use `unread_holder::judge_writes` when the holder read fails.
Both functions run after reconciliation without a lock.
If Git cannot read the target, the holder's declaration determines the answer without a second read.
Drift checks files that it can add to a reservation. A changed file that both units hold gives only a notice.
That notice requires no second read and does not prevent drift from adding other files.
The second read covers files that the caller does not hold and the overlap rule does not protect.
These include earlier changes that the caller's `HEAD` already contains (`ReservationFacts::scopes_protected_from`).
It reads `HEAD`, the status of these files and the files in the `HEAD` commit. If the holder reserved one of the files, it also reads them in the claim branch. Then it reads `HEAD` again (`RepositorySnapshot::holder_files`).

| Result | Answer |
| --- | --- |
| None of the files has work in the holder | The change passes |
| The folder of the holder is absent | The change passes |
| One of the files has work in the holder | `holder_unread`, exit code 6 |
| `HEAD` moved again | `holder_unread`, exit code 6 |
| Not readable, and the holder reserved one of the files | `holder_unread`, exit code 6 |
| Not readable, and the holder reserved none of the files | The change passes with the alert `holder_unread` |

The second read is in process. It starts no Git process and waits for none. Where a read needs Git, for example for submodules, a filter driver or more than one merge base, the holder counts as not readable. A file that only the target has also counts as not readable, because a rename in the target can move work of the holder to it.
The table gives the answers for `check` and `claim`. The edit hook refuses the same changes.
For files that drift can reserve, a refusal prevents acquisition for the call.
After a failed holder read, drift checks committed files outside widening separately in process.
It uses the prepared history and starts no Git process. An unresolved check requires another full comparison.
See [worktree-coordination.md](worktree-coordination.md) for the conditions and limits.

A pass that read each holder makes no second read, so the usual check has no added cost. The cost of one second read is counted from the code, not measured. For each group of 75 requested files, it decodes the index of the holder and reads one status. For `HEAD`, and for each claim branch with a different commit, it finds the merge base and compares two pairs of complete trees. A `HEAD` that is the target commit needs no comparison. One second read opens the repository three times, or four times when `HEAD` is not the target commit. Each claim branch adds one open. If its commit is not `HEAD` and not the target commit, it adds one more. Each further group of 75 files adds one. Holders are read one after the other. All visible caller alerts share one read and at most one write of the repository record.

A commit of a holder does not refuse each edit. It refuses an edit when the holder has work in a requested file, when it moves `HEAD` one more time during the second read, or when it is not readable and reserved the file. In the second case the next try passes, if the holder has no work in the file and does not commit again at that moment.

`hook/told_record.rs` keeps one record for the repository.
A successful check or claim can record the alert once per folder and error in 24 hours.
Two simultaneous checks can both give the alert.
Plain text from `drift` shows the alert whenever a call produces it. Drift applies no 24-hour limit to this alert.
The Bash hook omits this alert.
The repository record has no entry count or size limit. Each entry expires after 24 hours.
Parallel writes can lose entries, so a later check can repeat a warning.
The edit hook sends the complete notice in `additionalContext` without a permission decision.
The key is the complete text of the alert. An error text that names a different file or object gives a new alert. If the record is not writable, each permitted change shows the alert. If the clock goes back, the alert stays silent until 24 hours after the recorded time.

Known limits of the second read:

- The identity of the holder worktree is not readable. The change passes, because it is not proved that the folder is the holder.
- The holder is locked, and its registration gives no `HEAD` value. The change passes, because the folder can be absent.
- The target or the trunk has no readable commit. The change passes.
- The folder of the holder is absent, and its last commit came after the last complete read. The change passes.
- The holder changes a file after the second read and before the ledger records the claim of the caller. The change passes.
- A Bash command changed a file while the holder was not readable. Drift then reserves the file for the caller without a statement, and later edits of this file pass.
- The ledger was full, and the maintenance of the claim read the holders a second time. This claim does not judge a holder that only this second pass could not read.
- The holder commits and resets to the same commit during one check. The comparison of `HEAD` finds no move. The short answer of the edit hook has the same limit.
- The holder is not readable, and it changed a file that it did not reserve. The change of this file passes with the alert.
- The target renamed a folder, and the holder added a file to the old folder. Git can move that file to a requested file, and the comparison of the requested file does not see it. The same is true for a requested folder that has a file which the target renamed and the holder changed under its old name. The next complete read of the holder finds it.
- While a holder is not readable, some answers are more strict than usual. An overlap answer does not permit a file that the holder reserved and that its last extent does not protect. An outstanding reservation with an empty extent also refuses the files that it declared. The read compares the holder with the target, so a caller that contains the work of the holder can also get a refusal.

Git reports a changed file as unchanged while its index entry has the `skip-worktree` or the `assume-unchanged` flag. The complete status and this read give the same answer, so Berth does not see such a change.
The index names the tree that it holds until a change is staged. If this is the tree of `HEAD`, no file needs a lookup in `HEAD`.
The number of judged files has no limit, but the read uses the complete status when that is cheaper:

- the holder has a staged change, and the comparison judges more than 500 files (`MAXIMUM_HEAD_LOOKUPS`);
- more than 75 judged files have no proof from metadata (`MAXIMUM_STATUS_PATHSPECS`).

A changed file of another worktree that the comparison does not judge is not recorded by this call.
The next board, claim, release, gate, full drift or drift after a commit of the holder records it.
Such a call adds no journal record. The quiet note of a Bash hook depends on the journal length (`StateHasher::journal` in `hook/state_digest.rs`), so the note then stays valid longer.
Each digest reads the drift fingerprint once to distinguish an absent file, an unmarked file and a file with unchecked history.
This read starts no Git process.
The reconciliation holds the mutation lock while it waits for the judged files. The observation must not take that lock.

Time of one read in a checkout of 4,000 files in 200 folders (test build, natedev, best of five reads). The complete status needs 26 ms. This measurement is older than the check for filter drivers (List 6409). With a configured driver, that check looks up the `filter` attribute of each tracked file that the status selects. It reads the metadata only of a file that uses the driver or whose attributes are not readable.

| Judged files | Unchanged | Unchanged, beside a staged change | Untracked |
| --- | --- | --- | --- |
| 1 | 16 ms | 16 ms | 19 ms |
| 50 | 17 ms | 18 ms | 23 ms |
| 100 | 17 ms | 20 ms | 31 ms |
| 500 | 18 ms | 26 ms | — |
| 2,000 | 21 ms | 40 ms | — |
| 4,000 | 25 ms | 57 ms | — |

The first 16 ms open the repository and decode the index.

Added time of the check for filter drivers (List 6409): one `cargo-berth drift --full --json` command in a checkout of 10,000 tracked files in 500 folders.

| Filter driver | Median | Added time |
| --- | --- | --- |
| No driver is configured | 68.8 ms | — |
| A driver is configured, and no file uses it | 78.3 ms | 9.5 ms |
| A driver is configured, and each file uses it | 115.5 ms | 46.7 ms |

This is a test build on natedev, with 15 rounds and a load average of about 42. The lowest times give 8.9 ms and 41.3 ms of added time. The driver did not start in this test, so its own time is not in these numbers. The test did not measure a release build. One traced command for each case started one Git process.

## Check under load

The pre-edit `cargo-berth check` is described in [check-under-load.md](check-under-load.md).

## The short answer of the edit hook

In a worktree with no live reservation, `observe_edit_path` in `reconcile.rs` can prove that no other holder has the edited path. The hook then makes no complete pass.

- For each holder, it compares the commit of the holder with the target.
- If the holder is not on the claim branch, and the reservation contains the edited path, it also reads the tip of the claim branch. If that tip is not the commit of the holder, it compares the tip with the target. This adds one reference read and at most one comparison for each such reservation.
- The worktree registry read already names the branch of each worktree. A holder on its claim branch thus adds no read.
- While a holder is away from its claim branch and has work there that the target does not have, the recorded key has `left_branch`. A pass then does not use the recorded extent of that holder again. Each pass reads its changed files and compares both branches. `has_left_work` in `observe_merge_extent` makes this decision.
- The last step reads the `HEAD` of each holder worktree again (`DisjointEditObservation::prove`). A different commit, a different branch or a failed read gives no proof, and the hook then makes the complete pass. Thus the step finds a commit that a holder makes before this read.
- This step starts no Git process. Its cost is counted from the code, not measured: one open of the repository (8 to 13 files) for the complete step, and two files for each holder worktree, which are its `HEAD` and its branch. A detached `HEAD` needs one file. A branch that is only in `packed-refs` costs eight open calls for each holder, and six of them find no file. The step opens `packed-refs` one time, after it read the branch files of all holders. With 200 worktrees, the short check opens at least 3,394 files before this step. When each branch has its own file, the step adds about 30 files for 10 holder worktrees, and about 410 for 199.
- In a repository that needs a Git process for this read, the hook always makes the complete pass while a holder exists. Examples are replacement references, `reftable`, SHA-256 objects, a changed Git configuration environment, and a branch that is a symbolic reference.
- One live reservation with a `not_derived` or `unavailable` extent stops the short answer. Each first edit hook of a worktree with no live reservation then pays a complete pass, until a pass records an extent.

## The cost of checking shared history

The position check reads merge parents when at least two target commits changed affected files and one was a merge.
This adds one `git rev-list --parents` per such comparison, even without a copy.

Coverage runs when the first position check would ignore shared target commits or exclude holder merges from unmatched work.
That check skips coverage if no scoped target commit would remain or no protected patch needs a separate copy.
If the copies remain separate, a second position check can exclude omitted merges.
It needs a known copy and the coverage result.
An omitted merge is a merge that Git leaves out of its list, because its files are equal to those of one parent.
An initial or new `Unproven` can also require coverage before the check counts unmatched phase merges.
The checks skip coverage replays for a rename within the reservation.
Coverage can run even when the replay from the phase start already reports missing work.

1. A replay from the real merge base starts up to two processes, `git merge-tree` and `git diff`.
2. If replay finds no change or conflict, one `git rev-list --full-history` lists commits that changed a reserved file.
   The protected tip reaches each commit, and the phase start does not.
   The check excludes commits on the target's first-parent line.
   If the holder merged main, N includes qualifying commits from side branches that main merged earlier.
3. Each of the N remaining commits costs up to two replay processes.
   The check stops at the first replay that does not confirm the work.

Coverage adds up to `2 + 1 + 2N` Git processes per comparison.
N has no limit.
One evaluation can compare a historical candidate and then the current target.
If both lists have N commits, coverage adds up to `2 × (2 + 1 + 2N)` processes.
The parent reads cost up to two more processes in that evaluation.

### The cost of finding phase merges

The check can run `git rev-list <protected_tip> ^<phase_start>` once per whole phase comparison.
The initial position must be `Separated` or `Unproven`.
All these conditions apply.

- The protected work has no unmatched commit or protected rename.
- No remaining scoped target commit is a patch copy or brought one.
- The phase start or the protected tip reaches a parent after the first of a remaining scoped merge.
- After `Separated`, a different remaining merge must be an omitted merge without a patch copy.
  An initial `Unproven` needs no omitted merge.

The command lists commits that the protected tip reaches and the phase start does not.
A scoped merge with one of these commits as a later parent then counts as a known copy.
One evaluation starts at most two such processes, one for a historical candidate and one for the current target.
Each nonempty phase part adds a comparison but starts no such process.
The target reaches every parent of its merges and no commit in a part.
After `Separated`, the check first excludes omitted merges without copies.
Only an initial or new `Unproven` can then require removal of phase merges from the unmatched set.
Both steps use the same list.
An initial `Unproven` can start the lookup and the coverage processes above.
In this case, the lookup and coverage run before the check of separate files.
If a Git process fails in either one, the comparison gives no verdict.
If the position check proves the work directly, the comparison starts no more processes.
Some phases get their proof from their parts, or from a later comparison with the current target.
Such a phase can start coverage checks before it gets that proof.
All position checks in one comparison share one coverage result.

### The cost of checking restored files

This check runs only when counting phase merges would prove the position.
It reuses the phase commit list and the paths from the first-parent log of main.
If no shared main commit changed a reserved file without a net change, the check starts no process.
Otherwise, one `git log --no-walk` reads the paths of all phase commits outside that line, if any.
For a phase merge, Git compares the result with each parent in that process.
A difference from any parent counts as a change.
The target log compares each main merge with its first parent.
The check adds no replay unless both logs list the same reserved file without a net phase change.
Main alone can change a file and undo the change.
If the holder merges main after each edit, both merges can list the file and trigger replays.

Each shared first-parent commit that changed a restored file adds one replay.
Each replay starts `git merge-tree` and at most one `git diff`.
If replay from an older commit changes the target, a second replay can check the latest shared main commit from the same base.
Equal results mean that main alone accounts for the change.
The check starts at each phase commit outside the first-parent line of main that changed a restored file.
It follows first parents in the path log, including commits that changed only other files.
The second replay does not run if any chain fails to reach the first-parent line of main at the latest shared commit.
R counts shared main commits that changed a qualifying file. R has no limit.
C counts second replays and cannot exceed R.
The check adds at most `1 + 2R + 2C` Git processes per comparison.
One evaluation can compare a historical candidate and the current target.
For equal counts, the two comparisons can cost up to `2 × (1 + 2R + 2C)` extra processes.
A failed read or replay gives `Unavailable`.

### Commands and hooks that can check shared history

The following commands and hooks can reach the shared history check.

- A complete pass can reach it. The commands `board`, `check`, `drift`, `claim`, `sequence`, `retarget`, `renew`, `release`, `resolve` and `integrate` can make a complete pass. The edit hook, the shell hook, the session start hook, the post-commit hook, the prepared gate and the committed gate can also make one.
- An explicit `release` compares the work of its reservation itself. It does not use the recorded answer, unless an earlier proof is still in the history of the target. It can also compare the work with the repository trunk and with local branches. It can compare later commits. It can repeat the parts to name the part without proof.
- `resolve --integrated-as` compares the work with the commit that the command names.
- A `board` or `release` that is not a hook call examines kept commits. It proves at most 8 commits, with at most two comparisons for each commit. Kept commits have their own record.
- The end of a removed holder, and a checkpoint that ends earlier work, can compare saved work with the target.
- The check of an ordering edge can compare the earlier work with the `HEAD` of the waiting worktree. One preparation admits one such comparison and records its answer for that `HEAD`.

A complete pass records each finished answer for the protected work and the target commit.
It also records the answer that the work is not proved.
The next pass uses that answer until the target moves or the protected work changes.
A reservation keeps the answers for its last two targets.
Without preparation retries, complete passes evaluate one reservation once per target commit, with these exceptions:

- A comparison that Git could not finish records no answer, and a later pass makes it again.
- A pass that stops before it writes its records loses the answer.
- A plan hold with committed work and no unmerged file is compared in each pass until it ends. The gate, `drift` and the capacity pass of `claim` do not do this.
- A stale reservation with unchanged files and a live holder is compared again until it ends. Each direct `board`, each screen refresh of `board` and each capacity pass of `claim` makes this comparison.

The plan hold and the stale reservation stay open without a proof, or while the remote must still confirm the merge.

Each direct `board` call and each screen refresh repeats the scope checks for a stale reservation that still protects committed work. Hook calls skip this scan.
The program needs exactly one merge base to compare committed files without Git.
It compares the tree of that base with the holder's HEAD tree in the process.
A squash can give both tips the same tree while the holder still has changes since the base.

1. The scan compares the target with HEAD once per checkout, target commit and holder commit.
2. It compares the phase start with HEAD for each reservation that reaches the phase check, unless the phase start equals HEAD.
3. It runs `git merge-base --is-ancestor` if the reserved paths have no commit and the phase start differs from the target commit of the claim.

The scan uses `git diff --no-ext-diff --name-only --no-renames -z A...HEAD --` when it finds no merge base or several bases.
Git handles shallow history, grafts, replacement objects, an active namespace and a custom shallow file.
Git also handles environment variables that select the object store, replacement refs, grafts, shallow file or namespace.
Git also handles unsupported repository formats, changed gitlinks, `diff.orderFile` and failures to read objects or validate paths.
The scan reads both tips and the merge base again. It can reuse parent links if an intermediate commit disappears during the call.
The comparison assumes valid commit records.
A failed target comparison keeps the reservation open. A failed phase comparison requires merge confirmation.

The scan checks the cover before the phase check.
A commit in the reserved paths or work from before the claim can require remote confirmation.
A direct `board` call reads each awaited remote branch once. A screen refresh reads no remote branch. A successful read starts another pass, which can repeat both comparisons.

The scan then checks whether the reservation alone protects committed work.
One other open ordinary reservation for the checkout and target ends this check for all files.
A plan hold protects only its plan files. The scan ignores reservations that this pass will end.
The check stops at the first file that only this reservation protects and that has no local edits.
If only dirty files remain and the commits differ, `read::dirty_file_changes` compares committed entries in the process.
This check uses no saved merge answer. A failed read or a need for Git keeps the reservation open.
Shallow repositories and replaced commits can require Git for history reads.
When history reads need Git, a checkpoint with uncommitted work and a live ordering successor can add one `git rev-list` call.

The orphan scan and the stale scan compare each uncovered target tip with the trunk once per pass.
They never use a stored failure. The saved work warning uses their result when available.
The warning skips each file that the record names for this worktree, reservation and target in the last 24 hours.
Only the first three names in the notice enter the record. The JSON list can contain more files.
Without an eligible overlap, it starts no Git process.

The warning reads the repository record for previous notices when it finds an eligible file.
It reads the record again before it records visible alerts. It writes all new entries together.
For active holders, the warning checks the phase start before HEAD.
All holders share one repository reader for these tree and history checks.
Each holder with matching files needs its phase start tree and the target tree.
Equal tips need only one tree. An empty list needs no tree.

The table counts warning merges per target when only the acting HEAD changes.
It assumes that the trunk comparison has a saved answer unless the settings prevent reuse.

| State | Trunk merges | HEAD merges per new commit |
| --- | ---: | ---: |
| A. HEAD contains the target tip and the settings permit reuse | 0 | 0 |
| B. The phase start check removes all files | 0 | 0 |
| Files remain and history cannot prove that HEAD contains the target tip | 0 | 1 |
| C. Uncertain settings and a matching file after the phase start check | 1 | 1 |
| C. Uncertain settings and no matching file after the phase start check | 1 | 0 |

Equal tips need no merge. If HEAD equals the trunk tip, the trunk answer suffices.
When the trunk or target moves, a new trunk comparison can cost one merge.
A failed trunk comparison ends the check for that target.
With uncertain settings, the same costs apply on each complete check, even without a new commit.
The warning skips the history walk in that case because it cannot save the result.

For different tips, the warning checks `merge-answers-v2.json` before it walks the history of HEAD.
Only the warning can reuse a comparison error for the same tips and settings for one hour.
A saved success takes priority. A saved answer avoids both the walk and the merge.
One walk serves all holders of the same target tip.
It stops at the target and skips commits with a lower known generation.
Without generation data, a missing target can cost a full walk of all reachable commits.
A failed read or a read that needs Git leaves the decision to the merge.
The warning saves a successful answer, including an empty result from history, when the settings permit reuse.

Both comparisons share one merge batch. The stale scan uses its own batch.
A fatal error can start a new batch. Each pair can need one `git diff` if the internal read fails.

A pass prepares its answer outside the ledger lock.
If another process changes the journal before the pass acquires the lock, the pass prepares again.
After eight failed attempts outside the lock, the pass holds the lock for the ninth preparation.
Each preparation has a new evaluation budget and a new cache.
Thus one pass can cost up to nine times the process counts for one preparation.

One preparation admits one new evaluation for each target commit.
A gate pass can evaluate two target commits, the current tip and the proposed commit.
One evaluation starts at most `2 × S` coverage processes.
S is the sum of `2 + 1 + 2N` for the whole phase and for each nonempty part, each with its own N.
For a phase without parts, one evaluation starts at most `2 × (2 + 1 + 2N)` coverage processes.

Without retries or the exceptions above, a new target commit costs at most R evaluations for R reservations without proof.
R includes a released reservation that lost its proof.
These evaluations need at least R passes, if no two reservations have the same comparison.
All of them together start at most the sum of `2 × S` over the R reservations.
For example, take 20 reservations without parts, with 10 commits each.
For one target commit, the following coverage limits apply if none of the exceptions occur.

- Without retries, coverage starts at most 46 processes in one pass and 920 in all 20 passes.
- With nine preparations per pass, coverage starts at most 414 processes in one pass and 8,280 in all 20 passes.

If the target moves before these passes are complete, some reservations get no evaluation for the earlier commit. The count starts again for the new commit.
A reservation with a proof starts no coverage process while the commit of that proof stays in the history of the target.

These limits count only the coverage checks, and they come from the code, not from a measurement.

After a refusal, one `git rev-list --parents` lists the phase commits that the target lacks.
This step skips mapped rewrites and phases with no change to reserved files.
The check ends after the parent list if the walk finds no merge.
It also ends there if a merge has more than two parents or both parents appear on the list.
The same applies if one parent is on the list and the other is the phase start.
Otherwise, each merge on the walk separates parts.
Each separating merge costs up to two processes, `git merge-tree` and `git diff`.
Each nonempty part costs one comparison, including any coverage checks.
The check starts at the tip and stops at the first part without proof.
An explicit `release` repeats the check to name that part only when the committed work lacks proof.
If the walk finds parts, one extra `git diff` lists the reserved files that the phase changed.

## The cost of a stopped rewrite

A rewrite is stopped while `rewritten_checkpoint` refuses its new commits, for example because a file name is not valid. The edit hook then makes a complete pass, and that pass has more Git work until a person corrects the cause.

| Work in one pass | Before List 6407 | Now |
| --- | --- | --- |
| Evaluation slots for each target commit | 1 | 2, one from `budget` and one from `stopped_budget` only for stopped rewrites |
| Checkpoint reads (`rewritten_checkpoint`) | at most 1 for each target commit | at most 1 for each stopped reservation |

- One comparison of a stopped rewrite starts at most 4 Git processes: one `merge-base`, one `diff --name-status`, one `merge-tree` and one `diff --name-only`.
- If this comparison gives `Equivalent` and the checkpoint has accepted files, `rewritten_accepted_files` starts 2 more `diff` processes. Each accepted file that differs adds at most 4.
- A checkpoint read reads the files of the new commits, and starts one `rev-list` for each sibling that holds such a file.
- A pass without a stopped rewrite uses only the ordinary evaluation slot.
- The old limit is not possible with the current results. With one comparison for each target, a stopped rewrite uses the comparison that ends another reservation.
- Before List 6407, a pass stopped early if each marker was from a worktree with a rebase in progress. Now it also reads the reservations. This starts no Git process.
- For ready markers, the pass reads each candidate phase in the process. It follows the tips to commits that the start reaches, even after a merge of target work.
- During judgment, `PendingRewrite::candidate` in `reconcile.rs` calls `protected_phase_commits` for a possible match or an unavailable range. This starts an ordered Git `rev-list` for that phase and marker.
- While a marker is pending, the pass reads the reservation refs once. `RewritePhase::read_all` reuses the commits from judgments and walks the remaining tips once per phase. If the read in the process fails, the range is `Unavailable`. This step does not start Git after that failure. The phase keeps only its recorded tips, held commits and commits from earlier judgments.
- If the repository requires Git, each batch uses one `rev-list` for all phases. Examples include shallow repositories and repositories with grafts or replacement refs. Only a failed shared Git read causes separate retries for each phase.
- The ref of a new commit needs no checkpoint read and no comparison. A rewrite that waits for the comparison of its target also gets its ref in that pass.

Measured for List 6407 and List 6510: a debug build on natedev, one `board` command in a test repository with 7000 commits, 100 outstanding reservations and 10 worktrees. Each cell has the Git processes of one counted pass and the median time of the 9 passes after it. The second pass has no time of its own. Each column is one run. The load of the machine can change a time by much more than 10 %, so the number of processes is the reliable value.

| Case | main (20eacc8b5) | 5eaa4cff3 | bf344c9d4 | List 6407 now |
| --- | --- | --- | --- | --- |
| No marker | 2, 292 ms | 2, 300 ms | 2, 286 ms | 2, 303 ms |
| Stopped rebase, second pass | 17 | 23 | 153 | 53 |
| Stopped rebase, later passes | 4, 636 ms | 4, 618 ms | 104, 680 ms | 4, 657 ms |
| Refused ref, later passes | 9, 315 ms | 100, 528 ms | 181, 578 ms | 10, 508 ms |

- Refused ref: on main, the first pass deletes the marker, and the record of the new commit is lost. Now the marker stays, so each later pass judges it again. The programs in turn in one repository gave 336 ms for main and 531 ms now. Without the marker, both programs need the same time. The kept marker thus costs about 200 ms in each pass, until a person removes the lock of the ref.
- On the second pass of the stopped rebase, the amended commit gets a ref for 8 more reservations in its worktree. `kept_work` compares at most 8 refs per pass. Each comparison starts about 6 Git processes. `KeptCommit::is_due` reuses an `Unproved` result only while the target commit and holder tip stay the same. Each move of either tip makes the comparison due again. A moving target can therefore cause the higher process count to return. In this measurement, the second and third passes used more processes than main. From the fourth pass, the counts matched main.

### The object cache of the rewrite read

`rewrite_ranges` in `git/history.rs` walks the range of each phase separately. After a merge of the target, many ranges have the same commits. Without a cache, the walk decodes each shared commit again for each range, if no commit-graph file has it. The read therefore uses an object cache of 8 MiB (`REWRITE_OBJECT_CACHE_BYTES`), which holds about 10,000 commits. Only this read has the cache, and it ends with the read.

Measured for List 6407 and List 6510: a release build on natedev, one `board` command in a test repository with about 7,000 commits and 100 outstanding reservations. Each cell has the median time of 9 passes and the most memory. Each program ran its 9 passes together, so a change of the machine load can change one program only. In the merged layout, each range has about 350 commits of the target. In the plain layout, each range has only its own commits. "Git only" is the time of the program with the cache when the repository needs Git for its reads.

| Case | Without the cache | With the cache | Git only | Git processes: in process, Git only |
| --- | --- | --- | --- | --- |
| Merged, stopped rebase | 636 ms, 38 MiB | 240 ms, 39 MiB | 142 ms | 3, 229 |
| Merged, refused ref | 756 ms, 36 MiB | 401 ms, 38 MiB | 270 ms | 11, 218 |
| Plain, stopped rebase | 91 ms, 22 MiB | 88 ms, 22 MiB | 225 ms | 4, 231 |
| Plain, refused ref | 218 ms, 20 MiB | 225 ms, 21 MiB | 189 ms | 11, 218 |

- The cache helps only when the ranges share commits. The plain layout has no gain.
- Without a marker, the pass does not call this read. The cache has no effect there.
- With many merged commits, the route with only Git is still faster, but it starts more than 200 processes. The test repository is a hard case. No real repository was measured.

## How it works

### Keyed scope reduction

`crates/cargo-berth/src/scope/antichain.rs`:

- `pub(super) fn reduce(scopes: ReservationScopeSet, path_case: PathCase) -> ReservationScopeSet` keys each scope once by its path components. It collects every `Tree` key in a `HashSet`. Then it decides each scope in input order by hash lookups:
  - it is dropped when a tree sits on a strict-ancestor prefix of its key;
  - a `File` is dropped when a tree has the same key;
  - it is dropped when an earlier scope has the same key and kind (`seen_files` / `seen_trees`).
  - No pair of scopes is compared. The empty-result fallback `ReservationScopeSet::try_from(reduced).unwrap_or(scopes)` stays.
- `pub(super) fn component_keys(scope, path_case) -> Vec<String>` splits the path on `/` and maps each component through `PathCase::component_key`.
- `overlaps` and `contains` stay pairwise. They answer one pair, and other callers use them.

`crates/cargo-berth/src/scope/mod.rs`:

- `PathCase::component_key(self, &str) -> String` (`pub(super)`) returns the component unchanged under `Sensitive` and `to_lowercase` under `Insensitive`. Two components are `component_eq` exactly when their keys are equal.
- `ReservationScope::component_keys(&self, path_case: PathCase) -> Vec<String>` (`pub(crate)`) is the one way to key a scope outside the module. The reduction and the drift probe both use it.
- `DeclaredReservationScopeSet::into_minimal_antichain`, `into_exact_file_antichain` and `ReservationScopeSet::minimal_antichain` all call `antichain::reduce`.

### Drift coverage probe

`crates/cargo-berth/src/reservation/retention.rs`:

- `struct ProtectedConflictHolder<'r> { representative: &'r Reservation, scopes: ReservationScopeSet }` is one selected holder with its complete protection.
- `fn protected_conflict_holders(&self, path_case, acting_worktree, holder_is_foreign) -> Vec<ProtectedConflictHolder<'_>>` is the selection step:
  - It keeps holders whose `edit_blocking_status()` is `Blocking` and that pass the foreignness filter.
  - It keeps one holder per foreign worktree, because the merge union covers the whole checkout. Same-worktree race holders stay separate.
  - It calls `protection_for_conflict` and keeps only `ConflictProtection::Protected`. Each holder's union is reduced once there.
- `fn conflicts_overlapping_holders(holders, candidate, path_case, observed_at)` is the overlap step. It is a free function. It keys the candidate once, indexes each holder in a `KeyedConflictProtection` and asks `overlapping_scopes`. It compares no pair of scopes.
- `fn conflicts_with_holders(...)` is selection followed by overlap. `conflicts`, `bind_widened_scopes` and `conflicts_for_authorized_edit` call it. They index the holders on each call.
- `OverlapAnswers` in `reservation/overlap_answers.rs` finds the answered scopes of one overlap for `bind_widened_scopes`, `conflicts_for_authorized_edit` and a claim without an answer. It computes the protection of the holder one time. It computes one protection for all requesters against a holder of another worktree, and one for each requester against a holder of the same worktree. The number of scopes does not change this. It compares the declared scopes of a requester only with a scope that the side of the holder answered. `a_widening_computes_protections_for_each_holder_not_each_scope` counts the computations and the comparisons with 364 older overlap paths and a sibling reservation.
- `#[cfg(test)] fn conflicts_overlapping_holders_by_scan` compares every held scope with every candidate scope. It is the reference for the equivalence tests.
- `struct KeyedConflictProtection<'r>` wraps one `ProtectedConflictHolder`. Its indexes are built once:
  - `file_keys` and `tree_keys` (`HashMap<Vec<String>, Vec<usize>>`) hold exact keys of held files and trees.
  - `descendant_keys` (`BTreeMap<Vec<String>, Vec<usize>>`) holds every held key, for range lookup under a candidate tree.
  - It also caches the holder's `OverlapScopeRevision`.
- `KeyedConflictProtection::overlapping_scopes(candidate, candidate_keys)` finds overlaps three ways:
  - a held tree on the candidate key or on an ancestor prefix;
  - a held file on the exact key, for a candidate file;
  - every held key under the candidate key, for a candidate tree, through `descendant_keys.range(key..)` while `starts_with(key)` holds.
  - Matches are sorted by (held index, candidate index), which is the scan's loop order. Each match reports the candidate scope when the held scope contains it, and the held scope otherwise.
- `pub(crate) struct DriftCoverageProbe<'r> { standing_holders, foreign_holders: Vec<KeyedConflictProtection<'r>>, path_case, observed_at: RecordedAt }`.
- `RetainedReservationSet::drift_coverage_probe(&self, subject_worktree_id: WorktreeId, subject_coordination_run_id: CoordinationRunId, path_case: PathCase) -> DriftCoverageProbe<'_>` builds the probe:
  - It reads `RecordedAt::now()` once.
  - It selects standing holders, which are not foreign to the subject under `is_foreign_to_coordination_run_in_worktree`, and foreign holders, which are.
  - It indexes each holder.
- `DriftCoverageProbe::coverage(&self, candidate: &ReservationScopeSet) -> DriftBlockingCoverage` keys the candidate once. It returns `NoForeignStanding` if any standing holder overlaps. Otherwise it builds one `ReservationConflict` per overlapping foreign holder and returns `Foreign(conflicts)`, or `Unclaimed` when there are none.
- `ReservationConflict::for_overlap(holder, overlap_scope_revision, overlapping_scopes, observed_at)` in `reservation/conflict.rs` (`pub(super)`) is the one constructor. `conflicts_overlapping_holders` and `coverage` both use it, and both pass `overlapping_scopes.minimal_antichain(path_case)`.
- `blocking_coverage_for_drift` is `#[cfg(test)]` only. It builds a probe and asks it once.

`crates/cargo-berth/src/drift/classification.rs`:

- `subject_coverage_probe(reservations, subject, path_case)` calls `drift_coverage_probe(subject.actor().worktree, subject.actor().run, path_case)`.
- `PreLockForeignPathClassification::build` and `classify_locked` each build one probe per subject reservation, before `changes.visit_paths`. Every path of that subject is asked against that probe.
- The method `PreLockForeignPathClassification::blocking_coverage(&self, probe, subject, path)` and the free `blocking_coverage(probe, written_at: Option<CommitterTime>, path)` both take the probe. The free function keeps its `written_at` filter, which drops holders whose claim follows the commit that wrote the path.

`crates/cargo-berth/src/reservation/record.rs` holds `ConflictProtection::{Clear, Protected { representative, contributors, scopes }}`, `Reservation::protection_in_worktree` and `Reservation::edit_blocking_status`, which the selection step reads.

### First-parent intervals from one walk

`crates/cargo-berth/src/git/reachability.rs`, on `CommitAncestryGraph`:

- `fn first_parent_intervals_after<'c>(&self, target: &GitObjectId, candidates: impl Iterator<Item = &'c GitObjectId>) -> HashMap<GitObjectId, Vec<GitObjectId>>` walks the target's first-parent chain once. It seeds `boundaries` with each chain commit's index. For each distinct candidate it stores `chain[..boundary]`.
- `fn first_parent_ancestry_boundary(&self, candidate, chain_length, boundaries: &mut HashMap<GitObjectId, usize>) -> usize` is an iterative post-order search with `BoundaryVisit::{ParentsPending, ParentsVisited}`. A commit's boundary is the minimum of its parents' boundaries, or `chain_length` when it has none. Results are memoized across candidates, so shared ancestry is visited once. No candidate builds a full ancestor set.
- `fn classify_candidates_against_target(target, target_history, candidate_resolutions)` passes every resolved candidate that is in the graph to `first_parent_intervals_after`.
- `fn first_parent_commits_after(&self, tip, excluded_ancestor) -> Vec<GitObjectId>` reads `ancestors_including(excluded_ancestor)` and walks first parents from the tip. `earliest_containing_matches` and `descendant_commits` use it.

### One ancestor set per tip, one repository open per worker

`crates/cargo-berth/src/git/reachability.rs`, on `CommitAncestryGraph { ancestors_by_tip: Mutex<HashMap<GitObjectId, Arc<AncestorSet>>>, parent_graph: OnceLock<Arc<ParentGraph<GitObjectId>>>, parents_by_commit }`:

- `ParentGraph` (`git/parent_graph.rs`) gives one number to each commit that the parent links name. The graph makes it one time, for the first ancestor set. `SharedHistory` (`git/merge_base.rs`) uses the same type.
- `AncestorSet` holds one bit for each commit of the graph, and no commit id. A tip that the graph does not name has no number. The set then holds only that tip, in `AncestorSetMembers::UnnumberedTip`.
- `GitObjectId` holds an `Arc<str>`, so a copy of an id shares its text.
- `fn ancestors_including(&self, tip) -> Arc<AncestorSet>` returns the tip's ancestor set from `ancestors_by_tip`. It calls `compute_ancestors` only for a tip it has not seen. Each distinct tip therefore costs one ancestor set for the life of the graph.
- One graph belongs to one request. Reachability (`descendant_commits`: is the predecessor in the successor's ancestor set?), first-parent exclusion (`first_parent_commits_after`) and merge contributions (`target_merge_contributions`) all read the same sets.

`crates/cargo-berth/src/git/read.rs`:

- `CommitRepositoryReader<'root> { root, repository: OnceCell<Result<RepositoryRead<Repository>, Arc<GitError>>> }` opens the gix repository on first use and keeps it. `commit(expression)` resolves exact object ids, full refs and `HEAD` through it. Other expressions return `GitRequired(RevisionExpression)` and open nothing.
- In a repository that only Git can read, `OperationObjectReader::resolve` (`git/object.rs`) starts one more `git show-ref` for each full ref name (List 6503).
- Each worker makes its own reader and drops it with its batch: `history::read` makes one per history read, and `OperationObjectReader::resolve` (`git/object.rs`) makes one per batch of candidates. A batch of N candidates opens the repository once, not N times.

`crates/cargo-berth/src/git/work.rs`:

- Thread-local `ReadWorkCounts { repository_opens, ancestor_sets }`. `read::open` calls `record_repository_open`, and `compute_ancestors` calls `record_ancestor_set`. Each worker owns its counts. No decision reads them.
- `request_batches_open_each_worker_once_and_compute_each_distinct_ancestry_once` (`reachability.rs`) asserts one open per worker and one ancestor set per distinct tip.

### Hook passes skip released and foreign work

- `reconcile.rs`, `observe_holder_merge_extents`: at most `CONCURRENT_HOLDER_OBSERVATIONS` (8) threads read the worktrees of the holders at one time. Each read holds the decoded Git index of one worktree. The memory of a pass thus depends on this limit and on the size of the index, and not on the number of holders. A test build in a test repository with 20 holders and 12,000 index entries gave these medians for a Bash call after a write in the hook's own claim:

  | Threads | Private memory | Time of the hook |
  | --- | --- | --- |
  | One for each holder | 120 MB | 0.26 s |
  | 8 | 57 MB | 0.38 s |

  With one holder the memory is 16 MB and 17 MB. Lower limits were measured with one holder only, where the limit has no effect.
- `reconcile.rs`: holder observation and `holder_group` leave out reservations whose lifecycle is `Released`. A released reservation costs no merge extent and no sibling share.
- `reconcile.rs`, `ReservationEvidenceRead`: on `CompletedBashCall` the pass reads `LiveConstraints { invoking_worktree }`. It reads git evidence for a released reservation only when the reservation is in the invoking worktree or has a nonterminal dependent. A direct invocation and a session start read `AllRetained`.
  For each released reservation that it reads, a pass also asks for the target commit of the checkpoint (`TargetIntegrationReachability::candidate_ancestors`). Work without a proof thus gets the same status in each scope, and a repeated call adds no journal record. `calls_of_two_scopes_record_one_status_for_lost_released_work` checks it.
- `reconcile.rs`, `reservation_merge_extent`: `scope::ScopeContainmentIndex` indexes the reservation's scopes and its siblings' scopes by first path component and exact file path. Each observed path then tests only the trees under its own first component.
- `board/rows.rs`: `AheadBehindWorktrees::for_occasion` counts ahead/behind for every worktree on a direct invocation (`EngineAnswerOccasion::DirectInvocation`). On `CompletedBashCall` and `OpeningSession` it counts only the invoking worktree. `hook_counts_history_only_for_the_invoking_worktree` checks it.
- `scope/mod.rs`, `PathCase::component_eq`: an ASCII pair compares with `eq_ignore_ascii_case` and allocates nothing. A pair with `Σ` keeps the full `to_lowercase` compare for its final-sigma rule. Other pairs compare lowercase chars one by one.

### Incursion membership by id set

`crates/cargo-berth/src/reservation/retention.rs`:

- `incursion_incidents_of_coordination_identity(&self, reservation: &Reservation) -> impl Iterator<Item = &IncursionIncident>` collects one `HashSet<ReservationId>` of the reservations with that worktree and run, in one pass. It then filters `incursion_incidents` by membership. Retained order is kept. An incident charged to an unknown id is excluded. Its callers are in `recovery.rs` and `board/alerts.rs`.
- `observe_incursion(&self, entering, blocked_paths) -> IncursionObservation` collects the identity's incidents once into a `Vec<&IncursionIncident>`. It borrows blocked paths and clones them only into the returned `BlockedIncursionPathSet`.
- `fn incursion_path_coverage(incidents: &[&IncursionIncident], blocked: &BlockedIncursionPath) -> IncursionPathCoverage` is an associated fn. It keeps the holder-containment rule. The answer is `Outstanding(id)` at the first outstanding match, else `Answered` if any resolved incident matched, else `Uncovered`.

### Test fixtures

The fixtures live in `crates/cargo-berth/tests/support/fixtures`.

- `RepositoryTemplate` in `repository_template.rs` builds a repository in the fixture cache once per build of a test binary. `instantiate()` restores a private copy and renews its repository and worktree identities. [Fixture cache and scratch roots](test-git-and-discovery.md#fixture-cache-and-scratch-roots)
- `IntegrationRepository::from_template(template: RepositoryTemplate) -> Self` (`integration_repository.rs`) prepares the integration pair once per template through `PreparedIntegrationPair`: the `integration` checkout and its first hooked commit. Each copy renews both checkout identities.
- `DirectorySnapshot` (`tests/support/fixtures/directory_snapshot.rs`) holds a directory tree in memory. `capture`, `replace_text` and `restore` let a fixture built once start several cases. Restoration starts no process, except to run each new cached hook one time.

`crates/cargo-berth/tests`:

- `board.rs`:
  - The board matrices restore a captured fixture per case from `DirectorySnapshot`.
  - Setup commits whose hooks the test does not pin use `GIT.run_without_hooks`.
- `overlap.rs`: `INTEGRATION_MAIN` (name `integration-main`, built by `IntegrationRepository::build_main_template`) is derived from the file's `INITIALIZED_REPOSITORY` and used through `IntegrationRepository::from_template`.
- `tests/support/reanchoring.rs` restores the reanchoring cases from snapshots.
- `compaction.rs`: `INITIALIZED_REPOSITORY` (name `compaction-main`) wraps `build_initialized_repository`.
- `liveness.rs` uses a hookless setup commit.
- `edges.rs` runs `prune --expire=now` after `reflog expire` instead of `gc --prune=now`.
- `gate.rs`: `GATE_DEADLINE` is `Duration::from_millis(200)`. It is passed to `cargo-berth` through `CARGO_BERTH_TEST_GATE_DEADLINE_MS` (`GATE_DEADLINE_ENVIRONMENT`). Production `TOTAL_GATE_DEADLINE` in `src/cli.rs` stays 10 s. The environment value can only shorten it (`ledger::shortened_by_environment`).

## Invariants

- A hook or a `claim` gives no proof for a kept commit and starts no Git process for it. At each reconciliation, `ReferenceChanges::follow_head` reads one commit object in process for each live reservation that has a ref below `heads/<id>/` to a commit other than its recorded HEAD. Without a waiting message, `kept_work::take_messages` reads only `kept-work.json`. With one, it also takes the mutation lock and writes the file. See [Kept commits](worktree-coordination.md#kept-commits).
- Every answer is unchanged: the same conflicts, the same holders in the same order, the same `overlapping_scopes`, the same scope order, the same JSON.
- Keyed `reduce` equals the pairwise rule scope for scope and in order. The pairwise rule drops a candidate when another scope contains it and either the candidate does not contain that scope, or that scope comes first. So:
  - a scope under a strict-ancestor `Tree` goes;
  - a `File` sharing a path with any `Tree` goes;
  - a repeat of an earlier (path, kind) goes;
  - a `File` never removes a `Tree`.
  - Path comparison is per component under `PathCase`.
- The reference is test-only `reduce_by_pairs` in `antichain.rs`. `reduction_matches_the_pairwise_reference_on_every_short_ordering` and `…_on_long_mixed_lists` check it under both `PathCase` values.
- Probe coverage equals the test-only scan `conflicts_overlapping_holders_by_scan` on the same holders. `keyed_drift_coverage_matches_the_scope_scan` checks it under both `PathCase` values, with case-only differences and same-path tree/file pairs.
- Each first-parent interval equals `first_parent_commits_after(target, candidate)`, including when the walk reaches a root. `batched_first_parent_intervals_match_individual_walks` checks it.
- Incident membership equals a linear scan in order, including the unknown-id case. `incursion_identity_lookup_matches_the_reservation_scan` checks it.
- One probe per subject per pass. The pre-lock and locked passes each build their own.
- One ancestor set per distinct tip per request graph, and one repository open per worker. Reachability and first-parent exclusion read the same set.
- No state lives in memory across requests. The saved merges are a disposable file. A request's graph owns its ancestor sets, and each worker's reader owns its repository. Both drop when the request ends.
- `ReadWorkCounts` only observes. No Git decision reads it.
- No test takes a second.
- Some paths keep the scan:
  - `contains` and `overlaps` stay pairwise;
  - `first_parent_commits_after` stays for `earliest_containing_matches` and `descendant_commits`.

## Calibration and gotchas

- Never share a probe between the pre-lock and locked passes. They read different reservation sets: the snapshot, and the replay under the lock. A shared probe answers from a stale ledger.
- Journal replay rejects an incident charged to an unknown reservation. The unknown-id equivalence case therefore pushes the incident into the retained vector directly.
- `RepositoryTemplate` refuses a non-empty journal. A template may hold only setup that writes no ledger records. Hooked steps run after `instantiate`.
- Ruled out: a template cache for the whole `RewriteFixture`. Its hooked setup writes ledger records.
- Ruled out: separate work on allocation outside the incursion path.

Work-count tests (they count work, not wall-clock time):

| Test | File | Shape | Bound |
| --- | --- | --- | --- |
| `reduction_builds_each_scope_key_once_without_pairwise_comparisons` | `scope/antichain.rs` | 4,732 scopes, 364 distinct, `Insensitive` | 4,732 scope keys, 0 scope comparisons |
| `keyed_drift_queries_reuse_thirteen_holders_scope_keys` | `reservation/retention.rs` | 13 foreign holders, 4,732 held scopes, 200 candidates | at most 1,500 scope keys, 0 scope comparisons |
| `first_touch_overlap_indexes_unrelated_scope_paths` | `reservation/retention.rs` | 128 held files, 128 candidates under other roots | at most 256 scope comparisons |
| `batched_first_parent_intervals_share_ancestry_reads_across_candidates` | `git/reachability.rs` | 6,000 commits, 60 candidates | at most 6,000 ancestry parent reads |
| `incursion_observation_scans_reservations_once_for_hundreds_of_incidents` | `reservation/retention.rs` | 600 reservations, 600 incidents, 64 paths | 600 reservation reads |
| `request_batches_open_each_worker_once_and_compute_each_distinct_ancestry_once` | `git/reachability.rs` | 5 candidates over 3 distinct tips, 3 predecessor groups | 1 open per worker, 3 ancestor sets |
| `hook_counts_history_only_for_the_invoking_worktree` | `board/rows.rs` | 2 worktrees with reservations | ahead/behind for 1 worktree |

The cost-bound assertions `predecessor_graph_has_fixed_cold_cost` and `cold_proof_subjects_bound_git_evaluation_…` are kept.

Current hook cost: the complete post-Bash hook, release build, on the real cargo-liner ledger, medians of 5 interleaved runs on a loaded natedev:

- 133 ms wall.
- 140 ms CPU: 88 ms user and 51 ms system.
- 3 git children: `config`, `rev-list` and `update-ref`.

### Entries of the checkouts

A complete pass compares the ledger entry of each checkout with its Git folder and removes the entries of ended checkouts.
It starts no Git process.
Median times of 20 calls on natedev, release build, December 31, 2026, before and after List 7478 row A in one run:

| Linked checkouts | Bash hook before | Bash hook now | `board` before | `board` now |
| --- | --- | --- | --- | --- |
| 58 | 15.2 ms | 16.1 ms | 16.8 ms | 17.2 ms |
| 185 | 25.6 ms | 25.9 ms | 31.4 ms | 32.2 ms |

In that measurement, the first pass wrote all entries under the ledger lock without a forced disk save.
The Bash hook call with this pass took 29.0 ms for 185 checkouts and 22.0 ms for 58 checkouts.
The pass that removed 184 entries took 13.2 ms. The next pass took 11.5 ms.

A held edit reads the identity for authorization and for the Bash baseline.
`--accept-held` can finish after one lookup. A Git identity takes one read.
Each migrated lookup tries Git, reads the entry and checks Git metadata again.
Each linked lookup reads both times and the inode together and checks the entry directory for a symbolic link.
A Git identity requires a second registration check. Ordinary lookup reads no link and lists no directories.
An ordinary held check reads the marker at selection and again before publication.
Each read tries Git, then the entry, then Git again if both paths were absent.
A matching marker needs no temporary file, sync, rename or entry cleanup.
If another writer wins the hard link for a missing marker, the check repeats the marker read once.
The entry writer checks the registration and entry directory before it stages a replacement.
The ordinary held check takes no extra lock, lists no directories and starts no extra Git process.
Only creation needs the ledger lock for identity lookup.
Creation lists no shared directories and reads no other entry.
The first claim also runs a complete pass. That pass reads the registered identities independently of creation.
A linked held edit uses 10 path operations for identity.
With an entry marker, the two marker reads each add a failed Git open, registration metadata, an entry directory check and the entry open.
With a matching Git marker, each read adds only the Git open.
The old writer opened the Git marker twice and checked the registration and entry directory once for cleanup.
A locked publication checks the Git marker and entry identity metadata before it stages the run.
A locked publication syncs the selected entry before it removes a Git marker and syncs the Git directory.
It adds no journal replay. The first locked check lists no old directory and creates no compatibility link.
Only the complete pass reads and verifies both copies during migration.
The ordinary creation path uses 19 before publication costs.
The complete pass lists each resolved entry to check the owners of its files.
These counts exclude Git discovery, the journal and the lock.

| Path operation | Held edit with entry marker | New linked identity |
| --- | ---: | ---: |
| Registration metadata | 4 | 5 |
| Entry directory checks | 4 | 5 |
| Git identity opens | 2 | 2 |
| Git identity metadata | 2 | 2 |
| Entry identity opens | 2 | 3 |
| Checks for a missing entry identity | 0 | 2 |
| Git marker opens | 2 | 0 |
| Entry marker opens | 2 | 0 |

A `commondir` file with more than one hard link requires a search for another registration of the same file.
Each lookup lists the Git registrations and checks the other `commondir` files.
Even a backup hard link increases these scans from three to four per held edit.
The table excludes those scans.
The complete pass checks the entry path once after Git removal.
The complete pass lists the registrations, entries and compatibility links once.
If it finds an old folder, it reads the Git identities before it moves any files.
The measurements above predate these changes.

### Post-Bash hook in daily use

These call records of December 2026 come from a large repository with about 130 open reservations.
They include calls with a saved quiet answer, so the median is below the cost of a complete hook.

| Installed version | Calls | Median load | Median | 95 % value | Longest |
| --- | --- | --- | --- | --- | --- |
| Install 19, first measurement | 716 | 26 | 18 ms | 1,141 ms | — |
| Install 21, first hour | — | — | 23 ms | — | — |
| Install 21, December 30, 11:10 to 12:00 UTC+07 | 84 | 36 | 30 ms | 1,443 ms | 2,073 ms |

In the last measurement, 10 of the 84 calls (11.9 %) took more than 500 ms.
On December 30 at 15:36 UTC+07, a merge gate of this repository reached its total deadline of 10 seconds without an integration decision.
The load was 108. The slow-call record has no line for that gate, so its slow step is not known.
Its last line ended at 09:37:50 UTC+07 on the same day. The file has 1,048,345 bytes, 231 bytes below its limit of 1 MiB.
The installed version of that day skipped each line that would pass the limit. A later version keeps the newest half of the file.
After the last line, a missing line does not mean that no call was slow.
The comparison in the next section ran at the same time, and both installs were slow.
In its 33 pairs from 15:34 to 15:38, the median was 441 ms with install 20 and 674 ms with install 21.
Their median processor time stayed usual, at 206 and 240 ms. This suggests that most of the added time was a wait.
The cause of the slow calls is not known.
Give the share of calls above 500 ms in each later measurement.

### Orphans that stay open on a target without a cover

An orphan is a reservation whose worktree is removed.
This section is about an `Active` orphan whose last observation proved that nothing remained to merge.
While its target has no cover and its target commit differs from the trunk commit, a Bash hook keeps the orphan open.
There is one exception. A Bash hook that needs a new reservation at the reservation limit can end the orphan, if the target changed none of its reserved files.
Each complete reconciliation checks the claim branch against the target unless it already plans a release or cannot read the target.
Without a claim branch, it compares the last recorded HEAD. A failed branch read stops this comparison.
`orphan_branch_work` calls `RepositorySnapshot::unmerged_orphan_paths`. All orphans share the root checkout and its merge settings.
After the branch lookup, equal tips need no history read or merge.
For different tips, a saved answer with matching commits and settings avoids the history read and merge.
Otherwise, the check reads the target history. If the target contains the head, the answer has no paths.
Otherwise, the check uses the merge session. A failed read saves nothing.

A comparison on December 30, 2026 made 300 pairs of the same hook call in a copy of the cargo-liner repository.
Install 20 ended two such orphans before the measurement. Install 21 kept them, so it had 17 open reservations and install 20 had 15.

| Change before the call | Pairs | Median, 20 and 21 | Calls above 500 ms, 20 and 21 | Added processor time |
| --- | --- | --- | --- | --- |
| Target moved | 100 | 358 and 395 ms | 30 and 32 | 38 ms |
| File of another holder changed | 100 | 151 and 189 ms | 4 and 18 | 35 ms |
| No change | 100 | 27 and 27 ms | 1 and 0 | 0 ms |

The added processor time is the median of the pair differences. The load was between 25 and 148.
The source shows this comparison as the additional work, but its own time is not measured.
At 15:49 UTC+07 on that day, the cargo-liner board had no such orphan.

## Why

- The reduction is keyed because containment between scopes is a prefix relation on component keys. A hash lookup of each ancestor prefix answers it in time linear in total path depth. A pairwise reduction is quadratic in scope count, and one worktree's union of 13 reservations can be 4,732 scopes.
- `component_key` lowercases each component, so key equality matches `component_eq` exactly. Without that, the keyed and pairwise answers would differ under `Insensitive`.
- The probe exists because a holder's protection does not depend on the candidate path. Selection, `protection_for_conflict`, union reduction and indexing all happen once per subject. Only the overlap lookup runs per path.
- The probe is keyed by subject, not by invocation. Foreignness is relative to the subject's run and worktree. One probe for the invoking run would change which holders block every other subject.
- Selection and overlap are split so the scan and the probe share selection and `ReservationConflict::for_overlap`. Only the overlap search differs between them, and the equivalence test compares exactly that.
- Callers outside drift use the same keyed overlap search, but they index the holders on each call. They ask once per command, so a shared probe would save nothing there.
- First-parent intervals share one chain walk and one memoized boundary map. Candidates in one classification share most of their ancestry, so a per-candidate walk that builds a full ancestor set repeats that work.
- The ancestor sets live in the request's graph because one request asks for the same tips again: reachability, first-parent exclusion and merge contributions all start from them. The repository reader belongs to the worker for the same reason: each candidate needs the same repository. On the real ledger, a new ancestor set for each use and a new open for each candidate cost about 120 ms more CPU per hook call (260 ms against 140 ms) and 168 ms more wall time.
- No process lives across requests. A resident process that keeps the ledger and its indexes between requests would save about 5 ms CPU per request on the real ledger, which does not pay for a resident process.
- Incursion membership uses an id set. Finding each incident's reservation by a linear search over all reservations costs reservations × incidents.
- Test fixtures come from templates and snapshots. Most of each slow test's time was repeated git and `cargo-berth init` setup that writes no ledger records. Hooked steps still run per test, so every hook a test pins still runs.
- The test gate deadline is short because the tests that wait on it only need it to expire. The production deadline is unchanged.

## Temporary record of slow calls

Use `cargo-berth/slow-calls.jsonl` in the common Git directory to find which steps take the most time.
Remove the recorder when the cause is clear.
The recorder never deletes the file. The change that removes the recorder must also remove `slow-calls.jsonl`.
Versions without the recorder ignore the file.

A release build tries to append one JSON line after the answer for calls above one second.
This includes a Bash hook that uses a saved quiet answer.
A debug build writes only when you set `CARGO_BERTH_SLOW_CALL_MS`.
The value can shorten the limit in milliseconds. Release builds ignore the variable.

- `ended_at` gives the UTC end time. `call` names the command and any hook.
- `ms` and `processor_ms` give elapsed time and process CPU time in milliseconds.
  Timing starts at `Cli::run`. It excludes program startup and argument parsing.
- Each entry in `steps` gives a name and the same two times.
  Process CPU time includes parallel work during the step.
  `Other` includes work without a step, including hook output.
  The hooks read input and make decisions inside `write_response`, so only command output has an `AnswerWrite` step.
  The gate report keeps its 11 steps. The record also includes `EnginePreparation`.
  `IdentityFiles` measures checkout identity repairs and the sweep during a complete pass.
  The gate report includes this time in `Validation`.
  Outside the gate, `BashStateRead` includes the digest and Git status.
  `EditPathObservation` covers the first edit check across worktrees.
  `RemoteRead` covers the reads of target branches from their remotes.
  `JournalLockWait` and `EngineLockWait` measure waits for the journal and engine locks.
  An automatic compaction and its wait for the journal lock count as `Validation`.
  `LockWait` covers only the mutation lock.
  During drift, `HolderWorktrees` can include time that holder checks spend waiting for the status of the caller's worktree.
- `passes` lists decisions in order, with the `reason` and elapsed `ms` for each decision.
  Each decision in `reconcile_with_open_ledger_once` counts as one reconciliation pass.
  The Git gate counts each validation of a prepared update and each validation of a committed audit as one pass.
  A retry adds another pass. One committed hook can audit several updates.
  Outside reconciliation and the gate, only claim and drift decisions that repeat because a file decision changed count.
  Each independent sequence starts with `First`. The first entry always says `First`, even if capacity recovery starts it.
  Count entries for passes. Count entries with a reason other than `First` for repeats.
  A pass has `"stopped": true` if it still ran when the recorder took the snapshot.
  For example, the gate can reach its deadline during validation.
  In that case, `ms` measures time from the start of the pass to the snapshot.
  The recorder omits `stopped` for completed passes.
  You cannot use `scope_comparisons` to count gate passes because the gate skips these comparisons.
  A line without `passes` comes from an older program.
- `remote_reads` lists each attempted branch read once. The recorder omits an empty list.
  The `result` is `Updated` or `Failed`. A successful read can confirm a merge without a change to the target.
  The `target` is `Moved` or `Unchanged` when both commits use the same known proof ref.
  A failed read, a failed confirmation pass, a missing commit or a different or unknown proof ref gives `Unknown`.
- `holders` counts unreleased reservations in the first reconciliation pass.
  `reserved_files` counts their file scopes. The count excludes tree scopes.
  Both counts are `null` without reconciliation, as on the usual edit hook path for a file the caller already holds.
- `git_processes` counts Git processes that started.
  `git_ms` sums the lifetimes of finished processes, including idle time between requests.
  `slowest_git` gives the `operation` and elapsed `ms` of the slowest finished Git process.
  It sums request times separately for each object reader, merge batch and prepared `git update-ref --stdin` transaction.
  For a prepared transaction, it counts the start request through its reply and the commit request through process exit.
  It excludes the wait for the ledger lock between these requests.
  For readers and merge batches, each request runs from the send to the reply or error.
  For each other process, it compares the full lifetime.
  It excludes options, paths and revisions. It is `null` if no Git process finished.
  The line does not show whether a Git process still ran when the recorder took the measurement.
  After a gate timeout, the line can omit the slowest process.
- `merge_tree_requests` counts clean and conflicted `git merge-tree` replies across the call.
  `MergeTreeProcess::merge` counts each reply from a persistent process.
  `BranchMergeSession::paths` in `git/reachability.rs` starts this process for branch comparisons.
  `open_checkpoint_merge` in `git/paths.rs` starts it for checkpoint comparisons.
  Both the original and inherited checkpoint comparisons count.
  `scoped_merge_tree` in `git/patch.rs` counts each single replay process that returns a reply.
  The test in `git/saved_merge.rs` runs Git directly to simulate an old reader. That fixture runs outside the recorder.
  A saved reply adds nothing. `merge_tree_ms` sums request times in milliseconds.
  Parallel requests each contribute their full time.
  The recorder omits both fields when Git answers no request.
- `merge_tree_by_purpose` gives the same request count and milliseconds for each purpose with a live reply.
  Each reply counts once for the caller that started the merge.
  A caller that reuses the answer adds nothing.
  The recorder rounds each sum down to whole milliseconds.
  The sum of parallel merge times does not show how much time a change can save.
  - `holder_files` compares a holder or orphan tip with its target or baseline.
  - `containment` compares the acting HEAD or target with a holder.
  - `previous_claim` checks work on a previous claim branch.
    It also checks the current claim branch of a removed holder.
  - `scoped_patch` checks a patch in the reserved files.
    It includes replays that other checks start, such as a proof for a kept commit.
  - `checkpoint` replays the original or inherited parents for a checkpoint.
  - `kept_commit_proof` checks whether the target contains a kept commit.
  - `manual_merge` checks a merge commit for manual changes.
  - `uncovered_work` checks branches for work that needs protection.
- `holder_groups` counts groups that need a new comparison after the complete working tree check.
  A group has one holder worktree and one target.
  A saved merge reply or an ancestry check can still avoid a live merge.
  The recorder omits this object when no group needs a new comparison.
  The recorder writes `null` if the three reason counts do not sum to the number of comparisons that started.
  - `unchanged` means all recorded keys match the current key, including each reservation's evidence for a previous claim branch.
    A holder can still have work on a claim branch it left.
    The initial key omits that branch, so the pass compares the group again.
  - `target_only` means at least one target commit changed and all other key fields match for every reservation.
    A later HEAD check can fail without changing this count.
  - `other` counts all remaining groups.
    These include missing keys, uncertain claim evidence and targets without a proof target (`Unavailable`).
    During an unfinished merge in a holder checkout, a new target commit can also change the working tree part of the key.
    The group then counts as `other`.
  - `outside_request` counts groups that contain none of the requested reservations across all three reasons.
    Only drift, the Bash hook and release supply this count.
    Release uses its requested reservation.
    Drift and the Bash hook use the reservation IDs in the final drift report.
    A successful report without IDs counts every group as outside the request.
    The recorder omits the count if selection or preflight fails or the repository has no configuration.
    It writes no IDs.
  All merge and group counts include each pass and retry. The same group can count again.
- `git_logs` lists up to eight drift logs that took at least 500 ms, longest first.
  The recorder omits an empty list. Debug builds accept a shorter limit in `CARGO_BERTH_SLOW_LOG_MS`.
  - `kind` identifies `UnitWrites`, `HolderIncursions` or `ReservationRemoval`.
  - `history` is `AllParents` when Git uses `--full-history` and `Simplified` otherwise.
  - `ms` measures the process lifetime. `paths` counts pathspecs.
  - `commits` counts the commits that the boundary calculation visits before Git filters paths.
    Separate roots give a complete walk with a known count. Other complete walks and failed queries report `null`.
  - `starts_in_head` and `starts_beside_head` count readable starts inside and outside HEAD history.
    The unit log counts all readable starts. A holder log counts only its usable ancestor starts.
    The recorder omits both counts when drift has no graph or lacks a required object or parent record.
    A shallow root has a record with no parents.
  - `complete_reason` identifies a complete walk or a failed query. A successful limited walk omits it.
    - `MissingObject` means the graph lacks HEAD or a required start or parent record.
    - `TooManyEdges` means the boundary needs more than 500 distinct commits.
    - `NoBoundary` means drift retained no graph, HEAD has no first parent, or the histories have no common base.
    - `GitFailed` means the log query failed. This takes precedence over the boundary reason.
  - `ReservationRemoval` reports `commits: null` and omits both start counts. Only a failed query adds `complete_reason`.
    Older records can omit all new fields.
  - `reason` gives the reason for the history read.
    `Requested` means a full comparison. `StateUnavailable` covers missing or unreadable state.
    `StateUnavailable` also covers state that `cargo-berth` removed after a refusal, another blocking effect or a failed attempt to mark history as unchecked.
    `HistoryUnchecked` means the saved state lacks a history check.
    `ChangedFiles` means a cheap comparison found candidates for removal.
  - `checkout` marks the checkout root. `question` marks the Git arguments and the observed HEAD when available.
    The arguments include the boundaries, pathspecs, mode and format.
    Boundary order does not affect the mark. Removal checks use the HEAD from reconciliation.
    If reconciliation lacks HEAD, the mark includes that state.
    Each mark has 12 hexadecimal digits. Compare marks from the same build.
- `scope_comparisons` counts completed comparisons of committed paths inside the process.
  `scope_comparison_ms` sums only the time of these completed comparisons.
  `scope_git_fallbacks` counts comparisons that required Git, including failed attempts.
  If this count exceeds zero, `scope_fallbacks` lists one entry per reason in alphabetical order.
  Each entry gives the `reason` and its `count`. The counts sum to `scope_git_fallbacks`.
  `search_ms` sums the time before Git. `git_ms` sums the time of the subsequent
  `git diff` calls, including failures. `longest_ms` gives the longest single search and
  Git call together. The recorder converts microseconds to milliseconds after aggregation.
  The recorder uses these reasons.
  - `DiffOrder` means a `diff` section contains an `orderFile` key. This includes named subsections.
  - `Gitlink` means a gitlink changed.
  - `NoMergeBase` means the search found no common ancestor.
  - `RepositorySettings` means the program could not open the repository or its settings required Git.
  - `SeveralMergeBases` means the search found more than one merge base.
  - `SpawnLock` means the program could not acquire the spawn lock before the tree comparison.
  - `UnreadableHistory` means the program could not read the commit history.
  - `UnreadableTree` means the program could not read a tree or compare its objects.
  - `UnsupportedPath` means the program could not accept a path.
- `status_reads` counts successful status reads inside the process. A cached result or a Git fallback adds no read.
  `status_ms` sums their elapsed milliseconds. `status_processor_ms` sums CPU milliseconds on the calling threads.
  The `parallel` feature of `gix` can move work to other threads that this CPU count excludes.
  A build with `cargo-style` can enable that feature.
  The Git and status totals can include overlapping intervals. Do not add them to the step times.

- `record_work` reports totals for one call that loads the record. Other calls omit it.
  - `validator_us` measures the decision, including the first scoped claim in an edit hook.
    It includes `stale_scope_us` for checks of stale reservations.
    Both timers exclude each active nested step and all the work inside it.
    Gate calls use their own set of steps.
    The active `Reconciliation` step includes the work of `HolderWorktrees` and `MergeEvidence`.
    Thus `validator_us` excludes that work even when the gate reports no separate steps for it.
    Gate reconciliation defers stale releases, so it does not start `stale_scope_us`.
    Do not compare these times across gate calls and commands.
  - `stale_comparisons` counts comparisons of stale reservations and sums their elapsed time in microseconds.
    - `target_count` and `target_us` cover comparisons of the target commit with the holder commit.
      Each pass shares one result per worktree root and commit pair.
    - `protected_count` and `protected_us` cover the subset where every reservation has protected work in its scope.
    Each pass starts again. The totals include a working tree status read when no saved result exists.
    The protected time estimates possible savings. It does not prove a speed increase.
    An unfinished pass gives `null` for the object. These totals have no comparison limit.
  - `conclude_us` covers the transaction body, lock release, replay disposal and report construction.
    For a scoped claim, `conclude_us` starts after lock acquisition and includes lock release.
    `compaction_us` covers the compaction check and any compaction.
    These transaction times exclude nested named steps.
  - `small_load_us` measures the partial drift load before replay of the tail.
    `complete_load_us` measures how long an edit check takes to complete a deferred load.
    It includes the remaining checkpoint parts and the second replay of the tail.
    It is zero if the check needs no completion.
    `history_probe_us` measures the separate check for missing history.
  - `checkpoint_loads` counts decode attempts, including failures and history probes.
    `checkpoint_bytes` gives the largest verified checkpoint length.
    If the call verifies no checkpoint, `checkpoint_bytes` is `null`.
  - `tail_bytes` counts journal bytes, including incomplete final records.
    `tail_records` counts each application of a complete record. The second replay counts the same records again.
    Retries count each read again.
    During an edit check, an incursion or its resolution in the tail stops deferred reservation replay.
    The edit check then loads the complete state and reports `null` for `tail_records`.
    If compaction reads a tail that names removed history, `tail_bytes` excludes that read.
    A failed or unfinished read gives `null` for `tail_bytes`. A failed or unfinished replay gives `null` for `tail_records`.
    Proposed appends and history probes add no records.
  - Timers sum elapsed time in whole microseconds. Zero means a measured zero.
    An incomplete measurement gives `null`, including after 16 intervals per timer or 64 updates per counter.

- `holder_reads` lists passes that used at least one reader in `HolderWorktrees`.
  A stopped pass has no entry.
  The recorder omits an empty list. Each entry sums times across readers before conversion to whole milliseconds.
  - `pass` gives the position in `passes`, starting at zero. `readers` counts the reader threads.
  - `selected` counts requests for selected files. `complete` counts direct requests for all files.
    `promoted` counts selected requests that also needed a complete read. These requests stay in `selected` and do not increase `complete`.
  - `ms`, `processor_ms` and `queue_ms` give elapsed time, processor time and time in the queue for a processor.
  - `setup` covers installation options. `open` covers the repository open. `other_lock` covers all other uses of the process lock by readers.
    Each reports the acquisition count in `count`, the wait in `wait_ms` and the time under the lock in `held_ms`.
    `setup` and `open` also report `held_processor_ms`. Only `open` reports `held_queue_ms`, which counts only queue time under the lock.
    `wait_ms` and `queue_ms` can count the same time. Do not add them.
    The recorder omits unavailable queue times. Only Linux supplies them.
    Without scheduler accounting, Linux reports zero for queue times. natedev has scheduler accounting.
  - `index` reports `count`, `ms` and `processor_ms` for index reads during status checks.
    `index.count` can exceed `selected + complete + promoted`.
    `shared_wait_ms` measures the wait for the files that the drift check judges.
- `spawn_lock` reports `count`, `wait_ms` and `held_ms` for all uses of the process lock on other threads.

### Reasons for another pass

| Reason | What starts the pass |
| --- | --- |
| `LostRace` | The journal or session file changed during preparation. |
| `MissingHistory` | The decision requested history that the ledger had yet to load. |
| `NewCover` | A new branch cover needs a check. |
| `RemoteRead` | A confirmation pass follows a batch with at least one successful remote read. A release that reads a remote itself decides again without an entry. |
| `RewriteChanged` | The reservation lost its outstanding state or its proof revision no longer matches the rewrite. |
| `Incursion` | The Bash hook checks which incursions remain open. |
| `ReleaseCheckpoint` | A release saved a checkpoint and checks the reservation again. |
| `ClaimCapacity` | A claim reached the reservation limit and checks for free places. |
| `FileDecision` | The journal and session file stayed current, but the decision about a file changed. |

### Cost at or below one second

The recorder starts no Git process and writes nothing.
The seven record timers each read the clock twice per interval. They reuse step timestamps to exclude nested work.
Four counters use existing lengths and record counts. These counters add no file read, file scan or lock.
For each new group comparison, the recorder takes its mutex twice and builds a list of reservation IDs.
It compares the recorded key of each reservation with the current key until it finds a reason for `other`.
Drift takes the recorder mutex up to two more times. Release takes it one more time.
For stale reservations, the recorder reads the clock twice per target comparison.
The recorder and the decision share one search of the planned operations per candidate.
The recorder checks reserved scopes directly until one contains a protected scope.
It stops these checks for a target key at the first unprotected reservation.
Each holder reader opens `/proc/thread-self/schedstat` once on Linux.
The reader reads the second number when it starts and finishes.
The recorder takes raw scheduler samples before and after `gix::open_opts` under the process lock.
The elapsed time under the lock ends when the operation returns.
The recorder parses the samples, calculates durations and updates counters outside the lock.
Each reader and each status index read add four clock reads.
Each process lock adds three clock reads. Reader setup and repository opens add two processor clock reads each.
Each wait for shared files adds two clock reads.
The program usually prepares the pass without the mutation lock.
Only repeated conflicts cause it to prepare the pass under the lock.
Readers keep local totals. The caller combines them after the joins and takes the recorder mutex once.
Other threads update three atomic counters for each process lock.
The recorder reads two clocks at the start of the call and one at the end.
Each step adds four clock reads and two updates to the timing map under a mutex.
With a current engine and a held file, the usual edit hook enters three steps without a retry or lock wait.
`EnginePreparation`, `Decision` and `JournalReplay` add 12 clock reads, for 15 in total.
A full replay adds a nested `JournalReplay`, `CheckpointLoad`, `JournalRead` and `RecordDecode`, for 28 step reads and 31 in total.
Each Git process adds two clock reads.
Each merge request starts another timer.
Each recorded reply reads that timer and takes the timing mutex once.
The recorder updates one map entry for the purpose of the merge under that mutex.
Each successful status read inside the program adds four clock reads.
A failed status read or a status read that requires Git adds two initial clock reads.
A completed comparison of committed paths inside the program adds two clock reads.
A comparison that requires Git adds three clock reads and one short lock for the record.
Each Git fallback adds the clock reads for its Git processes.
Each complete pass adds four clock reads for `IdentityFiles`.
The recorder checks whether the process has initialized the mutex in `OnceLock`. It saves and restores the reason on the current thread.
An untimed file decision checks only the reason. A timed decision adds two clock reads and two mutex acquisitions.
A remote result adds one mutex acquisition and no clock read.
Each comparison with matching proof refs takes the mutex again, even for a repeat comparison.
The recorder searches cached maps, copies proof names and shares commit IDs.
The branch map uses larger entries. The next pass copies its keys. Release and claim also copy the map.
The lists allocate space as they grow.
Only a slow call takes the mutex to copy the pass, remote read and holder read lists and group counts for JSON output.
Drift logs reuse the process time. A short log adds no clock read, hash or path list.
A qualifying log can allocate two marks and space in the list. The recorder copies the list only for a slow call.
When a Git process ends, the recorder updates the total and maximum times under one mutex.
It copies the operation name only when the process sets a new maximum.

### Compare daily counts

The lower limit adds lines for shorter calls.
To compare days, count calls of at least two seconds separately.
Use each day's records as standard input.

```sh
jq -s '[.[] | select(.ms >= 2000)] | length'
```

Both times start at `Cli::run`.
The recorder checks the exact elapsed time after dispatch and then reads the clock again for `ms`.
It drops fractions of a millisecond.
The count can include calls that did not exceed the old limit at the first reading.

### Cost of writing the record

The command writes the answer before dispatch returns.
The recorder takes the call and step times before it calls `slow_call::append`.
That function appends one line or cuts the full file and adds the line.
Neither operation contributes to a recorded time. The process ends later by the time the operation takes.

Two samples of a debug test build on natedev gave these values. The machine had a load of 51 on 32 processors.

- One appended line took 33 to 45 µs of processor time and 30 to 43 µs of elapsed time.
- One cut of a full file took 5.0 to 7.8 ms of processor time and 9.7 to 14.3 ms of elapsed time.

### Missing or incomplete records

The interactive board, argument errors and calls that end before the program finds the ledger directory produce no line.
The recorder creates no directory. A missing or unwritable directory prevents a record.
A signal or a panic on the main thread can prevent a record.
The recorder omits unknown start counts.
An unknown target change uses `Unknown`. Other unknown measurements use `null`.
The record excludes arguments, paths and file contents.

The recorder ignores write errors. It appends a line directly if the file stays within 8 MiB.
Otherwise, it reads the file and keeps the newest complete lines that fit in 4 MiB.
It skips any incomplete final line and adds the new line last.
It writes a temporary file and renames it to replace the old file in one operation.
It takes no file lock and requests no disk sync. Replacement can lose lines from parallel calls.
The cleanup of stale records removes temporary files from interrupted replacements after 24 hours.
It keeps the published slow call file.

- The write has no time limit and can start while the worker still holds the mutation lock after a gate timeout.
- A partial write on a full disk leaves a broken line that can also contain the next record.
- N simultaneous calls can exceed 8 MiB by N − 1 lines.
