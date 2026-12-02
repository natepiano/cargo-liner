# cargo-tonnage

> **Status: IMPLEMENTATION PLAN — phased, direct-ready.** A Linux service that keeps the folder sizes of each drive current and writes them for the Disks page.

> **As-built disposition: create**

## Delegation Context

- **Project:** `crates/cargo-tonnage` (new) — a service that walks each configured drive once, then follows changes with fanotify. It writes every folder of 256 MiB or more to one JSON file.
- **Project started:** 2026-12-01T23:47:51.147+00:00
- **Stack:** Rust edition 2024, toolchain from `rust-toolchain.toml`. `rustix` 1.1 (`fs`, `mount`, `system`), `libc` 0.2.189 (fanotify and file handles), `clap`, `serde`, `serde_json`, `toml`, `rustc-hash`, `tempfile`. No `tui_pane` dependency: the service has no screen.
- **Layout:** `crates/cargo-tonnage/src/{main,cli,config,constants}.rs`, `src/scan/`, `src/tree/`, `src/drive/`, `src/follow/`, `src/output/`, `src/control/`, `crates/cargo-tonnage/tests/`.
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
  - `unsafe` stays in `src/scan/handle.rs` and `src/follow/fanotify.rs`. Each block has a `// SAFETY:` line, and each item has an allow with a reason. (Workspace lint.)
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

**Depends on:** none

#### Work Order

**Goal:** A folder tree reads a drive, keeps the size of every folder, and gives the same sizes as `du -x -B1` after any change to a scanned folder.

**Spec:**

1. `crates/cargo-tonnage` is a binary crate, version `0.1.0-dev`, with `README.md` and `CHANGELOG.md` in the form of `cargo-berth`. Modules are `#[cfg(target_os = "linux")]`. On other systems `main` prints `cargo-tonnage runs on Linux only` and returns `ExitCode::FAILURE`.
2. `scan::FileHandle` — the identity of a file on its drive: `{ kind: i32, bytes: [u8; 12] }`, `Copy`, `Eq`, `Hash`. `FileHandle::of(folder: BorrowedFd, name: &CStr)` calls `name_to_handle_at` without following links. `FileHandle::of_open(fd)` uses `AT_EMPTY_PATH`. A handle longer than 12 bytes is the error `HandleTooLong`. ext4 gives 8 bytes (inode and generation) and tmpfs gives 12 bytes, so a new folder with a reused inode has a new handle.
3. `scan::read_folder(fd) -> io::Result<FolderContents>` lists one open folder with `rustix::fs::Dir` and `statx(AT_SYMLINK_NOFOLLOW)`:

   ```rust
   pub(crate) struct FolderContents {
       pub(crate) own_bytes:  u64,              // the folder's blocks and each entry with one link
       pub(crate) links:      Vec<LinkedName>,  // each non-folder entry with more than one link
       pub(crate) subfolders: Vec<Subfolder>,   // name and handle
   }
   pub(crate) struct LinkedName { handle: FileHandle, bytes: u64, link_count: u32 }
   pub(crate) struct Subfolder  { name: Box<OsStr>, handle: FileHandle }
   ```

   An entry that is gone between the list and the `statx` is skipped. A subfolder on another device (`stx_dev` differs) is skipped.
4. `drive::DriveRoot` holds the open root and the mount path. `DriveRoot::open(mount)` calls `open_tree(mount, OPEN_TREE_CLONE | OPEN_TREE_CLOEXEC)`. The clone has no nested mounts: `/session` is an empty folder in it, and `/nix/store` shows the files of the drive. `DriveRoot::folder(path)` opens a plain folder; tests use it. `open_folder(relative)` uses `openat2` with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV`.
5. `tree::FolderTree` is an arena:

   ```rust
   pub(crate) struct FolderId(u32);
   struct Folder {
       name: Box<OsStr>, place: Place, handle: FileHandle,
       own_bytes: u64, total_bytes: u64,
       children: Vec<FolderId>, links: Box<[LinkId]>,
   }
   enum Place { Root, Under(FolderId), Detached }
   enum Slot  { Used(Folder), Free }
   ```

   `by_handle: FxHashMap<FileHandle, FolderId>` finds a folder. `total_bytes` is kept current: a change adds its difference to each ancestor. A free list reuses slots.
6. `FolderTree::apply(id, FolderContents) -> Vec<FolderId>` makes the folder equal to its contents and returns the folders that need a first scan:
   - a subfolder with a known handle moves here with its subtree and its name (rename and move);
   - an unknown subfolder becomes a new folder of zero bytes;
   - a child that is not in the list becomes `Detached`, and its bytes leave each ancestor.

   `drop_detached()` removes each folder that stayed detached since the previous call, with its subtree and links. The two halves of a move can be in different batches, so a detached folder lives through one complete batch.
7. `tree::LinkTable` counts hard links: `LinkedFile { handle, bytes, link_count, holders: Vec<FolderId> }`, one holder for each known name. The first holder carries the bytes when `holders.len() >= link_count`. Until then no holder carries them: the missing name was read when the file had one link, so its folder already has the bytes in `own_bytes`. A removed holder moves the bytes to the next holder. A file with one known name and `link_count` 1 leaves the table.
8. `drive::Walk` scans a list of folders depth first: `Walk::start(root)`, `Walk::all(tree)` for a rewalk, `step(&mut tree, &root) -> WalkProgress { Working, Complete }` for one folder. A folder that does not open, or whose handle is not the tree's handle, is skipped: its parent's scan corrects it.
9. `FolderTree::folders_of(keep_bytes) -> Vec<(PathBuf, u64)>` starts at the root and leaves a branch at the first folder below `keep_bytes`. The root is always in the result.

**Files:**
- `crates/cargo-tonnage/Cargo.toml` — new crate
- `crates/cargo-tonnage/README.md` — new crate
- `crates/cargo-tonnage/CHANGELOG.md` — new crate
- `crates/cargo-tonnage/src/main.rs` — entry
- `crates/cargo-tonnage/src/constants.rs` — entry
- `crates/cargo-tonnage/src/scan/mod.rs` — folder read and file handle
- `crates/cargo-tonnage/src/scan/handle.rs` — folder read and file handle
- `crates/cargo-tonnage/src/tree/mod.rs` — arena and hard links
- `crates/cargo-tonnage/src/tree/link_table.rs` — arena and hard links
- `crates/cargo-tonnage/src/drive/mod.rs` — drive root and walk
- `crates/cargo-tonnage/src/drive/walk.rs` — drive root and walk
- `Cargo.lock` — new crate

**Workers:** 1 writer + 1 tester; no worker capacity now, so the director writes all files.
- `impl` — all `src/` files; hub: `crates/cargo-tonnage/Cargo.toml`
- `test` — unit tests beside each module, from the Spec

**State:** none

**Constraints from prior phases:**

**Acceptance gate:** `verify.sh check cargo-tonnage`, `verify.sh lint cargo-tonnage` and `verify.sh test cargo-tonnage` pass. Tests prove, on a temporary folder:
1. A walk gives the `du -x -B1` size of every folder, with sparse files, symbolic links and hard links in one folder and across folders.
2. Create, delete, grow, rename, and a move across folders give the `du` sizes after a scan of only the changed folders.
3. A folder that is deleted and made again with the same name gets a new identity.
4. The four hard-link changes of Spec 7 (link added, plain name removed, holder removed, link count back to 1) give the `du` total.
5. A random sequence of 200 changes gives the `du` total after each batch.
6. A folder on another device is skipped.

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
3. `output::SizesFile` and `output::DriveReport` serialize the contract. `DriveState` is `Walking { walked_at: Option<UnixSeconds> } | Ready { walked_at } | Error { message, walked_at: Option<UnixSeconds> }`; serialization gives the flat fields. `host` is the node name from `rustix::system::uname`.
4. `output::Publisher` runs on the main thread. It receives `DriveReport` values on a channel. It writes a temporary file in the runtime folder, sets mode 0644 and renames it. It writes at a changed report, and at `refresh_seconds` with no change. Two writes are at least `settle_seconds` apart.
5. `drive::DriveWorker` is one thread for each drive. It owns the tree, the root and the walk, with no locks on the tree. It receives `DriveCommand::Rewalk`. During a walk it sends a report each `settle_seconds`. After a walk it sends `Ready`. A failure to open the drive sends `Error`, and the thread tries again at each rewalk.
6. `control::ControlSocket` binds `<runtime_directory>/control.sock`, mode 0600, and removes a stale socket first only when a connect to it is refused. One request is one line: `rewalk` or `rewalk <mount>`. The answer is `ok` or `error: <one line>`. A client that sends nothing within 1 s is closed, so one client cannot stop the next.
7. `rewalk` connects, sends, reads the answer, prints an error on stderr and exits 1, or exits 0.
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

**Workers:** 1 writer + 1 tester; no worker capacity now, so the director writes all files.
- `impl` — all `src/` files; hub: `crates/cargo-tonnage/Cargo.toml`, `src/main.rs`
- `test` — `crates/cargo-tonnage/tests/serve.rs`

**State:** writes `sizes.json` and `control.sock` in the runtime folder; both are made again at each start.

**Constraints from prior phases:** Phase 1 supplies `DriveRoot`, `FolderTree`, `Walk` and `folders_of`. `DriveRoot::open` needs `CAP_SYS_ADMIN`; tests give `serve` a configuration with a temporary folder, and run it in `unshare -Urm` only when the kernel permits it.

**Acceptance gate:** `verify.sh check cargo-tonnage`, `verify.sh lint cargo-tonnage` and `verify.sh test cargo-tonnage` pass. Tests prove:
1. The JSON has the exact fields and order of the contract in each of the three states.
2. Each configuration error names its key.
3. The publisher writes at a change, at the refresh time, and not more often than the settle time.
4. A reader never sees a part of a file.
5. `rewalk` exits 0 with the service, and 1 with one line without it and for an unknown mount.
6. A stale socket is replaced, and a live one makes the second service exit with an error.

### Phase 3 — Follow changes with fanotify  · status: todo

**Depends on:** Phase 1, Phase 2

#### Work Order

**Goal:** After its first walk, the service follows every size change on a drive without another walk.

**Spec:**

1. `follow::Watch` is one fanotify group with one `FAN_MARK_FILESYSTEM` mark for each drive, so an overflow names its drive. Init flags: `FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_REPORT_FID | FAN_REPORT_DIR_FID`. Mask: `FAN_CREATE | FAN_DELETE | FAN_MOVED_FROM | FAN_MOVED_TO | FAN_MODIFY | FAN_CLOSE_WRITE | FAN_ATTRIB | FAN_ONDIR`. `FAN_CLOSE_WRITE` gives the blocks that a mapped write made; such a write sends no `FAN_MODIFY`.
2. The mark is set before the walk starts, so no change between them is lost.
3. The event parser is safe code over the read buffer. It gives:

   ```rust
   pub(crate) enum Change { Folder(FileHandle), LinkCount(FileHandle), Overflow }
   ```

   A record with a folder handle (`FAN_EVENT_INFO_TYPE_DFID`) is `Folder`, except an event with only `FAN_ATTRIB`, which cannot change a size. A record with only a file handle and `FAN_ATTRIB` is `LinkCount`: the kernel sends it when a link is added or removed. Measured on natedev 2026-12-01, kernel 6.18. A bad length ends the buffer with an error.
4. A reader thread for each drive does only this: read events and add them to `Mutex<ChangeBatch>` (`FxHashSet<FileHandle>` of folders, one of links, and the overflow state). It sends `DriveCommand::Changed` when the batch changes from empty. The kernel queue (16384 events) then stays near empty.
5. At `Changed` the drive thread waits `settle_seconds`, takes the batch, and scans each known folder in it one time. For each `LinkCount` handle in the link table it also scans each holder. Then it calls `drop_detached()` and sends a report when a reported size changed. An unknown handle is skipped: the walk or the parent's scan reads that folder later. With no change the thread sleeps with no timer.
6. During a walk the drive thread takes the batch each `settle_seconds` between two folder reads.
7. `Overflow` writes one line to stderr with the drive and starts `Walk::all`. A second overflow in a rewalk starts it again.
8. The watch needs `CAP_SYS_ADMIN`. Without it the drive reports `error` with the cause.

**Files:**
- `crates/cargo-tonnage/src/follow/mod.rs` — watch, parser, batch
- `crates/cargo-tonnage/src/follow/fanotify.rs` — watch, parser, batch
- `crates/cargo-tonnage/src/follow/batch.rs` — watch, parser, batch
- `crates/cargo-tonnage/src/drive/worker.rs` — changed folders and overflow
- `crates/cargo-tonnage/tests/follow.rs` — kernel test
- `crates/cargo-tonnage/Cargo.toml`
- `crates/cargo-tonnage/README.md`

**Workers:** 1 writer + 1 tester; no worker capacity now, so the director writes all files.
- `impl` — all `src/` files; hub: `crates/cargo-tonnage/src/drive/worker.rs`
- `test` — `crates/cargo-tonnage/tests/follow.rs`

**State:** none

**Constraints from prior phases:** Phase 1 supplies `FileHandle`, `FolderTree::apply`, `drop_detached` and `LinkTable`. Phase 2 supplies `DriveWorker`, `DriveCommand` and `DriveReport`.

**Acceptance gate:** `verify.sh check cargo-tonnage`, `verify.sh lint cargo-tonnage` and `verify.sh test cargo-tonnage` pass. Tests prove:
1. The parser reads recorded kernel buffers for each event kind, a merged event, an overflow, and a short buffer.
2. A real fanotify group without rights (folder marks on a temporary folder) gives the handles that `FileHandle::of` gives.
3. A batch with a folder, a removed link and an unknown handle gives the `du` sizes.
4. An overflow starts a rewalk and the sizes are correct after it.

One more test has `#[ignore]` with its reason (kernel 6.16 or later and user namespaces). The director runs it on natedev in `unshare -Urm`: the service on a tmpfs follows a 10,000-change sequence, and `sizes.json` equals `du` within 5 s.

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

**Workers:** single writer: one set of measurements on one machine does not split.
- `impl` — all files
- `test` — opens as impl; no work of its own

**State:** none

**Constraints from prior phases:** The service needs the main commit of Phase 3 in the `cargo-liner` flake input and one rebuild by nate.

**Acceptance gate:** `verify.sh test cargo-tonnage` and `verify.sh lint cargo-tonnage` pass. Each limit of Spec 3 passes on natedev. The report unit confirms that the Disks page reads the live file.

## Source

2026-12-01 18:37 EST

List 1120, producer dwight. nate (bob tab, 18:29 and 18:36 EST Dec 1): make a new tool in the cargo-liner workspace; tool name cargo-tonnage, unit name tonnage. The tool runs all the time on natedev, walks / and /build once at start (same filesystem, as du -x), keeps the folder tree sizes in memory, follows changes with one fanotify mark per drive, and walks a drive again on queue overflow. It needs a NixOS service with CAP_SYS_ADMIN (nixos repo; nate rebuilds). The builds Disks page (List 1099, report unit) reads its output; the read form (sizes.json, rewalk command) is with dwight for the answer. Reuse, do not copy: tui_pane::HardLinks; cargo-port scan/disk_usage.rs DirSizes and the size walk (move it to a shared place); the cargo-tile hook.rs Unix socket pattern if a socket is needed. No Codex workers now: write the code yourself. First step: write a phased plan for crates/cargo-tonnage, send it to me and to dwight with the plan time, then start phase 1. My estimate for a first version: 4 to 6 work days.
