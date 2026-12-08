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

Version 2, from Phase 4. Agreed with the report unit on 2026-12-01 as version 1 (reader: the Disks page, List 1099). Version 2 replaces version 1 at the Phase 6 deploy.

1. File `/run/cargo-tonnage/sizes.json`, mode 0644, in a folder of mode 0755, replaced by rename:

   ```json
   {"version":2,"host":"natedev","updated_at":1796170000,
    "roots":[{"path":"/build","depth":2,"follow":"index","state":"ready","walked_at":1796169000,"error":null,
              "folders":{"/build":{"bytes":3100000000000,"measured_at":1796170000},
                         "/build/hana":{"bytes":900000000000,"measured_at":1796170000}}}]}
   ```

2. `state` is `walking`, `ready` or `error`, for each root. `walked_at` is null until the first walk of the root is complete. `error` is one line in the `error` state and null in the others.
3. `folders` holds each tracked folder of the root and no other folder. `measured_at` is the time of the newest size of that folder. It is null until the service reads the folder. Paths are absolute. A path that is not UTF-8 is written with replacement characters.
4. A write occurs after a report changes, at most one time each `settle_seconds`, and at least one time each `refresh_seconds`.
5. `cargo-tonnage rewalk [--root <path>]` exits 0 at once when the service accepts it. It exits 1 with one line on stderr when the service does not run or does not know the root. Sizes stay live during a rewalk.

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

### Phase 5 — File index for the "index" roots  · status: todo

**Depends on:** Phase 4

#### Work Order

**Goal:** A root with `follow = "index"` (natedev: `/build`) has one small record for each file and folder. A change corrects the size of its tracked folder with no measure. The new size is in `sizes.json` less than 2 s after the settle time of the change ends.

**Constraints from prior phases:**
- Phase 4 built the tracked roots, the shared fanotify group of each filesystem, rewalk routing, measure mode and `sizes.json` version 2. Keep these interfaces. This phase replaces only the storage and the updates of an index root.
- `follow/fanotify.rs` sets FID and directory FID reports. `follow/batch.rs` reduces the events of a batch to sets of handles. A measure root on the same group must keep its notifications.
- Index mode keeps each folder's last complete bytes and `measured_at` until a replacement subtree completes its reads and its event drain (Phase 4 `rewalk_ownership_in_mode`).
- A nested root owns its folder records. The outer root adds the inner size to its tracked parents (`src/roots/layout.rs`).
- The approved `unsafe` calls stay the two in `src/file_handle.rs`.

**Spec:**

1. Identity. Use three types, because they name three records: the configured root slot, the tracked-folder id, and the inode identity (inode number and generation from the file handle). The record of an inode holds its blocks and its tracked-folder id. One record is at most 16 bytes of data. The index holds no path and no name.
2. Events. Add `FAN_REPORT_TARGET_FID` to the group. Define the batch result: for each event, keep the operation, the parent directory handle, the name and the target handle. Merge repeated events for one target. An event finds its record from the target handle and its tracked folder from the record of its parent folder. Compare the inode generation, so a reused inode number gives a new record. A lookup returns a named outcome: found, stale (the inode is gone or reused), or outside every index root. It never returns a bare `Option`.
3. Updates. Create, change and delete correct the record and the total of one tracked folder. A file moved to another tracked folder moves its blocks. A folder that moves starts a walk of that folder only, at its new place: the walk gives the inodes to move. A folder moved out of every root is walked at its new place and its records are removed. A folder replaced at the same path while a walk is active ends with the records of the new folder only. An overflow starts a rewalk, as in Phase 3.
4. Hard links. A hard-linked inode counts one time in each root total, also when two roots compose a total and each holds a name of the inode. For sibling tracked folders, the test compares the sum of the siblings and the parent total with `du -x -B1`, because one walk can charge the inode to either sibling. Finding F034: pause the ownership rewalk, change the file through the name that the new layout excludes, and show the owned holder correct at the first `ready` report. Remove the F034 README limit when the test passes.
5. Unread samples. An unread index folder has its own state, not `SampleOrigin::Measure` and no made-up handle (finding F035). The serializer writes it as `"measured_at": null`. Replace the bare `Option` of `FolderSizes::get` with a named result.
6. The index replaces the Phase 1 folder tree. Remove `folder_tree/` and each caller that only it uses. Keep `rewalk_ownership_in_mode`, `tests/follow/index_rewalk.rs`, and its first-ready and recovery assertions; port them to the index.
7. Memory proof on natedev. An `#[ignore]` test builds the index of `/build` as `natepiano` through a plain walk, with no mount clone and no fanotify, so it needs no `CAP_SYS_ADMIN`. It counts the folders it cannot read. It gives the record count, the steady memory after the walk (`VmRSS` minus the memory before the walk) and the peak memory (`VmHWM`) through the first walk and one rewalk. It includes every structure the service keeps for an index root. The limit is 200 MB for both, for the full `/build` index (4.7 million entries now).
8. Update time. The clock starts when the settle time of the batch ends and stops at the rename of `sizes.json` that holds the new size. Test it under steady changes, so the spacing of writes is in the result.

**Files:**
- `crates/cargo-tonnage/src/index/` — new: the inode records, the identity types and the tracked-folder totals
- `crates/cargo-tonnage/src/follow/` — target FID, the batch result, events to records
- `crates/cargo-tonnage/src/drive/` — walks into the index, folder moves, rewalk
- `crates/cargo-tonnage/src/main.rs`, `crates/cargo-tonnage/src/file_handle.rs`, `crates/cargo-tonnage/src/folder_contents.rs` — module list, handle identity, folder reads
- `crates/cargo-tonnage/src/output/` — unread samples, the named lookup result
- `crates/cargo-tonnage/src/roots/layout.rs` — nested roots with index records
- `crates/cargo-tonnage/src/folder_tree/` — removed
- `crates/cargo-tonnage/tests/` — index tests, `support/` and the memory test
- `crates/cargo-tonnage/README.md`, `crates/cargo-tonnage/CHANGELOG.md` — index mode and its limits

**Workers:** 1 writer — storage, event routing and the report change together, so one owner holds them.
- `impl` — every file above; hub: `src/drive/` (the walks and the events meet there)

**Acceptance gate:** `verify.sh test cargo-tonnage --local` and `verify.sh lint cargo-tonnage --local` pass. Tests show each case of Spec 3 and Spec 4 against `du -x -B1`, and the update time of Spec 8 within `settle_seconds` + 1 s. A live ext4 test (skipped where ext4 is absent) shows target FIDs. A mixed test shows a measure root and an index root on one group. The memory test on natedev gives less than 200 MB steady and peak; the README records the count, the memory and the load.

### Phase 6 — Disks page, service text and measure tools  · status: todo

**Depends on:** Phase 5

#### Work Order

**Goal:** The Disks page shows the tracked folders of each root from `sizes.json` version 2. The service text is ready for nate. The Phase 7 measure tools read version 2 and pass on a fixture.

**Spec:**

1. Disks page. The code is in `~/.claude/scripts/disks/`: `disks.html` (fetches `disks.json`), `disks_page.py` and their tests. Its Measure now button reaches the old measure through `~/.claude/scripts/review_links/serve.py`. A unit does not edit `~/.claude`, so the director sends the change to the showrunner:
   - Read version 2. Show each root path, its state (`walking`, `ready` or `error`) and, for `error`, its one-line cause.
   - Show each tracked folder with its size and the age of its sample. Show `measured_at: null` as "not measured yet". Keep the age of a kept sample during a rewalk.
   - Proposed, for the showrunner to settle: keep capacity from `disks.json`; Measure now runs `cargo-tonnage rewalk --root <path>`.
   - Fixtures: a first walk, a rewalk with kept samples, and a root without file handles beside a healthy root.
2. Errors. A failed containment probe at start stops the service before the first write; its cause is on stderr. A failed probe or a refused send during `rewalk` reaches the CLI and keeps the active layout. The README gives the diagnostic and the retry for each. Keep the refusal test in `src/control/server.rs`. Add a process test: a rewalk probe failure, with the last healthy report still in `sizes.json`.
3. NixOS text for the nixos owner. Base it on `src/config.rs`, the crate README and the natedev roots below: `/etc/cargo-tonnage.toml` with `[measure]` and the six roots, and the service with `CAP_SYS_ADMIN` and `CAP_DAC_READ_SEARCH`, its user and its runtime folder `/run/cargo-tonnage`. Check the full configuration with the release binary. Send it; do not apply it.
4. Measure tools. Port the unit session folder `phases/4/measure/`, outside the repository, (`RUN.md`, `common.py`, `as_root.sh`, `du_compare.py`, `update_time.py` and their callers) from `drives`, `keep_bytes` and `--drive` to version 2 and the configured roots. The `du` comparison covers each tracked folder of all six roots with the mount and ownership rules of the service (`/session` is a bind mount; `/tmp/claude` is a nested root). Rehearse each tool on a fixture.
5. README and CHANGELOG: configuration, version 2, the two follow modes, the measure limits, the memory result and the limits of each mode.

**Files:**
- `crates/cargo-tonnage/README.md`, `crates/cargo-tonnage/CHANGELOG.md`
- `crates/cargo-tonnage/tests/` — the rewalk probe failure test**Workers:** 1 writer — the crate change is small. The director sends the page change to the showrunner and the NixOS text to the nixos owner.
- `impl` — README, CHANGELOG, the process test and the measure tools; hub: none
**Acceptance gate:** the showrunner confirms the Disks page change on the three fixtures. Each measure tool passes its fixture rehearsal. Test and lint pass. The README matches the code.

### Phase 7 — Live acceptance on natedev  · status: blocked on nate's word

**Depends on:** Phase 6

#### Work Order

**Goal:** The service runs on natedev with the natedev roots, and its cost and sizes are measured.

**Spec:** nate gives a second word before the install and the NixOS change. nate applies the NixOS change. Then the director runs the Phase 6 measure tools and records the results in the README:
- First walk, and 1-hour cost: whole-service processor and peak memory. The per-folder processor share does not cap the total.
- Overflow: a forced overflow ends in a rewalk and a `ready` report that matches `du`.
- Update time for `/build`, measured as Phase 5 Spec 8 under steady changes.
- 100,000 small writes: each folder matches `du` after the writes settle.
- `du` difference for each tracked folder of all six roots.

Limits: total memory 200 MB; mean processor 5% of one core; for `/build`, a size less than 2 s after its settle time ends; each folder within 0.1% of `du -x -B1` beyond the changes during `du`.

**Files:**
- `crates/cargo-tonnage/README.md` — the live results

**Workers:** none — the director runs the tools after nate's word.

**Acceptance gate:** each limit passes on natedev, and the README records the medians and spreads.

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
