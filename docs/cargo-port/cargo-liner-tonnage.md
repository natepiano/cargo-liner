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

### Phase 2 — Sizes file, configuration and rewalk command  · status: todo

**Depends on:** Phase 1

#### Work Order

**Goal:** `cargo-tonnage serve` walks each drive, writes `sizes.json` in the contract form, and obeys `cargo-tonnage rewalk`.

**Spec:**

1. `config::Config` reads TOML from `--config <path>`, default `/etc/cargo-tonnage.toml`:

   ```toml
   drives           = ["/", "/build"]
   keep_bytes       = 268435456
   settle_seconds   = 2
   refresh_seconds  = 60
   runtime_directory = "/run/cargo-tonnage"
   ```

   Every key is required. An unknown key, an empty drive list, a drive that is not absolute, or a zero time is an error that names the key. `serve` and `rewalk` read the same file.
2. `cli::Cli` has `serve` and `rewalk [--drive <mount>]`. `cargo tonnage ...` works as `cargo tile ...` does. A hidden `tonnage` subcommand holds the same commands, so `without_subcommand_name` (`cargo-tile`, `cargo-handler`) gets no third copy.
3. `output::SizesFile` and `output::DriveReport` serialize the flat output contract from `DriveState`. `DriveState` distinguishes `FirstWalk`, `Rewalking`, `Ready` and `Error`. Use `WalkHistory::{NeverCompleted, LastCompleted(UnixSeconds)}` wherever a drive state needs walk history. Convert it to a nullable `walked_at` only in the JSON record. `host` is the node name from `rustix::system::uname`.
4. `output::Publisher` runs on the main thread. It receives `DriveReport` values on a channel. It writes a temporary file in the runtime folder, sets mode 0644 and renames it. It writes at a changed report, and at `refresh_seconds` with no change. Two writes are at least `settle_seconds` apart.
5. `drive::DriveWorker` is one thread for each drive. It owns the tree, the root and the walk, with no locks on the tree. It receives `DriveCommand::Rewalk`. During a walk it sends a report each `settle_seconds`. After a walk it sends `Ready`. A failure to open the drive sends `Error`, and the thread tries again at each rewalk. The drive session is `DriveSession::{Closed, Open(OpenDrive)}`. Keep missing tree entries and transient moves inside the walk. Resolve pending moves (`Walk::retry_moved`) before success. A persistent folder read failure is `Error`, with the path and cause on one line. Set `walked_at` only after a successful walk.
6. `control::ControlSocket` binds `<runtime_directory>/control.sock`, mode 0600, and removes a stale socket first only when a connect to it is refused. One request is one line: `rewalk` or `rewalk <mount>`. The answer is `ok` or `error: <one line>`. A one-second deadline applies to the complete request line, so one client cannot stop the next. Use the socket ownership pattern of `crates/cargo-tile/src/hook.rs` (`capture_pty`). Serialize ownership of the runtime files across concurrent starts. Replace a stale socket only after a check of its file type and a refused connection.
7. `rewalk` converts the clap argument to `RewalkTarget::{AllDrives, OneDrive(PathBuf)}`, connects, sends, reads the answer, prints an error on stderr and exits 1, or exits 0.
8. The phase 2 checkpoint notice carries the NixOS text of Phase 4 Spec 1: the package, `/etc/cargo-tonnage.toml` and the service. The nixos owner then has it before Phase 3 is on main. (dwight, 2026-12-01 19:00 EST; agreed by the unit.)

**Files:**
- `crates/cargo-tonnage/src/cli.rs` — commands and configuration
- `crates/cargo-tonnage/src/config.rs` — commands and configuration
- `crates/cargo-tonnage/src/main.rs` — commands and configuration
- `crates/cargo-tonnage/src/constants.rs` — commands and configuration
- `crates/cargo-tonnage/src/output/mod.rs` — file form and writes
- `crates/cargo-tonnage/src/output/publisher.rs` — file form and writes
- `crates/cargo-tonnage/src/control/mod.rs` — socket and client
- `crates/cargo-tonnage/src/drive/mod.rs` — drive thread
- `crates/cargo-tonnage/src/drive/worker.rs` — drive thread
- `crates/cargo-tonnage/tests/serve.rs` — process test
- `crates/cargo-tonnage/Cargo.toml`
- `crates/cargo-tonnage/README.md`
- `crates/cargo-tonnage/src/drive/walk.rs` — walk access and completion
- `crates/cargo-tonnage/src/folder_tree/mod.rs` — tree methods used by the worker
- `crates/cargo-tonnage/src/folder_tree/link_table.rs` — test-only holder lookup
- `Cargo.lock` — service dependencies

**Workers:** 1 writer + 1 tester
- `impl` — the source files, manifests, README, unit tests and the Phase 2 checkpoint text. Start from the director's Phase 2 draft. Hub: `crates/cargo-tonnage/Cargo.toml`, `src/main.rs`
- `test` — `crates/cargo-tonnage/tests/serve.rs`: the CLI, socket and JSON contracts

**State:** writes `sizes.json` and `control.sock` in the runtime folder; both are made again at each start.

**Constraints from prior phases:** Open the drive with `Drive::open`, then make its tree with `Drive::new_tree`. Start the first walk and each rewalk with `Walk::start(&mut tree)`. Advance it with `Walk::step(&mut tree, &drive)`. Use `FolderTree::folders_of` for reports and keep the tree during a rewalk. Compile the Phase 1 modules on Linux (remove `test` from the `main.rs` cfg) and keep the exit on other systems. Make `Walk`, `start` and `step` visible to the drive worker. Keep the Phase 3 methods (`Walk::add`, `retry_moved`, `scan_link`, `FolderTree::find`, `holders_of`, `LinkTable::holders`) test-only until Phase 3 uses them. `Drive::open` needs `CAP_SYS_ADMIN`; tests give `serve` a configuration with a temporary folder, and run it in `unshare -Urm` only when the kernel permits it.

**Acceptance gate:** `verify.sh check cargo-tonnage`, `verify.sh lint cargo-tonnage` and `verify.sh test cargo-tonnage` pass. Tests prove:
1. The JSON has the exact fields and order of the contract in each of the three states.
2. Each configuration error names its key.
3. With a controlled clock and the shipped settings (`settle_seconds = 2`, `refresh_seconds = 60`): the publisher writes at a change, at least 2 s between writes, and within 60 s with no change.
4. A reader never sees a part of a file.
5. `rewalk` exits 0 with the service, and 1 with one line without it and for an unknown mount.
6. A stale socket is replaced. Two services that start together leave one reachable winner, and the other exits with an error. A partial request does not block the next client.
7. Without `CAP_SYS_ADMIN` the drive is `error` with a one-line cause and a null `walked_at`; a rewalk tries the open again. A successful walk reaches `ready` with the `du` totals and a time. A move during a walk and a refused folder read never publish incomplete totals as `ready`.

### Phase 3 — Follow changes with fanotify  · status: todo

**Depends on:** Phase 1, Phase 2

#### Work Order

**Goal:** After its first walk, the service follows every size change on a drive without another walk.

**Spec:**

1. Make one `follow::DriveWatch` for each configured drive. Each watch owns one fanotify group, one `FAN_MARK_FILESYSTEM` mark on the filesystem of the opened drive, and one reader, so an overflow names its drive. Init flags: `FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_REPORT_FID | FAN_REPORT_DIR_FID`. Mask: `FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_MODIFY | FAN_CLOSE_WRITE | FAN_ATTRIB | FAN_ONDIR`. `FAN_CLOSE_WRITE` gives the blocks that a mapped write made; such a write sends no `FAN_MODIFY`.
2. The mark is set before the walk starts, so no change between them is lost.
3. The event parser is safe code over the read buffer. It gives:

   ```rust
   pub(crate) enum Change { Folder(FileHandle), LinkCount(FileHandle), Overflow }
   ```

   A record with a folder handle (`FAN_EVENT_INFO_TYPE_DFID`) is `Folder`. Keep `FAN_ATTRIB` for folders, because an ext4 extended attribute can allocate blocks. A record with only a file handle and `FAN_ATTRIB` is `LinkCount`: the kernel sends it when a link is added or removed. Measured on natedev 2026-12-01, kernel 6.18. Validate record lengths and handle lengths before conversion. Convert event handles in `file_handle.rs` with the same kind and zero-padding rules as `name_to_handle_at`, so they equal Phase 1 handles. A malformed buffer counts as lost changes: the drive rewalks. A stopped reader reports `error` with its cause; reinstall the watch and complete a rewalk before `ready`.
4. A reader thread for each drive does only this: read events and add them to `Mutex<ChangeBatch>` (`FxHashSet<FileHandle>` of folders, one of links, and the overflow state). It sends `DriveCommand::Changed` when the batch changes from empty. The kernel queue (16384 events) then stays near empty.
5. At `Changed` the drive thread waits `settle_seconds`, takes the batch, and scans each known folder in it one time. For each `LinkCount` handle in the link table it also scans each holder. Then it calls `drop_detached()` and sends a report when a reported size changed. An unknown handle is skipped: the walk or the parent's scan reads that folder later. Resolve folder handles with `FolderTree::find` (`FolderLookup::{Known(FolderId), UnknownToTree}`). Use `Walk::scan_link` to scan holders until one still has the file. Call `Walk::retry_moved` after the batch and process the retries before the sweep. When detached folders still need a sweep, schedule the next one without a new kernel event, and publish its size correction. With no change and no pending sweep the thread sleeps with no timer.
6. During a walk the drive thread takes the batch each `settle_seconds` between two folder reads.
7. `Overflow` writes one line to stderr with the drive and starts `Walk::start(&mut tree)`. A second overflow in a rewalk starts it again.
8. The watch needs `CAP_SYS_ADMIN`. Without it the drive reports `error` with the cause.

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
- `crates/cargo-tonnage/src/drive/mod.rs` — mark the opened drive
- `crates/cargo-tonnage/src/drive/walk.rs` — scan changes
- `crates/cargo-tonnage/src/folder_tree/mod.rs` — Linux batch methods
- `crates/cargo-tonnage/src/folder_tree/link_table.rs` — Linux batch methods
- `Cargo.lock` — fanotify dependency

**Workers:** 1 writer + 1 tester
- `impl` — the source files, manifests, README, and parser and batch unit tests; the `drive/worker.rs` integration. Hub: `crates/cargo-tonnage/src/drive/worker.rs`
- `test` — `crates/cargo-tonnage/tests/follow.rs`: kernel handle delivery and live following

**State:** none

**Constraints from prior phases:** Phase 1 supplies `file_handle::FileHandle`, `Drive`, `Walk::start`, `step`, `add`, `retry_moved` and `scan_link`, and `FolderTree::find`, `folders_of` and `drop_detached`. Turn on the batch methods in Linux service builds (remove their `cfg(test)`). Phase 2 supplies `DriveWorker`, `DriveCommand` and `DriveReport`.

**Pending decision: reuse of HardLinks and DirSizes, and a writable mapping that stays open**

Actual problem:
- nate's source words say "Reuse, do not copy: tui_pane::HardLinks; cargo-port scan/disk_usage.rs DirSizes and the size walk (move it to a shared place)". Phase 1 shipped its own `folder_tree/` and `LinkTable`.
- A shared writable mapping can allocate blocks with no fanotify event until the file closes (`FAN_CLOSE_WRITE`). Acceptance gate 6 covers a mapping that closes.

What exists now:
- `tui_pane::HardLinks` is a set of `(st_dev, st_ino)`: the first link of a file counts its apparent length (`metadata.len()`), and nothing is removed.
- `cargo-port` `DirSizes` splits one project walk into target and non-target bytes plus a source mtime. The walk uses `WalkDir` and apparent bytes.
- `cargo-tonnage` counts allocated blocks (`du -B1`), keys files by kernel file handle, and keeps the holders of each linked file so that a removal or move changes the charge.
- fanotify sends no `FAN_MODIFY` for a write through a mapping, and no event reports an open for write.

What should change:
- Reuse: either record which code moves to a shared module, or approve the separate code.
- Mapping: either count the blocks at close and add this to the README limits, or find the open writable mappings with a timer and scan them.

Recommendation:
- Reuse: approve the separate code. The shared helpers measure a different quantity in a one-time walk. A shared module needs a choice of lengths or blocks and about half a day. Sent to the showrunner 2026-12-02 00:33 EST; it relays both to dwight for nate.
- Mapping: count at close and add the limit to the README. A timer costs CPU all the time for a rare case, a database that keeps its file mapped. Sent to the showrunner 2026-12-02 00:33 EST; it relays both to dwight for nate.

**Acceptance gate:** `verify.sh check cargo-tonnage`, `verify.sh lint cargo-tonnage` and `verify.sh test cargo-tonnage` pass. Tests prove:
1. The parser reads recorded kernel buffers for each event kind, a merged event, an overflow, and a short buffer.
2. A real fanotify group without rights (a folder inode mark with `FAN_EVENT_ON_CHILD` on a temporary folder) gives the handles that `FileHandle::of` gives.
3. A batch with a folder, a removed link and an unknown handle gives the `du` sizes. A move across two batches, and a deleted folder with a hard link that stays in another folder, also give the `du` sizes after the events stop.
4. One of two drive queues overflows. One diagnostic names that drive, a `walking` report has sizes, and the next `ready` report is correct. The other drive keeps following changes. A second overflow of the first drive during its rewalk starts the rewalk again.
5. After the first walk, a file with one name gets a second name in another folder and grows through that name. The first folder does not change. The drive total and the folder charges equal `du` with no manual rewalk.
6. A file written through a shared writable mapping and then closed gives the `du` sizes.
7. An injected malformed buffer and an injected reader failure each give a recovery or a drive `error` in `sizes.json`. A rewalk then restores the watch.
8. From a filesystem change to the updated `sizes.json` takes 5 s or less, with steady traffic and during a rewalk. The time includes the scan and the publisher delay.

One more test has `#[ignore]` with its reason (kernel 6.16 or later and user namespaces). The director runs it on natedev. It mounts a fresh tmpfs in `unshare -Urm` and proves that the production `FAN_MARK_FILESYSTEM` mark succeeds. The service then follows a 10,000-change sequence, and `sizes.json` equals `du` within 5 s. When the namespace cannot give the rights, run the test with the service capabilities. With those capabilities it also proves, on an ext4 folder, that blocks from an extended attribute reach `sizes.json` within 5 s.

### Phase 4 — Live acceptance on natedev  · status: todo

**Depends on:** Phase 3

#### Work Order

**Goal:** The service runs on natedev for `/` and `/build`, and its cost and correctness are measured.

**Spec:**

1. The NixOS part is outside this repository. The phase 2 checkpoint notice carries its text. The nixos owner adds a package in the form of `modules/common/pkgs/cargo-tile.nix` (`-p cargo-tonnage`, pinned `cargo-liner` input), `/etc/cargo-tonnage.toml`, and a service. nate rebuilds. The service: `User = natepiano`; `AmbientCapabilities` and `CapabilityBoundingSet` = `CAP_SYS_ADMIN CAP_DAC_READ_SEARCH`; `NoNewPrivileges = true`; `RuntimeDirectory = cargo-tonnage`; `RuntimeDirectoryMode = 0755` (report unit, 2026-12-01); `Restart = on-failure`; `Nice = 10`; `IOSchedulingClass = idle`; `MemoryMax = 2G`. The binary is in the Nix store, because a program of natepiano must not change a file that runs with `CAP_SYS_ADMIN`.
2. Measure on natedev, three times each, and write the median and spread in the README:
   - first walk time and memory for each drive;
   - memory and CPU after 1 hour of normal builds;
   - overflow count in that hour;
   - time of 100,000 small writes with the service on and off;
   - the largest difference from `du -x -B1` over each reported folder.
3. Repair each cause in the crate when a limit fails: memory 1.5 GB, mean CPU 5% of one core, no overflow in the hour, 10% more time for small writes, 0.1% difference from `du` beyond the changes that occur during `du`.
4. README: purpose, commands, configuration, file form, service needs, limits (Linux; a file below a mount point counts for its own drive; files that are deleted and still open do not count).

**Files:**
- `crates/cargo-tonnage/README.md` — measured facts and use
- `crates/cargo-tonnage/CHANGELOG.md` — measured facts and use
- `crates/cargo-tonnage/src/` — repairs of measured causes

**Workers:** 1 writer
- `impl` — the natedev measurements, README, changelog and crate repairs. Coordinate the rebuild with nate, and the package and service with the NixOS owner.

**State:** none

**Constraints from prior phases:** Use the Phase 2 checkpoint text for the NixOS package, configuration and service. Pin the main commit of Phase 3 in the `cargo-liner` flake input before nate rebuilds. Make sure that `/build` is mounted before the service starts. Measure `du -x -B1` on the same drive view that Phase 1 scans: a non-recursive clone of the mount, so files below a mount point count.

**Acceptance gate:** `verify.sh test cargo-tonnage` and `verify.sh lint cargo-tonnage` pass. Each limit of Spec 3 passes on natedev. Each drive total and each reported folder equals `du`. For folders that differ only in which folder carries a shared inode, the combined total of the group equals `du`, and the README records those groups. The report unit confirms that the Disks page reads both drives after the deploy, and keeps reading sizes during a requested rewalk.

## Source

2026-12-01 18:37 EST

List 1120, producer dwight. nate (bob tab, 18:29 and 18:36 EST Dec 1): make a new tool in the cargo-liner workspace; tool name cargo-tonnage, unit name tonnage. The tool runs all the time on natedev, walks / and /build once at start (same filesystem, as du -x), keeps the folder tree sizes in memory, follows changes with one fanotify mark per drive, and walks a drive again on queue overflow. It needs a NixOS service with CAP_SYS_ADMIN (nixos repo; nate rebuilds). The builds Disks page (List 1099, report unit) reads its output; the read form (sizes.json, rewalk command) is with dwight for the answer. Reuse, do not copy: tui_pane::HardLinks; cargo-port scan/disk_usage.rs DirSizes and the size walk (move it to a shared place); the cargo-tile hook.rs Unix socket pattern if a socket is needed. No Codex workers now: write the code yourself. First step: write a phased plan for crates/cargo-tonnage, send it to me and to dwight with the plan time, then start phase 1. My estimate for a first version: 4 to 6 work days.
