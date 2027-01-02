# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Slow calls report live merges by purpose and why holder groups need new comparisons (List 7534).
- Slow calls report checkpoint loads, journal reads, transaction times and target comparisons for stale reservations (List 7534).
  They show how many comparisons cover only reservations with protected work.
  Edit hooks report the time to complete a deferred load and count both replays of the journal tail.

- Slow calls report how long holder readers wait for the process lock, a processor and shared file results (List 7534).

- The ledger now stores each checkout's identity, run marker and Bash baseline together (List 7478).
  Renaming a Git folder keeps the run. A held check leaves a matching marker in place.
  The board reports unreadable markers and duplicate checkout IDs without stopping other checkouts.
  The pass uses a unique Git ID to recover the run from a damaged install 27 record.
  The repair pass keeps unregistered folders with damaged identity records.
  The first pass migrates up to 32 checkouts in parallel to reduce the time it holds the ledger lock (List 7478).
  After a copy, check each open reservation of a linked checkout.
  Verify that the replacement checkout contains all the work of the reservation, including uncommitted edits.
  If it does, run `cargo-berth resolve <id> --recovered` there.
  If it does not, restore the old checkout.

- Drift can read less history after a branch rewrite. Slow calls report log boundaries and merge times (List 7534).
- Edit hooks can reuse saved history replies from commit hooks. Slow calls report lookup and save results (List 7534).
- Slow calls now show Git gate passes and mark passes still in progress with `"stopped": true` (List 7534).
- Slow calls record pass times, reasons and remote read results (List 7534).
  They show target changes when both commits use the same known proof ref.

- Claims, widening, edit checks and Bash hooks warn when a change can conflict with saved work on a branch without a confirmed cover (List 7315).
- The Bash hook reports foreign holders and local releases for dirty paths in `changed_file_holders`. During an open merge, it lists matching target files separately in `from_target` so a later local edit gets a new check (List 6127).
- `check --accept-held` can skip conflict checks for files that the selected active reservation declares. A local plan hold on a requested file requires the ordinary check.
- Release builds temporarily try to record calls above one second, including quiet Bash hooks.
  The common Git directory holds `cargo-berth/slow-calls.jsonl`.
  It gives step times, Git process times and status reads.
  It times checkout identity work separately and lists up to eight drift logs that took at least 500 ms each.
  When a comparison of committed paths requires Git, `scope_fallbacks` groups the calls by reason.
  Each entry gives the count, total search time, total Git time and longest combined time.
  `slowest_git` names the slowest finished Git operation and gives its time in milliseconds.
  If the new line would increase the file above 8 MiB, the recorder keeps the newest complete lines that fit in 4 MiB.
  It then adds the new line.
  The interactive board, argument errors and calls that end before ledger discovery produce no line.
  A missing directory, a failed write or an interrupted call can prevent a record.
  Debug builds require `CARGO_BERTH_SLOW_CALL_MS` to enable the recorder.
- An open `release` with the status `evidence_revalidated` and the evidence
  `not_integrated` has `pending_paths`: the reserved or accepted files that the
  integration target does not have or can lack. The list is absent if Git cannot compare the files (List 6322).
- Refused `check` and `claim` requests append an `overlap_refused` journal
  record naming the requester, the refused paths and each overlapping holder.
  Recording is best effort and leaves the blocked envelope unchanged if the
  append fails. An older binary cannot replay that record, so every machine
  sharing the repository must run this version before any refusal is recorded.

- Test support exposes `IntegrationRepository::build_main_template` so integration-target fixtures can copy an initialized checkout with committed policy instead of repeating its git and berth setup.

- An optional `default_answer = "first_ready"` key in `.claude/config/berth.toml`, supplied by the main worktree's file, records an answer when an overlap arrives without one. A `claim` that overlaps holders and names no answer records an `--override` answer to every holder of the requested paths, reserves nothing, adds no holder, and reports `answered`; a first-touch edit that overlaps holders records the same answer and proceeds, and its clear `check` payload lists those holders in `answered`. No integration order is recorded and neither lane is held, so whichever checkpoint is ready first merges first. The recorded reason names `default_answer` and `berth.toml`. Unset, an unanswered overlap is refused as before.
- The README states what the edit check covers: only Claude Code's `Edit`, `Write`, and `NotebookEdit` tools. Writes from scripts, Bash commands, and Codex seats are not checked, so berth is advisory for them, and git merges remain the real conflict check.

- An optional `approver` key in `.claude/config/berth.toml` names the absolute worktree path whose session chooses overlap answers; the main worktree's file supplies it whenever that file exists. An overlap refusal tells the approver's own session to choose, and tells every other session to send the overlap to the session in that worktree and record the order it chooses with the claim command. Blocked `claim` and `check` payloads carry `approver: {worktree, caller_is_approver}` when it is set. The engine does not check who records an answer. An empty or relative path is an invalid configuration value.

- A disposable replay checkpoint, `replay-checkpoint.json` in the ledger directory, so a command replays only the journal records appended since it was written. The first command after upgrading replays the whole journal once and writes it; a checkpoint from another build, repository, or journal file, or one whose last record no longer matches the journal, is rebuilt the same way. `init --repair-projection` and `init --reinitialize-after-review` delete it.
- After an upgrade, run `cargo berth init` in each enrolled repository. It verifies or rebuilds `replay-checkpoint.json` for nonempty journals and reports write failures.
- `cargo-berth` compacts `journal.ndjson`: merge extent observations that later observations replace for every reservation they name are removed, automatically once 16 MiB of them accumulate or on `init --compact-journal [--json]`, which reports status `journal_compacted` with a `journal_compaction` payload of the records and bytes removed and remaining. Surviving records are unchanged and in order. The compacted journal replaces the original only when both replay alike; a refused compaction reports `ledger_unreadable` and leaves the journal unchanged, and a failed automatic one leaves `journal-compaction-refused.json`, which holds the next automatic attempt back until 16 MiB more is appended and which `init --repair-projection` deletes. The first command after upgrading a ledger with a large journal compacts it once, in several seconds.
- A present non-trunk integration target's worktree holds a cover reservation against its own target. `target_uncovered` reports a present target with waiting reservations and no current cover at the judged tip.

- Report `target_missing` when an unlanded live reservation's recorded branch disappears; board JSON now includes each row's `target` and a sorted top-level `targets` list.
- Coordinate exclusive file and tree reservations across a Git repository's
  worktrees with a journal of every mutation and disposable projections.
- Record directed integration order, deferred overlaps, explicit override
  answers, checkpoints, release evidence, recovery decisions, and incursions.
- Guard trunk updates with an observe-or-enforce `reference-transaction` hook
  and report post-commit drift without rejecting an existing commit.
- Inspect current coordination state through a terminal board or its frozen
  `board --json` contract.
- Recover from projection loss, corrupt journals after confirmed review,
  orphaned worktrees, rewritten integration evidence, and deferred bypass
  audit records.

- Record each reservation's local integration target from `claim --target`, the claimant branch's `branch.<name>.cargoBerthTarget` setting, or the repository trunk; `init` pins older claims and `retarget` replaces a live target.

- A `PostToolUse` answer that stops the run names each cause in the new field `berth.stop_causes`, for example `incursion` or `scope_overlap`. A front end reads the field and does not search the text. An answer without a stop omits the field (List 6143).

- A `PostToolUse` answer that stops the run and has a new line states all its lines, also those that the reader already received. The agent then finds in that answer which incident stops it. An answer without a new line stays quiet (List 6143).

- `init --compact-journal --json` reports the removed and the remaining records and bytes of each journal operation in the new field `operations`. Each complete compaction plan, automatic or on demand, writes the same counts to `journal-operations.json` in the ledger directory (List 3020).
- `journal-operations.json` has the new field `kept_history`: the kept records and bytes for each rule that keeps history, and the ids of the reservations that keep the most bytes. After the upgrade, a command that can compact makes one new plan if at least 16 MiB are due, also when an older program saved a result. The check for expired history runs at most once per minute, so this can be a later command. A refusal marker prevents this plan until the journal grows by 16 MiB, and a saved result that was not published delays it for at most 10 minutes. An automatic compaction now saves that result before its plan starts. If the command is killed during the plan, the next automatic plan waits 10 minutes, not only until the next check (List 3020).

### Changed

- Hook checks can reuse a slow Git path log for the same commits, paths and settings.
  After a branch moves, the new commit ID selects the corresponding saved reply if one exists.
  In linked worktrees, `gitdir:` and `gitdir/i:` conditions prevent saving and reusing path logs and merge answers.
  An open incursion still blocks the work (List 7534).

- The revised `holder_unread` text for replacement refs, shallow history or grafts can trigger one more alert per folder within 24 hours after upgrade (List 7534).

- The board can compare committed files for stale reservations without starting Git (List 7534).

- Checks can finish sooner when several holders have recent merges. When the shared history search succeeds, checks avoid repeated reads of older target commits (List 7534).

- Linked checkouts share one trunk history walk when Git history permits it. The final merge settings checks run in parallel (List 6127).

- Saved merge answers share paths and lists in `merge-answers-v2.json`. The file keeps up to 4,096 answers within 1 MiB and starts with the old answers (List 7507).

- One `cargo-berth release` ends the reservation when the integration target has the work and the reserved files are clean (List 6851).

- The Bash hook states each folder mismatch and each list of unclaimed files once in 24 hours for each session id and agent id, even across session starts.
  A changed line appears if the agent did not receive that exact line in the last 24 hours. The previous version reads the new record and ignores the extra field (List 7251).

- The Bash hook names commits, changed files and their local claims in the folder warning (List 6158).

- A journal record that holds only facts read from Git and from the journal has no `identity_inputs` now, so the journal grows more slowly. These are the merge extent observations, the evidence checks and the scoped patch checks. Older records stay as they are, and an older program reads the new records (List 3020).

- Work that was released as integrated more than 24 hours ago gives no lost-evidence alert after a trunk rewrite. A board, a reconciliation and the gate do not judge its proof again, so they do less Git work, and compaction can remove it. The alert stays for active and younger work, for work that an unfinished reservation needs, for a loss that the ledger already recorded, and for a commit that `resolve --integrated-as` named (List 6087).

- A `git reset` to an earlier commit of the same work keeps the recorded start of that work, also when the reset undoes a merge. Before, the start moved to the kept commit, and a full drift check did not find an undeclared file in the commits before it (List 6206).

- A drift check removes a file from an active reservation when an earlier drift check added it and the file holds no work: no change in the folder, nothing staged, and no commit since the claim or since the start of the work touches it. The removal needs `HEAD` on the branch that the claim recorded. A file that a claim or `cargo-berth check --path` names, a file with an order, delay or override answer, and the last file always stay. The journal gets one `narrow` record with the list of files for each reservation, and the drift answer has the effect `narrowed`. The Bash hook stays quiet about it. A program from before the record `narrow` cannot read a journal that contains it. So each program that uses the repository must know the record (List 6100).

- A check, a claim, the board and a hook use the saved answer of an earlier `git merge-tree` for the same commits. This includes the check of a merge commit after `git commit`. The answers are in `merge-answers-v2.json` in the ledger directory. A changed Git program, configuration or attribute file starts a new merge. A version that asks Git or reads its answer in a different way also starts a new merge.

- An ordering refusal that cannot verify the predecessor no longer tells the reader to restore missing Git objects when no object is known to be missing. It gives the `release` command that reads the cause and its repair (List 3093).

- The `SessionStart` hook gives the stop of an open incursion only to the worktree that entered the held paths. Before, each session that started or compacted in the repository got it. When no readable worktree holds the entering reservation, each opening session gets a notice without a stop (List 6192).

- `cargo-berth release` returns exit code 0 only when the reservation ended. It returns exit code 8 when the reservation is still open, and exit code 9 when Berth cannot judge the open reservation. Each `release` response states `payload.reservation_state`, and exit code 9 has `payload.cause`. A plain `release` of a reservation that ended before returns exit code 0, or 2 when its target lost the integrated commit. The output contract version is 7.

- `cargo-berth release <id>` ends a reservation with a checkpoint after its worktree is removed, when the target has the saved commit, also through a squash or a rebase. Before, it returned exit code 9. It returns exit code 8 when the target does not have the saved commit or later work of the holder on a reserved file, and it names that work. It returns exit code 9 when Git still lists the worktree or its recorded folder exists. Files without a commit at the last read are named and do not keep the reservation open (List 6218).

- When `cargo-berth release` leaves a reservation open, its message names the branch and the commit that judge it. When a second `release` finds files that differ, the message also gives the reason and the next step. When the trunk has the work, the message explains when to merge the work into the recorded target instead of changing the target. It warns that a change of the target to the trunk followed by release ends file protection for units on the recorded target. If a branch setting selects that target, the message names the setting. The message lists only the files that the reservation holds or accepted, and it gives the number of other files. `pending_paths` in the JSON answer stays complete. A `release` also reads the remote when only the local target has the saved commit and the holder is at that commit. It also does so when the worktree of the holder is removed. It can then end the reservation without an earlier `git fetch`. An uncommitted change to a file of the reservation prevents this read. If the holder worktree still exists, the message asks for a commit first. If that read fails, `release` returns exit code 8. If the command saved no checkpoint, the status is `target_unread`. Otherwise, the answer keeps the status of the saved checkpoint. The message still names the push even if a read of another target succeeds. With `CARGO_BERTH_NO_REMOTE_READ=1` it reads no remote, and the status stays `outstanding`. Before, the message listed all files without the branch and the reason (List 6298).
- When the next `release` can move a reservation to its rewritten commits, an answer with the status `outstanding` or the evidence `not_integrated` no longer adds the usual `integrate`, `resolve --integrated-as` and `release --abandon` commands. With `not_integrated`, the message also omits them when a notice asks for a commit or names the branch that has the work. The notice gives the next step, and the message still names the pending files (List 6298).

- The `PostToolUse` hook ends early when nothing changed since its last quiet answer to the same reader. It then loads no saved reservation state. A change of the journal, a branch, the policy, the program or a dirty file starts the complete check again. The check also runs at least one time in five minutes and in each case of doubt. Only a completed check that tells the reader nothing new, or a repeated `session_worktree_mismatch`, starts this state. An open incursion that the reader was told does not prevent it. The early answer gives the `foreign_held_files` list of the last check. The hook can report a write in another worktree up to five minutes late (List 6127).

- One check reads at most eight holder worktrees at the same time. Before, it started one thread for each holder, and each thread held the Git index of its worktree. In a test repository with 20 holders, the private memory of a Bash hook decreased from 120 MB to 57 MB, and its time increased from 0.26 s to 0.38 s (List 6127).

- An ancestor set of a commit holds one bit for each commit of the loaded history, not a copy of each commit id. This reduces the memory of a command in a repository with many worktrees (List 6127).

- A Bash hook that states an incursion also states each other open incident of its worktree that the reader did not receive. Before, an incident stayed unstated when the hook could not verify it and the agent then entered another file (List 6127).

- A Bash hook states at most five earlier open incidents in one answer, and then the number of the others. It does not state an incident again when a later commit contains the same files. A check that compared no files, because a Git operation started, does not start the quiet state (List 6127).

- A Bash hook discards its file baseline also while another hook holds it. Before, a busy lock kept the baseline, and the next Bash call did not check the same files again (List 6127).

- Drift compares this worktree only with the holders that protect a changed file. Before, it compared the branch of each live holder, and each comparison could wait for a Git process. The answers stay the same, with one exception: when Git cannot compare an unrelated holder, the Bash hook now still gives the `foreign_held_files` list. Before, it left the list out. A `widen` record can also name a different authorization, `existing_answers_cover_every_overlap` and not `no_conflict`. This changes no permission. `drift` and the Bash hook are faster in a repository with many holders (List 6127).

- The Bash hook and the cheap `drift` read the status of another worktree only for the files that they judge: the changed and dirty files of their own worktree and the files that active reservations hold. Before, they read the complete status of each holder worktree. This applies while the recorded merge extent of the holder is current: the same HEAD, the same target commit, the same reservations and the same share for each reservation. In all other cases they read the complete status as before. A changed file of another worktree that they do not judge is recorded later, by the next command with a complete read: the board, `claim`, `release`, the merge gate or `drift --full`. The complete read stays when another worktree reserves a folder, when it is cheaper than the read of the judged files and for a file system that ignores letter case (List 6127).

- A Bash hook or a cheap `drift` judges the file of a claim that another process adds during the call. Before, it used the claims from the start of the call. When a worktree had changed the claimed file, the next edit of that file in the claiming worktree was then not refused. A file that many reservations hold now counts one time for the limits of the status read (List 6127).

- Drift reads the path history of a branch only from the start of the oldest reservation that it judges. Before, it read the complete history of the repository, up to two times in one call. The answers stay the same. Drift still reads the complete history when the limit needs more than 500 commit names. After an amend or a rebase, the read that finds the files of a phase has no limit until the reservations with an old start are released. A commit subject that is not UTF-8 now stops drift only when the commit is in the part that drift reads. `drift` and the Bash hook are faster after a merge and when committed work enters a foreign reservation (List 6127).

- Drift reads the checkpoints of all released siblings with one history walk. Before, each released sibling started its own walk (List 6127).

- When a Bash hook compares dirty files with the committed work of other worktrees and a branch has a merge commit, the comparisons share one read of the complete history. Before, each such comparison read it again. The fast search before that read is not shared. It can still read a long linear history for each holder. The answers stay the same (List 6127).

- If a Bash hook records an incursion and then cannot verify the current incursions, it also states the other results of the check, for example an added claim. The next Bash call checks the same files again. Before, the hook stated only the stop (List 6127).

- A Bash hook states the release and maintenance notices of its second reconciliation also when the first reconciliation had such a notice. Before, it lost them (List 6127).

- When new records name finished work of another worktree, for example after a move of the main branch, each Bash hook loads the saved state two times. The next ordinary command, for example `board` or `claim`, now writes the saved state again if it has at least 256 new records or 256 KiB. Each later Bash hook then loads it one time. Before, this continued until the journal had grown by about a seventh of the saved state. No hook does this write (List 6127).

- A drift call keeps one journal replay for its reconciliation and classification. A manual or post-commit `drift` decodes the complete checkpoint once. A Bash hook decodes only the parts that it needs, and the rest on request. Each then reads only new journal records. A replaced or shorter journal causes a complete read. Only a first-touch claim still loads the complete ledger again. The drift call frees its replay before that claim (List 6127).

- After a new incursion, a Bash hook checks the current incursions from the live state and the history of its own worktree. It does not build the board. A fault that only the board can find does not hide the incursion. Each board command still reports that fault (List 6127).

- Reconciliation does not copy the replay when it has no record to append. Only the board and the merge gate calculate integration constraints. If a Git fact for these constraints is absent, only these two stop (List 6127).

- A Bash hook first reads the live state and the history of its own worktree. It loads more history or the complete state when an answer needs it. This reduces its memory and time in a repository with a long history (List 6127).

- After an update, one process rebuilds the saved state. Until a usable saved state exists, Bash hooks end without a check, and the next Bash call checks again. A Bash hook that already changed the ledger waits at most 20 seconds. If it cannot finish, it states that. If cargo-berth cannot store its saved state, a Bash hook that ends without a check states that also. An edit waits at most 20 seconds for that process. Then cargo-berth refuses the edit and asks you to try again (List 6127).

- `drift` uses less memory, because copies of the coordination state share their reservations. The hooks and `drift` leave journal compaction to the next ordinary command (List 6127).

- A commit in another worktree during a check does not end its reservation. Before, the check could combine the HEAD from before the commit with the clean files from after it, and then release a reservation with unmerged work. Now the check reads each HEAD again after the files. If a HEAD changed, the reservation, its orders and its last extent stay, and the next command reads the worktree again (List 6191).

- A reservation with a removed worktree does not end while its claim branch has unmerged paths. Before, it ended when the last observation found no work, also if a later commit was on the branch. Now the branch keeps its paths protected, and the alert names the commands that end the reservation (List 6191). If the branch is removed, the last recorded head takes its place (List 5687).

- `sequence` records no order if it did not observe both reservations. `release` refuses a reservation that the repository observation does not contain. Before, it skipped the check of the target branch (List 6127).

- Automatic journal compaction starts only when it can free at least 16 MiB. The count includes superseded merge extent observations and the records of finished reservations older than 24 hours. It leaves out records with no single owner, for example overlap refusals. After a plan or a rewrite, the next plan waits until the count grows by 16 MiB. A rewrite waits at most 250 ms for the ledger lock. It includes records that other commands add during the rewrite, unless one of them names a removed reservation. A compaction that cannot publish its rewrite tries again after 10 minutes, not at the next command. Before, one expired reservation of a few kilobytes started a rewrite of the complete journal, up to once per minute, and the command that wrote the record waited for it. Finished history older than 24 hours now stays in the journal and on the board until 16 MiB can go. `init --compact-journal` still removes all that it can. The first command after an upgrade replays the complete journal once (List 6087).

- Journal compaction uses less memory. It reads the journal one record at a time, keeps only small facts of each record, and frees the first replay before it writes the checkpoint. With a journal of 300 MB, `init --compact-journal` holds the ledger lock for about 0.01 s and not about 0.1 s. It releases the lock while it waits for a checkpoint writer, and it does not repeat a rewrite under the lock for a record that another command was writing. An automatic compaction holds the lock for longer than before, about 0.3 s and not about 0.17 s. The replay checkpoint is now synced to the disk before it replaces the old one, so a power loss cannot leave a damaged checkpoint (List 6127).

- A session finds its reservation when its claim command was ended after the journal record and before the session index was written, for example at a time limit. cargo-berth reads the journal records that the session index does not hold yet. When these records reach 64 KiB, the reader saves the index, so the next commands and hooks do not read them again (List 6180).

- Before `board`, `claim` or `release` ends a reservation as merged, it fetches the upstream of the target branch. All remote reads in a pass share a limit of 5 seconds. A `release` can make two passes. Reads never wait for a password. A failed fetch keeps the reservation open. The `release` command gives the reason and returns exit code 8. If the command saved no checkpoint, the status is `target_unread`. Otherwise, the answer keeps the status of the saved checkpoint. A branch with no upstream keeps the local answer with a line that says so. A refused `check` or `claim` says when a merge is only in the local target branch. `CARGO_BERTH_NO_REMOTE_READ=1` stops all remote reads. A remote branch without a fetch refspec counts as an upstream. A reservation whose holder went to a different branch stays open until the target has the work of the claim branch, and other worktrees cannot edit those files before that. `release` then makes the checkpoint at the tip of the claim branch. If the new branch also has unmerged commits, the work of both branches stays protected, and the checkpoint is at the current commit or, when the claim branch has all the unmerged paths, at its tip. If the worktree is removed, `release` and `resolve --integrated-as` need the commits of both branches on the target. The `key` of the merge extent names the claim branch work in the new optional field `left_branch`. The first command after an upgrade replays the complete journal once (List 5687).

- Reconciliation skips a journal record when only the trunk advances and the same ancestry proof still covers a released reservation.

- Diagnostics identify failed reads, journal operations, invalid claims and proposed ordering cycles.
  Release messages describe the outcome.
  Commit and reference lookups name the directory. Checkpoint command failures include the Git command and its directory.
  Replay hooks identify the journal, reason and subject.

- Checkpoint, recovery, and forced integration refusals now name the failed
  operation and its inputs in the JSON `message` value. Reconciliation and
  resnapshot report failed evidence reads on stderr. Git diagnostics redact each
  URL in Git stderr, including URLs in comma-separated lists. For `ssh`,
  `git+ssh`, `ssh+git`, and `user@host:path`, they redact only passwords.
  For all other URL schemes, they redact all user-info. They then limit
  stderr to 1,024 bytes, including the truncation marker.
- Edit and post-tool-use hook refusals name the path and the filesystem error.
  The installed post-commit hook names the executable and its exit status when
  available. Ledger, gate, and worktree errors name the affected paths, IDs,
  or repository. A failed bypass audit reports why neither write succeeded.
- Board JSON `merge_extent.failure` names the integration target, holder worktree,
  or commits involved in the failure. The journal keeps the same text.
  After an upgrade, reconciliation records the changed merge extent once for
  each reservation that still stores the previous failure text.

- Ambiguous edit refusals list the sessions mapped to each candidate phase reservation, so the director can select its phase without a lookup.
- Incomplete overlap answers name the holders left unanswered and print the complete claim to retry; mixed ordering flags leave the remaining direction to choose, and overrides explain how to narrow the scopes.
- Blocked `check` and `claim` messages name each holder's coordination run beside its reservation id, making the holder distinct from the requester.
- A repeated named `claim --before` or `--after` refuses an existing ordering edge without changing the journal or session mapping, preserving readable coordination state.
- `claim --reservation <id>` directs overlap answers and added scopes to that active phase reservation, preserving its target and baseline and publishing its session mapping. Deferrals and all-held answers record without acquiring paths; `--replace` leaves sibling ordering edges alone, sibling-held paths are reported, and widening needs no new reservation slot.
- Parallel phase checks name sibling-held paths and their reservations in `acquisition.already_held` while reserving only the free paths.
- A new phase check at the reservation limit reports `reservation_limit_reached` with the configured maximum instead of `invalid_input`.
- A phase checkpoint leaves a released sibling's completed checkpoint paths alone while still acquiring new edits.
- `check` under a new harness session opens its own reservation in the same run, keeping parallel phases separate. It reserves only paths no active sibling holds; mapped sessions keep their reservation, and a check without a usable session still joins the run's sole active reservation.
- A fresh session checking paths active siblings already hold reports `left_unmapped` for its session mapping: the session stays unmapped, so a later bare check under it can open new work.
- The post-tool-use hook widens a reservation only when it is the run's sole active reservation in the worktree. With several active phases, unheld changed paths report the candidate reservations instead of joining the hook session's mapped phase; explicit drift and post-commit drift retain session attribution.
- `GIT_CEILING_DIRECTORIES` is read as git reads it: entries after an empty entry are used as given, without resolving symlinks, and an absolute entry that cannot be resolved is kept as given instead of being dropped.
- The `PostToolUse` hook now states a routine outcome in one line naming the paths and the reservation, the same line to the user (`systemMessage`) and the session (`additionalContext`): `cargo-berth reserved <paths> for this worktree (new reservation <id>)` for a first touch and `cargo-berth added <paths> to reservation <id>` for a widening. It no longer says "widened this worktree reservation footprint" for a first touch or for alert-only output; an alert is named by its own one-line summary. Stops and lost integration evidence keep their headings.
- `sequence <first> <then> --why <text>` orders any two live reservations. A pending deferral between them is resolved as before; without one, an `Override` answer, including one that `default_answer = "first_ready"` recorded, or no answer at all, still yields an ordering edge, recorded as a new `sequence` journal record with `declaration: "sequence"`. The edge covers the override answer's shared scopes, or the predecessor's reserved scopes when no answer joins the pair, and holds `<then>`'s trunk update until `<first>` integrates or is released. An ended endpoint that no pending deferral joins is refused as `invalid_input` with reason `terminal_endpoint`; the `missing_deferral` status no longer occurs.
- A `--defer` answer reserves nothing and adds no holder: `claim --defer` appends an `answer` record against the acting run's oldest active reservation, when one exists, and the ordering graph holds that reservation against each blocker. `--defer` may repeat, so one claim answers every holder of a path.
- `--before` and `--after` may repeat, once per holder, and mix in one claim, such as `--after <merged-holder> --before <in-flight-holder>`. A claim naming every holder of a path records one ordering edge against each holder, in the direction its own flag chose, in one `claim` record whose authorization kind is `sequence_per_holder`, with one `{ blocker, direction, edge_id }` entry per holder; a claim naming one holder still records `sequence`. A holder named by both `--before` and `--after` is refused as `invalid_input`; `--defer` and `--override` still exclude every other answer. Still refused as `blocked_by_overlap` at exit 1: an answer that leaves a holder unnamed or names a reservation that does not conflict, such as a holder already released, and `--override` while several holders conflict. The overlap refusal's answer menu says to repeat the flag once per holder and that `--before` and `--after` mix.
- A `--before` or `--after` answer that orders a holder opposite to a live edge between that holder and an earlier reservation of the same run and worktree is refused at exit 1 with the new status `contradicts_live_ordering`, whose payload names each `{ reservation_id, edge_id, holder }` and whose `blocked_by` names the earlier reservations; it records nothing. `claim --replace` overturns the earlier order: the `sequence` or `sequence_per_holder` authorization carries `replaced` with those entries, and replay retires each named edge before adding the claim's own, in one record. The earlier reservation stays live. `--replace` with nothing to overturn is refused as `invalid_input`, and it requires `--before` or `--after`. The board marks the earlier answer's consequence `replaced` with the reservation that retired it, and lists `replaced` on the new answer. Without `--reservation`, the same direction again still records a second edge.
- `release` on integrated work releases it instead of moving its checkpoint; unintegrated work still moves to the holder's HEAD. Release journal entries record an optional `source` (`command` or `reconciliation`).

- **Breaking:** an overlap answer records in one invocation. `claim <paths> --before|--after|--defer|--override <holder> --overlap-why "<reason>"` appends at exit 0 with the ordinary `claimed` envelope when the named holder is the only conflict under the ledger lock, and is refused as `blocked_by_overlap` at exit 1 when any other holder also conflicts. The `--proposal` flag, the `needs_user_authorization` status, exit code `3`, and the proposal payload are removed; `output_contract_version` is 5. The blocked-edit guidance no longer asks for a separate approval step: it says who chooses the answer.

- An `INTEGRATION EVIDENCE LOST` notice tells the reader to inspect `cargo-berth board --reservation <id> --json` for the reservation it names, where it pointed at the whole `cargo-berth board --json`.
- The `reference-transaction` trunk gate in observe-only mode states one line per gated target update, naming the ref and how many entering reservations enforcing mode would refuse it for and pointing at `cargo-berth board`, in place of a full refusal for each held reservation. In enforce mode each refusal counts scopes where it listed every path, and the reconciliation alerts follow the refusals once instead of after each one. `cargo-berth integrate` still lists the paths.
- An overlap refusal is shorter. The edit refusal `hook pre-tool-use` prints names each holder on one line with its reservation id, branch and last activity, adding its shared scopes only when they differ from the requested ones; the envelope payload keeps the other holder facts. The answer menu, which a refused edit and a refused `claim` share, states each answer on one numbered line with its exact command and consequence, and drops the paragraph that repeated which answers add an ordering edge. Every answer, command and rule is unchanged.
- `cargo-berth board --json` no longer repeats the complete board as a pretty-printed block in `presentation` beside `payload`, which carries the same data; that copy made up most of the response. The presentation states only the board's notices. A text-format `board` response, which prints only its message and alerts, no longer builds that report either.
- `hook session-start` no longer publishes the complete board report, which ran to megabytes of mostly resolved history. After its notices it states one overview block: the entry counts of the non-empty `Ready now`, `Waiting` and `Unresolved overlaps` sections, one line with its instruction for each entry naming a reservation the invoking worktree holds, and the commands that read the rest. A board with no notices and none of those entries states nothing.
- `hook post-tool-use` states each notice line once to each reader, a reader being the payload's `session_id` and `agent_id` (none for the main agent). A line already stated to that reader is dropped, an answer with nothing new is silent, and a line with new facts is stated. `hook session-start` resets the main agent's record and removes records unwritten for 7 days. An exhausted ledger-lock deadline after Bash is now silent instead of asking the reader to retry a command it never ran; the next Bash call's drift covers the change.
- The managed `reference-transaction` hook decides with shell builtins alone: a transaction `cargo-berth` has no use for starts no helper process (a `prepared` run still probes the trunk ref with `git show-ref`), where each run used to start `mktemp`, `cat`, `grep`, `awk` and `rm`. An existing repository needs no `cargo berth init`: the first ref transaction the previous hook sends to `cargo-berth` replaces it with the current one, as the first one after any later hook change will. A hook without the managed marker is never rewritten.
- Reconciliation journals one `holder_merge_extent_observed` record per holder checkout's changed merge extent, listing each reservation it applies to, instead of one `merge_extent_observed` record per reservation. A holder with many outstanding reservations no longer repeats the same extent in each record; journals holding `merge_extent_observed` records still replay unchanged.
- Board `journal_byte_offset` can decrease after a journal compaction; order responses by `generation`. `reservation_revision` no longer counts merge extent observations.
- Hook and command cost no longer grows with journal length. Replay decodes each record once, folding reservation state as it goes and keeping only the records ordering, answers, enrollment, permits, the gate decision, and the bypass audit read; an append advances the held replay over the appended bytes instead of reading the journal again. On a 69.6 MB journal the post-tool-use hook drops from 1.43 s to 0.10 s, the same as on a 58.7 MB journal.
- The reference-transaction gate and `integrate` hold every live integration target to the ordering rules. Run `cargo-berth init` again to install the new hook and publish `gate-targets`.

- Ordering edges between reservations with the same target are judged at that target; edges across targets are judged at the repository trunk. The trunk gate holds an update that brings in a successor still held by a cross-target edge.

- Direct `release` leaves a reservation outstanding when its present target is uncovered; explicit `resolve --integrated-as` remains available. Containment judges each lane at its acting target, so a lane does not collide with that target's cover while work from `main` does.

- `release`, `resolve --integrated-as`, drift attribution, and rebase re-anchoring judge a reservation at its recorded target; malformed `--target` now names why it is not a local branch.

- Reconcile judges each reservation at its recorded target. A lane releases when it reaches its integration branch, and its merge extent holds only its own work.

- A linked worktree's `trunk` key no longer affects judgement; only the main worktree's key defines the repository trunk when its configuration exists.

- Release, lost-evidence, orphan, first-touch, edge-rewrite, and `resolve --integrated-as` text names the reservation's integration target instead of trunk, since that branch judges the work; the `--integrated-as` value is shown as `<TARGET_OID>`.

- `board --json` replaces `recorded_overlap_answers` with `live_overlap_answers` and `released_overlap_answer_count`. The list holds only answers to an overlap with another reservation (`enrollment`, `sequence`, `defer`, `override`, `ordering_created_from_deferral`) recorded by a reservation that is still active or outstanding; a released reservation's answers are only counted. A widen onto paths no other reservation holds, or whose overlaps earlier answers already cover, is scope growth and no longer appears as an answer, so the `widen_without_foreign_overlap` and `existing_answers_cover_every_overlap` board entries are gone. The journal keeps every answer record. `output_contract_version` is now 3.

- A released reservation's `merge_extent` in `board --json` and `board --reservation <id> --json` is `{"status": "released", "at_release": <extent>}`, so the extent last observed before release no longer reads as live protection. The single-reservation text labels it `Merge extent at release (not blocking)`. Active and outstanding rows are unchanged.

### Fixed

- Linked worktrees now use all settings from the main worktree when its configuration file exists. A stale limit or a damaged linked file no longer blocks claims or first edits (List 7581).
- After a squash, a local edit to a regular file that only the target changed no longer keeps the last stale reservation open. The board explains why a reservation stays open and how to end it (List 7343).
- The stale scan keeps the last reservation for a checkout and target while the target lacks committed changes outside the reserved files (List 7343).
- Bash hooks reuse saved orphan comparisons when both tips and the merge settings match (List 7315).
- Saved work checks compare active files with the phase start before they compare them with HEAD.
  With certain settings, they save the empty answer when HEAD contains the target tip.
  All holders share one reader. The check writes the repository record once for all new caller alerts.
- Live holders check history before reading merge settings and save only merge results.
- Active holders warn for each uncovered file even after another reservation, unrelated changes or a later target commit.
- A phase start match suppresses a warning only for equal present entries. A rename on main can still give a warning.
- Drift leaves hidden unread holder alerts for the next edit or claim.
- In `check`, each saved work warning from a successful comparison uses the short presentation summary. This includes `check --json`.
  The detail names the target branch. An edit keeps the short summary when the check transfers a hold.
- File warnings report that cargo-berth could not confirm a cover. Each matching active reservation can give a warning.
  The Bash hook keeps the heading of an earlier notice.
  Otherwise, a file warning gives the saved work heading even when a failed comparison comes first.
- Cleanup removes stale temporary files from interrupted slow call replacements.
- `slowest_git` counts only request times for each object reader, merge batch and prepared `git update-ref --stdin` transaction.
  `git_ms` still includes idle time.

- Edit notices give no permission decision, even with `CARGO_BERTH_BYPASS=1` (List 7368).
  The user sees each distinct summary once. Saved work warnings record only named files.
- Automatic orphan retirement and plain `release` wait for a cover at the judged target tip (List 7124).
  The board explains how to restore the cover. The stale scan also checks accepted files.
  A release keeps the diagnostic when a reservation ends between passes. It removes that reservation from the alerts.
  `release` creates no retention ref for a missing protected commit, even when Git reports another missing commit first.
- `check --accept-held` reads the inputs again if the journal length changes during the early check, including when the selection is ineligible (List 7124).
- The Bash holder report uses the repository rule for letter case, including during an open merge (List 7124).

- `release` now distinguishes checkpoint differences from the later integration check (List 7124).
  It reports the latest comparison and the release notices from both passes.
  It reports a successful end after a checkpoint in the same command.

- A stale reservation stays open when its uncovered target has changes in the reserved files that the trunk lacks (List 7124).
  Without a registered checkout, the board keeps the `target_uncovered` alert. The cover protects the files when it exists.

- When `release` confirms a missing saved commit, it names the commit and keeps the reservation open (List 7124).
  It creates no ref for the missing commit.
  A live holder with pending files gets exit 8 if Git can read the selected branch tip.
  An unreadable tip or no pending files gives exit 9 with `object_missing` and `object_unknown`.
  A corrupt target ref can stop the earlier branch lookup with exit 4.

- When Git loses a saved predecessor commit after a negative integration check, the board now asks the user to repair the object. The merge gate gives the `release` command that checks the cause (List 6851).

- The journal opens again after one pass releases an old reservation as `unchanged_scopes` and saves
  a comparison of its successor (List 3093). Such a release cancels the orders that wait for the reservation,
  so `cargo-berth` now writes no comparison for them and ignores a saved one.

- The Bash hook now reports a new write to a held file when no drift fingerprint exists, for example after a collision removes it (List 6826).

- The Bash hook claims a file again when a shell command rewrites it after `release --keep-work` or `release --abandon` (List 6817).
  The hook widens the only active claim of the acting run in this worktree.
  With two or more eligible claims, it reports `attribution_required` once and widens none.
  It never widens a claim of another run.
  A direct `drift` keeps known contents for the Bash comparison.
  A failure before comparison keeps the baseline so the next check finds the write.
  If another worktree holds the file, the hook reports the collision.

- Drift skips free untracked files that vanish before the final check (List 6738).
  The Bash hook now reports incursions when a file disappears between Git status reads.
  It detects a repeated edit when the file became clean between those reads.
  If a baseline update fails, drift discards the baseline so an identical write stays visible.
- `drift --full` no longer adds a file to the reservation of a unit when the unit takes a commit of another unit by fast-forward and that unit still reserves the file. Before, two open reservations then held the same file (List 6690).

- After a two-parent merge, the first `drift --full` can accept an undeclared file that matches the version from an ordinary new holder.
  Before, drift reported a collision for such a file.
  One live or protected tip must account for the commits and the file version, even through a nested merge.
  A merge that combines changes from the holder and the target or another unit can still cause a false collision.
  A holder can also cause a false stop if it rewrites its branch, or merges the target or the unit's work before drift.
  A fast-forward, rebase, cherry-pick or squash of unrecorded work still causes a collision for an ordinary new holder.
  In the target checkout, drift checks covers separately (List 6690).

- When Git cannot read the target commit, comparisons can only add protection (List 6722). Usually the upstream ref is absent.
  Without a recorded trunk commit or local target tip, cargo-berth can miss later changes.
  A comparison with only the local tip misses holder commits already on that tip.
  Even a stacked checkout can lose access to an inherited file.
  Older programs ignore `kept` and can permit an edit of a kept file.
  When the target returns, they can mark a removed holder's reservation as integrated.
  The current program replays that record.
  Older programs can also record the extent again without `kept`.
  The current program then loses the check that protects this earlier work.
  The next pass that can read both target and holder removes excess protection.
  To keep surviving work, run `resolve <id> --recovered` from a replacement worktree that contains this work.
  To end protection earlier, use `release <id> --keep-work --why <reason>` or `release <id> --abandon --why <reason>`.
  For a confirmed orphan, use `resolve <id> --retire-orphan --why <reason>`.
  Alternatively, `retarget <id> --target <branch>` selects a readable target for the next pass.

- A failed Git read could hide an overlap. cargo-berth now reports the failure and withholds files it cannot safely reserve. It checks unresolved committed files again without blocking other reservations (List 6704).

- `drift --full` no longer lists a file as unreserved when a unit merges an earlier commit from another unit that still reserves the file. The message still names files that no open reservation declares (List 6683).

- cargo-berth now keeps the saved copy of a commit if a file or folder move on the target hides a missing change. Before, it could remove the last saved copy of a commit although a part of the change was on no target commit (List 6663).

- `check`, `claim` and the edit hook no longer block a file that is equal to the target when another worktree has an open merge of a branch that contains the target. Before, each file of such a merge counted as work of that worktree until the merge was committed. A conflict, a manual edit and each file that is not equal to the target still count as work (List 6585).

- A Git command that only stopped, for example after SIGSTOP, now ends with the timeout error at its time limit. Before, on macOS, `cargo-berth` waited for the stopped command with no time limit. On macOS, `cargo-berth` now checks every 1 ms whether a Git command has ended. With the usual limit of 30 s, this gives approximately 30,000 checks at most (List 6387).

- If a status must read the content of a file that uses a filter driver, for example `git-lfs`, Git now reads the status with a time limit. Before, `cargo-berth` started the driver itself and waited for it with no time limit (List 6409). If a filter driver is configured and the attributes of such a file are not readable, Git also reads the status. A drift check removes no file from a reservation while the attributes of one of the files to remove are not readable. Two limits stay. A file that selects a configured driver, or its attribute, can change after the check and before `cargo-berth` reads the status. `cargo-berth` can then start the driver itself, and that wait has no time limit. If a file with a driver was written in the same second as the Git index, each status of the file starts Git and the driver until another Git command updates the index.

- A stopped Git command can now remove its lock files when its time limit ends. Before, `cargo-berth` killed the stopped command, and a lock file could stay in the repository (List 6409).

- A failed `git merge-tree` command now ends with its exit status when a different process keeps its error output open. Before, `cargo-berth` waited for that process with no time limit (List 6409).

- `cargo-berth` no longer uses the commit and the branch of an old worktree entry when two entries in `.git/worktrees` have the same path. It now reads the branch from the worktree itself, and the commit from this branch or from a detached `HEAD` (List 6409).

- `cargo-berth init` now names each worktree entry that an unfinished removal left in `.git/worktrees` with a name that is not valid in a Git reference. While such an entry exists, each command that reads the worktree list starts at least one more Git command. The report has the reason `unavailable` and tells how to remove the entry. It also names a removal in progress, so the text tells you to make sure that no removal runs before you run `git worktree prune` (List 6409).

- When `release` cannot confirm that the holder is absent, its text no longer tells you to run `git worktree prune` or `git worktree remove` without a check. When two entries have the same path, `git worktree prune` can remove the entry in use. The text now tells you to run `git worktree prune --dry-run --verbose` first, and what to do when it names an entry in use. It also tells you to make sure that no worktree removal is in progress before you run `git worktree prune` (List 6409).

- `check`, `claim` and the edit hook no longer permit a change without a statement when `cargo-berth` could not read a worktree with a reservation, or when that worktree got a commit during the complete read. These commands read the requested files of that worktree one more time. If one of these files has work there, or the worktree moved again, the answer is `holder_unread` with exit code 6. If the worktree stays unreadable, a file that it reserved gives the same answer. This also applies when your branch already contains earlier work of that worktree in the file. For another file the change is permitted, and the new alert `holder_unread` names the folder and the error. The edit hook gives the alert to the agent. The repository gets this alert one time in 24 hours for each folder and error. The short check before the first edit of a worktree also reads the `HEAD` of each other worktree with a reservation a second time. If one of them moved, `cargo-berth` makes the complete read (List 6465).

- The gate no longer reads the full history of a branch as new commits when Git gives the hook no old commit. Git does this for `git update-ref` without an old value, `git branch -f` and `git checkout -B`. The gate now reads the present commit of the branch. Before, it could refuse the update, or give a wrong warning, because of a reservation whose work the branch already has (List 6503).

- `cargo-berth` now reads a full ref name such as `refs/heads/topic` only as that exact ref. Before, if the branch `topic` did not exist, a branch with the full name `refs/heads/refs/heads/topic` could supply its commit. Then the gate could permit a new branch that contains held work, and a read of the target could use the history of the wrong branch (List 6503).

- When `cargo-berth drift --json` reports an incursion, its `presentation` now also names a changed file that more than one reservation can own. The board alert for a target without a worktree, and the board line for a remote that Git cannot read, now name the next command (List 6441).

- A refused `check`, `claim` or edit no longer tells you to push the target branch when the holder is still at the commit where its claim started, or when a requested file that the reservation blocks has an uncommitted change. The text is also absent when the current commit of a checkpointed holder is a later commit on top of its checkpoint, and the local target branch does not contain that commit. Before, you could get this text although a push did not free the files. The refusal text for an unconfirmed merge now also names the configured remote in `git fetch`. Before, a remote name with a slash was cut, and a copy in a different ref folder gave the name of the folder (List 6278).

- An automatic compaction no longer stores the counts of a discarded journal in `journal-operations.json` after `init --reinitialize-after-review` (List 3020).

- When reservations of one worktree have the same start, `release` of the last one no longer waits for later commits of the others. Its protected tip is now its own last commit, also when the target already has that commit. A reservation without a commit does not wait for the others. A commit of the reservation that is not on the target still keeps it open. When the target branch is missing and another reservation has a later commit, `release` now refuses. The text names the missing branch and the `cargo-berth retarget` command (List 6282).

- A second `release` now protects new commits of a reservation when reservations of one worktree have the same start. Before, the old protected tip could stay when another reservation held a file of the later commits. It also protects the first commit of a reservation whose first `release` had only uncommitted files (List 6282).

- An empty commit (`git commit --allow-empty`) no longer stops `release` when reservations of one worktree have the same start. Before, the refusal said that the changed paths do not identify one owner. A merge without a file change still stops `release` when one merged commit is not on the target, and the text now names this cause. This is also true for a merge of more than two parents. A submodule change counts as a file change, also when the Git configuration hides it. This is also true for the comparison of released work with the target (List 6282).

- When `release` refuses a commit that also changes a file of other reservations with the same start, it now names each reservation that holds the file. Before, it named only one (List 6282).

- When a reservation that ended stops `release`, the text now gives the true cause and a next command. The causes are: the work is not on the target, berth recorded no commit, Git does not have the commit, or Git failed. Before, the text always said that the work is not on the target (List 6282).

- `release` no longer refuses the first checkpoint of a unit because of a file that the unit committed without a reservation. The commit must be on the unit's own line after the claim, and no other unit can own the file. When the release compares the files with the reservations of the unit, its text names each such file. It names no file for a unit that is alone in its worktree, or when it only excludes the work of an earlier reservation. The text also names each other open reservation that holds the file; that reservation does not change. The release still refuses the file when another unit has an open reservation in the same worktree that can hold later work. It also refuses the file when a reservation of another unit ended after the claim and its work is not on the target of this release. The release still refuses the commits that a merge commit brought from a branch that is not on the target. After a fast-forward or a reset to another branch, the commits of that branch count as commits of the unit, because Git does not show who made them. The refusal names each reservation that can own the work. `drift` now names the files that earlier commits changed and that no reservation holds; its exit code does not change. The text of `drift` for a check without a new result no longer says that no changed path is outside the reservation, because that was not always true. The text of `drift` no longer says that it found no new problem before it refuses a second run (List 6233).

- `release` no longer refuses with "Cannot prove a separate checkpoint" for the files that a merge of the target brought, when two reservations of one worktree have the same start. Before, each file of the target needed a reservation. Now only a file that differs from Git's own merge needs one. A merge of a branch that is not on the target still needs an owner for each file (List 6158).

- A command no longer waits without a limit for a process that Git started outside its process group and that holds an output pipe open. The read of the output ends at the time limit of the command, and the error names the command and the held pipe (List 5687).

- A command no longer fails with "could not read worktree HEAD" while another program removes a worktree. The removal can give the folder in `.git/worktrees` a temporary name. That name can be an invalid Git reference name, for example when it starts with a dot. `cargo-berth` now asks Git for the list of worktrees in that case (List 6402).

- An unreadable linked worktree HEAD could stop checks and releases in other worktrees. Git now lists the worktrees. A notice names the holder, which keeps its protection. Another worktree can take its first checkpoint if no unlanded commit changed a path the live holder reserved. The holder's own `release` still refuses. An unreadable main HEAD still stops the command (List 6530).

- Calls from different worktrees now record the same evidence status for released work that has no proof on the target. Before, a call that did not ask Git for the target commit of the checkpoint recorded `object_unknown`, and the next call recorded `not_integrated` again. Each of these records ended the quiet answer of the other sessions (List 6127).

- A command no longer stops with "projection is ahead of the journal" when other commands compact the journal three times during its read. It reads the new journal again (List 6127).

- Each read of a journal that a different command replaces stops after 32 attempts. Before, two limits were nested, so some commands could try 1024 times (List 6282).

- The gate refuses an update that brings the released work of a successor without its predecessor when the two have different targets and the predecessor is not on the trunk. Before, the order counted as fulfilled when the `HEAD` of the successor's worktree contained the predecessor, also when the commit that landed did not. An update that brings only an earlier released commit of the successor is also refused. A squash or a different rewrite of the predecessor on its own target counts as the predecessor. A squash or a rebase of that target on the trunk does not count, because no record names the new commits. The order can thus hold although the trunk has the work. The refusal and the board line name the step that works. Merge the target of the predecessor and the target of the successor into the successor's worktree, and land its `HEAD`. This also lands the newer commits of the predecessor's target (List 6282, List 6407).

- A refusal for an order between two targets names the check that failed: the predecessor, the `HEAD` of the successor's worktree, a worktree that is missing or that Berth cannot verify, or a branch. It gives `cargo-berth release <predecessor>` only for the predecessor. The board instruction names the same check. The JSON value stays `object_unknown` (List 6282).

- A `session_worktree_mismatch` refusal says when Berth could not check the changed files or the commits of the worktree (List 6282).

- An incursion notice for a reservation in a locked worktree says that the worktree is locked. Before, it said that no readable worktree holds the reservation (List 6282).

- `release` no longer answers `integrated` for a commit that is not on the target when two reservations of one worktree have the same start and hold the same file. Before, a commit that fit the later reservation belonged only to that reservation. Now a commit that changes a file of both reservations belongs to both. The first reservation keeps that commit as its protected tip and stays open, with exit code 8, until the target reaches it. The other reservation does not change. The same rule applies to three or more reservations with one start. Before, `release` refused each of them with exit code 5, also when all their work was on the target (List 6189).

- After a merge with a conflict, `drift` and the post-commit hook no longer count a file that Git merged by itself as an edit of the unit. A file that is equal to Git's own merge of the two parents adds no scope and enters no other reservation. A hand change in the merge still counts, also in a file without a conflict (List 5954).

- A merge that brings in the finished work of another unit no longer enters the files that a third unit holds. The work is finished when its reservation has a checkpoint and the merge contains that checkpoint. Unfinished work that a unit merges directly, work after the checkpoint and only a part of the finished work still count. The order of the finished work still applies when the merged branch lands (List 5954).

- `release` lets a unit release its work when an older session of the same unit reserved one of the files and both sessions have only plain session IDs. Two plain session IDs count as one unit only when the worktree and the run are both equal. Unit names compare by name, as before. A plain session ID matches a unit name only in the case of List 6268 below (List 5920).

- `release` lets a unit release a phase when the same agent made later claims in the worktree under its plain session ID, not under the work name of the phase. Before, one commit with the work of all these claims stopped each release until the commit was on the target. A claim with only plain session IDs now counts as work of the same unit as a claim under a work name when the same Claude Code session made both claims in one run and one worktree. A claim of another session, another run or another worktree still stops the release (List 6268).

- A session that selects a reservation in another worktree can now use its one active claim in the current worktree when another key of the same unit made the claim. Before, the drift check refused with `session_worktree_mismatch` and checked nothing. Two such claims, or a claim of another unit, still give the refusal. A command with `--reservation` also accepts such a claim. `check --reservation <id>` now selects an active claim of the current worktree in one step, also when the session selects a claim in another worktree. The other claim stays active (List 6158).
- A claim that a session made under another name before an update of `cargo-berth` now counts too. Before, `session_worktree_mismatch` stayed until such a claim ended, and the drift check checked nothing in that worktree. The first command that needs the earlier claims reads the claim records of the journal and saves them in the session index. Only one process reads them, and a stopped read continues at its last saved position. Until the read is complete, a command makes no decision from an absent claim and gives `contention`. Only the trunk gate of Git still states the mismatch (List 6158).
- When an error stops the first read of the earlier claims after an update, the refusal now names the file and the error, and tells you to repair the cause. Before, each command gave the same text without the cause. For example, the lock file `earlier-claims.lock` cannot be opened. The status `contention` and the exit code do not change (List 6158).

- A `claim` without an answer now accepts an overlap that a recorded answer already permits in the same worktree, as the edit check does. The answer must name the same path and the same holder, and it must still be valid. A path without such an answer is still refused, unless `default_answer` is set. Before, the refusal told a session to ask for an answer that another session of the worktree had already recorded. A widening no longer records an older overlap without an answer as answered, so the edit check refuses such a path until an answer is recorded. The record that a widening or such a claim keeps of earlier answers gives no permission of its own. So an old record without an answer permits nothing, and the permission of an answer in a reservation ends when that reservation is released. An answer for a path that the reservation already holds is recorded for the worktree, and it stays, as before (List 6158).

- A worktree that Git moved keeps its reservation when another worktree now uses its old folder. Before, the board showed the holder with liveness `unknown`. Now cargo-berth finds the one worktree with the recorded identity, records its new folder and shows its state. If no worktree or more than one worktree has that identity, the state does not change. If the worktree in the old folder has no valid identity, cargo-berth does not search, because it can be the holder itself (List 6097).

- When only older open claims of the same checkout protect the changed paths, the refusal of `release` names each older claim with its phase, each path and each commit one time. It gives the step that completes the release: run `cargo-berth release <id>` when the commits are on the target. The `command` of these findings is that release command. The text no longer asks for a `check` command for each path (List 6025).

- A worktree that Git moved and then locked before the next cargo-berth command keeps its reservation. The board shows the new folder with liveness `unavailable` and no orphan alert. `check` and `claim` refuse a path that this worktree changed. For another reservation's first checkpoint, `release` checks for commits that the locked worktree shares and the target lacks. It refuses the checkpoint if such a commit changed a path the locked worktree claims. This rule excludes a linear checkpoint history that the locked worktree received only through merges. Both rules already applied to locked worktrees that stayed in their original folders (List 6072).

- The `PostToolUse` hook no longer reports `session_worktree_mismatch` when the worktree has no dirty file and no new commit, because the refused check has nothing to protect there. A commit is new when no integration branch and no checkpoint of an open reservation contains it. The first dirty file or new commit brings the report back. The edit hook, the gate and the `drift` command refuse as before (List 6158).

- The `PostToolUse` hook also reports no `session_worktree_mismatch` when the only new commits are clean merges, for example of the target branch. A merge with a resolved conflict, another strategy or an added change still brings the report. The first call after such a merge starts one `git merge-tree`, and later calls use its saved answer (List 6158).

- When `git merge-tree` fails or ends at its time limit in this check, the `PostToolUse` hook states `session_worktree_mismatch` and does not start the same merge again for one hour. Before, most later calls in a busy repository waited for it again (List 6158).

- A session no longer gets `session_worktree_mismatch` in a worktree where it holds one active claim under a different name, for example the work name of a phase. Before, the check found such a claim only when the name had the same unit part as the session. A plain session ID and a name such as `<unit>.<date>.<time>` have no common part, so each new phase in a second worktree gave the report. Two such claims in one worktree still give it. A claim that the session index already holds at the update counts only after the next complete replay of the index (List 6158).

- When `session_worktree_mismatch` refuses the check after a Bash call, the `PostToolUse` hook now reads the Git status of the current folder. One new line names at most 20 changed files that no active claim in that folder covers, then gives the number of the others, and `foreign_held_files` lists the files that other units protect. Before, the message named no file and the hook omitted the list. No command refuses more than before (List 5975).

- When a session selects a reservation in another worktree, `drift` uses the session's own claim in the current worktree if there is exactly one. A drift never replaces the reservation that the session selects, also with `drift --reservation`. If the session has exactly one active reservation in the current worktree, the `session_worktree_mismatch` refusal names the command that selects it. The Bash hook lists a changed file that another unit also holds, and never lists the session's own claims as foreign. It omits `berth.foreign_held_files` when it cannot check protection (List 5975).

- `release` gives numbered recovery steps for shared commits. The steps keep pushed branches and separate changes in claim order when possible. If `release` cannot identify a holder, the refusal names the conflicting path and commit or the path check error (List 6025).

- If `release` cannot identify another holder, the first checkpoint can proceed when no unlanded commit touches that holder's reserved files or folders. An unreadable path still blocks the checkpoint (List 5922).

- `hook post-tool-use` returns a JSON object for each completed foreground Bash call, also when it has nothing to report. That answer sets `berth.stop` to false and shows no line. The new field `berth.foreign_held_files` lists the changed files of the worktree that another unit protects. The hook omits the field if it cannot check protection. Background calls stay silent (List 5974).
- `hook post-tool-use` omits `berth.foreign_held_files` when it cannot read the folder of another unit that protects files. If the folder does not exist, the hook uses the last known protection (List 6058).

- Each release of a reservation sets `last_activity_at` to the time of the release, as `claim`, `renew` and `checkpoint` do (List 5974).

- The Bash post hook saves the contents of dirty files after each call. The next call removes unchanged files from the comparison, so a Bash read does not claim or widen a reservation over them. Without a saved comparison, the hook uses the earlier drift comparison (List 5866).

- `release` names an unavailable holder worktree and recommends object recovery only when Git confirms a missing object ID. When an absent holder lacks a clean recorded HEAD, `release` and `resolve --integrated-as` give recovery and retirement commands.

- `hook pre-tool-use` now allows Git metadata edits without a reservation and directs ledger edits to cargo-berth commands.

- A proposed ordering cycle returns `ordering_cycle` and exit code `2` during transaction validation.

- Ledger failures identify the journal, projection or lock file. Drift errors from `GitOperation` name the failed step.
- When reservation replay fails for a new batch, cargo-berth protects each new HEAD before it appends the batch. A failed reference write stops the append.

- When Git cannot read the merge bases, `release` identifies the requesting
  reservation and the holder of the second commit. The release still fails.
  If the holder commit is missing, the refusal shows `cargo-berth resolve --retire-orphan` for the holder’s owner.

- Every command that reads the repository trunk names the configuration file if the branch name is invalid.

- Session mapping errors name the failed operation and the file. A failed replacement names the destination.

- `resolve --rehome` no longer refuses when an unrelated checkout has no worktree identity. It still refuses when that checkout is at the recorded holder path or on the recorded holder branch, or when an identity file is not valid (List 5903). For a prunable registration, `release` and `resolve --rehome` first confirm that the checkout folder is gone. If the folder exists or the check fails, both commands refuse. Otherwise, they check the identity in the Git directory. Both commands name each registration that prevents them from confirming that the holder is absent.

- The nextest wrapper and template builder set `GIT_CONFIG_SYSTEM=/dev/null`. The in-process hook reader passes this path directly to gix because it blocks `GIT_` variables.

- Ledger I/O errors name the operation, path and cause. Ledger failure messages name the command and show the source error.

- A plan doc edit no longer makes a second ordinary reservation that holds only the plan. In a worktree with an active phase reservation, the edit joins that reservation. With no active phase, the edit takes an exact-path plan hold. The hold keeps the overlap checks against other worktrees. Drift does not select it for a phase, and reconciliation releases it after Git shows the plan change is integrated. A later phase that edits the held plan widens its own reservation and releases the hold in one transaction.

- Drift no longer widens a phase's reservation with paths introduced by a sibling phase's checkpoint commit while that sibling is outstanding.

- `board --reservation <id> --json` includes every declared ordering edge and live overlap answer naming the reservation, matching the full board and retaining all scope answers bound to a reused edge. The rendered report lists both after lifecycle and extent details.

- The terminal board checks for journal changes once a second and refreshes reservations without reopening. Refresh failures retain the last good board and retry; pane selection and scroll positions survive rebuilds. Overview shows only its Reservations table, with raw diagnostics available through `board --json`.

- `claim --reservation R --before H` and `--after H` reuse an existing edge in that direction when adding paths, retaining its identity and original reason. A repeat whose paths are already approved succeeds without appending to the journal and still selects R for the session. Only new edges count toward the edge limit; opposite directions still require `--replace`.

- Drift defers while Git records a pending rebase, merge, cherry-pick, or revert, so trial merges and stopped operations create no first-touch reservations or incursions. Checks resume after completion or abort; completed `--no-commit` cherry-picks and reverts remain ordinary working-tree edits.

- Incursion classification excludes commits already reachable from the integration target or its locally available upstream. An answered working-tree write stays answered when first committed; a further entering commit reopens it. Resolved paths retain commit-based coverage as holders grow, and reopen only for new entering commits; older incidents keep their original holder-based coverage.

- `init` excludes `.claude/config/berth.toml` through the common Git `info/exclude` in every worktree, so a clean initialization leaves no untracked `.claude/` entry. Re-running `init` repairs older repositories without duplicating an existing exclude entry; tracked configurations remain visible.
- A checkpoint or resnapshot without a current merge extent names the holder worktree path and the cause. The release stays outstanding and omits `pending_paths`.

- An orphan whose protected tip or scoped work reached trunk again suggests verifying the resolved trunk commit. Unlanded work keeps its unproven recovery alert; an unavailable checkout still prevents automatic settlement.

- The checkpointing release now names the phase's pending paths, including dirty files and committed work not yet in its integration target.

- A phase reservation stays outstanding while its own paths contain uncommitted or unmerged work. A release after the merge finishes in one call.

- A busy ledger during an edit check now answers as busy instead of reporting an overlap with no holder.

- Edit checks of paths already held by the caller's selected reservation return without locking or reconciliation; reconciliation observes distinct holder worktrees concurrently while preserving operation order and Git cost counts.

- Discovery skips an empty or partial `.git` directory and honours `GIT_CEILING_DIRECTORIES` when searching for a worktree.

- Reconciliation settles an outstanding reservation when its committed work reached the integration target and its own observed merge extent is empty. Unclaimed dirty or unmerged work keeps every phase of that holder and target outstanding.

- An overlap answer to a holder protecting many paths no longer exceeds the 16 KiB record limit. Answer, enrollment, and widen records named the holder's scope revision by copying every holder scope, so `claim --after <holder>` against a holder with a few hundred files failed with `invalid_input` however few paths the caller named. A scope revision is now a fixed-size SHA-256 digest of the scopes, in records, in board `exact_approved_scopes`, and in a conflict's `overlap_scope_revision`; `output_contract_version` is 6. Records written before the change carry the scope array and replay unchanged.

- `git pack-refs --prune`, which `git gc --auto` and `git maintenance run --auto` run after ordinary commits, no longer reports that the trunk was deleted with no proven rename. Git reports each loose ref it prunes as a deletion after writing it to `packed-refs`; a trunk that still resolves leaves the managed hook unchanged and prints nothing.
- Hook notices carry only the invoking worktree's alerts. A `PostToolUse` drift states only alerts whose reservation the worktree holds, and `SessionStart` also states alerts no live worktree holds; hand-run verbs and the git gate still report every alert.
- A recorded `--before`, `--after`, `--defer`, or `--override` answer keeps
  authorizing edits to the files it names when the holder's merge extent grows
  elsewhere, as when the holder first-touches or dirties another file. The
  answer covers its recorded shared scopes whatever the holder's scope revision
  has become, as enrollment already did; a file newly shared with the holder
  still asks for an answer of its own.
- `resolve <id> --retire-orphan --why <reason>` now clears lost integration
  evidence on a released reservation whose work landed where git cannot match
  it. It appends a `replace_release_disposition` record that replaces the
  `integrated` or `rewritten_integration` disposition with `retired_orphan`, so
  the lost-evidence alert stops on the next reconciliation instead of repeating
  on every hook call. The lost-evidence notice and its board JSON `recovery`
  (new `retirement` member) name this route. An older binary cannot replay that
  record, so every machine sharing the repository must run this version before
  anyone uses it.
- `board --json` lists a live endpoint of an unresolved overlap under `waiting`, which now carries each held reservation's row with a `hold` of `ordering_edge` or `unresolved_overlap`; `unresolved_overlaps` drops a pair once both endpoints are released, and its `consequence` (renamed type `DeferralConsequence`) names which side is still held. `output_contract_version` is now 4.
- An incursion recorded against one reservation now covers every reservation of
  its run in its worktree: post-commit drift no longer charges an answered or
  standing overlap again to each sibling the run claims later, `resolve` accepts
  any of those reservations, and the board's `outstanding_count` counts across them.
- A first-touch `check` no longer widens its selected reservation onto a path a
  sibling reservation of the same run and worktree already declares; it reports
  `already_held`.
- A lane merged into trunk ends its run even when its checkout holds an
  uncommitted edit to a tracked `.claude/config/berth.toml`. Uncommitted
  configuration changes no longer count as lane work in merge-extent or
  enrollment observations; committed changes still do.
- A lane whose history criss-crosses with trunk (each merged the other) gets a
  merge extent of the paths merging it would change or conflict on, instead of
  `merge_extent_unavailable` from `git diff --merge-base` failing with
  "multiple merge bases found". Branch paths now come from `git merge-tree
  --write-tree`, so a modify/delete conflict path is still protected.

- An orphaned or released reservation whose protected tip is not in trunk no
  longer suggests `cargo-berth resolve <id> --integrated-as <trunk tip>`. Both
  notices name that trunk as not containing the work; the orphan notice offers
  `--recovered`, `--retire-orphan`, or `--abandon`, and the lost-evidence notice
  asks for a trunk commit that carries the work. `resolve --integrated-as`
  refuses a trunk commit that carries neither the protected tip nor an
  equivalent of its scoped changes.

- A linked worktree added after `cargo-berth init` reads the main worktree's
  untracked `.claude/config/berth.toml` when it has none of its own, rather than
  reporting `unconfigured` and letting the edit hook allow every write in silence.
- With `CARGO_BERTH_BYPASS=1`, the pre-edit wrapper skips the engine and tries to write a pending marker.
  If the write succeeds, a later reconciliation tries to import the marker into the journal.
- A post-commit drift check names only the paths the commit introduced or the
  working tree holds open, rather than re-reporting a path left unclaimed at every
  later commit on the branch.
- An ambiguous first touch gives the work-start command for the checkout.
  Run the printed reservation selection command from the session that issued the check.
- A refused claim no longer prints a wrong direction for a holder that the answer does
  not name. When this work already has an order with that holder, the printed command
  gives that direction. When an earlier answer has no direction, or the orders differ,
  the command gives `--before-or-after`. This is also the result when no answer names that
  holder. Before, it copied the flag of the other holders, so the command could reverse a
  recorded order or give an order that nobody selected. The message of an answer without
  an order follows the same rule. Before, it gave `--after` for each holder. Replace
  `--before-or-after` with `--before` or `--after`. `cargo-berth` refuses an unchanged copy,
  and the text has no characters that a shell uses for files. A refused
  `--defer` answer still gives `--defer` for each holder, because one claim cannot mix
  `--defer` with an order. The printed command keeps `--replace` only when it contradicts
  a recorded order. Before, it always kept `--replace`, so the command could be refused.
  The refusal of a merge for a deferred overlap now names the two reservations and gives
  no fixed order in the `sequence` command (List 6352).
- A mismatch for a named reservation or a Git hook names the session's work folder
  and the step's work folder. Run the step from the session that has that work.
  For unit work, dispatch the step to the worker of that phase.
- Clear a stale session mapping only after its work finishes or someone abandons it.
- Session mismatch responses omit the `claim_separately_here` and `clear_session_mapping` action records.
- An incursion observation pairs each entered path with the holders that block it.
  Carried as two independent sets, an answered path stopped matching its own
  incident as soon as an unrelated path added a holder. The `incursion` record now
  writes `blocked_paths`; records in the two-array layout replay unchanged.
- A checkpoint file that the reservation does not hold stays protected until it is on
  the integration target. This is also true when another reservation holds the file.
  Before, a squash or a cherry-pick without the file could end the reservation. The
  `checkpoint` and `resnapshot` records now keep the names in `accepted_files`. An older
  binary ignores this field.
- When the later commits of the unit continue from the protected commit, a second
  release protects them, also outside the scopes. If it cannot, its message names each
  changed file that has no protection. The message also names the command that protects
  the file. A rebase or an amend that drops a change of an accepted file keeps the old
  checkpoint.
- A rebase, an amend or a squash after the release can add a file that the reservation
  does not hold. The `resnapshot` record now names this file in `accepted_files`, and the
  reservation stays open until the target has the file. This is also true when a rebase
  puts a later commit below the released commit. A commit that only other reservations of
  the worktree protect does not add its files. Before, no record named the file, and
  the reservation could end without it. One command compares one rewrite for each target
  commit, so the other reservations of a rebase move in the next commands. A `release`
  moves its own reservation first, and it says when to run the same command again. If Git
  cannot read the new files, or a file name is not valid, the reservation waits at the old
  checkpoint. This stops no other reservation. A `release` from the new commits then names
  the cause, the ref that keeps the new commit and the next command. This version adds no
  file to a checkpoint that an older version already moved. A second `release` on the same
  commit also does not add it (List 6281 part 2).
- `release` ends a reservation when the files of one commit landed in several commits of
  the target. Before, the reservation stayed open, although the target had each file. An
  edit of a protected file between these commits still keeps it open. A negative result
  of an older version stays in use until the target moves. To check again before that,
  run `cargo-berth release <id>` (List 6281 part 2).
- A second `release` names HEAD when HEAD has work that is not on the target, and
  neither HEAD nor the protected commit contains the other. Before, the message did not
  say that this work has no protection. The refusal for commits that do not continue
  from the start commit now also names `release --keep-work` and `release --abandon`
  (List 6281 part 2).
- The setting `log.showSignature` no longer changes the commit and path lists that
  cargo-berth reads from `git log` (List 6281 part 2).
- After the installation of this version, the first command in each repository reads the
  full journal one time, because the saved state has a new format. Other commands wait
  for it. While a program of an older version still runs, for example an open board, it can
  write the old format again. The next command then reads the full journal again
  (List 6281).
- A hook compares an open incursion by its incident, its paths and its holders, and not
  by its text. A changed text thus does not state the same incursion again. A new path or
  a new holder is still stated. After the update, a hook can state an old incident one
  more time (List 6281).
- A release that stays open names the accepted files that the target does not have. It
  also names the command that ends the reservation in each state.
- A stale outstanding reservation no longer ends as `unchanged_scopes` while the
  integration target does not have the work of its protected commit. Before, this
  occurred when the holder worktree was at the target and the claim branch was deleted
  or reset. Work that landed still ends the reservation, also when the target changed
  the same file later. `board` and a request at the reservation limit now name each
  such reservation, its protected commit, and the commands that end it.
- A `release` can stay open because the target does not have the protected commit. It
  then also names `resolve --integrated-as`, for work that landed in a different commit.
  It names `release --abandon` for work that the owner dropped. This command is also for
  work that later work replaced, when each file of the reservation is on the target with
  its final content.
- `release --keep-work` can keep the tip of a claim branch that the holder left with
  work. It does so only if that tip or the integration target contains HEAD. In each
  other case it keeps HEAD. The message names the claim branch if it can have work that
  the ref does not protect.
- The batched-attribution benchmark no longer sits in the test suite: it timed two
  hand-copied git command lines against each other with a 25ms margin and never
  ran cargo-berth at all.
- The gate applies an integration order also to work that another branch received
  before a second release or a rebase replaced the protected tip. Before, that
  work could reach main ahead of its predecessor without a refusal or a warning.
  The refusal and the warning name the replaced commit.
- The `PostToolUse` hook names each reservation whose phase-start commit Git cannot
  read. It does so also when the same drift check finds an incursion, a collision, a
  widening or a first touch. Before, the hook left out that reservation, and nothing
  told the session to restore the commit. Beside an incursion, the `presentation` of
  `drift --json` now also has the collisions and these reservations.
- `cargo-berth` never removes the last ref of a commit that has no proof on the
  integration target. Before, the end of a reservation deleted the refs of its later
  commits and of its commits from before the claim. A moved HEAD and the end of a plan
  shrink hold also deleted refs without a proof, and a new checkpoint kept no ref to the
  old one. Now the commits stay at
  `refs/cargo-berth/kept-work/<id>/<commit>` until the target has the work. A commit
  with a file, or a part of a file, that a later commit removed also stays.
  `release --keep-work` also keeps the protected commit. Its other commits stay at
  `refs/cargo-berth/heads/<id>/<commit>`. `--abandon` and
  `--retire-orphan` keep no ref. A commit that an earlier version left only at
  `refs/cargo-berth/reservations/<id>` also gets a ref before `cargo-berth` deletes that
  one (List 6291).
- A commit with a file name that is not valid, for example with a backslash, now also gets
  a ref. Before, no record and no ref named it. The board and the message to the owner name
  the file and the ref. A squash gives no proof for such a commit, so its ref can stay until
  a person deletes it. If Git refuses the ref, only that reservation stays open until a later
  command writes the ref. The commands of the other reservations and a trunk update continue.
  The message names the reservation, the lock file and the step that removes the lock. If only
  the ref keeps the reservation open, its orders and overlaps do not refuse the update. Before,
  the reservation could end, and then only a branch held the commit. The message now tells you
  to keep a branch on the commit until its ref exists. A refused ref of a usual new commit
  still stops each command that must record this commit (List 6407).
- The new commit of a rewrite also gets a ref while the rewrite waits, while Git cannot read its
  history, and while a rebase is in progress. The same is true for a second amend of the same
  commit, and for a rewrite that drops the last commit. Before, the reservation could end
  first. Then no ref of `cargo-berth` held the commit (List 6407).
- The message about a Git lock file now gives a check before the removal of the file. Make sure
  that no Git process runs in the repository. The message gives the time when the file was
  written. Before, it gave the age of the file, so the hook repeated the message after each
  Bash call (List 6407).
- After an update of a target in `enforce` mode, the journal records the force permit of
  each reservation that landed. Before, one other reservation with a hold and no permit
  stopped all these records, and each permit stayed available. This occurred if the update
  landed without the gate (List 6407).
- After a landing, `cargo-berth` deletes `refs/cargo-berth/kept-work/<id>` only if the ref
  still holds the landed commit. Before, it also deleted a ref that a person moved, and the
  branch that a symbolic ref names. A `release --keep-work` that fails also keeps that
  branch now (List 6407).
- A busy lock or a failed read of the branches no longer loses the finished proofs of the
  kept commits (List 6407).
- A `claim` no longer gives the proofs of the kept commits before its answer, because a unit
  waits for that answer. The next `board` or `release` by hand gives them. A `claim` that a
  saved reservation refuses has the same status and holders as before. Its message now says
  that the proof waits, and names `cargo-berth release <id>` (List 6407).
- A second `release` now also names unprotected later changes after the protected commit
  landed. This applies while the reservation is still open. The message gives the
  `cargo-berth claim` command that protects them. Before, it said nothing (List 6407).
- When a merge without files stops a `release`, the message now first says to land the
  merged branch with a merge commit or a fast-forward. If the branch cannot land, the
  message says to keep a branch on each merged commit before a rewrite removes the merge
  (List 6407).
- The refusal for commits that do not continue from the start commit now first says to
  keep a branch on HEAD. A rewrite can remove the last ref of a commit. The message of a
  second `release` says the same when HEAD does not contain the protected commit. The
  messages for a file name that is not valid, and for a rebase onto the target of a
  predecessor, also say it (List 6407).
- If Git refuses the ref of a new commit, `cargo-berth` now saves the finished comparisons.
  The next command can then compare another reservation for the same target. Before, each
  command could repeat the same comparison until a person removed the lock. If `integrate`
  rejects a reservation that does not enter the target update, the message now also names
  the lock file (List 6407).
- A command is faster while a rebase is stopped or Git refuses a ref, if many reservations
  merged the target. In a test repository with 100 reservations, `board` took 240 ms in
  place of 636 ms (List 6510).
- The owner of an ended reservation gets one message when no local branch and no worktree
  has a commit without a proof. The message names the commit and the commands that get it
  back or drop it (List 6291).
- A stale outstanding reservation ends when its protected commit has the content of the
  start of the work. Before, it stayed open, because no target commit could prove work
  that does not exist (List 6291).
- A refusal can name a holder that did not reserve the file, but its saved commit changed
  it. The refusal then names the `release` command that frees the file (List 6291).
- `release` no longer refuses a commit that is already on its target because another
  open reservation with a different target protects that commit. The other reservation
  does not change and still protects the commit (List 6440).
- A merge commit that brings in the holder's own commit to a held file no longer opens an
  incursion. For work after the holder's checkpoint, or without a checkpoint, the holder's
  worktree must be on its claim branch. If the merging unit changed the file itself, also
  in the merge commit, or if the proof cannot be read, the incursion stays. It also stays
  after a fast-forward (List 6533).
- A merge commit of two branches that drops the holder's change to a held file opens an
  incursion that names the merge. Drift finds this only while the merge is at `HEAD`. If a
  third branch drops the change, and the unit merges that branch cleanly, no incursion opens.
  A later merge can then lose the holder's change without a conflict (List 6533).
- A merge commit of more than two branches keeps the incursion for the holder's commit, also
  if the merge drops nothing. The commits of a holder's checkpoint give no incursion there
  (List 6533).
- After a merge of the holder's commit, a later commit in a checkout of the target opens no
  incursion for that work. An amend or a rebase of the holder also opens none, if the reflog
  of the claim branch names the earlier commit (List 6533).
- The first `cargo-berth drift --full` after a merge no longer reports a collision for a
  file that the holder held before the merge. A new blocker usually causes a collision.
  If another holder held the file at the first read, drift checks committed changes.
  No collision occurs if all relevant commits predate the new claim (List 6554).
- Drift now reports a collision when a commit from a known holder enters a new blocker's
  scope after an earlier commit by the unit (List 6554).
- A merge that keeps a held file as it is in the first parent opens no incursion for a holder
  that has the same version of the file (List 6554).
- If `git diff-tree` fails for a merge at `HEAD`, drift keeps the incursion (List 6554).
- One `git merge -X ours` or `git merge -s ours` command starts no post-commit hook. If no
  full drift runs before the next commit, a dropped change of a holder gives no incursion
  (List 6554).
- Automatic release and `resolve --integrated-as` now allow shared commits and
  merges of shared work between copies (List 6543). Replay must find no change
  or conflict. Main can take the first part by merge or fast-forward.
- Automatic release and `resolve --integrated-as` can ignore unrelated merges that Git
  omits from the patch list (List 6543). Replay must find no change or conflict.
  Without a scoped patch copy, a merge can count as a copy even after an earlier main edit to the same file.
  The protected tip must reach a parent after the first that the phase start does not reach.
  This includes commits from other units.
  If only the count of unmatched phase merges proves the position, cargo-berth checks reserved files without a net change for lost restorations.
  The phase log now counts a difference from any merge parent.
  This can detect a file that the holder restored while merging main.
  Other proofs can still accept a loss. Earlier positive verdicts still apply.
  The restoration check keeps a fast-forward proof if the proof still holds after cargo-berth excludes unrelated merges.
  A direct edit between two phase merges after an earlier main edit can still cause a false refusal.
  After a fast-forward, a direct edit and an unrelated merge of the same file can still cause a false refusal.
  If main contains the saved commit, that fact still proves the work first.
  Otherwise, a failed replay stops the comparison before the position or the phase parts can hide the failure.
  Only `release` names the failed Git command when that failure prevents a verdict.
  If it fails again after a retry, use `release <id> --keep-work --why <reason>`.
  This ends the reservation and keeps the work.
- If the holder merged main, cargo-berth can prove the phase in parts (List 6543).
  A later edit on main to a line from main no longer blocks that proof.
  A merge of the holder's own branches or a merge with more than two parents keeps the old check.
  `release` names the first part or merge without proof.
  If an older program stored a refusal under the current rules, cargo-berth reuses it until main moves or you run `release`.
- A rename within the reservation keeps the old check. If main copied a change
  that the holder later removed, the old check applies when the replay list
  includes the original holder commit.
- The coverage check runs when cargo-berth would otherwise ignore shared history,
  when the copies stay separate and it can exclude an omitted merge, or before it
  counts an unmatched phase merge (List 6543).
  It can run even if the first replay reports missing work.
  A replay from the real merge base costs up to two Git processes.
  If that replay finds no change or conflict, one process lists commits on
  the holder's branch that changed reserved files during the phase.
  cargo-berth excludes commits on the first-parent line of main.
  Each listed commit costs up to two more processes for replay.
  For N listed commits, coverage adds up to `2 + 1 + 2N` processes per comparison.
  N has no limit.
  One evaluation can compare a historical candidate and then the current target.
  If both lists have N commits, coverage adds up to `2 × (2 + 1 + 2N)` processes.
  Each comparison also runs `git rev-list --parents` if at least two target commits changed affected files and one was a merge.
  If Git fails, exceeds its time limit or gives unreadable output, cargo-berth stores no verdict for that comparison.
  The reservation stays open and the next pass repeats the check.
- Automatic release checks older refusals again. If reconciliation records the
  requested commit during `resolve`, the command reports success.
- Main can miss a line that the holder kept during a merge or restored in
  a later commit (List 6543). This can happen when main copies the other work
  immediately. A squash counts as a copy. One intervening commit can give the
  same result if the shared main commit also changed a file of the work.
  `resolve --integrated-as` then accepts the state. Automatic release keeps the
  reservation while a merge of the holder's current branch still changes a reserved file.
  After the holder resets its branch to main, automatic release can also accept this state.
  Automatic release can also accept this state when the worktree is at main and the holder
  deleted or renamed the claim branch or claimed with a detached `HEAD`.
  The reservation then ends, and the commit with the line stays in a saved ref.
- Main can remove a line that the holder kept when main merges the holder's work (List 6543).
  A later merge misses this loss only if main's history includes the holder
  commit that kept the line.
- A holder rename can hide an edit when main moves another file outside
  the reservation (List 6543). `resolve --integrated-as` then accepts the state.
  Automatic release keeps the reservation while its merge extent names the new path.
  If another open reservation of the holder covers that path, automatic release can
  also accept this state. The reservation then ends, and the commit with the edit
  stays in a saved ref.
- Main can copy a commit before the holder amends it to remove part of the work
  (List 6543). If main copies the next commit immediately, cargo-berth can accept
  the extra text. The history looks the same as if another author wrote that text on main.
- Main can take a commit by fast-forward and its revert by fast-forward or a merge with `--no-ff`,
  directly or through another branch (List 6543).
  Main then copies the commit again.
  Automatic release and `resolve --integrated-as` accept the text, because main made the
  last decision.
- Main can copy work before the holder removes part of it in a later commit (List 6543).
  Automatic release and `resolve --integrated-as` can both accept if the copies follow each other or have one commit between them.
  Main keeps the removed text even if the position check keeps all target commits.
  This can happen without shared history or when one merge on main brought only part of the work.
  A merge of the holder branch gives the same content because the branches changed the text in different orders.
  If the holder removed a complete file change, a saved ref keeps the commit.
- Main can change, restore or drop lines when or after it merges an earlier part (List 6543).
  With `git merge -s ours`, main took the part by a merge that kept none of its lines.
  cargo-berth accepts the release if the other parts pass.
  Main still reaches all commits of the earlier part.
- For an outstanding reservation, the `resolve --integrated-as` refusal for missing
  work offers `--retire-orphan` only when cargo-berth confirms that the holder's
  worktree is gone (List 6543).
- An incursion no longer says "this phase authored it". The text for `phase_authored` is
  "on this phase's own line, not on the first-parent line of a named holder". A different
  commit that the target does not have gets the text "not on the integration target" and the
  JSON value `not_on_target`. In a checkout of the target, such a different commit has the
  text "origin undetermined". This is also the text if the target cannot be read (List 6533).

### Notes

- The initial release coordinates one repository at a time. It does not select
  integration order, track project phases, or provide an editor write hook.
- The trunk gate ships in observe mode. Rejection is enabled per repository.
