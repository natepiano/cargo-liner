use std::io;
use std::mem;
use std::os::fd::AsFd;
use std::path::Path;
use std::path::PathBuf;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;
use rustix::io::Errno;
use thiserror::Error;

use super::Drive;
use crate::file_handle::FileHandle;
use crate::folder_contents::FolderContents;
use crate::folder_tree::DetachedFolders;
use crate::folder_tree::FolderId;
use crate::folder_tree::FolderLookup;
use crate::folder_tree::FolderTree;
use crate::folder_tree::Location;
use crate::folder_tree::ScanKind;
use crate::output::UnixSeconds;

/// What is left of a [`Walk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WalkProgress {
    Working,
    Complete,
}

/// Why a folder in the tree has no current contents.
enum FolderIssue {
    MovedOrRemoved,
    Refused { path: PathBuf, source: io::Error },
}

/// A read that the drive refused.
#[derive(Debug, Error)]
#[error("cannot read folder {}: {source}", .path.display())]
pub(super) struct WalkRefusal<'a> {
    path:   PathBuf,
    source: &'a io::Error,
}

/// The pending reads and unresolved issues for one walk.
pub(super) struct Walk {
    pending: Vec<FolderId>,
    unread:  FxHashMap<FolderId, FolderIssue>,
}

impl Walk {
    /// Walk the complete drive of `tree`.
    pub(super) fn start(tree: &mut FolderTree) -> Self {
        tree.start_walk();
        let mut walk = Self::follow();
        walk.pending.push(tree.root());
        walk
    }

    /// Follow new changes without changing the walk number.
    pub(super) fn follow() -> Self {
        Self {
            pending: Vec::new(),
            unread:  FxHashMap::default(),
        }
    }

    /// Scan again each folder that was not at its path.
    fn retry_moved(&mut self) {
        self.unread.retain(|&id, issue| match issue {
            FolderIssue::Refused { .. } => true,
            FolderIssue::MovedOrRemoved => {
                self.pending.push(id);
                false
            },
        });
    }

    /// Retry refused reads one time before the completion drain.
    pub(super) fn retry_refused(&mut self) {
        self.pending.extend(
            self.unread.iter().filter_map(|(&id, issue)| {
                matches!(issue, FolderIssue::Refused { .. }).then_some(id)
            }),
        );
    }

    /// Give a read that the drive still refuses.
    pub(super) fn result(&self, tree: &FolderTree, mount: &Path) -> Result<(), WalkRefusal<'_>> {
        for (&id, issue) in &self.unread {
            if let FolderIssue::Refused { path, source } = issue
                && matches!(tree.location(id), Location::Reachable { .. })
            {
                return Err(WalkRefusal {
                    path: mount.join(path),
                    source,
                });
            }
        }
        Ok(())
    }

    /// The subtrees that still have an unread descendant after the drain.
    pub(super) fn incomplete_subtrees(&self, tree: &FolderTree) -> FxHashSet<PathBuf> {
        self.unread
            .keys()
            .filter_map(|&id| match tree.location(id) {
                Location::Reachable { path, .. } => Some(path),
                Location::Detached | Location::Gone => None,
            })
            .flat_map(|path| path.ancestors().map(Path::to_path_buf).collect::<Vec<_>>())
            .collect()
    }

    /// Scan the changed folders before the remaining steps of the full walk.
    pub(super) fn scan_batch(
        &mut self,
        tree: &mut FolderTree,
        drive: &Drive,
        folders: FxHashSet<FileHandle>,
        links: FxHashSet<FileHandle>,
    ) {
        let remaining_walk = mem::take(&mut self.pending);
        self.pending.extend(
            folders
                .into_iter()
                .filter_map(|handle| match tree.find(handle) {
                    FolderLookup::Known(id) => Some(id),
                    FolderLookup::UnknownToTree => None,
                }),
        );
        let mut scanned = FxHashSet::default();
        self.scan_pending(tree, drive, &mut scanned);
        for link in links {
            self.scan_link(tree, drive, link, &mut scanned);
        }
        self.retry_moved();
        self.scan_pending(tree, drive, &mut FxHashSet::default());
        self.pending.extend(
            remaining_walk
                .into_iter()
                .filter(|id| !scanned.contains(id)),
        );
    }

    /// Scan the holders of a linked file until a read finds a name.
    fn scan_link(
        &mut self,
        tree: &mut FolderTree,
        drive: &Drive,
        handle: FileHandle,
        scanned: &mut FxHashSet<FolderId>,
    ) {
        for holder in tree.holders_of(handle) {
            self.pending.push(holder);
            self.scan_pending(tree, drive, scanned);
            if !self.unread.contains_key(&holder) && tree.holders_of(handle).contains(&holder) {
                return;
            }
        }
    }

    fn scan_pending(
        &mut self,
        tree: &mut FolderTree,
        drive: &Drive,
        scanned: &mut FxHashSet<FolderId>,
    ) {
        while let Some(id) = self.pending.pop() {
            if scanned.insert(id) {
                self.scan(tree, drive, id, ScanKind::Change);
            }
        }
    }

    /// Scan one folder during a full walk.
    pub(super) fn step(&mut self, tree: &mut FolderTree, drive: &Drive) -> WalkProgress {
        if let Some(id) = self.pending.pop() {
            self.scan(tree, drive, id, ScanKind::FullWalk);
        }
        if self.pending.is_empty() {
            WalkProgress::Complete
        } else {
            WalkProgress::Working
        }
    }

    /// Remove old detached folders and forget their read issues.
    pub(super) fn sweep(&mut self, tree: &mut FolderTree) -> DetachedFolders {
        let detached = tree.drop_detached();
        self.unread
            .retain(|&id, _| !matches!(tree.location(id), Location::Gone));
        detached
    }

    fn scan(&mut self, tree: &mut FolderTree, drive: &Drive, id: FolderId, kind: ScanKind) {
        let result = match tree.location(id) {
            Location::Reachable { path, .. } if !drive.owns(&path) => return,
            Location::Reachable { path, file_handle } => read(drive, path, file_handle),
            Location::Detached => Err(FolderIssue::MovedOrRemoved),
            Location::Gone => {
                self.unread.remove(&id);
                return;
            },
        };
        match result {
            Ok(contents) => {
                self.unread.remove(&id);
                self.pending
                    .extend(tree.apply(id, contents, kind, UnixSeconds::now()));
            },
            Err(issue) => {
                self.unread.insert(id, issue);
            },
        }
    }
}

fn read(
    drive: &Drive,
    path: PathBuf,
    file_handle: FileHandle,
) -> Result<FolderContents, FolderIssue> {
    let contents = (|| {
        let folder = drive.open_folder(&path)?;
        if FileHandle::of_open(folder.as_fd())? != file_handle {
            return Err(Errno::STALE.into());
        }
        FolderContents::read(folder.as_fd()).map(|contents| drive.owned_contents(&path, contents))
    })();
    contents.map_err(|source| match Errno::from_io_error(&source) {
        Some(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::AGAIN | Errno::STALE) => {
            FolderIssue::MovedOrRemoved
        },
        _ => FolderIssue::Refused { path, source },
    })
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
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Instant;

    use rustc_hash::FxHashSet;
    use tempfile::TempDir;

    use super::Walk;
    use super::WalkProgress;
    use crate::drive;
    use crate::drive::Drive;
    use crate::file_handle::FileHandle;
    use crate::folder_tree::DetachedFolders;
    use crate::folder_tree::FolderLookup;
    use crate::folder_tree::FolderTree;
    use crate::follow;
    use crate::follow::ChangeBatch;
    use crate::follow::DriveWatch;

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
        tree:   FolderTree,
        walk:   Walk,
    }

    impl Disk {
        /// Read `folder` with a first walk.
        fn walked(folder: TempDir) -> Self {
            let drive = Drive::folder(folder.path()).expect("open the drive");
            let mut tree = drive.new_tree().expect("make the tree");
            let walk = Walk::start(&mut tree);
            let mut disk = Self {
                folder,
                drive,
                tree,
                walk,
            };
            disk.finish();
            disk.walk = Walk::follow();
            disk
        }

        fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

        fn finish(&mut self) {
            while self.walk.step(&mut self.tree, &self.drive) == WalkProgress::Working {}
        }

        /// One batch of changes, in the order of the service.
        fn scan_batch(
            &mut self,
            folders: impl IntoIterator<Item = FileHandle>,
            links: impl IntoIterator<Item = FileHandle>,
        ) {
            self.walk.scan_batch(
                &mut self.tree,
                &self.drive,
                folders.into_iter().collect(),
                links.into_iter().collect(),
            );
            self.walk.sweep(&mut self.tree);
        }

        /// One batch of changes in folders that the disk has now.
        fn scan(&mut self, folders: &[&str]) {
            let handles: Vec<_> = folders
                .iter()
                .map(|name| folder_handle(&self.path(name)))
                .collect();
            self.scan_batch(handles, []);
        }

        fn sizes(&self) -> BTreeMap<PathBuf, u64> { self.tree.folders_of(0).into_iter().collect() }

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

    fn empty() -> TempDir { tempfile::tempdir().expect("make the folder") }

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
        let id = disk.tree.find(moved);
        disk.scan(&["two"]);

        assert_eq!(disk.tree.find(moved), id);
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_folder_that_moves_before_its_first_scan_is_scanned() {
        let folder = pair();
        fs::create_dir(folder.path().join("one/in")).expect("make a folder");
        write(&folder.path().join("one/in/file"), FILE_BYTES);
        let drive = Drive::folder(folder.path()).expect("open the drive");
        let mut tree = drive.new_tree().expect("make the tree");
        let mut walk = Walk::start(&mut tree);
        assert_eq!(walk.step(&mut tree, &drive), WalkProgress::Working);
        fs::rename(folder.path().join("one"), folder.path().join("two/one")).expect("move");
        let mut disk = Disk {
            folder,
            drive,
            tree,
            walk,
        };
        disk.finish();

        disk.scan(&["", "two"]);

        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn the_completion_batch_reads_a_move_to_a_folder_already_read() {
        let folder = pair();
        let drive = Drive::folder(folder.path()).expect("open the drive");
        let mut tree = drive.new_tree().expect("make the tree");
        let mut walk = Walk::start(&mut tree);
        assert_eq!(walk.step(&mut tree, &drive), WalkProgress::Working);
        let paths = tree
            .folders_of(0)
            .into_iter()
            .map(|(path, _)| path)
            .skip(1)
            .collect::<Vec<_>>();
        let [destination, source] = paths.as_slice() else {
            assert_eq!(paths.len(), 2);
            return;
        };
        assert_eq!(walk.step(&mut tree, &drive), WalkProgress::Working);
        fs::rename(source, destination.join("moved")).expect("move the folder");
        let mut disk = Disk {
            folder,
            drive,
            tree,
            walk,
        };
        disk.finish();
        let moved = folder_handle(&destination.join("moved"));
        let known = disk.tree.find(moved);

        disk.scan_batch(
            [
                folder_handle(disk.folder.path()),
                folder_handle(destination),
            ],
            [],
        );
        assert!(disk.walk.result(&disk.tree, disk.folder.path()).is_ok());
        assert_eq!(disk.tree.find(moved), known);
        assert_eq!(disk.sizes(), du(disk.folder.path()));
    }

    #[test]
    fn a_remade_folder_is_a_new_folder() {
        let mut disk = Disk::walked(pair());
        let first = folder_handle(&disk.path("one"));
        fs::remove_dir_all(disk.path("one")).expect("delete the folder");
        fs::create_dir(disk.path("one")).expect("make the folder again");

        disk.scan(&[""]);
        disk.tree.drop_detached();

        assert_eq!(disk.tree.find(first), FolderLookup::UnknownToTree);
        assert!(matches!(
            disk.tree.find(folder_handle(&disk.path("one"))),
            FolderLookup::Known(_)
        ));
        assert_eq!(disk.sizes(), du(disk.folder.path()));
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
    fn a_sweep_keeps_the_charge_of_a_link_to_a_deleted_folder() {
        let folder = pair();
        fs::hard_link(
            folder.path().join("one/file"),
            folder.path().join("two/link"),
        )
        .expect("add another name");
        let mut disk = Disk::walked(folder);
        let removed = folder_handle(&disk.path("one"));
        let known = disk.tree.find(removed);
        let file = file_handle(&disk.path("two/link"));
        fs::remove_dir_all(disk.path("one")).expect("remove the folder");

        disk.scan_batch([folder_handle(disk.folder.path())], [file]);
        assert_eq!(
            disk.tree.find(removed),
            known,
            "the first batch preserves the folder"
        );

        assert_eq!(disk.walk.sweep(&mut disk.tree), DetachedFolders::None);
        assert_eq!(disk.tree.find(removed), FolderLookup::UnknownToTree);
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

        disk.walk = Walk::start(&mut disk.tree);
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
            // A deleted folder stays detached for one sweep. When it holds the
            // name that carries a hard-linked file, the total does not count
            // that file until the next sweep, so sweep again before the check.
            disk.tree.drop_detached();

            let expected = du(disk.folder.path());
            assert_eq!(disk.total(), disk.du_total(), "batch {batch}");
            assert!(disk.sizes().keys().eq(expected.keys()), "batch {batch}");
        }
    }
}
