# cargo-tonnage

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** A Linux service that keeps the folder sizes of each drive current and writes them for the Disks page.

> **As-built disposition: create**

## Delegation Context

- **Project:** `crates/cargo-tonnage` (new) — a service that walks each configured drive once, then follows changes with fanotify. It writes every folder of 256 MiB or more to one JSON file.
- **Project started:** 2026-12-01T23:47:51.147+00:00
- **Stack:** Rust edition 2024, toolchain from `rust-toolchain.toml`. `rustix` 1.1 (`fs`, `mount`, `system`), `libc` 0.2.189 (fanotify and file handles), `clap`, `serde`, `serde_json`, `toml`, `rustc-hash`, `tempfile`. No `tui_pane` dependency: the service has no screen.
- **Layout:** `crates/cargo-tonnage/src/{main,cli,config,constants,file_handle,folder_contents}.rs`, `src/folder_tree/`, `src/drive/`, `src/follow/`, `src/output/`, `src/control/`, and `crates/cargo-tonnage/tests/`.
- **Key files:**
  - `Cargo.toml` — workspace members (`crates/*`), dependency versions and lints.
  - `crates/cargo-tile/src/hook.rs:1051` — Unix socket pattern: private directory, socket mode 0600, owned-file removal on drop.
  - `crates/cargo-tile/src/cli.rs:143` — the `cargo tile` word that cargo adds.
  - `crates/tui_pane/src/disk_usage.rs` — `HardLinks`; its rule "count an inode once" is the rule here.
  - `crates/cargo-port/src/scan/disk_measurements.rs` — cargo-port's index. It keeps one path for each file, so it cannot hold the 22.7 million files of `/`.
  - `/home/natepiano/.claude/scripts/disks/measure.py` — the present `du` measure that this output replaces.
- **Test lanes:** `crates/cargo-tonnage/tests/`
- **Build:** `bash ~/.claude/scripts/direct/verify.sh check cargo-tonnage`
- **Test:** `bash ~/.claude/scripts/direct/verify.sh test cargo-tonnage`
- **Lint:** `bash ~/.claude/scripts/direct/verify.sh lint cargo-tonnage`
- **Invariants:**
  - A size is `st_blocks * 512`. A folder's size includes its own blocks and its children. (report unit, 2026-12-01: as `du -B1`.)
  - A hard-linked inode counts once on each drive. (report unit, 2026-12-01.)
  - No configured value is in the code. `/etc/cargo-tonnage.toml` holds the drives, limits, times and folder. (User rule "no hard-coded config", 2026-10-31.)
  - The service writes only in its runtime folder on `/run`. A write on a measured drive would change the sizes that it reports. (Plan author.)
  - The service never holds a file open on a measured drive longer than one folder read. (Plan author: a held folder blocks an unmount.)
  - The service code is Linux only. On other systems the crate compiles, prints one line and exits 1. (Plan author: the Mac is out of scope in List 1120.)
  - A type makes an invalid state impossible. No placeholder values, no `bool` that stands for a state. (User rule.)
  - The one approved `unsafe` call is `name_to_handle_at` in `src/file_handle.rs` (showrunner, 2026-12-02 00:10 EST). fanotify uses nix 0.29 with the `fanotify` feature for initialization and marks, and `AsFd` with a safe read for the parser. Each approved unsafe block has a `// SAFETY:` line and an allow with a reason. (Workspace lint.)
  - Each test is less than 1 s at normal load. (User rule.)

## Output contract

Agreed with the report unit on 2026-12-01 (reader: the Disks page, List 1099).

1. File `/run/cargo-tonnage/sizes.json`, mode 0644, in a folder of mode 0755, replaced by rename:

   ```json
   {"version":1,"host":"natedev","updated_at":1796170000,"keep_bytes":268435456,
    "drives":[{"mount":"/build","state":"walking","walked_at":null,"error":null,
               "folders":{"/build":3100000000000,"/build/hana":900000000000}}]}
   ```

2. `state` is `walking`, `ready` or `error`. `walked_at` is null until the first walk of the drive is complete. `error` is one line in the `error` state and null in the others.
3. `folders` always holds the mount. It also holds each folder at any depth of `keep_bytes` or more. Paths are absolute. A path that is not UTF-8 is written with replacement characters.
4. A write occurs within 5 s of a size change, at most one time each 2 s, and at least one time each 60 s.
5. `cargo-tonnage rewalk [--drive <mount>]` exits 0 at once when the service accepts it. It exits 1 with one line on stderr when the service does not run or does not know the mount. Sizes stay live during a rewalk.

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

#### Work Order

**Goal:** After its first walk, the service follows every size change on a drive without another walk.

**Spec:**

1. Make one `follow::DriveWatch` for each configured drive. Each watch owns one fanotify group, one `FAN_MARK_FILESYSTEM` mark on the filesystem of the opened drive, and one reader, so an overflow names its drive. The mark covers the complete filesystem, and the drive is the view of its configured path: a handle outside the view is unknown to the tree and is skipped. Init flags: `FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_FID | FAN_REPORT_DIR_FID`. Mask: `FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_MODIFY | FAN_CLOSE_WRITE | FAN_ATTRIB | FAN_ONDIR`. `FAN_CLOSE_WRITE` gives the blocks that a mapped write made; such a write sends no `FAN_MODIFY`. Count those blocks at close. A file that grows through a writable mapping shows its new size only when it closes: add this limit to the README beside the limit for deleted files that are still open. (dwight, 2026-12-02 00:49 EST.)
2. The mark is set before the walk starts, so no change between them is lost.
3. The event parser is safe code over the read buffer. It gives:

   ```rust
   pub(crate) enum Change { Folder(FileHandle), RecheckLinkCount(FileHandle), Lost(LostChanges) }
   pub(crate) enum LostChanges { QueueOverflow, MalformedBuffer(String) }
   ```

   A record with a folder handle (`FAN_EVENT_INFO_TYPE_DFID`) is `Folder`. Keep `FAN_ATTRIB` for folders, because an ext4 extended attribute can allocate blocks. A record with only a file handle and `FAN_ATTRIB` is `RecheckLinkCount`: the kernel sends it when a link is added or removed. Measured on natedev 2026-12-01, kernel 6.18. Validate record lengths and handle lengths before conversion. Convert event handles in `file_handle.rs` with the same kind and zero-padding rules as `name_to_handle_at`, so they equal Phase 1 handles. A malformed buffer is `Lost(MalformedBuffer(cause))`.
4. A reader thread for each drive does only this: wait with `poll` on the group, read events until `EAGAIN`, and add them to `Mutex<ChangeBatch>`. `ChangeBatch::{Empty, Pending { folders, links }, Lost(LostChanges)}`: `folders` and `links` are `FxHashSet<FileHandle>`, and `Lost` absorbs pending changes, because a rewalk reads them all. It sends `DriveCommand::Changed` when the batch leaves `Empty`. The kernel queue (16384 events) then stays near empty.
5. Change batches use `Walk::follow()`: a walk with no pending folders that keeps the current walk number. The drive thread keeps it between batches, so a move whose second half is in a later batch survives. At `Changed` the drive thread waits `settle_seconds` from the first change of the batch; later changes do not extend the wait. Then it takes the batch and scans each known folder in it one time. Resolve folder handles with `FolderTree::find`, which returns `FolderLookup::{Known(FolderId), UnknownToTree}` (convert the map's `Option` inside `find`). An unknown handle is skipped: the walk or the parent's scan reads that folder later. For each `RecheckLinkCount` handle in the link table, `Walk::scan_link` scans its holders until one still has a name of the file; the folder that lost a name has its own `Folder` change. Call `Walk::retry_moved` after the batch and process the retries. Then call `drop_detached()` one time and send a report when a reported size changed. When detached folders remain, schedule one more sweep with no kernel event (`SweepSchedule::{Idle, Due(Instant)}`) and publish its size correction. With no change and `Idle`, the thread sleeps with no timer.
6. During a walk the drive thread takes the batch each `settle_seconds` between two folder reads. At walk completion, after the last step, the drive thread drains the group: it reads the group until `EAGAIN` under the batch lock, takes the batch, scans it, calls `retry_moved`, and steps until `pending` is empty. Events queue during the syscall, so this drain sees each change made before it. `Walk::result` then fails only for a refused read: a folder that is still not at its path goes with its issue into the follow walk, and the next batch reads it. Remove `WalkError::Move` and `walk_with_retry`: they served walks without events. Then call `drop_detached()` two times, as now, and publish `ready`. This closes the routed finding: a known folder moved during a rewalk into a folder already read keeps its bytes.
7. `Lost` writes one line to stderr with the drive and the cause, and starts `Walk::start(&mut tree)`. A second loss in a rewalk starts it again.
8. The watch needs `CAP_SYS_ADMIN`. Without it the drive reports `error` with the cause. A reader failure (a read error other than `EAGAIN`) writes one line to stderr with the drive and the cause; the drive thread installs a new watch and starts a rewalk. When the install fails, the drive is `error` with the cause and keeps its `walked_at`, and each `rewalk` tries the install again. Keep the watch state in a type, for example `WatchState::{Following(DriveWatch), Failed(WatchFailure)}`.
9. A folder whose read is refused in a batch (not a missing folder) makes the drive `error` with the path and the cause on one line. `walked_at` keeps its value and the sizes stay in the file. A `rewalk` after access returns gives `ready`.
10. Single-name files: `FolderContents::read` records the inode number of each file with one name, and the tree keeps them for each folder (8 bytes a file, for example a sorted `Box<[u64]>`). When a scan in a change batch finds a linked file with fewer known names than its link count, the tree finds the folder that holds that inode as a single-name file, and the batch scans that folder. A hard-linked inode then counts once with no rewalk (Delegation Context invariant). Remove the README limit for a file that gets a second name. Phase 4 measures the memory. (unit, 2026-12-02, architect review of Phase 2.)
11. `DriveThread::run` must never lose a `Changed`: replace the rewalk-only `try_recv` drain. A queued `Rewalk` takes priority, and the changes stay in the batch for the rewalk.

**Files:**
- `crates/cargo-tonnage/src/follow/mod.rs` — watch, parser, batch
- `crates/cargo-tonnage/src/follow/fanotify.rs` — watch, parser, batch
- `crates/cargo-tonnage/src/follow/batch.rs` — watch, parser, batch
- `crates/cargo-tonnage/src/drive/worker.rs` — changed folders and overflow
- `crates/cargo-tonnage/tests/follow.rs` — kernel test
- `crates/cargo-tonnage/Cargo.toml`
- `crates/cargo-tonnage/README.md`
- `crates/cargo-tonnage/src/main.rs` — Linux module declaration
- `crates/cargo-tonnage/src/file_handle.rs` — event handle conversion
- `crates/cargo-tonnage/src/folder_contents.rs` — single-name inode numbers
- `crates/cargo-tonnage/src/drive/mod.rs` — mark the opened drive
- `crates/cargo-tonnage/src/drive/walk.rs` — scan changes, walk completion
- `crates/cargo-tonnage/src/folder_tree/mod.rs` — Linux batch methods, folder lookup
- `crates/cargo-tonnage/src/folder_tree/arena.rs` — single-name inode lookup
- `crates/cargo-tonnage/src/folder_tree/link_table.rs` — Linux batch methods
- `crates/cargo-tonnage/tests/serve.rs` — shared process fixture
- `Cargo.lock` — fanotify dependency

**Workers:** 1 writer + 1 tester
- `impl` — the source files, `Cargo.toml`, `Cargo.lock`, README, and the in-crate tests (parser, batch, walk completion, command drain). Hub: `crates/cargo-tonnage/src/drive/worker.rs`
- `test` — `crates/cargo-tonnage/tests/follow.rs` and any process fixture it moves out of `tests/serve.rs`: kernel handle delivery and live following. Start the final kernel test run only after the writer's handoff, on a stable source tree.

**State:** none

**Constraints from prior phases:** Phase 1 supplies `file_handle::FileHandle`, `Drive`, `Walk::start`, `step`, `add`, `retry_moved` and `scan_link`, and `FolderTree::find`, `folders_of` and `drop_detached`. Turn on the batch methods in Linux service builds (remove their `cfg(test)`); `Walk::add`, `Walk::scan_link`, `FolderTree::find`, `FolderTree::holders_of` and `LinkTable::holders` are still test-only. `FolderTree::find` returns `Option<FolderId>` now. `FolderTree::drop_detached` removes a folder at the second call after it detaches, so a detached folder lives through one batch. `Walk` keeps `unread: FxHashMap<FolderId, FolderIssue>` (`Refused { path, source }`, `Detached`, `Moved(path)`), with `retry_unread()` and `result(&tree, mount)`. Phase 2 supplies `drive/worker.rs`: `DriveWorker`, `DriveCommand::Rewalk`, `DriveThread::run` (blocks on `recv`, then drains queued commands with `try_recv`), `DriveSession::{Closed, Open(OpenDrive)}`, `OpenDrive::{measure, walk, scan}` and `Reporter::send_tree`; and `output/drive_report.rs`: `DriveReport`, `DriveState`, `WalkHistory`, `FolderSizes`. The publisher writes only the newest report, so a lasting `error` reaches `sizes.json` and a short one that a recovery replaces does not. `tests/serve.rs` runs `serve` in `unshare -Urm`. A test run is canceled when a source file changes before its build. cargo-tonnage keeps its own size code (`folder_tree/`, `LinkTable`): `tui_pane` and `cargo-port` do not change. (dwight, 2026-12-02 00:49 EST.)

**Acceptance gate:** `verify.sh check cargo-tonnage`, `verify.sh lint cargo-tonnage` and `verify.sh test cargo-tonnage` pass. Tests prove:
1. The parser reads recorded kernel buffers for each event kind, a merged event, an overflow, and a short buffer.
2. A real fanotify group without rights (a folder inode mark with `FAN_EVENT_ON_CHILD` on a temporary folder) gives the handles that `FileHandle::of` gives.
3. A batch with a folder, a removed link and an unknown handle gives the `du` sizes. A move across two batches, and a deleted folder with a hard link that stays in another folder, also give the `du` sizes after the events stop; the hard link keeps its charge. A detached folder lives through one batch, then the scheduled sweep removes it with no new event. During a rewalk: a known folder moved into a folder already read keeps its bytes, and the first `ready` report equals `du`; a deleted folder does not fail the walk.
4. One of two drive queues overflows. One diagnostic names that drive, a `walking` report has sizes, and the next `ready` report is correct. The other drive keeps following changes. A second overflow of the first drive during its rewalk starts the rewalk again.
5. After the first walk, a file with one name gets a second name in another folder and grows through that name. The first folder does not change. The drive total and the folder charges equal `du` with no manual rewalk.
6. A file written through a shared writable mapping and then closed gives the `du` sizes.
7. An injected malformed buffer gives one diagnostic and a rewalk to a `ready` report equal to `du`. An injected reader failure gives one diagnostic, a new watch and a rewalk. An injected install failure gives `error` with its cause and the last `walked_at` in `sizes.json`; a rewalk after the fault clears gives the watch and `ready` again. A folder read refused in a batch gives `error` with its path; a rewalk after access returns gives `ready`. In each case the other drive keeps following changes.
8. With controlled time: the batch wait starts at the first change, and steady changes do not extend it. The ignored test below proves 5 s or less from a filesystem change to the updated `sizes.json`, with steady traffic and during a rewalk; the time includes the scan and the publisher delay.
9. `queued_commands_give_one_rewalk` covers a `Changed` before and after a `Rewalk`: one rewalk runs, and no change is lost.

One more test has `#[ignore]` with its reason (kernel 6.16 or later and user namespaces). The director runs it on natedev. It mounts a fresh tmpfs in `unshare -Urm` and proves that the production `FAN_MARK_FILESYSTEM` mark succeeds. The service then follows a 10,000-change sequence, and `sizes.json` equals `du` within 5 s. When the namespace cannot give the rights, run the test with the service capabilities. With those capabilities it also proves, on an ext4 folder, that blocks from an extended attribute reach `sizes.json` within 5 s.

### Phase 4 — Live acceptance on natedev  · status: todo

**Depends on:** Phase 3

#### Work Order

**Goal:** The service runs on natedev for `/` and `/build`, and its cost and correctness are measured.

**Spec:**

1. The NixOS part is outside this repository. The phase 2 checkpoint notice carried its text (sent 2026-12-02 02:20 EST): `modules/common/pkgs/cargo-tonnage.nix`, `modules/linux/cargo-tonnage.nix` and an import in `configuration.nix` of the nixos repo. Before the deploy, check with `findmnt` that `/` and `/build` are the roots of two filesystems. After a crate repair under Spec 3 reaches main, the nixos owner pins that main commit, nate rebuilds, and the affected measurements run again. The nixos owner adds a package in the form of `modules/common/pkgs/cargo-tile.nix` (`-p cargo-tonnage`, pinned `cargo-liner` input), `/etc/cargo-tonnage.toml`, and a service. nate rebuilds. The service: `User = natepiano`; `AmbientCapabilities` and `CapabilityBoundingSet` = `CAP_SYS_ADMIN CAP_DAC_READ_SEARCH`; `NoNewPrivileges = true`; `RuntimeDirectory = cargo-tonnage`; `RuntimeDirectoryMode = 0755` (report unit, 2026-12-01); `Restart = on-failure`; `Nice = 10`; `IOSchedulingClass = idle`; `MemoryMax = 2G`. The binary is in the Nix store, because a program of natepiano must not change a file that runs with `CAP_SYS_ADMIN`.
2. Measure on natedev, three times each, and write the median and spread in the README:
   - first walk time and memory for each drive;
   - memory and CPU after 1 hour of normal builds, with the part of the single-name inode index;
   - overflow count in that hour;
   - time of 100,000 small writes with the service on and off;
   - the largest difference from `du -x -B1` over each reported folder.
3. Repair each cause in the crate when a limit fails: memory 1.5 GB, mean CPU 5% of one core, no overflow in the hour, 10% more time for small writes, 0.1% difference from `du` beyond the changes that occur during `du`.
4. README: the commands, configuration, file form, Linux support and rewalk are in it now. Add the service needs, the measured results, the limits (a file below a mount point counts for its own drive; files that are deleted and still open do not count; a file that grows through a writable mapping shows its new size only when it closes), and the recovery of each `error` (open failure, watch failure, refused read: `cargo-tonnage rewalk` after the cause is repaired).

**Files:**
- `crates/cargo-tonnage/README.md` — measured facts and use
- `crates/cargo-tonnage/CHANGELOG.md` — measured facts and use
- `crates/cargo-tonnage/src/` — repairs of measured causes

**Workers:** 1 writer
- `impl` — the natedev measurements, README, changelog and crate repairs. Coordinate the rebuild with nate, and the package and service with the NixOS owner.

**State:** none

**Constraints from prior phases:** Use the Phase 2 checkpoint text for the NixOS package, configuration and service. Pin the main commit of Phase 3 in the `cargo-liner` flake input before nate rebuilds. Make sure that `/build` is mounted before the service starts. Measure `du -x -B1` on the same drive view that Phase 1 scans: a non-recursive clone of the mount, so files below a mount point count.

**Acceptance gate:** `verify.sh test cargo-tonnage` and `verify.sh lint cargo-tonnage` pass. Each limit of Spec 3 passes on natedev. natedev is never quiet, so each drive total and each reported folder is within 0.1% of `du -x -B1` beyond the changes during `du`; exact equality is the Phase 3 gate on a test filesystem. For folders that differ only in which folder carries a shared inode, the combined total of the group is the measure, and the README records those groups. The installed `cargo-tonnage rewalk` is accepted by the live service. Carried from Phase 3, which ran without `CAP_SYS_ADMIN`: under the live service, an extended attribute that allocates a block on a file in `/build` (ext4) reaches `sizes.json` within 5 s, and the folder equals `du -x -B1`. The report unit confirms that the Disks page shows both drives after the deploy, keeps the sizes and the last walk time during a requested rewalk, and shows the one-line cause of a drive in `error`.

## Source

2026-12-01 18:37 EST

List 1120, producer dwight. nate (bob tab, 18:29 and 18:36 EST Dec 1): make a new tool in the cargo-liner workspace; tool name cargo-tonnage, unit name tonnage. The tool runs all the time on natedev, walks / and /build once at start (same filesystem, as du -x), keeps the folder tree sizes in memory, follows changes with one fanotify mark per drive, and walks a drive again on queue overflow. It needs a NixOS service with CAP_SYS_ADMIN (nixos repo; nate rebuilds). The builds Disks page (List 1099, report unit) reads its output; the read form (sizes.json, rewalk command) is with dwight for the answer. No Codex workers now: write the code yourself. First step: write a phased plan for crates/cargo-tonnage, send it to me and to dwight with the plan time, then start phase 1. My estimate for a first version: 4 to 6 work days.

Showrunner note, 2026-12-02 00:49 EST: this sentence is dwight's, not nate's, and dwight declined it at 19:01 EST Dec 1: "Reuse, do not copy: tui_pane::HardLinks; cargo-port scan/disk_usage.rs DirSizes and the size walk (move it to a shared place); the cargo-tile hook.rs Unix socket pattern if a socket is needed."
