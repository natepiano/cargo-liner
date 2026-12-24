# cargo-tonnage

`cargo-tonnage` is a Linux service. It reports the sizes of selected folders
below each configured root.

## Commands

- `cargo tonnage serve` starts the service and follows changes.
- `cargo tonnage rewalk` asks the service to walk all roots again.
- `cargo tonnage rewalk --root /build` asks it to walk one root again.

Both commands read `/etc/cargo-tonnage.toml`. Use `--config <path>` after the
command to read a different file. Run `rewalk` as the service user. The
control socket has mode `0600`.

## Configuration

Set each key. Use absolute paths and positive times in seconds. The time
keys accept fractional seconds. Set `refresh_seconds` to at least
`settle_seconds`.

```toml
settle_seconds = 2
refresh_seconds = 60
runtime_directory = "/run/cargo-tonnage"

[measure]
interval_seconds = 10
processor_share = 0.05

[[roots]]
path = "/build"
depth = 2
follow = "index"

[[roots]]
path = "/"
depth = 1
follow = "measure"
```

Each root has its own record. Set `depth` to 0 for the root only. Set it to 1
to include its children or 2 to include its grandchildren. These folders
must be on the same filesystem as the root.

Use `follow = "index"` to index the files and folders on ext4 or tmpfs.
The index stores each inode's blocks and tracked folder. It stores no file
paths or names. Fanotify events update the inode records.
Use `follow = "measure"` to measure a tracked folder again after a change.
The service shares one fanotify mark between roots on the same filesystem.

The first event in a batch starts the settle time. In measure mode, each
tracked folder owns a separate part of the root. At the depth limit, that
part includes the full subtree. Above the limit, it includes the folder
itself and its direct entries other than folders.

After a change, the service reads the part of the deepest tracked folder
that contains the change. For a changed hard link, it reads each part
that has a known name for the inode. The service adds the sizes of the
direct tracked children to the parent part without another folder read.
It records the time of the sum as the sample time.
On a filesystem with an unknown file handle format, the removal of a file
or a new hard link makes the service read each part that holds a file
with one name, inside the limits.

Each part read and each sum has a separate limit. After each operation,
the next operation of the same kind on that folder waits for its previous
processor time divided by `measure.processor_share`. Use a share greater
than 0 and at most 1. A part read also waits at least
`measure.interval_seconds` after the previous read ends.
The first walk can repeat reads and sums immediately to include changes.

## Sizes file

The runtime directory holds `sizes.json` and `control.sock`. The service
publishes the sizes file with one rename. It writes after a report changes
and at the refresh time. The settle time is the minimum time between writes.

```json
{
  "version": 2,
  "host": "natedev",
  "updated_at": 1796170000,
  "roots": [
    {
      "path": "/build",
      "depth": 2,
      "follow": "index",
      "state": "ready",
      "walked_at": 1796169000,
      "error": null,
      "folders": {
        "/build": {"bytes": 3100000000000, "measured_at": 1796170000},
        "/build/hana": {"bytes": 900000000000, "measured_at": 1796170000}
      },
      "folder_samples": {
        "2f6275696c64": {"bytes": 3100000000000, "measured_at": 1796170000},
        "2f6275696c642f68616e61": {"bytes": 900000000000, "measured_at": 1796170000}
      },
      "refusals": [],
      "attempt_id": 1
    }
  ]
}
```

Each root reports `walking`, `ready`, or `error`. The field `walked_at` gives
the time of the last successful walk. It is null before the first success.

Each root has an unsigned 64-bit integer `attempt_id`. The first walk in each
service run has ID 1. Each rewalk increases the ID by one when it starts.
A failed walk keeps its ID in the error report. A request refused before the
walk starts leaves the ID unchanged. A publication without a new walk keeps
the same ID. A service restart starts the sequence at 1 for each root.

Each folder has a size and a sample time. An unread sample has zero bytes
and a null sample time. A measured zero has a sample time. A folder outside
the report has no entry. Paths that contain invalid UTF-8 use replacement
characters.

`folder_samples` uses lowercase hexadecimal path bytes as keys. Use these keys
when display names can refer to more than one folder.
`refusals` lists the failed reads owned by the root. Each entry has a display
`path`, a hexadecimal `path_bytes` value, and a `cause`.
A refusal can name a folder below the sample depth. The tracked folder
that owns the part keeps the refusal until a read succeeds. The report
lists each failed path once. A parent keeps its last size and sample time
while a child lacks a sample from this walk or has a refusal.
This rule also applies to each ancestor. A successful retry lets the service
update the sums without another parent read. The root's `error` can also describe
a watch failure or a nested root error.

## Sizes and limits

A size is the space a file uses on the drive, as `du -x -B1` gives it. The
folder size includes its own blocks. A measure counts each hard-linked inode
once. Index mode charges the inode to one folder of the root. When two nested roots
hold names of one inode, their combined size counts the inode once.

A nested root on the same filesystem owns its folder records. The outer
root adds the inner size to its tracked parents. The outer scan skips the
inner root, including when a bind mount names it. The outer root stays in
`walking` until each nested root has a sample. It shows an error when a
nested root has an error. The service does not enter nested mounts. A file hidden below a
mount point counts for the filesystem that holds the file.

Each rewalk opens the configured path again. Index mode keeps each folder's
last complete size and sample time until it reads the subtree and drains its
changes. A successful parent read removes a missing folder from the report.
A refused parent read keeps the last known children.
During a change in root ownership, the service keeps the last published size
until it has a sample for the new layout.
A root without file handles reports its own error when no other root shares
its filesystem.
A deleted open file can still take space. The service stops counting it after its last
name goes away. A file that grows through a shared writable mapping shows
its new size when the file closes. A write through a file opened by handle
can give no folder event. Its size can stay unchanged until a folder read.
Each part keeps the sorted inode numbers of files with one name as encoded
differences. When a part has fewer names for an inode than its link count,
the service searches the other parts for the first name.
The service also searches for the first name when a new name appears
in a nested root or outside the root on the same filesystem.
An ancestor can count the file twice until the service reads the first folder again.
Allow the settle time, the rest of the first folder's read window, both
reads and the window of each sum above the folder. The read window uses
the longer of `measure.interval_seconds` and the last processor time
divided by `measure.processor_share`. A refused read extends this delay.
Index mode reads a moved folder at its new location. Queue overflow starts
a rewalk. That rewalk reuses the inode table.

The ignored test `the_build_index_fits_in_200_mb` walks `/build` as the
current user. It uses no mount clone or fanotify mark. It prints the
estimated capacity in bytes for the index structures. The steady RSS
increase uses the RSS before the first walk as its baseline. Peak RSS is
cumulative. The limit for both is 200 MB.

The release test on natedev on 2026-12-08 gave these results.

| Pass | Inode records | Refused folders | Steady increase (bytes) | Peak RSS (bytes) | Load at end (1, 5, 15 min) |
| --- | ---: | ---: | ---: | ---: | --- |
| First walk | 4,515,955 | 14 | 164,917,248 | 177,057,792 | 9.61, 14.68, 18.55 |
| Rewalk | 4,514,183 | 14 | 157,925,376 | 177,057,792 | 10.65, 13.12, 17.40 |

The load averages before the first walk were 11.19, 18.73, and 20.37.

## Service requirements and errors

Mount each configured filesystem before the service starts. Give the
service `CAP_SYS_ADMIN` to open and watch the filesystems. Give it
`CAP_DAC_READ_SEARCH` to read protected folders. Put the runtime directory
under `/run` with mode `0755`. The sizes file has mode `0644`. Keep the
runtime directory across a restart (systemd `RuntimeDirectoryPreserve =
"restart"`), so the last sizes file stays readable until the first new write.
Mount `/proc` so the service can resolve directory handles.

An open error gives its cause. A configured root path cannot contain a symbolic link.
A mark error starts with `cannot mark the filesystem with fanotify:`.
A refused folder read gives the path. Other tracked folders continue to update
in measure mode. The next change or rewalk retries the refused folder and checks
for its tracked descendants. Run `cargo tonnage rewalk --root <path>` to retry
after you correct the cause. A rewalk also retries a failed watch.

A failed containment probe reports `cannot determine if <inner> is inside <outer>`
and gives the cause. At startup, the service exits before it writes a sizes file.
Correct the root paths, mount layout, or access in the diagnostic. Then start the
service again.

During a rewalk, the command prints the probe failure on stderr and exits 1.
If a worker refuses the request, stderr gives `the thread of root <path> stopped`.
The service keeps the active layout and its last samples after either failure.
Correct the cause and retry the rewalk. Restart the service to replace a stopped
worker.

The first measure walk can do two immediate passes for changes that arrive during
the walk. The worker accepts rewalks between those passes. Later measures wait
for the configured limits.
