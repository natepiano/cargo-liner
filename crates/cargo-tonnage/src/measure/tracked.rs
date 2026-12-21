//! Keeps the samples and schedules of one measure root.

use std::collections::BTreeMap;
use std::io;
use std::io::ErrorKind;
use std::mem;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;

use super::MeasureLimits;
use super::scan;
use super::scan::MeasureReadError;
use super::schedule;
use super::schedule::MeasureWindow;
use crate::drive::Drive;
use crate::drive::DriveWake;
use crate::file_handle::FileHandle;
use crate::output::FolderSizes;
use crate::output::SizeSample;
use crate::roots;
use crate::roots::Depth;

/// The tracked folders and the directory handles seen since the last move.
#[derive(Default)]
pub(super) struct TrackedFolders {
    folders:         BTreeMap<PathBuf, TrackedFolder>,
    directories:     FxHashMap<FileHandle, DirectoryOwner>,
    absent_windows:  FxHashMap<FileHandle, MeasureWindow>,
    unread_branches: BTreeMap<PathBuf, MeasureReadError>,
}

#[derive(Clone)]
enum DirectoryOwner {
    Tracked(PathBuf),
    OutsideRoot,
}

struct TrackedFolder {
    handle:   FileHandle,
    window:   MeasureWindow,
    work:     FolderWork,
    last:     SizeSample,
    refusals: Vec<MeasureReadError>,
}

pub(super) enum WalkWork {
    UnreadThisWalk,
    PendingUpdates,
    AllCurrent,
}

enum FolderWork {
    UnreadThisWalk,
    Current,
    Due,
    Refused,
}

impl FolderWork {
    const fn dirty(&mut self) {
        if !matches!(self, Self::UnreadThisWalk) {
            *self = Self::Due;
        }
    }

    const fn needs_read(&self) -> bool { matches!(self, Self::UnreadThisWalk | Self::Due) }
}

impl TrackedFolder {
    fn read_due(&self, now: Instant, pass: MeasurePass) -> bool {
        self.work.needs_read()
            && (matches!(pass, MeasurePass::FirstWalkCompletion)
                || self.window.remaining(now).is_zero())
    }

    fn record_measure(&mut self, measured: Result<SizeSample, Vec<MeasureReadError>>) {
        match measured {
            Ok(sample) => {
                self.last = sample;
                self.work = FolderWork::Current;
                self.refusals.clear();
            },
            Err(errors) => {
                self.work = FolderWork::Refused;
                // Keep earlier refusals below a folder that this scan could not enter.
                self.refusals.retain(|earlier| {
                    errors.iter().any(|blocked| {
                        earlier.path() != blocked.path()
                            && earlier.path().starts_with(blocked.path())
                    })
                });
                self.refusals.extend(errors);
            },
        }
    }
}

/// Whether this read must wait for the regular measure window.
#[derive(Clone, Copy)]
pub(super) enum MeasurePass {
    Scheduled,
    FirstWalkCompletion,
}

impl TrackedFolders {
    /// Find new tracked folders and forget folders that moved away.
    pub(super) fn discover(&mut self, drive: &Drive, depth: Depth) -> io::Result<()> {
        let mut pending = vec![(PathBuf::new(), drive.root_handle()?)];
        let mut old: FxHashMap<_, _> = mem::take(&mut self.folders)
            .into_iter()
            .map(|(path, folder)| (folder.handle, (path, folder)))
            .collect();
        let mut unread_branches = BTreeMap::new();
        let mut changed = Vec::new();
        while let Some((path, handle)) = pending.pop() {
            if depth.tracks_children(&path) {
                match drive.read_children(&path) {
                    Ok(children) => pending.extend(
                        children
                            .into_iter()
                            .map(|child| (path.join(&*child.name), child.file_handle)),
                    ),
                    Err(error)
                        if error.kind() == ErrorKind::NotFound && !path.as_os_str().is_empty() =>
                    {
                        continue;
                    },
                    Err(error) => {
                        let cause =
                            MeasureReadError::new(roots::join_relative(drive.path(), &path), error);
                        unread_branches.insert(path.clone(), cause);
                    },
                }
            }
            let folder = if let Some((previous, mut folder)) = old.remove(&handle) {
                if previous != path {
                    let from = roots::join_relative(drive.path(), &previous);
                    let to = roots::join_relative(drive.path(), &path);
                    for error in &mut folder.refusals {
                        error.move_with_folder(&from, &to);
                    }
                    changed.extend([previous, path.clone()]);
                }
                folder
            } else {
                changed.push(path.clone());
                TrackedFolder {
                    handle,
                    window: self.absent_windows.remove(&handle).unwrap_or_default(),
                    work: FolderWork::UnreadThisWalk,
                    last: SizeSample::Unread,
                    refusals: Vec::new(),
                }
            };
            self.folders.insert(path, folder);
        }
        let now = Instant::now();
        self.absent_windows
            .retain(|_, window| !window.remaining(now).is_zero());
        for (path, folder) in old.into_values() {
            if unread_branches
                .keys()
                .any(|branch| path.starts_with(branch))
            {
                self.folders.entry(path).or_insert(folder);
            } else {
                if !folder.window.remaining(now).is_zero() {
                    self.absent_windows.insert(folder.handle, folder.window);
                }
                changed.push(path);
            }
        }
        for path in &changed {
            self.dirty_ancestors(path);
        }
        for path in unread_branches.keys() {
            if !self.unread_branches.contains_key(path) {
                self.dirty_ancestors(path);
            }
        }
        self.unread_branches = unread_branches;
        self.directories.clear();
        Ok(())
    }

    pub(super) fn dirty_all(&mut self) {
        self.directories.clear();
        for folder in self.folders.values_mut() {
            folder.work = FolderWork::UnreadThisWalk;
        }
    }

    pub(super) fn walk_work(&self) -> WalkWork {
        let mut work = WalkWork::AllCurrent;
        for folder in self.folders.values() {
            match folder.work {
                FolderWork::UnreadThisWalk => return WalkWork::UnreadThisWalk,
                FolderWork::Due => work = WalkWork::PendingUpdates,
                FolderWork::Current | FolderWork::Refused => (),
            }
        }
        work
    }

    pub(super) fn invalidate_boundaries(
        &mut self,
        root: &Path,
        before: &[PathBuf],
        after: &[PathBuf],
    ) {
        if before == after {
            return;
        }
        let now = Instant::now();
        self.folders.retain(|path, folder| {
            if after.iter().any(|excluded| path.starts_with(excluded)) {
                if !folder.window.remaining(now).is_zero() {
                    self.absent_windows.insert(folder.handle, folder.window);
                }
                return false;
            }
            folder.refusals.retain(|error| {
                error.path().strip_prefix(root).is_ok_and(|relative| {
                    !after.iter().any(|excluded| relative.starts_with(excluded))
                })
            });
            true
        });
        self.unread_branches
            .retain(|path, _| !after.iter().any(|excluded| path.starts_with(excluded)));
        let changed = before
            .iter()
            .filter(|path| !after.contains(path))
            .chain(after.iter().filter(|path| !before.contains(path)));
        for path in changed {
            for ancestor in path.ancestors().skip(1) {
                if let Some(folder) = self.folders.get_mut(ancestor) {
                    folder.last = SizeSample::Unread;
                }
            }
        }
    }

    pub(super) fn note_topology(
        &mut self,
        drive: &Drive,
        depth: Depth,
        parents: FxHashSet<FileHandle>,
    ) -> io::Result<()> {
        self.directories.clear();
        let paths = drive.find_directories(parents)?;
        if paths.values().any(|path| depth.tracks_children(path)) {
            self.discover(drive, depth)?;
        }
        Ok(())
    }

    pub(super) fn dirty_directories(
        &mut self,
        drive: &Drive,
        handles: FxHashSet<FileHandle>,
    ) -> io::Result<()> {
        // Keep storage proportional to the tracked folders and the active batch.
        let capacity = self.folders.len().max(handles.len());
        if self.directories.len().saturating_add(handles.len()) > capacity {
            self.directories
                .retain(|handle, _| handles.contains(handle));
        }
        let missing = handles
            .iter()
            .filter(|handle| !self.directories.contains_key(handle))
            .copied()
            .collect();
        let mut locations = drive.find_directories(missing)?;
        for handle in handles {
            let path = self.directories.entry(handle).or_insert_with(|| {
                locations
                    .remove(&handle)
                    .and_then(|path| {
                        path.ancestors()
                            .find(|ancestor| self.folders.contains_key(*ancestor))
                            .map(Path::to_path_buf)
                    })
                    .map_or(DirectoryOwner::OutsideRoot, DirectoryOwner::Tracked)
            });
            if let DirectoryOwner::Tracked(path) = path.clone() {
                self.dirty_ancestors(&path);
            }
        }
        Ok(())
    }

    pub(super) fn dirty_link_holders(&mut self, links: &FxHashSet<FileHandle>) {
        for folder in self.folders.values_mut() {
            if let SizeSample::Measured { allocation, .. } = &folder.last
                && links.iter().any(|&handle| allocation.holds(handle))
            {
                folder.work.dirty();
            }
        }
    }

    fn dirty_ancestors(&mut self, path: &Path) {
        for parent in path.ancestors() {
            if let Some(folder) = self.folders.get_mut(parent) {
                folder.work.dirty();
            }
        }
    }

    #[cfg(test)]
    pub(super) fn retry_folder(&mut self, path: &Path) -> bool {
        if let Some(folder) = self.folders.get_mut(path) {
            folder.work.dirty();
            return true;
        }
        false
    }

    pub(super) fn next_wake(&self, now: Instant) -> DriveWake {
        self.folders
            .values()
            .filter(|&folder| folder.work.needs_read())
            .fold(DriveWake::OnCommand, |wake, folder| {
                wake.earlier(folder.window.remaining(now))
            })
    }

    pub(super) fn scan_due(
        &mut self,
        drive: &Drive,
        depth: Depth,
        limits: MeasureLimits,
        pass: MeasurePass,
    ) -> io::Result<()> {
        let now = Instant::now();
        if self.unread_branches.keys().any(|path| {
            self.folders
                .get(path)
                .is_some_and(|folder| folder.read_due(now, pass))
        }) {
            self.discover(drive, depth)?;
        }
        for (path, folder) in &mut self.folders {
            if !folder.read_due(Instant::now(), pass) {
                continue;
            }
            let start = schedule::processor_time()?;
            let measured = scan::measure(drive, path);
            let cpu = schedule::processor_time()?.saturating_sub(start);
            folder.window.record(Instant::now(), cpu, limits);
            folder.record_measure(measured);
        }
        Ok(())
    }

    fn refusals(&self) -> impl Iterator<Item = &MeasureReadError> {
        self.unread_branches
            .values()
            .chain(self.folders.values().flat_map(|folder| &folder.refusals))
    }

    pub(super) fn refusal(&self) -> Option<&MeasureReadError> { self.refusals().next() }

    pub(super) fn sizes(&self, root: &Path) -> FolderSizes {
        let mut sizes = FolderSizes::unread(root);
        for (path, folder) in &self.folders {
            sizes.set(roots::join_relative(root, path), folder.last.clone());
        }
        for error in self.refusals() {
            error.record(&mut sizes);
        }
        sizes
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::time::Duration;
    use std::time::Instant;

    use super::MeasurePass;
    use super::MeasureReadError;
    use super::TrackedFolders;
    use crate::drive::Drive;
    use crate::drive::DriveWake;
    use crate::measure::MeasureLimits;
    use crate::output::FolderSampleLookup;
    use crate::output::FolderSizes;
    use crate::roots::Depth;

    #[test]
    fn scheduled_reads_wait_for_the_interval_and_processor_share() -> anyhow::Result<()> {
        for (interval, share) in [
            (Duration::from_secs(10), 1.0),
            (Duration::from_nanos(1), 1e-10),
        ] {
            let root = tempfile::tempdir()?;
            let drive = Drive::folder(root.path())?;
            let file = root.path().join("file");
            let limits = MeasureLimits::new(interval, share)?;
            let mut folders = TrackedFolders::default();
            folders.discover(&drive, Depth::Root)?;
            folders.scan_due(&drive, Depth::Root, limits, MeasurePass::Scheduled)?;
            let original = folders.sizes(root.path());
            fs::write(&file, vec![0; 8192])?;
            folders.dirty_all();
            assert!(matches!(
                folders.next_wake(Instant::now()),
                DriveWake::After(delay) if delay > Duration::from_secs(1)
            ));
            folders.scan_due(&drive, Depth::Root, limits, MeasurePass::Scheduled)?;
            assert_eq!(folders.sizes(root.path()), original);
        }
        Ok(())
    }

    #[test]
    fn a_read_error_keeps_other_sizes_current_and_retries_on_a_change() -> anyhow::Result<()> {
        let bytes_at = |state: &FolderSizes, path: &Path| match state.get(path) {
            FolderSampleLookup::Present(sample) => Some(sample.bytes()),
            FolderSampleLookup::OutsideReport => None,
        };
        for depth in [Depth::Children, Depth::Grandchildren] {
            let root = tempfile::tempdir()?;
            let refused = root.path().join("refused");
            let sibling = root.path().join("sibling");
            fs::create_dir(&refused)?;
            fs::create_dir(&sibling)?;
            let unseen = refused.join("unseen");
            let drive = Drive::folder(root.path())?;
            let limits = MeasureLimits::new(Duration::from_nanos(1), 1.0)?;
            let mut folders = TrackedFolders::default();
            folders.discover(&drive, depth)?;
            folders.scan_due(&drive, depth, limits, MeasurePass::Scheduled)?;
            let original = folders.sizes(root.path());
            fs::create_dir(&unseen)?;
            fs::write(unseen.join("file"), vec![0; 8192])?;
            fs::set_permissions(&refused, fs::Permissions::from_mode(0o000))?;
            folders.discover(&drive, depth)?;
            fs::write(sibling.join("file"), vec![0; 8192])?;
            folders.dirty_all();
            folders.scan_due(&drive, depth, limits, MeasurePass::FirstWalkCompletion)?;
            let cause = folders.refusal().map(ToString::to_string);
            fs::set_permissions(&refused, fs::Permissions::from_mode(0o700))?;
            assert!(cause.is_some_and(|cause| cause.contains(&refused.display().to_string())));
            let changed = folders.sizes(root.path());
            assert_eq!(changed.get(&refused), original.get(&refused));
            assert_ne!(bytes_at(&changed, &sibling), bytes_at(&original, &sibling));
            folders.dirty_ancestors(Path::new("refused"));
            folders.scan_due(&drive, depth, limits, MeasurePass::FirstWalkCompletion)?;
            assert!(folders.refusal().is_none());
            let recovered = folders.sizes(root.path());
            if depth == Depth::Grandchildren {
                let output = Command::new("du")
                    .args(["-sx", "-B1"])
                    .arg(&unseen)
                    .output()?;
                assert!(output.status.success(), "{output:?}");
                let size = String::from_utf8(output.stdout)?;
                let bytes = size.split_once('\t').expect("read the du size").0.parse()?;
                assert_eq!(bytes_at(&recovered, &unseen), Some(bytes));
            } else {
                assert_eq!(recovered.get(&unseen), FolderSampleLookup::OutsideReport);
            }
        }
        Ok(())
    }

    #[test]
    fn a_measure_records_each_refusal_below_the_sample_depth() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let drive = Drive::folder(root.path())?;
        let limits = MeasureLimits::new(Duration::from_nanos(1), 1.0)?;
        let paths = ["one/blocked", "two/blocked"];
        for name in paths {
            let path = root.path().join(name);
            fs::create_dir_all(&path)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o000))?;
        }
        let mut folders = TrackedFolders::default();
        folders.discover(&drive, Depth::Root)?;
        folders.scan_due(
            &drive,
            Depth::Root,
            limits,
            MeasurePass::FirstWalkCompletion,
        )?;
        for name in paths {
            fs::set_permissions(root.path().join(name), fs::Permissions::from_mode(0o700))?;
        }
        let mut failures: Vec<_> = folders.refusals().map(MeasureReadError::path).collect();
        failures.sort_unstable();
        assert_eq!(failures, paths.map(|name| root.path().join(name)));
        folders.dirty_all();
        folders.scan_due(
            &drive,
            Depth::Root,
            limits,
            MeasurePass::FirstWalkCompletion,
        )?;
        assert!(folders.refusal().is_none());
        Ok(())
    }

    #[test]
    fn a_folder_that_moves_out_and_back_keeps_its_measure_window() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let scope = root.path().join("root");
        let relative = Path::new("tracked");
        let tracked = scope.join(relative);
        let outside = root.path().join("outside");
        fs::create_dir_all(&tracked)?;
        let drive = Drive::folder(&scope)?;
        let limits = MeasureLimits::new(Duration::from_secs(10), 1.0)?;
        let mut folders = TrackedFolders::default();
        folders.discover(&drive, Depth::Children)?;
        folders.scan_due(&drive, Depth::Children, limits, MeasurePass::Scheduled)?;
        let now = Instant::now();
        let first_wait = folders
            .folders
            .get(relative)
            .expect("read the tracked folder")
            .window
            .remaining(now);

        fs::rename(&tracked, &outside)?;
        folders.discover(&drive, Depth::Children)?;
        fs::rename(&outside, &tracked)?;
        folders.discover(&drive, Depth::Children)?;
        let returned = folders
            .folders
            .get(relative)
            .expect("read the returned folder");
        assert_eq!(returned.window.remaining(now), first_wait);
        assert!(first_wait > Duration::ZERO);
        Ok(())
    }
}
