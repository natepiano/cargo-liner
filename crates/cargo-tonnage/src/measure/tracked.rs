//! Keeps the samples and schedules of one measure root.

use std::collections::BTreeMap;
use std::io;
use std::io::ErrorKind;
use std::iter;
use std::mem;
use std::path::Path;
use std::path::PathBuf;
use std::time::Instant;

use rustc_hash::FxHashMap;
use rustc_hash::FxHashSet;

use super::Allocation;
use super::MeasureLimits;
use super::scan;
use super::scan::MeasureReadError;
use super::schedule;
use super::schedule::MeasureWindow;
use super::single_names::SingleNames;
use crate::drive::Drive;
use crate::drive::DriveWake;
use crate::file_handle::FileHandle;
use crate::follow::ChangedTargets;
use crate::follow::Operation;
use crate::follow::TargetKind;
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

enum DirectoryOwner {
    Tracked(PathBuf),
    OutsideRoot,
}

struct TrackedFolder {
    handle:       FileHandle,
    window:       MeasureWindow,
    work:         FolderWork,
    last:         SizeSample,
    single_names: SingleNames,
    sum:          FolderSum,
    refusals:     Vec<MeasureReadError>,
}

// A leaf stores its part in `TrackedFolder::last`. Only a branch needs a separate part.
enum FolderSum {
    Leaf,
    Branch {
        part:   SizeSample,
        window: MeasureWindow,
        work:   SumWork,
    },
}

enum SumWork {
    UnreadThisWalk,
    Due,
    Current,
}

impl FolderSum {
    fn for_path(depth: Depth, path: &Path) -> Self {
        if depth.tracks_children(path) {
            Self::Branch {
                part:   SizeSample::Unread,
                window: MeasureWindow::FirstMeasure,
                work:   SumWork::UnreadThisWalk,
            }
        } else {
            Self::Leaf
        }
    }

    const fn pending(&self) -> bool {
        matches!(
            self,
            Self::Branch {
                work: SumWork::UnreadThisWalk | SumWork::Due,
                ..
            }
        )
    }

    const fn dirty(&mut self) {
        if let Self::Branch { work, .. } = self
            && matches!(work, SumWork::Current)
        {
            *work = SumWork::Due;
        }
    }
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
    const fn part(&self) -> &SizeSample {
        match &self.sum {
            FolderSum::Leaf => &self.last,
            FolderSum::Branch { part, .. } => part,
        }
    }

    const fn has_part(&self) -> bool {
        matches!(self.work, FolderWork::Current | FolderWork::Due)
            && self.refusals.is_empty()
            && matches!(self.part(), SizeSample::Measured { .. })
    }

    fn read_due(&self, now: Instant, pass: MeasurePass) -> bool {
        self.work.needs_read()
            && (matches!(pass, MeasurePass::FirstWalkCompletion)
                || self.window.remaining(now).is_zero())
    }

    fn record_measure(&mut self, measured: Result<SizeSample, Vec<MeasureReadError>>) {
        match measured {
            Ok(sample) => {
                match &mut self.sum {
                    FolderSum::Leaf => self.last = sample,
                    FolderSum::Branch { part, .. } => *part = sample,
                }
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
                    if depth.tracks_children(&previous) != depth.tracks_children(&path) {
                        folder.sum = FolderSum::for_path(depth, &path);
                        folder.work = FolderWork::UnreadThisWalk;
                    }
                    if !folder.refusals.is_empty() {
                        folder.work.dirty();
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
                    single_names: SingleNames::Empty,
                    sum: FolderSum::for_path(depth, &path),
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
            if let Some(parent) = path.parent() {
                self.dirty_ancestors(parent);
            }
        }
        for path in unread_branches.keys() {
            self.dirty_ancestors(path);
            if !self.unread_branches.contains_key(path)
                && let Some(folder) = self.folders.get_mut(path)
            {
                folder.work.dirty();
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
            if let FolderSum::Branch { work, .. } = &mut folder.sum {
                *work = SumWork::UnreadThisWalk;
            }
        }
    }

    pub(super) fn walk_work(&self) -> WalkWork {
        let mut work = WalkWork::AllCurrent;
        for folder in self.folders.values() {
            if let FolderSum::Branch { work: sum, .. } = &folder.sum {
                match sum {
                    SumWork::UnreadThisWalk => return WalkWork::UnreadThisWalk,
                    SumWork::Due => work = WalkWork::PendingUpdates,
                    SumWork::Current => (),
                }
            }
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
        // The root handle already identifies the parent in this drive view.
        if let Some(root) = self.folders.get(Path::new(""))
            && parents.contains(&root.handle)
        {
            let handle = root.handle;
            if depth.tracks_children(Path::new("")) {
                self.discover(drive, depth)?;
            }
            self.directories
                .insert(handle, DirectoryOwner::Tracked(PathBuf::new()));
            return Ok(());
        }
        let paths = drive.find_directories(parents)?;
        if paths.values().any(|path| depth.tracks_children(path)) {
            self.discover(drive, depth)?;
        }
        Ok(())
    }

    pub(super) fn dirty_moved_folders(&mut self, targets: &ChangedTargets) {
        // A read can reach a replacement at the old path, even after a round trip.
        let moved: Vec<_> = self
            .folders
            .iter()
            .filter_map(|(path, folder)| {
                let events = targets.get(&folder.handle)?;
                events
                    .at_parent
                    .iter()
                    .any(|event| {
                        event.kind == TargetKind::Directory
                            && matches!(event.operation, Operation::MoveFrom | Operation::MoveTo)
                    })
                    .then(|| path.clone())
            })
            .collect();
        for path in moved {
            for (_, folder) in self
                .folders
                .range_mut(path.clone()..)
                .take_while(|(child, _)| child.starts_with(&path))
            {
                folder.work.dirty();
            }
        }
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
            if let DirectoryOwner::Tracked(path) = path
                && let Some(folder) = self.folders.get_mut(path)
            {
                folder.work.dirty();
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn cache_outside_directory(&mut self, handle: FileHandle) {
        self.directories.insert(handle, DirectoryOwner::OutsideRoot);
    }

    pub(super) fn note_link_count_changes(
        &mut self,
        handles: &FxHashSet<FileHandle>,
    ) -> io::Result<()> {
        // The kernel can send the create event in a different batch.
        let mut candidates = Vec::with_capacity(handles.len());
        for handle in handles {
            match handle.inode() {
                Ok(inode) => candidates.push(inode.number),
                Err(error) if error.kind() == ErrorKind::Unsupported => (),
                Err(error) => return Err(error),
            }
        }
        // One unknown inode can belong to any part that holds a file with one name.
        if candidates.len() != handles.len() {
            for folder in self.folders.values_mut() {
                if !folder.work.needs_read()
                    && matches!(folder.single_names, SingleNames::Files { .. })
                {
                    folder.work.dirty();
                }
            }
            return Ok(());
        }
        candidates.sort_unstable();
        self.dirty_first_names(&candidates);
        Ok(())
    }

    fn dirty_first_names(&mut self, candidates: &[u64]) {
        if candidates.is_empty() {
            return;
        }
        // A pending read already covers changes to that part.
        for folder in self.folders.values_mut() {
            if !folder.work.needs_read() && folder.single_names.intersects(candidates) {
                folder.work.dirty();
            }
        }
    }

    pub(super) fn dirty_link_holders(&mut self, links: &FxHashSet<FileHandle>) {
        for folder in self.folders.values_mut() {
            if let SizeSample::Measured { allocation, .. } = folder.part()
                && links.iter().any(|&handle| allocation.holds(handle))
            {
                folder.work.dirty();
            }
        }
    }

    fn dirty_ancestors(&mut self, path: &Path) {
        for parent in path.ancestors() {
            if let Some(folder) = self.folders.get_mut(parent) {
                folder.sum.dirty();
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

    fn children<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a TrackedFolder> {
        self.folders
            .range(path.to_path_buf()..)
            .take_while(move |(child, _)| child.starts_with(path))
            .filter_map(move |(child, folder)| (child.parent() == Some(path)).then_some(folder))
    }

    fn can_sum(&self, path: &Path, folder: &TrackedFolder) -> bool {
        folder.sum.pending()
            && folder.has_part()
            && !self.unread_branches.contains_key(path)
            && self
                .children(path)
                .all(|child| child.has_part() && !child.sum.pending())
    }

    pub(super) fn next_wake(&self, now: Instant) -> DriveWake {
        let mut wake = DriveWake::OnCommand;
        for (path, folder) in &self.folders {
            if folder.work.needs_read() {
                wake = wake.earlier(folder.window.remaining(now));
            }
            if let FolderSum::Branch { window, .. } = folder.sum
                && self.can_sum(path, folder)
            {
                wake = wake.earlier(window.remaining(now));
            }
        }
        wake
    }

    fn sum_due(&mut self, limits: MeasureLimits, pass: MeasurePass) -> io::Result<()> {
        // Reverse path order puts each child before its parent in `folders`.
        let branches: Vec<_> = self
            .folders
            .iter()
            .rev()
            .filter_map(|(path, folder)| {
                let FolderSum::Branch { window, .. } = &folder.sum else {
                    return None;
                };
                (folder.sum.pending()
                    && (matches!(pass, MeasurePass::FirstWalkCompletion)
                        || window.remaining(Instant::now()).is_zero()))
                .then(|| path.clone())
            })
            .collect();
        for path in branches {
            let folder = &self.folders[&path];
            if !self.can_sum(&path, folder) {
                continue;
            }
            let start = schedule::processor_time()?;
            let mut total = Allocation::default();
            for sample in
                iter::once(folder.part()).chain(self.children(&path).map(|child| &child.last))
            {
                if let SizeSample::Measured { allocation, .. } = sample {
                    total.include(allocation);
                }
            }
            if let Some(folder) = self.folders.get_mut(&path)
                && let FolderSum::Branch { window, work, .. } = &mut folder.sum
            {
                folder.last = SizeSample::measured(total);
                *work = SumWork::Current;
                let cpu = schedule::processor_time()?.saturating_sub(start);
                window.record(Instant::now(), cpu, limits.for_sum());
            }
        }
        Ok(())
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
        let due: Vec<_> = self
            .folders
            .iter()
            .filter(|(_, folder)| folder.read_due(Instant::now(), pass))
            .map(|(path, _)| path.clone())
            .collect();
        for path in due {
            let start = schedule::processor_time()?;
            let measured = scan::measure(drive, &path, depth);
            if let Ok(part) = &measured {
                self.dirty_first_names(&part.links_elsewhere);
            }
            if let Some(folder) = self.folders.get_mut(&path) {
                let sample = measured.map(|part| {
                    folder.single_names = part.single_names;
                    part.sample
                });
                folder.record_measure(sample);
                let cpu = schedule::processor_time()?.saturating_sub(start);
                folder.window.record(Instant::now(), cpu, limits);
            }
            self.dirty_ancestors(&path);
        }
        self.sum_due(limits, pass)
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
    use std::time::Duration;
    use std::time::Instant;

    use super::FolderWork;
    use super::MeasurePass;
    use super::MeasureReadError;
    use super::TrackedFolders;
    use crate::drive::Drive;
    use crate::drive::DriveWake;
    use crate::measure::MeasureLimits;
    use crate::measure::worker;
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
            assert_eq!(changed.get(root.path()), original.get(root.path()));
            assert!(matches!(
                folders.next_wake(Instant::now()),
                DriveWake::OnCommand
            ));
            assert_ne!(bytes_at(&changed, &sibling), bytes_at(&original, &sibling));
            assert_eq!(
                bytes_at(&changed, &sibling),
                Some(worker::du_bytes(&sibling)?)
            );
            assert!(folders.retry_folder(Path::new("refused")));
            folders.scan_due(&drive, depth, limits, MeasurePass::FirstWalkCompletion)?;
            assert!(folders.refusal().is_none());
            let recovered = folders.sizes(root.path());
            let bytes: usize = folders
                .folders
                .values()
                .map(|folder| folder.single_names.memory_bytes())
                .sum();
            let inodes: usize = folders
                .folders
                .values()
                .map(|folder| folder.single_names.inode_count())
                .sum();
            assert_eq!(inodes, 2);
            let average = f64::from(u32::try_from(bytes)?) / f64::from(u32::try_from(inodes)?);
            println!(
                "{depth:?} single-name sets use {bytes} bytes for {inodes} inodes ({average:.2} bytes per inode)"
            );
            assert_ne!(
                bytes_at(&recovered, root.path()),
                bytes_at(&original, root.path())
            );
            assert_eq!(
                bytes_at(&recovered, root.path()),
                Some(worker::du_bytes(root.path())?)
            );
            assert_eq!(
                bytes_at(&recovered, &refused),
                Some(worker::du_bytes(&refused)?)
            );
            if depth == Depth::Grandchildren {
                assert_eq!(
                    bytes_at(&recovered, &unseen),
                    Some(worker::du_bytes(&unseen)?)
                );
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
    fn a_move_retries_only_the_refused_part() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let blocked = root.path().join("blocked");
        let current = root.path().join("current");
        fs::create_dir(&blocked)?;
        fs::create_dir(&current)?;
        fs::write(blocked.join("file"), [1; 8192])?;
        let drive = Drive::folder(root.path())?;
        let mut folders = TrackedFolders::default();
        let depth = Depth::Children;
        let limits = MeasureLimits::new(Duration::from_nanos(1), 1.0)?;
        let pass = MeasurePass::FirstWalkCompletion;
        folders.discover(&drive, depth)?;
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000))?;
        folders.scan_due(&drive, depth, limits, pass)?;
        fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700))?;
        assert_eq!(
            folders.refusal().map(MeasureReadError::path),
            Some(blocked.as_path())
        );

        let moved = root.path().join("moved");
        fs::rename(blocked, &moved)?;
        fs::rename(current, root.path().join("unchanged"))?;
        folders.discover(&drive, depth)?;
        assert_eq!(
            folders.refusal().map(MeasureReadError::path),
            Some(moved.as_path())
        );
        assert!(matches!(
            folders.folders[Path::new("unchanged")].work,
            FolderWork::Current
        ));
        folders.scan_due(&drive, depth, limits, pass)?;
        assert!(folders.refusal().is_none());
        assert_eq!(
            folders.folders[Path::new("moved")].last.bytes(),
            worker::du_bytes(&moved)?
        );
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
