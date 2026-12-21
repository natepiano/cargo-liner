# cargo-tonnage

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** A Linux service that keeps the sizes of the tracked folders of each configured root current and writes them for the Disks page.

> **As-built disposition: create**

## Delegation Context

- **Project:** `crates/cargo-tonnage` (new) — a service that follows each configured root with fanotify. It keeps one size for each tracked folder (the root and the folders at most 1 or 2 levels below it) and writes them to one JSON file.
- **Project started:** 2026-12-01T23:47:51.147+00:00
- **Stack:** Rust edition 2024, toolchain from `rust-toolchain.toml`. `rustix` 1.1 (`fs`, `mount`, `system`), `libc` 0.2.189 (fanotify and file handles), `clap`, `serde`, `serde_json`, `toml`, `rustc-hash`, `tempfile`. No `tui_pane` dependency: the service has no screen.
- **Layout:** `crates/cargo-tonnage/src/{main,cli,config,constants,file_handle,folder_contents}.rs`, `src/folder_tree/`, `src/drive/`, `src/follow/`, `src/output/`, `src/control/`, and `crates/cargo-tonnage/tests/`.
- **Key files:**
  - `Cargo.toml` — workspace members (`crates/*`), dependency versions and lints.
  - `crates/cargo-tile/src/hook.rs:1051` — Unix socket pattern: private directory, socket mode 0600, owned-file removal on drop.
  - `crates/cargo-tile/src/cli.rs:143` — the `cargo tile` word that cargo adds.
  - `crates/tui_pane/src/disk_usage.rs` — `HardLinks`; its rule "count an inode once" is the rule here.
  - `crates/cargo-port/src/scan/disk_measurements.rs` — cargo-port's index. It keeps a full path for each file: about 750 bytes for each file, so 3.3 GB for `/build`.
  - `/home/natepiano/.claude/scripts/disks/measure.py` — the present `du` measure that this output replaces.
- **Test lanes:** `crates/cargo-tonnage/tests/`
- **Build:** `bash ~/.claude/scripts/direct/verify.sh check cargo-tonnage`
- **Test:** `bash ~/.claude/scripts/direct/verify.sh test cargo-tonnage`
- **Lint:** `bash ~/.claude/scripts/direct/verify.sh lint cargo-tonnage`
- **Invariants:**
  - A size is `st_blocks * 512`. A folder's size includes its own blocks and its children. (report unit, 2026-12-01: as `du -B1`.)
  - A hard-linked inode counts once on each drive. (report unit, 2026-12-01.)
  - No configured value is in the code. `/etc/cargo-tonnage.toml` holds the roots, limits, times and folder. (User rule "no hard-coded config", 2026-10-31.)
  - The service writes only in its runtime folder on `/run`. A write on a measured drive would change the sizes that it reports. (Plan author.)
  - The service never holds a file open on a measured drive longer than one folder read. (Plan author: a held folder blocks an unmount.)
  - The service code is Linux only. On other systems the crate compiles, prints one line and exits 1. (Plan author: the Mac is out of scope in List 1120.)
  - A type makes an invalid state impossible. No placeholder values, no `bool` that stands for a state. (User rule.)
  - The approved `unsafe` calls are `name_to_handle_at` (showrunner, 2026-12-02 00:10 EST) and `open_by_handle_at` (showrunner, 2026-12-08 11:58 PST: FFI only, the result fd into an `OwnedFd` at once), both in `src/file_handle.rs`. No other `unsafe` item without a new ruling. fanotify uses nix 0.29 with the `fanotify` feature for initialization and marks, and `AsFd` with a safe read for the parser. Each approved unsafe block has a `// SAFETY:` line and an allow with a reason. (Workspace lint.)
  - Each test is less than 1 s at normal load. (User rule.)

## Output contract

Version 2, from Phase 4, extended in Phase 6. Agreed with the report unit on 2026-12-01 as version 1 (reader: the Disks page, List 1099). Version 2 replaces version 1 at the Phase 9 deploy.

1. File `/run/cargo-tonnage/sizes.json`, mode 0644, in a folder of mode 0755, replaced by rename:

   ```json
   {"version":2,"host":"natedev","updated_at":1796170000,
    "roots":[{"path":"/build","depth":2,"follow":"index","state":"ready","walked_at":1796169000,"error":null,
              "attempt_id":3,
              "folders":{"/build":{"bytes":3100000000000,"measured_at":1796170000},
                         "/build/hana":{"bytes":900000000000,"measured_at":1796170000}},
              "folder_samples":{"2f6275696c64":{"bytes":3100000000000,"measured_at":1796170000},
                                "2f6275696c642f68616e61":{"bytes":900000000000,"measured_at":1796170000}},
              "refusals":[]}]}
   ```

2. `state` is `walking`, `ready` or `error`, for each root. `walked_at` is null until the first walk of the root is complete. `error` is one line in the `error` state and null in the others; it can also describe a watch failure or a nested root error.
3. `folders` holds each tracked folder of the root and no other folder, keyed by display path. `measured_at` is the time of the newest size of that folder. It is null until the service reads the folder. Paths are absolute. A path that is not UTF-8 is written with replacement characters. `folder_samples` holds the same samples keyed by the lowercase hexadecimal bytes of each path; use it when two display paths can be equal.
4. `attempt_id` is an unsigned 64-bit integer for each root. It is 1 for the first walk of each service run and increases by one when each rewalk starts, for a success or a failure. A request refused before the walk starts (for example a failed containment probe) leaves it unchanged. A publication with no new walk keeps it.
5. `refusals` lists the failed reads owned by the root, one `{path, path_bytes, cause}` entry for each failed path, also below the sample depth. An entry clears when the scan of that exact folder succeeds. A root read refusal uses the root path itself.
6. A write occurs after a report changes, at most one time each `settle_seconds`, and at least one time each `refresh_seconds`.
7. `cargo-tonnage rewalk [--root <path>]` exits 0 at once when the service accepts it. It exits 1 with one line on stderr when the service does not run, does not know the root, or refuses the request. Sizes stay live during a rewalk.

## Phases

### Phase 1 — Folder tree and folder scan  · status: done

#### As-built

- `crates/cargo-tonnage` is a binary crate, version `0.1.0-dev`. Its modules are `#[cfg(all(target_os = "linux", test))]`, because no service code calls them yet. `main` prints one line and exits 1.
- `file_handle::FileHandle` is the identity of a file on its drive: a `kind` and 12 bytes. `FileHandle::of(folder, name)` and `of_open(fd)` make it. `read_handle` holds the one approved `unsafe` call, `libc::name_to_handle_at`, with a `// SAFETY:` line and a reasoned allow.
- `FolderContents::read(BorrowedFd)` lists one folder with `rustix::fs::RawDir` (32 KiB buffer) and `statx(AT_SYMLINK_NOFOLLOW)`: own bytes, linked names and subfolders. A size is `st_blocks * 512`.
- `drive::Drive { mount, folder }` opens a drive with `open_tree(OPEN_TREE_CLONE)`. `open_folder(relative)` uses `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV)`. `new_tree()` makes the tree; `folder(path)` is test-only.
- `folder_tree::FolderTree` is an arena keyed by handle. Each folder has a `LastScan` walk number and a `Location::{Reachable { path, file_handle }, Detached, Gone}`. Methods: `apply`, `start_walk`, `find`, `holders_of`, `folders_of(keep_bytes)`, `drop_detached`. `break_cycle` handles a folder that moves below one of its own children. `LinkTable` keeps the holders of each linked file and removes a file with no holders.
- `drive::Walk { pending, moved }`: `start(&mut tree)` walks the complete drive and is also the rewalk. `step(&mut tree, &drive) -> WalkProgress` reads one folder. `add(folder)`, `retry_moved()` and `scan_link(&mut tree, &drive, handle)` serve change batches. A folder that is not at its path (moved, `ENOENT`, `ENOTDIR`, `ELOOP`, `EAGAIN`) goes to `moved` for `retry_moved`; a refused folder is skipped.

**Files:**
- `crates/cargo-tonnage/Cargo.toml`, `README.md`, `CHANGELOG.md` — the crate
- `crates/cargo-tonnage/src/main.rs`, `src/constants.rs` — entry and limits
- `crates/cargo-tonnage/src/file_handle.rs` — file identity
- `crates/cargo-tonnage/src/folder_contents.rs` — one folder read
- `crates/cargo-tonnage/src/folder_tree/{mod,arena,link_table}.rs` — sizes, moves, hard links
- `crates/cargo-tonnage/src/drive/{mod,walk}.rs` — drive open and walk

**Binds later work:** `Walk::step` reports `Complete` when `pending` is empty, also with moved or refused folders unresolved. `scan_link` stops at the first holder that still has the name. A file that gets a second name and grows through that name keeps its old size until the folder of its first name is scanned again (README).

**Gotchas:**
- No crate in the workspace wraps `name_to_handle_at` or `open_by_handle_at`, and rustix has no fanotify. nix 0.29 `sys::fanotify` (feature `fanotify`) gives safe `init` and `mark`, but its `read_events` drops the file-handle records, so a parser reads the fd itself.
- A plan-doc edit during a phase makes a second berth reservation with the same start commit; the checkpoint release then refuses until that reservation is retired.

### Phase 2 — Sizes file, configuration and rewalk command  · status: done

**Depends on:** Phase 1

#### As-built

- `cargo-tonnage serve` reads `/etc/cargo-tonnage.toml` (or `--config <path>`), opens each drive in its own `DriveWorker` thread, walks it, and writes `sizes.json` in the output contract form. `cargo-tonnage rewalk [--drive <mount>]` asks the running service for a rewalk over `control.sock`. `cargo tonnage ...` and a hidden `tonnage` subcommand hold the same commands.
- `config::Config`: every key (`drives`, `keep_bytes`, `settle_seconds`, `refresh_seconds`, `runtime_directory`) is required, and each error names its key. `Problem::ShorterThanSettle` refuses a refresh below the settle time.
- `drive/worker.rs`: `DriveWorker` and `DriveCommand::Rewalk` (its only variant). `DriveThread::run` blocks on `recv`, then drains queued commands with `try_recv` before one rewalk. `DriveSession::{Closed, Open(OpenDrive)}`; `OpenDrive::{measure, walk, scan}`. `measure` walks, then calls `FolderTree::drop_detached` two times. `walk_with_retry` runs the walk again once on `WalkError::Move`. `Reporter::send_tree` sends each report.
- `drive/walk.rs`: `Walk { pending, unread: FxHashMap<FolderId, FolderIssue> }` with `FolderIssue::{Refused { path, source }, Detached, Moved(path)}`, `retry_moved`, `retry_unread` and `result(&tree, mount) -> Result<(), WalkError>` (`WalkError::{Read, Move}`). A refused folder read is `error` with the path and cause on one line; `walked_at` changes only after a successful walk.
- `output/`: `DriveReport { state, folders }`, `DriveState` (`walking` / `ready` / `error`), `WalkHistory::{NeverCompleted, LastCompleted(UnixSeconds)}` (nullable `walked_at` only in JSON), `FolderSizes` (mount first), `SizesFile`. `Publisher` and `WriteSchedule` write at a change, at least `settle_seconds` apart, and at `refresh_seconds` with no change. `SizesWriter` writes the fixed `sizes.json.new` (`O_NOFOLLOW`, truncate, mode 0644) and renames it.
- `control/`: `ControlSocket::bind` binds, sets mode 0600 and listens. It replaces a stale socket only after a file-type check and a refused connect. One one-second deadline covers the request line. `RewalkTarget::{AllDrives, OneDrive}`; the answer is `ok` or `error: <line>`, and the client exits 0 or 1.
- `service.rs` (`serve`, `host_name` from `uname`), `text.rs` (`one_line`); `anyhow` carries startup errors.

**Files:**
- `crates/cargo-tonnage/src/{cli,config,constants,service,text,main}.rs` — commands, configuration, startup
- `crates/cargo-tonnage/src/drive/worker.rs` — drive thread
- `crates/cargo-tonnage/src/drive/walk.rs` — walk access, retries and result
- `crates/cargo-tonnage/src/output/{mod,drive_report,sizes_file,publisher}.rs` — file form and writes
- `crates/cargo-tonnage/src/control/{mod,client,request,line,server}.rs` — socket and client
- `crates/cargo-tonnage/tests/serve.rs` — process tests in `unshare -Urm`

**Binds later work:** `DriveThread::run` drains only `Rewalk`; change following must keep each queued change. `Walk::add`, `Walk::scan_link`, `FolderTree::find` (returns `Option<FolderId>`), `FolderTree::holders_of` and `LinkTable::holders` are still test-only. The publisher writes only the newest report, so a lasting `error` reaches `sizes.json` and a short one that a later report replaces does not. `tests/serve.rs` runs `serve` in `unshare -Urm` and reads only the first sizes.

**Gotchas:**
- `FolderTree::drop_detached` removes a folder only at the second call after it detaches.
- `the_publisher_writes_a_change_then_refreshes_the_same_report` uses a 150 ms real-time window.
- A test run is canceled when a source file changes before its build.

**Ruled out:** a deploy of this phase alone — a known folder moved during a rewalk into a folder already read loses its bytes until change events exist.

### Phase 3 — Follow changes with fanotify  · status: done

**Depends on:** Phase 1, Phase 2

#### As-built

- `follow::DriveWatch`: one fanotify group for each drive with one `FAN_MARK_FILESYSTEM` mark (`FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_FID | FAN_REPORT_DIR_FID`; `FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_MODIFY | FAN_CLOSE_WRITE | FAN_ATTRIB | FAN_ONDIR`). The mark is set before the walk. A handle outside the drive view is unknown to the tree and is skipped. `follow/reader.rs` `KernelReader` is the only work of the reader thread: `poll`, then read until `EAGAIN`.
- The parser in `follow/fanotify.rs` is safe code. It gives `Change::{Folder(FileHandle), LinkedFile(FileHandle), Lost(LostChanges)}` and `LostChanges::{QueueOverflow, MalformedBuffer(String)}`. A file event gives its parent as `Folder` and the file as `LinkedFile`; a directory event (`FAN_ONDIR`) gives `Folder` only. A record with no usable handle is `Lost(MalformedBuffer)`. Event handles convert in `file_handle.rs` with the `name_to_handle_at` rules, so they equal walk handles.
- `follow/batch.rs`: `WaitingChanges::{Pending(ChangedHandles), Lost(LostChanges)}` starts from a first `Change`, so a waiting batch is never empty; `Lost` absorbs pending changes. `ChangeBatch` is made at `take_due`. A batch settles `settle_seconds` from its first change; later changes do not extend it. `follow::settle_remaining` saturates.
- `DriveCommand::{Rewalk, Changed}`. `DriveThread::run` never loses a `Changed`; a queued `Rewalk` takes priority and keeps the changes for the rewalk.
- `drive/open_drive.rs`: `OpenDrive`, `WatchInstaller`, `WatchState`, `SweepSchedule::{Idle, StartedAt(Instant)}` and `DriveWake::{OnCommand, After(Duration)}`. A change batch scans each known folder one time through `Walk::follow()` (keeps the walk number), then `retry_moved` and one `drop_detached`. `Walk::sweep` returns `DetachedFolders`; a sweep with no kernel event corrects detached folders about 2 × `settle_seconds` later, also while a newer batch settles.
- `drive/drive_walk.rs` `DriveWalk`: the full walk takes the batch between folder reads, and at walk end drains the group until `EAGAIN`, scans the batch and steps until `pending` is empty. `Walk::result` fails only for a refused read. `WalkError::Move` and `walk_with_retry` are gone.
- `FolderTree::find` returns `FolderLookup`. `FolderContents::read` records the inode of each single-name file; each folder keeps them in a sorted `Box<[u64]>`. A linked file with fewer known names than its link count makes the batch scan the folder that holds the inode, so a hard-linked inode counts once with no rewalk.
- Failures: a lost change (queue overflow, malformed buffer) writes `cargo-tonnage: <mount>: <cause>` to stderr and starts a rewalk; a second loss during the rewalk starts it again. A reader failure writes one line, installs a new watch and rewalks. A watch install failure (`cannot mark the filesystem with fanotify: <cause>`) gives drive `error` and keeps `walked_at`; each `rewalk` tries the install again. A refused folder read in a batch gives `error` with the path; sizes and `walked_at` stay.

**Files:**
- `crates/cargo-tonnage/src/follow/{mod,fanotify,batch,reader}.rs` — watch, parser, waiting batch, reader thread
- `crates/cargo-tonnage/src/drive/{worker,open_drive,drive_walk,walk,mod}.rs` — drive thread, open drive state, full walk, batch scans
- `crates/cargo-tonnage/src/folder_tree/{mod,arena,link_table}.rs`, `src/folder_contents.rs`, `src/file_handle.rs` — folder lookup, single-name inode index, event handles
- `crates/cargo-tonnage/tests/follow.rs`, `tests/support/mod.rs` — live follow test (`#[ignore]`) and the shared process fixture of `tests/serve.rs`

**Binds later work:** The overflow journal line is `cargo-tonnage: <mount>: fanotify queue overflow`. `FolderTree::single_name_folder` returns `Option<FolderId>`, and `Change::LinkedFile` also carries files with one name. The ext4 extended-attribute case of the live test needs `CAP_SYS_ADMIN`.

**Gotchas:**
- Below kernel 6.16, the kernel refuses `FAN_MARK_FILESYSTEM` on a tmpfs in a user namespace (`EPERM`). `tests/support` skips that case only below 6.16.
- A write through a file opened by handle (`open_by_handle_at`) can give no folder event; the README states this limit.
- A shared writable mapping sends no `FAN_MODIFY`; its blocks count at `FAN_CLOSE_WRITE`.
- The live test `a_filesystem_watch_keeps_live_sizes_equal_to_du` runs on natedev in `unshare -Urm` (10,000 changes, settle 2, about 21 s).

### Phase 4 — Tracked roots and the measure-again mode  · status: done

**Depends on:** Phase 3

#### As-built

- Configuration `/etc/cargo-tonnage.toml`: `[[roots]]` tables with `path`, `depth` (0, 1 or 2) and `follow` (`"index"` or `"measure"`); a `[measure]` table with `interval_seconds` and `processor_share`; `settle_seconds`, `refresh_seconds` and `runtime_directory`. Each key is required, unknown keys are refused, and each error names its full key. `drives` and `keep_bytes` are removed. `rewalk --drive` is `rewalk --root`.
- The tracked folders of a root are the root and each folder at most `depth` levels below it, on its filesystem. A nested root owns its folder records; the outer root adds the inner size to its tracked parents and its scan skips the inner root, also through a bind mount. Nesting is decided by folder file handle (`src/roots/layout.rs`); a failed probe is `Containment::ProbeFailed` and reports an error.
- One fanotify group with one `FAN_MARK_FILESYSTEM` mark for each filesystem, shared by its roots.
- `follow = "measure"`: an event marks the tracked folder that holds it as changed. After `settle_seconds` the service measures that folder again as `du -x -B1` does. The next measure of a folder waits at least `measure.interval_seconds` after the previous one ends, and at least its processor time divided by `measure.processor_share`.
- `follow = "index"` uses the Phase 3 folder tree. An ownership rewalk keeps each folder's last complete size and sample time until its subtree is read and its changes drained, and drops a deleted folder at its parent read (`src/drive/index_samples.rs`).
- `sizes.json` is version 2 (see Output contract). A root without file-handle support reports its own error; the other roots start.

**Files:**
- `crates/cargo-tonnage/src/config.rs` — the configuration file and its errors
- `crates/cargo-tonnage/src/roots/` — tracked folders and the nested-root layout
- `crates/cargo-tonnage/src/measure/` — one folder measure, its schedule and limits, and the measure worker
- `crates/cargo-tonnage/src/follow/filesystems.rs` — one group for each filesystem
- `crates/cargo-tonnage/src/drive/` — index walks, rewalk and index samples; test-only pause hooks in `drive_walk.rs`
- `crates/cargo-tonnage/src/output/folder_sizes.rs`, `publisher.rs` — version 2 report and its publication
- `crates/cargo-tonnage/tests/follow/measure.rs`, `tests/follow/index_rewalk.rs`, `tests/support/namespace.rs` — process tests in `unshare -Urm` on tmpfs

**Binds later work:** the index report contract: complete samples kept during an ownership rewalk, worker-owned folder membership, and their tests `rewalk_ownership_in_mode` and `tests/follow/index_rewalk.rs`. The workers and the publisher change the root layout together.

**Gotchas:**
- `/session` is a bind mount of `/home/natepiano/session`. Compare device ids before the handle probes, so a filesystem without handle support does not stop other roots.
- A nested root that opens late changes root ownership only at a rewalk.
- A new file made by a worker must be in the phase reservation before the checkpoint, or a stray first-touch reservation blocks the release.

**Ruled out:** a flat `measure_interval_seconds` / `measure_processor_share` key form — the settings of one feature form a table.

### Phase 5 — File index for the "index" roots  · status: done

**Depends on:** Phase 4

#### As-built

- `src/index/` holds one record for each inode of an index root: its blocks and its `TrackedFolderId`, at most 16 bytes of data, keyed by inode number and generation. The index holds no path and no name. `DirectoryId` names a folder, `TrackedFolderId` a tracked folder, and `FileIndex` is the store (`storage.rs`).
- A lookup returns `IndexLookup::{Found, Stale, Outside}`; a reused inode number has a new generation and gives a new record.
- The group reports `FAN_REPORT_TARGET_FID`. The batch keeps the operation, parent handle, name and target handle of each event and merges repeated events for one target (`follow/batch.rs`).
- Create, change and delete correct one record and one tracked-folder total. A moved file moves its blocks. A moved folder is walked at its new place only; a folder moved out of every root loses its records. An overflow starts a rewalk.
- A hard-linked inode counts one time in each root total. An ownership rewalk keeps the last complete samples and corrects the owned holder of a link across a nested-root boundary.
- An unread index folder is written as `"measured_at": null`; `FolderSizes::get` returns a named result.
- `folder_tree/` is removed. `drive/index_walk.rs`, `index_changes.rs`, `index_root.rs` and `index_samples.rs` walk and update index roots.
- Memory on natedev (`/build`, about 4.52 million records, 14 unreadable folders): peak 177.06 MB, steady 164.92 MB after the first walk and 157.93 MB after the rewalk. The README records the counts and the load.

**Files:**
- `crates/cargo-tonnage/src/index/` — inode records, identity types, tracked-folder totals
- `crates/cargo-tonnage/src/drive/index_*.rs` — index walks, events to records, rewalk samples
- `crates/cargo-tonnage/src/follow/` — target FID and the batch result
- `crates/cargo-tonnage/src/output/` — unread samples and the named lookup result
- `crates/cargo-tonnage/tests/follow/index.rs`, `tests/follow/index_rewalk.rs` — cases against `du -x -B1` and the publication deadline

**Binds later work:** an unread sample is `bytes: 0` with `measured_at: null`; a measured zero has a `measured_at`; a folder outside the report has no entry. During `walking` a root keeps its last complete sizes and ages.

**Gotchas:**
- `hand_made` runs cannot read `/build`. The memory test `the_build_index_fits_in_200_mb` runs as a copied release test binary through `detached_runs`.
- Live deadline tests measure from the first event of a batch to the `sizes.json` rename on one monotonic clock (strace timestamps). A reader that wakes late must not decide the deadline. Plain `du` comparisons wait up to 5 s.

### Phase 6 — Disks page, service text and measure tools  · status: done

**Depends on:** Phase 5

#### As-built

- `sizes.json` version 2 roots carry `attempt_id`, `refusals` and `folder_samples`. `attempt_id` is a u64: 1 for each service run, +1 at each walk start. `refusals` holds `{path, path_bytes, cause}` for each failed path; a folder's own successful scan clears its entry. `folder_samples` keys are lowercase hex path bytes.
- `roots::join_relative` (`src/roots/mod.rs`) builds sample and refusal paths in both follow modes; an empty suffix returns the root path.
- A failed containment probe at start stops the service before the first write, with the cause on stderr. A failed probe or a refused send during `rewalk` reaches the CLI (exit 1) and keeps the last healthy report.
- The README gives the probe diagnostics and retries, the new fields and the sample states. The CHANGELOG has no folder tree line.
- Outside the repository: the Disks page (`~/.claude`, ef66ddfc79) reads the integer `attempt_id`. The measure tools (unit session `phases/4/measure/`) read version 2 for the six roots; `du_compare` reads `refusals`; `update_time` keeps the first index latency and waits for the measure sample. The NixOS text is `phases/6/nixos_text.md`, held for live acceptance.

**Files:**
- `crates/cargo-tonnage/src/drive/{index_walk,index_samples,open_drive,worker,drive_walk,mod}.rs` — refusals, attempt start, root paths
- `crates/cargo-tonnage/src/measure/{tracked,scan,worker,mod}.rs` — per-folder scan failures
- `crates/cargo-tonnage/src/output/{drive_report,folder_sizes,publisher,sizes_file}.rs` — the new report fields
- `crates/cargo-tonnage/src/roots/mod.rs` — `join_relative`
- `crates/cargo-tonnage/tests/follow/{refusal_report,measure,index_rewalk}.rs`, `tests/serve.rs` — tests, including the failed rewalk probe that keeps the healthy report

**Binds later work:** the live acceptance rehearsal uses `--refusal-reports` from the serializer test. The `du` comparison reads `refusals`. The rewalk-path check reads `attempt_id`.

**Gotchas:**
- A request refused before the walk (failed containment probe) leaves `attempt_id` unchanged; the CLI exits 1.
- `attempt_id` restarts at 1 after a service restart.

**Ruled out:** parsing the service error text to attribute refusals — it cannot be exact.

### Phase 7 — Named states for the walk need and the drained samples  · status: done

**Depends on:** Phase 6

#### As-built

- `OpenDrive` (`src/drive/open_drive.rs`) holds `walk_need: WalkNeed`, with `WalkNeed::{Due, NotDue}`. `Due` makes the next change scan start an attempt and walk before it reads the watch batch. A drained walk sets `NotDue`; a failed read sets `Due`.
- `IndexSamples` (`src/drive/index_samples.rs`) holds `drained: LastDrainedSamples`, with `LastDrainedSamples::{NotDrainedYet, Drained { folders, excluded }}`. A failed drain reports the drained samples when they exist, else unread index samples.
- Behaviour, attempt starts and refusal clearing are as in Phase 6.

**Files:**
- `crates/cargo-tonnage/src/drive/open_drive.rs` — the walk need state
- `crates/cargo-tonnage/src/drive/index_samples.rs` — the last drained samples state

**Gotchas:** one index follow test timed out once after a file delete and passed on the rerun.

**Ruled out:** `LastWalkDrained` as the variant name — it stays set after a later drain fails.

### Phase 8 — Index follow test deadline after a file delete  · status: done

**Depends on:** Phase 7

#### As-built

- Cause: a plain unlink in an index root gives a target-only `FAN_ATTRIB` and a named `FAN_DELETE`. The handle open of the target returns `EPERM`, and the old code started a rewalk, which the test rejected.
- `src/drive/index_changes.rs`: after `EPERM` from `handle.open_entry`, `NameEvidence::{SurvivingName, RemovalObserved, Unconfirmed}` decides the target. `RemovalObserved` needs one indexed link, a delete of the target in the batch, and only delete or change events for it. Any create or move keeps `EPERM` and starts the rewalk. Other lookup errors return as themselves.
- `follow::TargetEvents` reports `at_parent` and `has_event_without_parent` for a target in a batch.
- 20 repeats of the index follow test pass; the longest takes 0.552 s.

**Files:**
- `crates/cargo-tonnage/src/drive/index_changes.rs` — removal proof after `EPERM`
- `crates/cargo-tonnage/src/follow/batch.rs`, `fanotify.rs`, `mod.rs` — target events of a batch
- `crates/cargo-tonnage/tests/follow/index.rs` — holds the deleted file open; `attempt_id` stays 1
- `crates/cargo-tonnage/tests/follow/index_rewalk.rs` — rewalk cases (unnamed move, hard-link delete, create plus delete); namespace tests require `EPERM`

**Ruled out:** a removal proof that allows no other event for the target — the live unlink carries `FAN_ATTRIB`, so it rewalked.

### Phase 9 — Live acceptance on natedev  · status: blocked on nate's word

**Depends on:** Phase 15

#### Work Order

**Goal:** The service runs on natedev with the natedev roots, and its cost and sizes are measured.

**Spec:** Step 1 needs no word of nate. One worker completes the measure tools in the unit session folder `phases/4/measure/` and rehearses them on fixtures:
- `service_cost.py` also records the disk bytes that the service cgroup reads (`io.stat` difference) with the elapsed time, and the `attempt_id` of each root. More than one walk in a sample fails the sample.
- `du_compare.py` repeats the comparison for a folder that differs, until it agrees or a bound ends. The bound is three times the longest wait in the README (hard links in measure roots). A difference that stays is an error; one that ends is recorded as temporary. It lists the folders above a refused folder apart, because they keep an earlier size, and compares them again after the refusal clears.
- `RUN.md` gets a procedure for a forced overflow in an isolated unit, with the recovery check for each root that shares the watch, and a procedure for the rewalk checks with an isolated refusal fixture.

Step 2: nate gives a second word before the install and the NixOS change. nate applies the NixOS change. Then the director runs the measure tools and records the results in the README:
- First walk, and 1-hour cost: the deployed process with all six roots through startup, steady changes and one rewalk. Whole-service processor, peak memory, and the bytes that the service cgroup reads from disk (`io.stat`). The per-folder processor share does not cap the total. Before the change read of one tracked folder, the service read 29 TB in 18 hours (List 1120); report the new rate beside that number.
- Overflow: a forced overflow writes its journal line and ends in a rewalk and a `ready` report that matches `du`.
- Update time for `/build`: one monotonic clock from the first event of a batch to the matching `sizes.json` rename, minus the configured settle, under steady changes while the measure roots also publish.
- 100,000 small writes: each folder matches `du` after the writes settle. Run this sample apart from the 1-hour sample, because it restarts the service.
- `du` difference for each tracked folder of all six roots.

- Rewalk paths: after one accepted rewalk, each root's `attempt_id` advances by exactly 1, a completed report follows, and a refresh with no walk keeps the ID. A controlled containment probe refusal exits 1, shows its cause, and keeps the earlier IDs and samples.
- Forced overflow runs apart from the 1-hour cost window: an isolated stimulus on one named root; pass when the journal line, an advanced `attempt_id`, a `ready` report and `du` agreement all follow.

Limits: total memory 200 MB as the service cgroup peak (the NixOS `MemoryMax = "2G"` is a separate guard); mean processor 5% of one core; for `/build`, a size less than 2 s after its settle time ends; each folder within 0.1% of `du -x -B1` between the two `du` captures, with disjoint hard-link groups for index roots. Record a failed capture and run again when folder membership changes between captures.

**Constraints from prior phases:**
- One cutover: the last Phase 15 checkpoint or later, not 7ce9de950 (service, with the change read of one tracked folder and the repair of renamed folders), Disks page revision ef66ddfc79 or later (admin-console, deployed by the showrunner), and `phases/6/nixos_text.md` held by sdlc (restart, Nice 10, idle IO, MemoryMax 2G). After nate applies NixOS and the showrunner deploys the page, confirm six `ready` roots and one working Measure now.
- Before sampling, verify the Nix-store binary, the service user and its capabilities, journal access, `/build` as its own ext4 filesystem, and the `/session` bind mount.
- Commands come from the unit session folder `phases/4/measure/RUN.md`: three runs of each timed sample, the first walk in a temporary unit, and paired small-write runs outside the cost hour. Wait two quiet settle periods before each timed probe and keep the later `/tmp` publication check.
- Rehearse the tools in step 1: generate the serializer reports with `TONNAGE_REFUSAL_FIXTURE` and `verify.sh ... --no-cache` (RUN.md:92–114) and pass them to `fixture_check.py --refusal-reports`.
- `du_compare` lists service refusals, unread samples and `du` errors apart; the Disks page shows the root's one-line error and reads sizes from `folders`.
- A plain file delete in an index root does not start a rewalk; `attempt_id` stays. A create or move of the target in the same batch still starts a rewalk. A file with more than one link starts one only when the service cannot find a name that remains.
- A change in a file reads only the tracked folder that holds it. The sizes above it are sums and read no folder. A new, moved or removed folder above the depth limit also makes the service list the folders above the limit again.
- After a hard link change, a folder above the two names can count the file two times until the first folder is read again. A difference that ends in the bound of step 1 is not a failure.
- A file removal or a new hard link searches the inode sets one time for each batch, and a part read that finds a new link searches them one more time. On natedev, one search took 20 ms median and 26 ms at most for 22.5 million inodes and 1,000 candidates; the sets took 1.01 bytes for each inode. The whole-service processor sample includes the searches.
- Package tests and the Phase 5 `/build` memory test already give their evidence. Step 1 adds the rehearsal of the new tool parts, and step 2 adds the installed-service results.

**Files:**
- `crates/cargo-tonnage/README.md` — the live results

**Workers:** step 1: 1 writer — `test`, the measure tools in the unit session folder. Step 2: none — the director runs the tools after nate's word. Handoffs: nate (second word, NixOS apply), sdlc (NixOS text), the showrunner (Disks page deploy), the director (measurements).

**Acceptance gate:** each limit passes on natedev, and the README records the medians and spreads.

### Phase 10 — Namespace tests on CI runners, and fast publication tests  · status: done

**Depends on:** Phase 8

#### As-built

- `tests/support/namespace.rs`: `MountNamespace::{User, Sudo}`. `in_namespace` tries `unshare -Urm` first. When the runner refuses it (GitHub runners refuse the uid map write), it uses `sudo -n unshare -m`. When both fail, the test fails with both causes. `a_refused_uid_map_selects_sudo_or_reports_both_errors` tests the choice.
- No namespace test skips: the `can_unshare` skips are gone (follow.rs, serve.rs). The kernel check counts only for the user path.
- Under sudo the child is root. The mark refusal test injects `EPERM` with strace. The index rewalk refusal tests use a seccomp filter that returns `EPERM` for file handles and allows folder handles.
- The two publication tests use the deployment times scaled by 1/20 and check a 1 s limit: publisher 8.5 s to 0.45 s, live index 9.0 s to 0.51 s.
- CI run 50487422406 on 53ecd751e passed Clippy, cargo mend and Test Suite. natedev: 99 passed, 3 skipped.

**Files:**
- `crates/cargo-tonnage/tests/support/namespace.rs`, `namespace_test.rs`, `mod.rs` — namespace selection
- `crates/cargo-tonnage/tests/follow.rs`, `serve.rs`, `follow/index.rs`, `follow/index_rewalk.rs`, `follow/measure.rs` — tests through `in_namespace`
- `crates/cargo-tonnage/src/output/publisher.rs` — scaled publisher test

### Phase 11 — Publisher tests without the wall clock  · status: done

**Depends on:** Phase 10

#### As-built

- `src/output/publisher.rs`: the trait `PublisherClock` gives schedule time as a `Duration` from the run start and the file time as `UnixSeconds`. The service uses `Instant`; tests use a fixed clock. `WriteSchedule` stores `Duration` values.
- The publisher schedule tests do not sleep; each takes 3 to 21 ms. Every bound of the queued index size test stays.
- `tests/follow/index.rs`: the live publication test waits for its first walk with the 5 s setup limit. The 1 s check starts when both roots are ready. The publication bound is unchanged.
- CI run 50543610778 on e9c4c18d0 passed all jobs.

**Files:**
- `crates/cargo-tonnage/src/output/publisher.rs` — clock seam and tests
- `crates/cargo-tonnage/tests/follow/index.rs` — setup limit for the first walk

### Phase 12 — l5802-tempfile: tempfile only in the dev-dependencies  · status: done

#### As-built

`tempfile` is in `[target.'cfg(target_os = "linux")'.dev-dependencies]` of `crates/cargo-tonnage/Cargo.toml`; only tests and `#[cfg(test)]` code use it. The release build of cargo-tonnage gives no warning. `Cargo.lock` did not change.

**Files:**
- `crates/cargo-tonnage/Cargo.toml` — `tempfile` as a Linux dev-dependency

### Phase 13 — Live publication test without a wall-clock window  · status: done

#### As-built

- `steady_index_changes_meet_the_publication_bound_with_a_scaled_settle` (`tests/follow/index.rs`) checks only order and content: it waits for the measure publication, starts steady write traffic, writes the probe after the first traffic pair, then requires an index size equal to `du` with `walked_at` unchanged. No assertion compares a test-thread `Instant` with a bound; the 5 s setup limit stays as a hang guard.
- The helper `matching_publication(...) -> (Instant, Value)` returns the publication time with the report. `publication()` keeps its deadline assertion for the other live index tests.
- The timing claim is a fixed-clock row in `a_due_measure_or_refresh_includes_a_queued_index_size` (`src/output/publisher.rs`): for `PublicationWake::{Index, Measure, Refresh}`, a queued index size is due at `first_write + settle` and no later than `batch_end + settle`.

**Files:**
- `crates/cargo-tonnage/tests/follow/index.rs` — live publication tests without wall-clock windows
- `crates/cargo-tonnage/src/output/publisher.rs` — fixed-clock schedule rows

**Gotchas:** live write traffic must start before the probe; otherwise the test does not prove publication under steady writes.

**Ruled out:** removing the 5 s setup limit — it guards a hang, not a timing claim.

### Phase 14 — A measure root is ready after its first pass  · status: done

#### As-built

- `FolderWork` (`src/measure/tracked.rs`) has `UnreadThisWalk`, `Current`, `Due` and `Refused`. New folders and `dirty_all` set `UnreadThisWalk`; `dirty()` keeps `UnreadThisWalk` and sets `Due` otherwise. `needs_read` is true for `UnreadThisWalk` and `Due`.
- `TrackedFolders::walk_work() -> WalkWork { UnreadThisWalk, PendingUpdates, AllCurrent }` summarizes the folders; one unread folder gives `UnreadThisWalk`.
- The measure worker (`src/measure/worker.rs`) sets `MeasureProgress::Following` (state `ready`) when no folder is `UnreadThisWalk` and no refusal is open. A due folder from a later change does not hold back ready. It drains and applies watch changes only when the work is `AllCurrent`, so a refusal keeps unsettled changes queued with their settle time. First-walk completion passes run while passes remain and work is not `AllCurrent` after the changes are applied.
- Live test `a_measure_root_becomes_ready_and_stays_ready_under_steady_writes` holds a file under 2 ms writes with an 8 ms `getdents64` delay; the root reaches `ready` and stays `ready` while growth publishes. Unit test `a_refusal_keeps_the_settle_time_while_a_sibling_waits` covers the refusal rule.

**Files:**
- `crates/cargo-tonnage/src/measure/tracked.rs` — folder work states and `WalkWork`
- `crates/cargo-tonnage/src/measure/worker.rs` — the ready rule and the refusal test
- `crates/cargo-tonnage/tests/follow/measure.rs` — the steady-write live test

**Gotchas:** `note_changes` can add a folder as `UnreadThisWalk` after `scan_due`; read `walk_work()` again after it. The root set needs no change: `RootLayout` places `/session` inside `/home/natepiano` by file handle across the bind mount.

### Phase 15 — A change measures only the deepest tracked folder  · status: done

**Depends on:** Phase 14

#### Work Order

**Goal:** A change reads only the deepest tracked folder that holds it. The size of a folder above it is a sum, with no walk. List 1120: on Dec 20 and 21 the service read 29 TB in 18 hours.

**Spec:**
1. Cause: `TrackedFolders::dirty_ancestors` (`src/measure/tracked.rs`) marks each tracked folder above a change as due, and `scan_due` walks the full subtree of each due folder. One write below `/home/natepiano/a/b` walks `a/b`, `a` and `/home/natepiano`.
2. Each tracked folder owns one part of the root, and no two parts overlap. For a folder at the depth limit, the part is its full subtree. For a folder above the limit (`Depth::tracks_children`), the part is the folder itself and its direct entries that are not folders: one folder read. Its subfolders are tracked children, or nested roots that `Drive` leaves out.
3. A folder's published size is its part plus the sizes of its direct tracked children, joined with `Allocation::include`. Thus an inode with names in two children counts once. At the depth limit, the size is the part.
4. A changed directory makes only the part of its deepest tracked folder due. A changed linked inode makes each part that holds one of its names due, and no folder above them. A new, moved or removed tracked folder makes the sizes above it due for a new sum; only a new folder's part is unread.
5. When a folder's size changes, its parent's sum is due. Sums read no directory. Do the children before the parents in one pass, so that one pass brings a change to the root.
6. A part read obeys the present measure window (`interval_seconds` and `processor_share`). A sum has its own window with `processor_share` only, so the interval does not delay it once for each level. `FirstWalkCompletion` ignores both windows, as now.
7. A parent keeps its last size and sample time while a direct child has no size from this walk, has a refusal, or waits for such a child. A blocked sum sets no wake time; the child's read releases it. The worker must not wake in a loop for a blocked sum.
8. A walk completes (`walk_work`) when each part is read in this walk and each sum includes the parts of this walk. A sum that is due again because of a later change does not hold back `ready`. The Phase 14 rules stay.
9. A refusal belongs to the folder whose part read failed. When that part reads again, the refusal clears and the parent's sum follows. The report still lists each failed path once.
10. `sample time` of a sum is the time of the sum.
11. A file with one name can get a second name in another tracked folder. The event does not name the first folder, so the service finds it. (dwight and cargo-liner, 2026-12-21.)
    - Each part keeps the inode numbers of its files that have one name, sorted and delta-encoded in bytes. The sample gave 1 byte for each inode. Use the `stx_ino` that `FolderContents::read_sizes` already reads. Add no system call.
    - A part read counts the names that it holds for each linked inode. When the count is lower than `stx_nlink`, the inode has a name elsewhere.
    - After a part read, look for those inodes in the sets of the other parts. Mark each part that has one as due, inside its own window. Its next read removes the inode from its set and adds the link, so the lookup cannot repeat for that name. A read with no such inode decodes no set.
    - A link from a nested root gives an event with a parent outside this root, so no part read starts the search. `link()` also gives an attribute event with no parent. A batch keeps the handles of those events. Search the sets for each of these handles, with no other condition: the create event can come in another batch. The removal of a name gives the same event, so a batch with a removal also decodes the sets of the parts that are not due. A new file and a write decode no set.
    - A reused inode number can cause one read that is not necessary. It causes no wrong size.
    - A moved tracked folder keeps its set. A refused read keeps the old set. A removed folder drops its set.
    - README: change the measure text (limits, refusals, hard links). Replace the double-count limit with one line: an ancestor can count such a file two times until the first folder is read again. Give the longest time: the settle time, the rest of the first folder's measure window (the longer of `interval_seconds` and its last processor time divided by `processor_share`), the reads, and the window of each sum above it. A refused read extends it.
12. No new config key and no new public item. No change to the index mode or to `sizes.json` fields.
13. The unit test `a_child_retry_keeps_the_parent_refusal_until_the_parent_measures` (`src/measure/worker.rs`) states the old rule. Change it to rule 9: after the child's retry the state is `ready`, the refusals are empty, and the parent size grows by the child's growth in the same step. Keep its other assertions.

**Files:**
- `crates/cargo-tonnage/src/measure/` — tracked.rs, scan.rs, schedule.rs, worker.rs, and one new file for the inode set
- `crates/cargo-tonnage/src/folder_contents.rs` — the inode numbers and the link count of each name
- `crates/cargo-tonnage/src/follow/batch.rs` — the handles of the files whose link count changed
- `crates/cargo-tonnage/tests/follow/measure.rs` — Test A, Test C and the caller tests
- `crates/cargo-tonnage/README.md` — measure text

**Workers:** 1 writer + 1 tester.
- `impl` — `src/measure/`, `src/folder_contents.rs`, README; hub: `src/measure/mod.rs`. A unit test for the encoded set: empty, one, dense, large gaps and 64-bit numbers; each member is found and each neighbour is not.
- `test` — `tests/follow/measure.rs`. Test A is a namespace test with a depth-2 measure root, several tracked folders at each level, and steady writes in one folder at depth 2 that has subfolders. It traces `getdents64` with strace and the folder paths of the descriptors (`-y`). After `ready`, each folder that the service reads is in the changed tracked folder, and the reads for each measure are at most the folders of that tracked folder. The sizes of the changed folder, its parent and the root equal `du` after the writes. An inode with names in two tracked folders counts once above them. The test prints its reads for each measure. Test C is a namespace test. After `ready`, it compares each ancestor with `du` after each step: (a) link a one-name file from a quiet tracked folder into a busy tracked folder, with no other change; (b) remove the second name; (c) link it again, then remove the first name while the second stays; (d) move a one-name file between two tracked folders. Step (a) fails without item 11. A file with a second name outside the root causes no read of another tracked folder.

**State:** none

**Acceptance gate:** `verify.sh final cargo-tonnage` passes on natedev. Test A fails on the tree before the change and passes after it. The checkpoint report gives the folder reads for each change, before and after, and the set bytes for each inode on the test tree and on a `/home` sample.

### natedev roots

| Root | Depth | Follow | Tracked folders now |
| --- | --- | --- | --- |
| `/build` | 2 | index | about 220 |
| `/` | 1 | measure | 18 |
| `/home/natepiano` | 2 | measure | about 3,100 |
| `/tmp` | 1 | measure | about 10,900 |
| `/session` | 1 | measure | about 2,670 |
| `/tmp/claude` | 2 | measure | about 5,340 |

`/`, `/home/natepiano`, `/tmp` and `/session` are on one filesystem, so they share one fanotify mark. `/tmp/claude` is its own root at depth 2 (dwight, Dec 8). Its largest tracked folder has about 460,000 files; one measure takes about 2 processor seconds, so `[measure] processor_share` = 0.05 keeps that size up to about 40 s old under steady changes. Smaller folders stay about 13 s old.

## Source

2026-12-08, List 1120 decision of nate (dwight tab, typed 11:25 PST Dec 8, relayed by the showrunner): "do the one that takes about 165MB and is under 2 seconds". This is option 6: a small record for each file of `/build`, and a measure of a changed tracked folder for the other roots. Limits from dwight: no install on natedev and no NixOS change before a second word of nate; the tracked folders as proposed (`/build` depth 2, `/` depth 1, `/home/natepiano` depth 2, the level-1 folders of `/tmp` and `/session`); the wait values are configuration keys; the memory is proved by a measurement on natedev, under 200 MB; the Disks page change goes with it. New configuration key names and rights go to nate before a merge.

nate, dwight tab, Dec 7: "there has to be a way to keep track of the size of a few hundred folders in real time without taking 0.6 GiB"; "we have a top level folder with maybe 1 or 2 levels below that we need to see ... the roots that we are tracking are what's important and we can get notifications from when new folder show up there or not".

2026-12-01 18:37 EST

List 1120, producer dwight. nate (bob tab, 18:29 and 18:36 EST Dec 1): make a new tool in the cargo-liner workspace; tool name cargo-tonnage, unit name tonnage. The tool runs all the time on natedev, walks / and /build once at start (same filesystem, as du -x), keeps the folder tree sizes in memory, follows changes with one fanotify mark per drive, and walks a drive again on queue overflow. It needs a NixOS service with CAP_SYS_ADMIN (nixos repo; nate rebuilds). The builds Disks page (List 1099, report unit) reads its output; the read form (sizes.json, rewalk command) is with dwight for the answer. No Codex workers now: write the code yourself. First step: write a phased plan for crates/cargo-tonnage, send it to me and to dwight with the plan time, then start phase 1. My estimate for a first version: 4 to 6 work days.

Showrunner note, 2026-12-02 00:49 EST: this sentence is dwight's, not nate's, and dwight declined it at 19:01 EST Dec 1: "Reuse, do not copy: tui_pane::HardLinks; cargo-port scan/disk_usage.rs DirSizes and the size walk (move it to a shared place); the cargo-tile hook.rs Unix socket pattern if a socket is needed."
