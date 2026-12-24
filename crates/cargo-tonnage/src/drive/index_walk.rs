//! Reads an index subtree one directory at a time.

use std::cmp::Reverse;
use std::io;
use std::io::Error;
use std::os::fd::AsFd;
use std::path::Path;
use std::path::PathBuf;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use rustix::io::Errno;

use super::Drive;
#[cfg(test)]
use super::drive_walk;
use super::index_root::IndexRoot;
use crate::file_handle::FileHandle;
use crate::file_handle::InodeIdentity;
use crate::folder_contents;
use crate::folder_contents::IndexedEntry;
#[cfg(test)]
use crate::index;
use crate::index::DirectoryId;
use crate::index::IndexLookup;
use crate::output::FolderSizes;
use crate::output::UnixSeconds;
use crate::roots;

#[derive(Clone)]
pub(super) struct DirectoryRead {
    pub(super) path:   PathBuf,
    pub(super) handle: FileHandle,
    pub(super) parent: FileHandle,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot read folder {}: {source}", path.display())]
pub(super) struct IndexReadError {
    path:   PathBuf,
    source: Error,
}

/// The pending reads and failures of a walk.
#[derive(Default)]
pub(super) struct IndexWalk {
    pub(super) pending: Vec<DirectoryRead>,
    failed:             FxHashMap<FileHandle, FailedRead>,
}

struct FailedRead {
    read:   DirectoryRead,
    source: Error,
}

impl IndexWalk {
    #[cfg(test)]
    pub(super) fn print_memory(&self) {
        let pending = self.pending.capacity() * size_of::<DirectoryRead>();
        let names: usize = self.pending.iter().map(|read| read.path.capacity()).sum();
        let failed = index::map_bytes(&self.failed);
        let failed_names: usize = self
            .failed
            .values()
            .map(|read| read.read.path.capacity())
            .sum();
        println!(
            "walk_queue_bytes={pending} walk_path_bytes={names} failed_read_table_bytes={failed} failed_read_paths_bytes={failed_names}"
        );
    }

    pub(super) fn restart(&mut self, index: &mut IndexRoot, root: FileHandle) -> io::Result<()> {
        index.restart(root, UnixSeconds::now())?;
        self.pending.clear();
        self.pending.push(DirectoryRead {
            path:   PathBuf::new(),
            handle: root,
            parent: root,
        });
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn start(index: &mut IndexRoot, root: FileHandle) -> io::Result<Self> {
        let mut walk = Self::default();
        walk.restart(index, root)?;
        Ok(walk)
    }

    pub(super) fn step(&mut self, index: &mut IndexRoot, drive: &Drive) -> bool {
        let Some(read) = self.pending.pop() else {
            self.pending = Vec::new();
            return false;
        };
        match self.read(index, drive, &read, UnixSeconds::now()) {
            Ok(()) => {
                self.failed.remove(&read.handle);
            },
            Err(source) => {
                if disappeared(&source)
                    && !matches!(
                        index.files.lookup_directory(read.handle),
                        IndexLookup::Found(_)
                    )
                {
                    index.forget_unread(&read.path, read.handle);
                }
                self.remember_error(drive, read, source);
            },
        }
        true
    }

    pub(super) fn finish(&mut self, index: &mut IndexRoot, drive: &Drive) {
        while self.step(index, drive) {}
    }

    pub(super) fn merge_failures(&mut self, walk: Self) { self.failed.extend(walk.failed); }

    pub(super) fn remember_error(&mut self, drive: &Drive, read: DirectoryRead, source: Error) {
        if disappeared(&source) || !drive.owns(&read.path) {
            self.failed.remove(&read.handle);
        } else {
            self.failed.insert(read.handle, FailedRead { read, source });
        }
    }

    pub(super) fn read(
        &mut self,
        index: &mut IndexRoot,
        drive: &Drive,
        read: &DirectoryRead,
        at: UnixSeconds,
    ) -> io::Result<()> {
        if !drive.owns(&read.path) {
            return Ok(());
        }
        let folder = drive.open_folder(&read.path)?;
        let own = IndexedEntry::open(folder.as_fd())?;
        if own.handle != read.handle {
            return Err(Errno::STALE.into());
        }
        let parent = if read.path.as_os_str().is_empty() {
            DirectoryId::ROOT
        } else {
            let IndexLookup::Found(parent) = index.files.lookup_directory(read.parent) else {
                return Err(Errno::STALE.into());
            };
            parent
        };
        let directory = index.directory(own.handle, &read.path, parent, own.blocks, at)?;
        let children = folder_contents::index_entries(folder.as_fd(), |file| {
            index
                .files
                .record_name(file.handle, file.blocks, file.links, directory, at)
        })?;
        let mut tracked_children = FxHashSet::default();
        for child in children {
            let path = read.path.join(&*child.name);
            if drive.owns(&path) {
                tracked_children.insert(PathBuf::from(&*child.name));
                index.discover(child.file_handle, &path, directory)?;
                self.pending.push(DirectoryRead {
                    path,
                    handle: child.file_handle,
                    parent: own.handle,
                });
            }
        }
        index.reconcile_paths(&read.path, &tracked_children);
        index.files.finish_read(directory, at);
        #[cfg(test)]
        drive_walk::pause_after_read(&read.path);
        Ok(())
    }

    pub(super) fn retry_failures(&mut self) {
        let start = self.pending.len();
        self.pending
            .extend(self.failed.values().map(|failure| failure.read.clone()));
        self.pending[start..].sort_unstable_by_key(|read| Reverse(read.path.components().count()));
    }

    pub(super) fn result(&self, drive: &Drive) -> Result<(), IndexReadError> {
        self.failed.values().next().map_or(Ok(()), |failure| {
            Err(IndexReadError {
                path:   roots::join_relative(drive.path(), &failure.read.path),
                source: Error::new(failure.source.kind(), failure.source.to_string()),
            })
        })
    }

    #[cfg(test)]
    pub(super) fn refused_count(&self) -> usize { self.failed.len() }

    pub(super) fn incomplete(&self) -> FxHashSet<PathBuf> {
        self.failed
            .values()
            .flat_map(|failure| failure.read.path.ancestors().map(Path::to_path_buf))
            .collect()
    }

    pub(super) fn record_refusals(&self, drive: &Drive, sizes: &mut FolderSizes) {
        for failure in self.failed.values() {
            if drive.owns(&failure.read.path) {
                sizes.refuse(
                    roots::join_relative(drive.path(), &failure.read.path),
                    failure.source.to_string(),
                );
            }
        }
    }
}

pub(super) fn disappeared(error: &Error) -> bool {
    matches!(
        Errno::from_io_error(error),
        Some(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::XDEV | Errno::STALE)
    )
}

/// The result of finding an inode by one of its names.
pub(super) enum NameLookup {
    Found(IndexedEntry),
    StaleParent,
    OutsideParent,
    NotPresent,
}

/// Find one entry with this inode identity in the parent folder.
pub(super) fn find_name(
    drive: &Drive,
    index: &IndexRoot,
    parent: DirectoryId,
    inode: InodeIdentity,
) -> io::Result<NameLookup> {
    let handle = index.files.directory_handle(parent);
    let path = match directory_path(drive, handle)? {
        IndexLookup::Found(path) => path,
        IndexLookup::Outside => return Ok(NameLookup::OutsideParent),
        IndexLookup::Stale => return Ok(NameLookup::StaleParent),
    };
    let folder = match drive.open_folder(&path) {
        Ok(folder) => folder,
        Err(error) => {
            let error = Error::from(error);
            return if disappeared(&error) {
                Ok(NameLookup::StaleParent)
            } else {
                Err(error)
            };
        },
    };
    if FileHandle::of_open(folder.as_fd())? != handle {
        return Ok(NameLookup::StaleParent);
    }
    folder_contents::find_index_name(folder.as_fd(), inode)
        .map(|entry| entry.map_or(NameLookup::NotPresent, NameLookup::Found))
}

pub(super) fn directory_path(
    drive: &Drive,
    handle: FileHandle,
) -> io::Result<IndexLookup<PathBuf>> {
    #[cfg(test)]
    if drive.uses_fixture_paths() {
        return fixture_path(drive, handle);
    }
    let device = rustix::fs::fstat(&drive.folder)?.st_dev;
    match drive.event_path(device, handle) {
        Ok(Some(path)) => Ok(IndexLookup::Found(path)),
        Ok(None) => Ok(IndexLookup::Outside),
        Err(error) if disappeared(&error) => Ok(IndexLookup::Stale),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
fn fixture_path(drive: &Drive, handle: FileHandle) -> io::Result<IndexLookup<PathBuf>> {
    let mut pending = vec![PathBuf::new()];
    while let Some(path) = pending.pop() {
        match drive.open_folder(&path) {
            Ok(folder) if FileHandle::of_open(folder.as_fd())? == handle => {
                return Ok(IndexLookup::Found(path));
            },
            Ok(_) => (),
            Err(error) if error == Errno::ACCESS => continue,
            Err(error) => return Err(error.into()),
        }
        for child in drive.read_children(&path)? {
            let next = path.join(&*child.name);
            if child.file_handle == handle {
                return Ok(IndexLookup::Found(next));
            }
            pending.push(next);
        }
    }
    Ok(IndexLookup::Stale)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::CString;
    use std::ffi::OsStr;
    use std::fs;
    use std::fs::File;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Instant;

    use rustc_hash::FxHashSet;
    use tempfile::TempDir;

    use super::IndexWalk;
    use crate::drive;
    use crate::drive::Drive;
    use crate::drive::index_changes;
    use crate::drive::index_root::IndexRoot;
    use crate::file_handle::FileHandle;
    use crate::follow;
    use crate::follow::ChangeBatch;
    use crate::follow::ChangedTargets;
    use crate::follow::DriveWatch;
    use crate::index::IndexLookup;
    use crate::roots::Depth;

    const BATCHES: usize = 25;
    const CHANGES_IN_A_BATCH: usize = 8;
    const FILE_BYTES: usize = 10_000;
    const LARGEST_FILE_BYTES: usize = 40_000;
    const RANDOM_SEED: u64 = 0x2545_f491_4f6c_dd1d;
    const SPARSE_BYTES: u64 = 50_000_000;

    /// A folder on the disk and the tree that follows it.
    struct Disk {
        folder: TempDir,
        drive:  Drive,
        index:  IndexRoot,
        walk:   IndexWalk,
    }

    impl Disk {
        /// Read `folder` with a first walk.
        fn walked(folder: TempDir) -> Self {
            let drive = Drive::folder_fixture(folder.path()).expect("open the drive");
            let root = drive.root_handle().expect("read the root handle");
            let mut index = IndexRoot::new(root, Depth::Grandchildren).expect("make the index");
            index.track_all_folders();
            let walk = IndexWalk::start(&mut index, root).expect("start the walk");
            let mut disk = Self {
                folder,
                drive,
                index,
                walk,
            };
            disk.finish();
            disk.walk = IndexWalk::default();
            disk
        }

        fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

        fn finish(&mut self) { self.walk.finish(&mut self.index, &self.drive); }

        /// One batch of changes, in the order of the service.
        fn scan_batch(
            &mut self,
            folders: impl IntoIterator<Item = FileHandle>,
            links: impl IntoIterator<Item = FileHandle>,
        ) {
            index_changes::apply(
                &mut self.index,
                &self.drive,
                &mut self.walk,
                ChangedTargets::default(),
                folders.into_iter().collect(),
                links.into_iter().collect(),
            )
            .expect("apply the batch");
        }

        /// One batch of changes in folders that the disk has now.
        fn scan(&mut self, folders: &[&str]) {
            let handles: Vec<_> = folders
                .iter()
                .map(|name| folder_handle(&self.path(name)))
                .collect();
            self.scan_batch(handles, []);
        }

        fn sizes(&self) -> BTreeMap<PathBuf, u64> {
            self.index
                .tracked_sizes()
                .into_iter()
                .map(|folder| {
                    (
                        self.folder.path().join(folder.path),
                        folder.allocation.bytes(),
                    )
                })
                .collect()
        }

        fn total(&self) -> u64 { self.sizes()[self.folder.path()] }

        fn du_total(&self) -> u64 { du(self.folder.path())[self.folder.path()] }
    }

    /// The size of each folder below `folder`, from `du`.
    fn du(folder: &Path) -> BTreeMap<PathBuf, u64> {
        let output = Command::new("du")
            .args(["-x", "-B1"])
            .arg(folder)
            .output()
            .expect("run du");
        String::from_utf8(output.stdout)
            .expect("read the du output")
            .lines()
            .map(|line| {
                let (bytes, path) = line.split_once('\t').expect("split a du line");
                (path.into(), bytes.parse().expect("read a du size"))
            })
            .collect()
    }

    fn folder_handle(path: &Path) -> FileHandle {
        let folder = File::open(path).expect("open a folder");
        FileHandle::of_open(folder.as_fd()).expect("read a folder handle")
    }

    fn file_handle(path: &Path) -> FileHandle {
        let folder = File::open(path.parent().expect("find the parent")).expect("open the parent");
        let name = path
            .file_name()
            .map(OsStr::as_bytes)
            .expect("find the name");
        let name = CString::new(name).expect("make the name");
        FileHandle::of(folder.as_fd(), &name).expect("read a file handle")
    }

    fn write(path: &Path, bytes: usize) { fs::write(path, vec![1; bytes]).expect("write a file"); }

    fn append(path: &Path, bytes: usize) {
        OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open a file")
            .write_all(&vec![1; bytes])
            .expect("append to a file");
    }

    fn empty() -> TempDir { crate::fixture::tempdir().expect("make the folder") }

    /// A folder with two folders of one file each.
    fn pair() -> TempDir {
        let folder = empty();
        for name in ["one", "two"] {
            fs::create_dir(folder.path().join(name)).expect("make a folder");
            write(&folder.path().join(name).join("file"), FILE_BYTES);
        }
        folder
    }

    #[test]
    fn a_walk_gives_the_du_size_of_each_folder() {
        let folder = pair();
        let one = folder.path().join("one");
        let deep = folder.path().join("two/deep/deeper");
        fs::create_dir_all(&deep).expect("make the deep folders");
        write(&deep.join("file"), FILE_BYTES);
        File::create(one.join("sparse"))
            .and_then(|file| file.set_len(SPARSE_BYTES))
            .expect("make a sparse file");
        symlink("short", one.join("short link")).expect("make a short link");
        symlink("long/".repeat(100), one.join("long link")).expect("make a long link");
        fs::hard_link(one.join("file"), one.join("same folder")).expect("link in one folder");
        fs::create_dir(folder.path().join("three")).expect("make a folder");
        fs::hard_link(one.join("file"), folder.path().join("three/across"))
            .expect("link across folders");

        let disk = Disk::walked(folder);

        // The file with names in "one" and "three" counts in one of the two, so
        // only their sum is equal.
        let mut sizes = disk.sizes();
        let mut expected = du(disk.folder.path());
        let mut take = |name: &str| {
            let path = disk.path(name);
            (sizes.remove(&path), expected.remove(&path))
        };
        let (one, three) = (take("one"), take("three"));
        assert_eq!(
            one.0.zip(three.0).map(|(one, three)| one + three),
            one.1.zip(three.1).map(|(one, three)| one + three)
        );
        assert_eq!(sizes, expected);
    }

    #[test]
    fn a_scan_of_the_changed_folders_gives_the_du_sizes() {
        type Change = fn(&Path);
        let changes: [(&str, Change, &[&str]); 8] = [
            (
                "create a file",
                |root| write(&root.join("one/new"), FILE_BYTES),
                &["one"],
            ),
            (
                "grow a file",
                |root| append(&root.join("one/file"), FILE_BYTES),
                &["one"],
            ),
            (
                "create a folder",
                |root| {
                    fs::create_dir_all(root.join("one/in/side")).expect("make the folders");
                    write(&root.join("one/in/side/file"), FILE_BYTES);
                },
                &["one"],
            ),
            (
                "rename a folder",
                |root| fs::rename(root.join("one/in"), root.join("one/renamed")).expect("rename"),
                &["one"],
            ),
            (
                "move a folder",
                |root| fs::rename(root.join("one/renamed"), root.join("two/in")).expect("move"),
                &["one", "two"],
            ),
            (
                "swap a folder with its parent",
                |root| {
                    fs::rename(root.join("two/in/side"), root.join("two/side")).expect("move");
                    fs::rename(root.join("two/in"), root.join("two/side/in")).expect("move");
                },
                &["two/side/in", "two/side", "two"],
            ),
            (
                "delete a folder",
                |root| fs::remove_dir_all(root.join("two/side")).expect("delete"),
                &["two"],
            ),
            (
                "delete a file",
                |root| fs::remove_file(root.join("one/new")).expect("delete"),
                &["one"],
            ),
        ];
        let mut disk = Disk::walked(pair());
        for (name, change, folders) in changes {
            change(disk.folder.path());

            disk.scan(folders);

            assert_eq!(disk.sizes(), du(disk.folder.path()), "{name}");
        }
    }

    #[test]
    fn a_move_in_two_batches_keeps_the_subtree() {
        let mut disk = Disk::walked(pair());
        let moved = folder_handle(&disk.path("one"));
        fs::rename(disk.path("one"), disk.path("two/one")).expect("move the folder");
        append(&disk.path("two/one/file"), FILE_BYTES);

        disk.scan_batch([folder_handle(disk.folder.path()), moved], []);
        let id = disk.index.files.lookup_directory(moved);
        disk.scan(&["two"]);

        assert_eq!(disk.index.files.lookup_directory(moved), id);
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_folder_that_moves_before_its_first_scan_is_scanned() {
        let folder = pair();
        fs::create_dir(folder.path().join("one/in")).expect("make a folder");
        write(&folder.path().join("one/in/file"), FILE_BYTES);
        let drive = Drive::folder_fixture(folder.path()).expect("open the drive");
        let root = drive.root_handle().expect("read the root handle");
        let mut index = IndexRoot::new(root, Depth::Grandchildren).expect("make the index");
        index.track_all_folders();
        let mut walk = IndexWalk::start(&mut index, root).expect("start the walk");
        assert!(walk.step(&mut index, &drive));
        assert!(!walk.pending.is_empty());
        fs::rename(folder.path().join("one"), folder.path().join("two/one")).expect("move");
        let mut disk = Disk {
            folder,
            drive,
            index,
            walk,
        };
        disk.finish();

        disk.scan(&["", "two"]);

        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn the_completion_batch_reads_a_move_to_a_folder_already_read() {
        let folder = pair();
        let drive = Drive::folder_fixture(folder.path()).expect("open the drive");
        let root = drive.root_handle().expect("read the root handle");
        let mut index = IndexRoot::new(root, Depth::Grandchildren).expect("make the index");
        index.track_all_folders();
        let mut walk = IndexWalk::start(&mut index, root).expect("start the walk");
        assert!(walk.step(&mut index, &drive));
        assert!(!walk.pending.is_empty());
        let paths = walk
            .pending
            .iter()
            .rev()
            .map(|read| folder.path().join(&read.path))
            .collect::<Vec<_>>();
        let [destination, source] = paths.as_slice() else {
            assert_eq!(paths.len(), 2);
            return;
        };
        assert!(walk.step(&mut index, &drive));
        assert!(!walk.pending.is_empty());
        let moved = folder_handle(source);
        assert!(walk.step(&mut index, &drive));
        let previous = index.files.lookup_directory(moved);
        assert!(matches!(previous, IndexLookup::Found(_)));
        fs::rename(source, destination.join("moved")).expect("move the folder");
        let mut disk = Disk {
            folder,
            drive,
            index,
            walk,
        };
        disk.finish();
        assert_eq!(folder_handle(&destination.join("moved")), moved);

        disk.scan_batch(
            [
                folder_handle(disk.folder.path()),
                folder_handle(destination),
            ],
            [],
        );
        assert!(disk.walk.result(&disk.drive).is_ok());
        assert_eq!(disk.index.files.lookup_directory(moved), previous);
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_remade_folder_is_a_new_folder() {
        let mut disk = Disk::walked(pair());
        let first = folder_handle(&disk.path("one"));
        fs::remove_dir_all(disk.path("one")).expect("delete the folder");
        fs::create_dir(disk.path("one")).expect("make the folder again");

        disk.scan(&[""]);

        let replacement = folder_handle(&disk.path("one"));
        let old_inode = first.inode().expect("read the old identity");
        let new_inode = replacement.inode().expect("read the replacement identity");
        assert_ne!(old_inode, new_inode);
        let retired = if old_inode.number == new_inode.number {
            IndexLookup::Stale
        } else {
            IndexLookup::Outside
        };
        assert_eq!(disk.index.files.lookup_directory(first), retired);
        assert!(matches!(
            disk.index.files.lookup_directory(replacement),
            IndexLookup::Found(_)
        ));
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_refused_unregistered_folder_retries_or_leaves_the_report_when_deleted()
    -> anyhow::Result<()> {
        for keep in [true, false] {
            let folder = pair();
            let refused = folder.path().join("one");
            let drive = Drive::folder_fixture(folder.path())?;
            let root = drive.root_handle()?;
            let mut index = IndexRoot::new(root, Depth::Children)?;
            let mut walk = IndexWalk::start(&mut index, root)?;
            fs::set_permissions(&refused, fs::Permissions::from_mode(0o0))?;
            if drive.open_folder(Path::new("one")).is_ok() {
                eprintln!("Skip the refused folder test. The test user can read the folder.");
                return Ok(());
            }
            walk.finish(&mut index, &drive);
            assert!(walk.result(&drive).is_err());
            let mut disk = Disk {
                folder,
                drive,
                index,
                walk,
            };
            fs::set_permissions(&refused, fs::Permissions::from_mode(0o700))?;
            if !keep {
                fs::remove_dir_all(&refused)?;
            }
            fs::write(disk.path("two/file"), [2; 16_384])?;
            disk.scan(&["two"]);
            assert!(disk.walk.result(&disk.drive).is_ok());
            assert_eq!(disk.sizes(), du(disk.folder.path()));
        }
        Ok(())
    }

    #[test]
    fn repeated_folder_replacements_reuse_index_slots() -> anyhow::Result<()> {
        let mut disk = Disk::walked(empty());
        let child = disk.path("child");
        for round in 0..30 {
            fs::create_dir(&child)?;
            fs::create_dir(child.join("nested"))?;
            write(&child.join("nested/file"), FILE_BYTES);
            disk.scan(&[""]);
            if round == 0 {
                assert_eq!(disk.sizes(), du(disk.folder.path()));
            }
            let first = folder_handle(&child);
            fs::remove_dir_all(&child)?;
            disk.scan(&[""]);
            assert_eq!(
                disk.index.files.lookup_directory(first),
                IndexLookup::Outside
            );
        }
        assert_eq!(disk.index.files.slot_counts(), (3, 3));
        assert_eq!(disk.sizes(), du(disk.folder.path()));
        Ok(())
    }

    #[test]
    fn a_hard_link_change_gives_the_du_total() {
        let mut disk = Disk::walked(pair());
        let file = file_handle(&disk.path("one/file"));

        // The first name was read when the file had one name.
        fs::hard_link(disk.path("one/file"), disk.path("two/link")).expect("add a name");
        disk.scan_batch([folder_handle(&disk.path("two"))], [file]);
        assert_eq!(disk.total(), disk.du_total(), "a name added");

        append(&disk.path("two/link"), FILE_BYTES);
        disk.scan(&["two"]);
        assert_eq!(
            disk.total(),
            disk.du_total(),
            "growth through the second name"
        );
        let combined =
            |sizes: BTreeMap<PathBuf, u64>| sizes[&disk.path("one")] + sizes[&disk.path("two")];
        assert_eq!(combined(disk.sizes()), combined(du(disk.folder.path())));

        fs::hard_link(disk.path("one/file"), disk.path("two/other")).expect("add a name");
        disk.scan(&["one", "two"]);
        assert_eq!(disk.total(), disk.du_total(), "a second name added");

        fs::remove_file(disk.path("one/file")).expect("remove the first name");
        let outside = empty();
        disk.scan_batch(
            [
                folder_handle(&disk.path("one")),
                folder_handle(outside.path()),
            ],
            [file],
        );
        assert_eq!(disk.total(), disk.du_total(), "the first name removed");

        append(&disk.path("two/link"), FILE_BYTES);
        fs::rename(disk.path("two/other"), disk.path("one/other")).expect("move a name");
        disk.scan(&["one", "two"]);
        assert_eq!(disk.total(), disk.du_total(), "a name moved");

        fs::remove_file(disk.path("two/link")).expect("remove a name");
        disk.scan_batch([folder_handle(&disk.path("two"))], [file]);
        assert_eq!(disk.total(), disk.du_total(), "one name left");
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_write_through_an_outside_name_updates_the_in_view_size() {
        let parent = empty();
        let view = tempfile::tempdir_in(parent.path()).expect("make the drive view");
        let outside = tempfile::tempdir_in(parent.path()).expect("make a folder outside the view");
        let file = view.path().join("file");
        let link = outside.path().join("link");
        write(&file, FILE_BYTES);
        fs::hard_link(&file, &link).expect("add the outside name");
        let mut disk = Disk::walked(view);
        let before = disk.total();
        let folder = File::open(outside.path()).expect("open the outside folder");
        let group = follow::test_inode_watch(folder.as_fd()).expect("mark the outside folder");

        append(&link, FILE_BYTES);

        let watch = DriveWatch::test();
        let now = Instant::now();
        for change in
            follow::read_test_changes(&group).expect("read changes through the outside name")
        {
            watch.inject(change, now);
        }
        let batch = watch.take().expect("take the batch");
        let ChangeBatch::Pending { folders, links, .. } = batch else {
            assert!(matches!(batch, ChangeBatch::Pending { .. }), "{batch:?}");
            return;
        };
        assert_eq!(
            folders,
            FxHashSet::from_iter([folder_handle(outside.path())])
        );
        assert_eq!(links, FxHashSet::from_iter([file_handle(&file)]));
        disk.scan_batch(folders, links);
        assert!(disk.total() > before);
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_delete_keeps_the_charge_of_a_link_to_a_deleted_folder() {
        let folder = pair();
        fs::hard_link(
            folder.path().join("one/file"),
            folder.path().join("two/link"),
        )
        .expect("add another name");
        let mut disk = Disk::walked(folder);
        let removed = folder_handle(&disk.path("one"));
        let known = disk.index.files.lookup_directory(removed);
        let file = file_handle(&disk.path("two/link"));
        fs::remove_dir_all(disk.path("one")).expect("remove the folder");

        disk.scan_batch([folder_handle(disk.folder.path())], [file]);
        assert!(matches!(known, IndexLookup::Found(_)));
        assert_eq!(
            disk.index.files.lookup_directory(removed),
            IndexLookup::Outside
        );
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_close_after_a_shared_mapping_write_updates_the_size() {
        let mut disk = Disk::walked(pair());
        let path = disk.path("one/mapped");
        File::create(&path)
            .and_then(|file| file.set_len(SPARSE_BYTES))
            .expect("make a sparse file");
        disk.scan(&["one"]);
        let old_size = disk.total();
        let status =
            drive::write_shared_mapping(&path).expect("write through a mapping and close the file");
        assert!(status.success());

        disk.scan(&["one"]);

        assert!(disk.total() > old_size);
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_second_walk_corrects_changes_that_were_not_seen() {
        let mut disk = Disk::walked(pair());
        fs::create_dir_all(disk.path("two/in/side")).expect("make the folders");
        write(&disk.path("two/in/side/file"), FILE_BYTES);
        fs::rename(disk.path("one"), disk.path("two/in/one")).expect("move a folder");
        append(&disk.path("two/in/one/file"), FILE_BYTES);

        disk.walk = IndexWalk::start(
            &mut disk.index,
            disk.drive.root_handle().expect("read the root handle"),
        )
        .expect("start the rewalk");
        disk.finish();

        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    /// Random numbers that are equal in each run.
    struct Random(u64);

    impl Random {
        fn below(&mut self, limit: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            let limit = u64::try_from(limit).expect("widen the limit");
            usize::try_from(self.0 % limit).expect("narrow the number")
        }

        fn pick<'a>(&mut self, paths: &'a [PathBuf]) -> Option<&'a PathBuf> {
            (!paths.is_empty()).then(|| &paths[self.below(paths.len())])
        }
    }

    /// The handles that the kernel reports for a batch of changes.
    #[derive(Default)]
    struct Reported {
        folders: FxHashSet<FileHandle>,
        links:   FxHashSet<FileHandle>,
    }

    impl Reported {
        fn parent_of(&mut self, path: &Path) {
            let parent = path.parent().expect("find the parent");
            self.folders.insert(folder_handle(parent));
        }

        /// The kernel reports a file when its link count changes.
        fn link_count_of(&mut self, path: &Path) { self.links.insert(file_handle(path)); }
    }

    fn list(folder: &Path, folders: &mut Vec<PathBuf>, files: &mut Vec<PathBuf>) {
        folders.push(folder.to_path_buf());
        let mut paths: Vec<_> = fs::read_dir(folder)
            .expect("list a folder")
            .map(|entry| entry.expect("read an entry").path())
            .collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                list(&path, folders, files);
            } else {
                files.push(path);
            }
        }
    }

    /// Make one random change and record what the kernel reports for it.
    fn change(root: &Path, name: &str, random: &mut Random, reported: &mut Reported) {
        let mut folders = Vec::new();
        let mut files = Vec::new();
        list(root, &mut folders, &mut files);
        let target = random.pick(&folders).expect("pick a folder").join(name);
        let bytes = random.below(LARGEST_FILE_BYTES);
        let file = random.pick(&files);
        let folder = random.pick(&folders[1..]);
        match random.below(9) {
            0 => {
                fs::create_dir(&target).expect("make a folder");
                reported.parent_of(&target);
            },
            1 | 2 => {
                write(&target, bytes);
                reported.parent_of(&target);
            },
            3 => {
                if let Some(file) = file {
                    append(file, bytes);
                    reported.parent_of(file);
                }
            },
            4 => {
                if let Some(file) = file {
                    reported.link_count_of(file);
                    reported.parent_of(file);
                    fs::remove_file(file).expect("delete a file");
                }
            },
            5 => {
                if let Some(file) = file {
                    reported.parent_of(file);
                    fs::rename(file, &target).expect("move a file");
                    reported.parent_of(&target);
                }
            },
            6 => {
                // The folder of the first name changes too, so each name is read
                // again before the file grows.
                if let Some(file) = file {
                    fs::hard_link(file, &target).expect("link a file");
                    reported.link_count_of(file);
                    reported.parent_of(file);
                    reported.parent_of(&target);
                }
            },
            7 => {
                if let Some(folder) = folder
                    && !target.starts_with(folder)
                {
                    reported.parent_of(folder);
                    fs::rename(folder, &target).expect("move a folder");
                    reported.parent_of(&target);
                }
            },
            _ => {
                if let Some(folder) = folder
                    && random.below(3) == 0
                {
                    let mut inside = (Vec::new(), Vec::new());
                    list(folder, &mut inside.0, &mut inside.1);
                    for file in &inside.1 {
                        reported.link_count_of(file);
                        reported.parent_of(file);
                    }
                    reported.parent_of(folder);
                    fs::remove_dir_all(folder).expect("delete a folder");
                }
            },
        }
    }

    #[test]
    fn random_changes_give_the_du_total_after_each_batch() {
        let mut disk = Disk::walked(pair());
        let mut random = Random(RANDOM_SEED);
        for batch in 0..BATCHES {
            let mut reported = Reported::default();
            for number in 0..CHANGES_IN_A_BATCH {
                let name = format!("{batch}-{number}");
                change(disk.folder.path(), &name, &mut random, &mut reported);
            }

            disk.scan_batch(reported.folders, reported.links);

            let expected = du(disk.folder.path());
            assert_eq!(disk.total(), disk.du_total(), "batch {batch}");
            assert!(disk.sizes().keys().eq(expected.keys()), "batch {batch}");
        }
    }
}
