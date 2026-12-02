# cargo-tonnage

`cargo-tonnage` keeps the folder sizes of each drive current. It is a Linux
service.

## Commands

- `cargo tonnage serve` starts the service and walks each configured drive.
- `cargo tonnage rewalk` asks the service to walk all drives again.
- `cargo tonnage rewalk --drive /build` asks it to walk one drive again.

Both commands read `/etc/cargo-tonnage.toml`. Use `--config <path>` after
the command to read a different file. The service needs `CAP_SYS_ADMIN` to
open each drive.

## Configuration

Set each key. Use absolute paths and positive times in seconds.

```toml
drives = ["/", "/build"]
keep_bytes = 268435456
settle_seconds = 2
refresh_seconds = 60
runtime_directory = "/run/cargo-tonnage"
```

The runtime directory holds `sizes.json` and `control.sock`. The service
replaces the sizes file with one rename. It writes after a report changes and
at the refresh time. The settle time is the minimum time between writes.

The JSON contains the host name, the report time, the size threshold and a
record for each drive. Each record contains the mount and the folders that
meet the size threshold. The record always includes the mount. Each drive
reports `walking`, `ready` or `error`. The field `walked_at` is the time
of the last successful walk, or `null` before the first success.

## Sizes

- A size is the space that a file uses on the drive, as `du -x -B1` gives it.
- The size of a folder includes its own blocks and everything below it.
- A hard-linked file counts one time on each drive.
- A folder on another device does not count.

## Limits

The service measures changes on a rewalk. It keeps the existing sizes while
the rewalk reads the drive.

A file that was read with one name can get a second name. If the file then
grows through the second name only, its old size stays until the folder of its
first name changes or the drive is read again.
