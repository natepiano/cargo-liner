# cargo-tonnage

`cargo-tonnage` keeps the folder sizes of each drive current. It is a Linux
service.

The crate is in progress: it has the folder tree, and no command yet.

## Sizes

- A size is the space that a file uses on the drive, as `du -x -B1` gives it.
- The size of a folder includes its own blocks and everything below it.
- A hard-linked file counts one time on each drive.
- A folder on another device does not count.

## Limits

A file that was read with one name can get a second name. If the file then
grows through the second name only, its old size stays until the folder of its
first name changes or the drive is read again.
