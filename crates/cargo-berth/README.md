# cargo-berth

`cargo-berth` coordinates path ownership and merge order between Git worktrees.
It keeps a journal of every mutation in the repository's common Git directory,
so every worktree sees the same reservations.

It does not choose an order for you. It records explicit answers, checks them
before integration, and shows the resulting state on a board.

## First use

Install the binary, initialize one repository, claim the paths you are about to
touch, do the work, then walk the reservation through its lifecycle:

```console
$ cargo install cargo-berth
$ cargo berth init
$ cargo berth claim crates/parser src/main.rs --run 01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b --why "update the parser"
$ cargo berth board
# ... edit and commit ...
$ cargo berth release <reservation-id>     # checkpoint: pins the current commit
$ cargo berth integrate <reservation-id>   # moves trunk to this worktree's HEAD
$ cargo berth release <reservation-id>     # records the integrated disposition
```

`cargo berth ...` and `cargo-berth ...` invoke the same executable.

`init` creates `.git/cargo-berth/journal.ndjson`, writes
`.claude/config/berth.toml`, and installs two managed hooks when their names are
available: a `reference-transaction` trunk gate and a non-blocking `post-commit`
drift warning.

Every worktree uses all settings from the main worktree's configuration file.
A linked worktree reads its own file only if the main file is missing.
An invalid or unreadable main file is an error. The linked file does not replace it.

From any worktree, `init` creates the main file if it is missing.
It uses the linked worktree's settings if that worktree has a valid file.
It keeps an existing main file.

Every `init` adds `/.claude/config/berth.toml` once to the common Git
`info/exclude`, creating its directory when needed. The configuration stays at
the same path and is excluded from `git status` in every worktree. An existing
entry with or without the leading `/` is kept; tracked configurations remain
visible to Git.

You can initialize a repository with work already in flight. `init` inspects
every live worktree and reserves its committed changes relative to trunk plus
its staged, unstaged, and untracked paths. Each worktree with work and no prior
reservation gets one reservation; clean worktrees and worktrees with reservation
history are omitted. Uncommitted changes to the configuration file, including
the untracked file `init` creates, do not count as work.

The report lists new reservation ids, worktree roots, and branches or detached
heads. If worktrees overlap, it names both reservations and their shared paths,
then prints two ready-to-run `sequence` commands. Choose the command whose first
reservation should integrate first; edit its `--why` explanation if needed.
Both sides may keep editing the recorded overlap, but integration has a pending
ordering hold until you answer. The board also shows these enrollment overlaps.

Re-running `init` preserves existing reservations and reports unresolved
enrollment overlaps again, including pairs with an ended reservation. After
adding a worktree that already has commits, run `init` again before its first
edit to enroll that work. Fix any reported enrollment failure and retry `init`;
other eligible worktrees are still enrolled. See
[enrollment operations](https://github.com/natepiano/cargo-liner/blob/main/docs/cargo-berth/as-built/operations.md#worktree-enrollment)
for recovery steps.

One `release` ends the reservation when the target has the work and the
reserved files are clean. If the command saves a checkpoint, it reads the
ledger again and checks that checkpoint once. If the reservation stays open,
the message gives the comparison or explains why the comparison failed.
For parallel phases in one worktree, Berth checks each reservation on its
own paths. Unclaimed dirty or unmerged paths keep every phase open.
You can safely repeat `release`.

`release` exits with 0 only when the reservation ended. If Berth saves a new
checkpoint and the reservation stays open, it exits with 8 even if the comparison fails.
If Berth cannot judge an open reservation, it exits with 9 only when it saved no new checkpoint.
The message gives the reason.

When `release` finds differing files, its message names the branch and
the commit that judge the reservation. It lists the pending paths of the
reservation, and it gives other files only as a count. Then it gives the reason
and the next step. For example, the trunk can have the work while the recorded
target does not. Merge the work into the recorded target if other units still need protection.
The alternative, `cargo-berth retarget` to the trunk followed by release, ends
file protection for units that merge into the recorded target.

If only the local target branch has the saved commit, `release` can read the
remote. One command makes at most two passes. The remote reads in each pass
share a limit of 5 seconds. If a read fails, the reservation stays open
with exit code 8. If the command saved no checkpoint, the status is
`target_unread`. Otherwise, the answer keeps the status of the saved checkpoint.
The message gives the cause and the next command. With `CARGO_BERTH_NO_REMOTE_READ=1`, `release` reads no remote,
and such a reservation stays `outstanding`.

`integrate` never checkpoints and `release` never moves trunk. Keeping them
separate is what lets a reservation hold a pinned commit while trunk moves
underneath it.

This example shows a checkpoint followed by one release after integration.
The protected changes to `crates/parser/src/lib.rs` and `src/main.rs` are
committed between `board` and the first `release`:

```console
$ cargo berth init
Initialized the cargo-berth ledger.
$ cargo berth claim crates/parser src/main.rs --run 01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b --why "update the parser"
Claimed 2 reservation scope(s) as 01a0371f-ff36-75a3-ad13-b1dee3820f97.
$ cargo berth board
The reservation board was read. Use `cargo-berth board --json` to inspect it.
$ cargo berth release 01a0371f-ff36-75a3-ad13-b1dee3820f97
Reservation 01a0371f-ff36-75a3-ad13-b1dee3820f97 is outstanding at protected tip 292471ef2254a985665228c46355571f54e4148a. Files that differ from main (5d1c0a7e): crates/parser/src/lib.rs, src/main.rs. The checkpoint is saved.
Reservation 01a0371f-ff36-75a3-ad13-b1dee3820f97 remains outstanding: its recorded target is main, judged at main (5d1c0a7e). Pending paths: crates/parser/src/lib.rs, src/main.rs. Merge the work into main. Then run `cargo-berth release 01a0371f-ff36-75a3-ad13-b1dee3820f97`.
$ cargo berth integrate 01a0371f-ff36-75a3-ad13-b1dee3820f97
Integrated reservation 01a0371f-ff36-75a3-ad13-b1dee3820f97; the ordering gate was clear.
$ cargo berth release 01a0371f-ff36-75a3-ad13-b1dee3820f97
Reservation 01a0371f-ff36-75a3-ad13-b1dee3820f97 released. The work reached its integration target.
$ cargo berth board --json | jq -c '{status, lifecycle: .payload.data.resolved.entries[0].lifecycle}'
{"status":"board_ready","lifecycle":{"stage":"released","disposition":{"kind":"integrated"}}}
```

The full verb set is:

- `init`: initialize the ledger and hooks and enroll existing worktree work,
  repair the projection, or perform a confirmed reinitialization.
- `claim`: reserve paths and, when needed, propose one answer for an overlap.
- `check`: ask whether proposed file paths collide with a foreign reservation.
- `hook pre-tool-use`: read a raw Claude Code `PreToolUse` payload from standard
  input and emit the complete edit-authorization hook response.
- `hook post-tool-use` reads a Claude Code `PostToolUse` payload from standard input.
  It returns one JSON object for each completed foreground Bash call that it checks.
  If it needs a lock that another process holds, it prints nothing.
  If it ends without a check and the last write of the saved state failed, it says so.
  After its first ledger record, it waits at most 20 seconds for the lock.
  Then it states what it recorded, and that the check did not finish.
  The next Bash call checks again.
  A background launch produces no output.
- `hook session-start`: read a raw Claude Code `SessionStart` payload from
  standard input, reconcile the repository once, and emit the complete session
  response.
- `drift`: compare changed paths with reservation scopes.
- `board`: inspect current constraints, answers, incidents, and audit history.
- `sequence`: record a directed ordering edge between two live reservations,
  resolving the deferred overlap between them when one exists.
- `integrate`: update configured trunk to the current worktree `HEAD`;
  `--force --why <text>` records an explicit permit when ordering or deferral
  holds remain.
- `release` saves the checkpoint if necessary. It ends the reservation when
  the target has the work and the reserved files are clean.
- `resolve`: answer an incursion or record an explicit recovery disposition.
- `renew`: refresh reservation activity without changing scopes or edges.

Run `cargo berth <verb> --help` for every argument and flag. The help surface is
kept in step with this guide.

## Enforcement boundaries

The trunk gate is a Git `reference-transaction` hook. Once installed and set to
enforce, it rejects a trunk update whose reservation order has not been
satisfied. A caller does not need an editor integration for that protection.
The shipped configuration uses `gate_mode = "observe"`: violations are reported
and the update is permitted. Set `gate_mode = "enforce"` to reject them.

`cargo-berth hook pre-tool-use` reads a Claude Code `PreToolUse` payload from
standard input. It resolves the edit path before it checks reservations.
Inside the worktree, files in a Git directory need no reservation.
This rule includes nested repositories. The hook exits 0 without output or
journal changes. It refuses edits to the `cargo-berth` folder in that Git
directory with exit 2. Use cargo-berth commands to change those files.

The edit hook gives no permission decision or reason. It writes notices to standard output.
With `CARGO_BERTH_BYPASS=1`, the pre-edit wrapper skips the engine and tries to write a pending audit marker.
When you run the hook directly with this setting, it skips the check and reports the audit result in `additionalContext`.
It writes refusals to standard error and exits 2.
When `check` exits 4, the hook normally exits 0.
It stays silent for an unconfigured repository and reports an unreadable configured ledger.
If the hook cannot prepare the saved state in time, it refuses the edit and exits 2.
If the engine omits the refusal detail, the hook blocks the edit and reports the error.

The edit check covers only Claude Code's `Edit`, `Write`, and `NotebookEdit`
tools; the hook answers every other tool name with no check. A write made by a
script, a Bash command, or a Codex seat is never checked, so for those writers
berth is advisory: reservations and answers record intent, and nothing stops the
write. Git merges remain the real conflict check.

Two further harness events are answered by the engine, one process each.
`cargo berth hook post-tool-use` runs drift and checks the current incursions only when drift needs them.
The Codex shell hook reads `hookSpecificOutput.berth.stop`. No hook reads `hookSpecificOutput.berth.foreign_held_files` now.
When `stop` is true, `hookSpecificOutput.berth.stop_causes` names each cause of the stop, for example `incursion` or `scope_overlap`.
`foreign_held_files` contains each dirty path that another unit protects, once, in sorted order relative to the repository root.
An empty list means no other unit protects a dirty path.
The hook ignores the session’s own claims across worktrees. A shared path stays in the list when another unit also protects it.
The hook omits the list if it cannot check protection, including when the repository lacks a configuration or a Git comparison fails.
When the reader has no new lines, the response keeps `continue` true and sets `stop` to false.
It omits `systemMessage` and `additionalContext`. A quiet answer does not clear an earlier stop.

`cargo berth hook session-start` reads a `SessionStart` payload and reconciles the repository once.
It emits nothing when it has no message. Both hooks exit 0.

`hook session-start` takes one deliberate position on identity that is worth
stating outright. It takes its harness session identity from the payload alone: a
payload carrying no `session_id`, or one this engine cannot read, binds the
process to no session at all rather than falling back to the ambient
`CARGO_BERTH_SESSION_ID` or `CLAUDE_CODE_SESSION_ID`. Those variables belong to
whichever session launched the hook process, so adopting either would let one
session report on, and later attach itself to, another session's reservation.
Having no session is an answer; borrowing one invents a session identity this
process was never given. A command other than `cargo-berth hook` does read them:
`CARGO_BERTH_SESSION_ID`, then `CLAUDE_CODE_SESSION_ID` when the first is unset,
so a claim a Claude Code session runs directly maps under the id its edit hooks
read. The managed git hooks are the exception: the `reference-transaction` gate
and post-commit drift read `CARGO_BERTH_SESSION_ID` alone, because git hands its
hooks the environment of whichever process ran git.

A Claude Code hook can execute these commands, but those harness hooks are not
installed by this crate. A general Git user instead gets the managed
`post-commit` warning. It runs after the commit already
exists, never rejects the commit, names the paths that strayed and the foreign
holders they reached, and leaves the decision with the user. Run `cargo berth
drift` for the same check on demand. `CARGO_BERTH_BYPASS=1` skips the post-commit
check.

Permissive overlap answers also have a stated limit. An answer records in the
one `claim` invocation that carries it, and only when the holders it names are
every conflict the engine finds under the ledger lock; any other conflicting
holder refuses the claim. The resulting fact records the submitting repository,
worktree, and coordination run, the reason, and the exact overlap. It guarantees
that the answer was reasoned, limited to the named holder's current overlap,
attributed to the submitting coordination identity, and visible on the board
until the reservation that recorded it is released; the journal keeps it after
that. It does not identify who chose the answer.

A repository can name the session that chooses overlap answers with the
optional `approver` key in `.claude/config/berth.toml`, an absolute worktree
path such as `approver = "/home/me/rust/project_catalyst"`. The main worktree's
file supplies it whenever that file exists. A refusal then tells the approver's
own session to choose, and tells every other session to send the overlap (the
holder ids, the shared paths, and the answer choices) to the session working in
that worktree and record the order it chooses with the claim command. Without
the key, the refused session chooses. The approver is routing only: the engine
does not check who records an answer. An empty or relative path is rejected like
any other invalid configuration value.

The gate has four intentional permit paths:

- Observe mode reports a violation and permits it. Choose `gate_mode =
  "enforce"` when rejection is required.
- An unreadable `.claude/config/berth.toml` permits the update and explains why.
  Restore the configuration file.
- A missing or unstartable `cargo-berth` executable permits the update and
  explains why. Restore the executable and rerun `cargo berth init`.
- An unrelated `reference-transaction` hook is preserved, not replaced. `init`
  succeeds, but that gate is inactive. Its text message and JSON `hooks` payload
  report the inactive hook. Move the existing hook aside first, run `cargo berth
  init` so it can install the managed hook, then combine the saved hook with the
  installed managed hook in a wrapper. Do not rerun `init` after installing the
  wrapper: a wrapper without the managed marker is preserved and reported
  inactive, while a wrapper containing the marker is replaced by the managed
  hook.

For example, the last case reports:

```text
Initialized the cargo-berth ledger. Hook 'reference-transaction' is occupied by an unmanaged hook, so cargo-berth protection for that hook is not active. Incorporate the existing hook in a wrapper or move it aside, then rerun cargo berth init.
```

Journal loss follows a stricter rule. `integrate` and the trunk gate fail closed
on an absent, corrupt, or unknown-epoch journal because losing the journal can
erase a recorded merge order. An unreadable configuration file instead means
the gate cannot determine repository policy, so it permits and explains. These
are different inputs: coordination facts are retained conservatively, while an
unavailable policy file never silently selects enforce mode.

An unresolvable trunk or protected tip produces
`IntegrationEvidenceStatus::ObjectUnknown`. It creates a holding violation and
keeps edit checks blocked. Under the shipped `observe` mode, `integrate` reports
that violation and still updates trunk; `enforce` mode rejects the update. The
violation never expires. Restore the missing Git object and let reconciliation
revalidate the evidence.

## Claims and collisions

Every `check` or `claim` refused with `blocked_by_overlap` appends one
`overlap_refused` journal record naming the requester, the refused paths and
each holder with its own overlapping scopes. It records the final refusal in a
separate transaction and creates no reservation or ordering edge. If the audit
append fails, the refusal and its remedy stay unchanged.

A bare path passed to `claim` reserves that path and its whole subtree. A bare
path passed to `check` asks about exactly one file. Prefix either command's
argument with `file:` or `tree:` to override its default. Overlap follows path
components, so `crates/foo` and `crates/foobar` do not overlap. A path need not
exist before it is claimed. Comparisons ignore case when Git reports
`core.ignoreCase=true` for the repository.

Repository manifests such as `Cargo.toml`, `Cargo.lock`, and individual files
under `.claude/config` use ordinary exact exclusive claims. Paths touched only
for verification do not need claims.

Here is an actual collision from two linked worktrees. Branch `holder` owns
`tree:crates/shared`; branch `requester` asks for the same tree. The UUIDs below
are the binary's output from that repository.

```console
requester$ cargo berth claim tree:crates/shared --run 01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c --plan docs/work.md --phase requester --why "consume the shared API"
Reservation 01a0370c-860c-7d90-bd62-3497dd7063aa (coordination run 01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b) on refs/heads/holder (plan docs/work.md, phase holder, update the shared API) holds paths that overlap the requested paths; reduce the requested scopes or coordinate with the holder, then retry.
[exit 1]

requester$ cargo berth claim tree:crates/shared --run 01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c --plan docs/work.md --phase requester --why "consume the shared API" --after 01a0370c-860c-7d90-bd62-3497dd7063aa --overlap-why "the holder API must land first"
Claimed 1 reservation scope(s) as 01a0370c-890c-7312-969f-0af2605dfc82.
[exit 0]
```

The four answers are:

- `--before <holder>`: the requester integrates before the holder.
- `--after <holder>`: the requester integrates after the holder.
- `--defer <holder>`: neither may integrate until a later `sequence` command
  supplies an order. A deferral reserves nothing and adds no holder: it records
  an `answer` against the acting run's oldest active reservation, when one
  exists. `--defer` may repeat, so one claim answers every holder of a path.
- `--override <holder>`: editing is authorized without an integration order.
  A later `sequence` command can still order the pair.

`--before` and `--after` may also repeat, once per holder, and mix in one
claim, so one claim orders the requester against every holder of a path,
recording one ordering edge for each holder in the direction its own flag
chose. A requester that comes after a holder already merged and before a
holder still in flight names both:

```console
requester$ cargo berth claim src/panel.rs --after <merged-holder> --before <in-flight-holder> --overlap-why "builds on the merged phase; the in-flight phase builds on this one"
```

A holder named by both `--before` and `--after` is refused as invalid input.
`--defer` and `--override` cannot be combined with any other answer.

To re-rule an order, claim again with the opposite flag and `--replace`. While
an earlier reservation of the same run and worktree holds a live edge to that
holder pointing the other way, the new answer is refused at exit 1 with status
`contradicts_live_ordering`, naming the edge, and records nothing; with
`--replace` the claim retires that edge and records the new order in one
journal record. The earlier reservation stays live and keeps its other edges.
`--replace` with nothing to overturn is refused as invalid input, and it
requires `--before` or `--after`:

```console
requester$ cargo berth claim src/panel.rs --after <holder> --replace --overlap-why "the holder must land first after all"
```

Each answer requires `--overlap-why <text>` and records in that one
invocation. An answer that leaves a conflicting holder unnamed, or names a
reservation that does not conflict while another holder does, is refused at
exit 1 and records nothing. Give every holder its own `--before` or `--after`, or repeat
`--defer` once per holder; `--override` names one holder, so narrow the
requested scopes until one holder remains.

## Drift and the post-commit warning

`cargo berth drift` defaults to the cheap comparison. It compares the current
tracked-status and untracked-path fingerprint with the preceding observation,
answering “which path memberships changed since the last check?” It normally
runs two Git queries. If no usable fingerprint exists, it falls back to the full
comparison.

`cargo berth drift --full` compares committed, staged, unstaged, and untracked
paths with the reservation's protected phase-start commit. It answers “what has
changed since this reservation began?” It runs four Git queries for one
reservation and one extra committed-diff query for each additional reservation.
Both modes reconcile first and acquire the mutation lock; the cheap fingerprint
alone is not the complete command cost.

On a small scratch repository, five measured complete default calls took 0.12,
0.09, 0.10, 0.11, and 0.10 seconds. Those measurements include process startup,
reconciliation, lock acquisition, and comparison. A 0.20-second upper bound is
the integration budget derived from that measurement; repository size and Git
performance can increase it.

Use `--reservation <id>` to select a reservation. Without it, `drift` first uses
the harness session mapping, then accepts an implicit selection only when one
active reservation matches. Ambiguity is a usage error that names every
candidate:

```text
drift is ambiguous; choose one active reservation with --reservation: 01a036fd-c494-73c3-8999-9682008496f1, 01a036fd-c539-76f2-9121-2b4d79bf3075
[exit 5]
```

A result can have three consequences:

- An auto-widen appends scopes to the selected reservation.
- An incursion records that a local reservation entered paths held by a foreign
  reservation. The incident has a durable id and remains outstanding until
  `cargo berth resolve <reservation-id> --incursion <incident-id>` records its
  disposition.
- A collision refuses to widen. It reports the foreign holders and changes no
  reservation.

The `post-commit` hook examines every active reservation held by the invoking
worktree for incursions and collisions, without mutating those results. It can
auto-widen exactly one reservation: the session-mapped reservation, an explicit
`--reservation`, or the sole active candidate. If it cannot identify one, it
widens nothing and names `drift --reservation <id>`:

```text
Widened reservation 01a036fd-c84d-72c2-a2a6-44e0e7148f26 to cover file:outside.txt.
```

That is the single-reservation outcome. A two-reservation worktree reports
every incursion, leaves each scope unchanged when it cannot select a widening
subject, and points at the explicit command:

```text
cargo-berth could not complete the post-commit drift check. Changed paths outside.txt were not widened because attribution is ambiguous among reservations 01a036fd-c494-73c3-8999-9682008496f1, 01a036fd-c539-76f2-9121-2b4d79bf3075. Run `cargo-berth drift --reservation <id>` with one listed reservation. Run `cargo-berth drift --full` by hand; this commit remains in place.
```

That is the intended non-mutating outcome: the commit exists, no reservation
changed, and the paths can be attributed by hand. An unidentified coordination
run is reported only by the command, because there is no identity to journal:

```text
Changed paths outside.txt were not widened because no coordination run was identified. Set CARGO_BERTH_RUN to the run that owns the target reservation, then run `cargo-berth drift --reservation <id>`.
Incursion 01a036fe-2b98-7e11-8ebb-af53d83640bf: reservation 01a036fd-cbbc-7ce3-8a72-6f1ee19c4693 entered shared/entered.txt held by foreign reservation(s) 01a036fd-cd09-7c10-b121-354321926b1b. Stop and resolve the overlap with `cargo-berth resolve 01a036fd-cbbc-7ce3-8a72-6f1ee19c4693 --incursion 01a036fe-2b98-7e11-8ebb-af53d83640bf` before making more changes.
Incursion 01a036fe-2b98-7e11-8ebb-af664b883b7c: reservation 01a036fd-cc5e-7b12-bcf8-e4f18ca90755 entered shared/entered.txt held by foreign reservation(s) 01a036fd-cd09-7c10-b121-354321926b1b. Stop and resolve the overlap with `cargo-berth resolve 01a036fd-cc5e-7b12-bcf8-e4f18ca90755 --incursion 01a036fe-2b98-7e11-8ebb-af664b883b7c` before making more changes.
```

`CARGO_BERTH_BYPASS=1` skips the whole post-commit check.

## Board

`board` reconciles the journal with Git before rendering. It has three output
modes:

- Bare `cargo berth board` opens a full-screen view only when both standard
  input and standard output are terminals. A normal quit restores the terminal,
  exits 0, and prints nothing afterwards.
- Bare `cargo berth board` with either stream redirected prints one pointer line
  plus any recovered-bypass notices. It does not print board rows. Redirected
  standard input therefore selects this mode even when standard output remains
  attached to a terminal.
- `cargo berth board --json` is the only mode that emits board facts. Use it for
  every script.

The terminal panes are **Overview**, **Reservations**, **Integration
constraints**, **Answers and bypasses**, **Incursions**, and **Alerts**. Press
`q` to quit, `Tab` or `Shift-Tab` to move between panes, arrows to scroll or pan,
`Home`/`End` to jump, and `PageUp`/`PageDown` to page.

The terminal checks the journal once a second, including while keys or resize
events arrive. A changed journal triggers reconciliation and refreshes every
pane, so new reservations appear without reopening the board. Selection and
scroll positions survive a refresh, clamped to the new content. A failed refresh
keeps the last good board, shows the error in the status line, and retries on the
next check.

Overview contains only the Reservations table. Raw diagnostics, including
journal positions, recovered bypasses, integration order, targets, and Git cost,
remain available through `board --json`; they are omitted from terminal panes.

If the terminal fails before its first frame, the command exits 0 and its
envelope still carries the board with a terminal diagnostic; rerun with
`--json`. If it fails after a frame was visible, it prints no facts and exits 7;
the user already saw the board, and should rerun with `--json`. Text mode has no
status field, so scripts must use the exit code and JSON status.

The redirected form was observed as:

```text
The reservation board was read. Use `cargo-berth board --json` to inspect it.
Recovered bypass marker cargo-berth-pending-bypass-redirect-example.json: a bypass recorded earlier while the journal was unwritable has now been filed in the journal.
```

The interactive run displayed the six panes and, after `q`, restored the
terminal and emitted no line. The corresponding `--json` run emitted the facts
below.

The full envelope schema — every payload variant and every journal record type —
is in [JSON and journal contract](https://github.com/natepiano/cargo-liner/blob/main/docs/cargo-berth/as-built/json-contract.md).

## Configuration

`cargo berth init` writes `.claude/config/berth.toml` at the main worktree root
with these fields:

```toml
trunk = "main"
maximum_reservations = 128
maximum_ordering_edges = 512
gate_mode = "observe"
```

- `trunk`: the local branch whose update counts as integration.
- `maximum_reservations`: the maximum number of live reservations retained at
  once.
- `maximum_ordering_edges`: the maximum number of live ordering constraints.
- `gate_mode`: `observe` reports and permits; `enforce` reports and rejects.

Two optional fields are not written by default. The main worktree's file
supplies both whenever that file exists:

- `approver`: the absolute worktree path whose session chooses overlap answers,
  for example `approver = "/home/me/rust/project_catalyst"`. Unset, the refused
  session chooses.
- `default_answer`: the answer recorded when an overlap arrives without one. The
  only value is `"first_ready"`. A `claim` that overlaps holders and names no
  answer then records an `--override` answer to every holder of the requested
  paths, reserves nothing, adds no holder, and reports status `answered`. A
  first-touch edit that overlaps holders records the same answer and proceeds;
  its clear `check` payload names those holders in `answered`. No integration
  order is recorded and neither lane is held: whichever checkpoint is ready
  first merges first, and the other lane brings that work in through its own
  git merge. The overlap stays on the board. The recorded reason names
  `default_answer` and `berth.toml`. Unset, an overlap without an answer is
  refused as before.

Missing fields take these defaults. Unknown fields, duplicates, invalid values,
and an unreadable file are configuration errors.

## Recovery and identity

How edit authorization resolves, how bypasses are audited, and how to recover a
damaged ledger are in [Operations](https://github.com/natepiano/cargo-liner/blob/main/docs/cargo-berth/as-built/operations.md).

## Process exit codes

The meanings in this table are the executable's public contract:

| Code | Meaning |
| ---: | --- |
| 0 | The command may proceed. |
| 1 | A reservation overlap blocks the command. |
| 2 | An unsatisfied ordering edge blocks the command, or `hook pre-tool-use` refuses the edit. For `release`: the reservation ended before, and its target lost the integrated commit. |
| 4 | The ledger cannot be read. Edit paths fail open; `integrate` fails closed. |
| 5 | The command line is invalid. |
| 6 | Another mutation holds the ledger lock, or the first read of the earlier claims after an update is not complete, or a worktree with a reservation could not be read; if the message names a cause, repair it first, then retry the command. |
| 7 | The board was handed a terminal and the terminal failed. |
| 8 | `release` finished, and the reservation stays open until its work is integrated, or until a read of the remote confirms the merge. This includes a failed comparison after a new checkpoint. |
| 9 | `release` saved no new checkpoint and cannot judge the open reservation. The `cause` in the JSON payload gives the reason. |

`hook post-tool-use` and `hook session-start` always exit 0. They report on work
that is already finished and block nothing, so their whole answer is in the
response object and never in the process status.

Each command envelope has the common fields `output_contract_version`,
`verb`, `status`, `exit_code`, `reservations`, `blocked_by`, `message`, and
`presentation`, followed by a typed `payload`. The payload variants are in
[JSON and journal contract](https://github.com/natepiano/cargo-liner/blob/main/docs/cargo-berth/as-built/json-contract.md).

## Where the rest of the documentation lives

This crate is one member of a workspace, and the longer references sit in the
repository at `docs/cargo-berth/` rather than inside the published package. The
links below are absolute so they resolve from crates.io as well as a checkout.

- [JSON and journal contract](https://github.com/natepiano/cargo-liner/blob/main/docs/cargo-berth/as-built/json-contract.md) — the envelope `--json`
  emits, every payload variant, and every journal record type.
- [Operations](https://github.com/natepiano/cargo-liner/blob/main/docs/cargo-berth/as-built/operations.md) — how edit authorization resolves, how
  bypasses are audited, and how to recover a damaged ledger.

## Deliberate omissions

`cargo-berth` does not choose merge order, read plans, track phases, parse work
orders, or coordinate paths across repositories. One ledger belongs to one Git
repository. A harness can supply plan and phase labels as provenance, but the
binary treats them only as text.
