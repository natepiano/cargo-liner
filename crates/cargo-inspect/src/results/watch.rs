use std::collections::BTreeMap;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::io::{self};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use super::Environment;
use super::error::ReadError;
use super::session::SessionFolders;
use super::tree::Git;
use super::tree::WatchScope;
use super::tree::{self};
use crate::constants::PREFIX;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Check {
    Same,
    Changed(PathBuf),
    Unreadable,
}

type Entries = BTreeMap<PathBuf, Vec<u8>>;
type Stats = BTreeMap<PathBuf, FileStat>;

#[derive(Debug)]
pub(super) struct Watch {
    root:    PathBuf,
    env:     Environment,
    folders: SessionFolders,
    scope:   Rc<WatchScope>,
    start:   Entries,
    stats:   Stats,
}

#[derive(Debug, PartialEq, Eq)]
struct FileStat {
    mode:     u32,
    inode:    u64,
    size:     u64,
    modified: (i64, i64),
    changed:  (i64, i64),
}

impl Watch {
    pub(super) fn start(
        folder: &Path,
        env: &Environment,
        folders: &SessionFolders,
        scope: Rc<WatchScope>,
    ) -> Result<Self, ReadError> {
        let root = tree::root_path(folder, env)?;
        let mut watch = Self {
            root,
            env: env.clone(),
            folders: folders.clone(),
            scope,
            start: Entries::new(),
            stats: Stats::new(),
        };
        watch.start = watch.snapshot()?;
        Ok(watch)
    }

    pub(super) fn check(&mut self) -> Check {
        if !self.stats.is_empty()
            && self
                .stats
                .iter()
                .all(|(path, old)| stat(path).is_ok_and(|now| now == *old))
        {
            return Check::Same;
        }
        let Ok(current) = self.snapshot() else {
            self.stats.clear();
            return Check::Unreadable;
        };
        let first = self
            .start
            .keys()
            .chain(current.keys())
            .filter(|path| self.start.get(*path) != current.get(*path))
            .min_by(|left, right| left.as_os_str().cmp(right.as_os_str()));
        if let Some(path) = first {
            self.stats.clear();
            return Check::Changed(path.clone());
        }
        Check::Same
    }

    fn snapshot(&mut self) -> Result<Entries, ReadError> {
        let git = Git {
            folder: &self.root,
            env:    &self.env,
        };
        let excluded = self.folders.excluded(&self.root);
        // Run watch_stats before read_root so a concurrent write invalidates Watch.stats.
        // Only read_root must succeed. Empty stats force another Git read.
        let mut stats = git.watch_stats(&self.scope, &excluded).unwrap_or_default();
        let tree = tree::read_root(self.root.clone(), &self.env, &self.folders)?;
        let mut entries = tree.entries;
        entries.retain(|relative, _| self.scope.watched(&self.root.join(relative)));
        if entries
            .keys()
            .any(|path| !stats.contains_key(&self.root.join(path)))
        {
            stats.clear();
        }
        self.stats = stats;
        Ok(entries)
    }
}

fn stat(path: &Path) -> io::Result<FileStat> {
    let meta = fs::symlink_metadata(path)?;
    Ok(FileStat {
        mode:     meta.mode(),
        inode:    meta.ino(),
        size:     meta.size(),
        modified: (meta.mtime(), meta.mtime_nsec()),
        changed:  (meta.ctime(), meta.ctime_nsec()),
    })
}

fn add_existing(stats: &mut Stats, path: &Path) -> io::Result<()> {
    for candidate in path.ancestors() {
        match stat(candidate) {
            Ok(value) => {
                stats.insert(candidate.to_owned(), value);
                return Ok(());
            },
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {},
            Err(error) => return Err(error),
        }
    }
    Err(ErrorKind::NotFound.into())
}

fn paths(bytes: &[u8]) -> impl Iterator<Item = &Path> {
    bytes
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .map(|name| Path::new(OsStr::from_bytes(name)))
}

impl Git<'_> {
    fn watch_stats(&self, scope: &WatchScope, excluded: &[PathBuf]) -> Result<Stats, ReadError> {
        let ignored = self.ignored()?;
        let ignored: HashSet<_> = paths(&ignored).collect();
        let mut stats = Stats::new();
        let mut pending = vec![self.folder.to_owned()];
        while let Some(folder) = pending.pop() {
            stats.insert(folder.clone(), stat(&folder)?);
            for item in fs::read_dir(folder)? {
                let item = item?;
                let path = item.path();
                if item.file_name() == ".git"
                    || excluded.iter().any(|dir| path.starts_with(dir))
                    || path
                        .strip_prefix(self.folder)
                        .is_ok_and(|relative| ignored.contains(relative))
                {
                    continue;
                }
                if item.file_type()?.is_dir() {
                    pending.push(path);
                } else if item.file_name() == ".gitignore" || scope.watched(&path) {
                    stats.insert(path.clone(), stat(&path)?);
                }
            }
        }
        for relative in paths(&self.tracked()?) {
            let path = self.folder.join(relative);
            if !excluded.iter().any(|dir| path.starts_with(dir))
                && scope.watched(&path)
                && !stats.contains_key(&path)
            {
                add_existing(&mut stats, &path)?;
            }
        }
        self.git_stats(&mut stats)?;
        Ok(stats)
    }

    fn git_stats(&self, stats: &mut Stats) -> Result<(), ReadError> {
        let locations = self.control_paths()?;
        for name in locations
            .split(|b| *b == b'\n')
            .filter(|part| !part.is_empty())
        {
            add_existing(stats, Path::new(OsStr::from_bytes(name)))?;
        }
        for path in &self.exclude_paths()? {
            add_existing(stats, path)?;
            if let Some(parent) = path.parent() {
                add_existing(stats, parent)?;
            }
        }
        Ok(())
    }
}

pub(super) fn cancelled(verb: &str, path: &Path) -> String {
    format!(
        "{PREFIX} cancelled — the tree changed while {verb} ran ({}), so this result would be stale. Resubmit the {verb} when your edits are done.\n",
        path.display()
    )
}
