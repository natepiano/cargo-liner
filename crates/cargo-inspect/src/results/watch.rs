use std::collections::BTreeMap;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::io::{self};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use super::Environment;
use super::error::ReadError;
use super::hash::FileFact;
use super::hash::Hash;
use super::hash::Parts;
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
type FileFacts = BTreeMap<PathBuf, FileFact>;

#[derive(Debug, PartialEq, Eq)]
enum FactCheck {
    ReadGit,
    Known(Hash),
}

#[derive(Debug)]
pub(super) struct Watch {
    root:    PathBuf,
    env:     Environment,
    folders: SessionFolders,
    scope:   Rc<WatchScope>,
    paths:   Vec<u8>,
    entries: Vec<Hash>,
    facts:   FactCheck,
}

impl Watch {
    pub(super) fn start(
        folder: &Path,
        env: &Environment,
        folders: &SessionFolders,
        scope: Rc<WatchScope>,
    ) -> Result<Self, ReadError> {
        let mut watch = Self {
            root: tree::root_path(folder, env)?,
            env: env.clone(),
            folders: folders.clone(),
            scope,
            paths: Vec::new(),
            entries: Vec::new(),
            facts: FactCheck::ReadGit,
        };
        let (facts, entries) = watch.snapshot()?;
        watch.entries = entries.values().map(|entry| Hash::entry(entry)).collect();
        watch.refresh(facts, &entries);
        Ok(watch)
    }

    const fn paths(&self) -> WatchedPaths<'_> {
        WatchedPaths {
            records: self.paths.as_slice(),
            path:    Vec::new(),
        }
    }

    pub(super) fn current_facts(&self) -> io::Result<Hash> {
        let mut paths = self.paths();
        let mut parts = Parts::default();
        while !paths.records.is_empty() {
            FileFact::read(paths.next_path())?.add_to(&mut parts);
        }
        Ok(parts.finish())
    }

    pub(super) fn changed_paths(&mut self) -> Result<Vec<PathBuf>, ReadError> {
        if let FactCheck::Known(saved) = self.facts
            && self.current_facts().is_ok_and(|now| now == saved)
        {
            return Ok(Vec::new());
        }
        self.facts = FactCheck::ReadGit;
        let (facts, entries) = self.snapshot()?;
        let mut paths = self.paths();
        let mut current = entries.iter().peekable();
        let mut changed = Vec::new();
        for saved in &self.entries {
            let relative = paths
                .next_path()
                .strip_prefix(&self.root)
                .map_err(|_| io::Error::from(ErrorKind::InvalidData))?;
            while let Some((added, _)) = current.next_if(|(path, _)| path.as_path() < relative) {
                changed.push(added.clone());
            }
            if current
                .next_if(|(path, _)| path.as_path() == relative)
                .is_none_or(|(_, value)| Hash::entry(value) != *saved)
            {
                changed.push(relative.to_owned());
            }
        }
        changed.extend(current.map(|(path, _)| path.clone()));
        if changed.is_empty() {
            self.refresh(facts, &entries);
        } else {
            changed.sort_unstable_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
        }
        Ok(changed)
    }

    pub(super) fn check(&mut self) -> Check {
        self.changed_paths().map_or(Check::Unreadable, |paths| {
            paths.into_iter().next().map_or(Check::Same, Check::Changed)
        })
    }

    fn snapshot(&self) -> Result<(FileFacts, Entries), ReadError> {
        let git = Git {
            folder: &self.root,
            env:    &self.env,
        };
        let excluded = self.folders.excluded(&self.root);
        // Read facts first so the next check detects writes during read_root.
        let facts = git.watch_stats(&self.scope, &excluded).unwrap_or_default();
        let mut tree = tree::read_root(self.root.clone(), &self.env, &self.folders)?;
        tree.entries
            .retain(|relative, _| self.scope.watched(&self.root.join(relative)));
        Ok((facts, tree.entries))
    }

    fn refresh(&mut self, mut facts: FileFacts, entries: &Entries) {
        self.paths.clear();
        let mut previous = PathBuf::new();
        let mut parts = Parts::default();
        let fact_count = facts.len();
        let mut append = |path: PathBuf| {
            let bytes = path.as_os_str().as_bytes();
            let prefix = previous
                .as_os_str()
                .as_bytes()
                .iter()
                .zip(bytes)
                .take_while(|(a, b)| a == b)
                .count();
            self.paths.extend_from_slice(&prefix.to_le_bytes());
            self.paths.extend_from_slice(&bytes[prefix..]);
            self.paths.push(0);
            previous = path;
        };
        for relative in entries.keys() {
            let path = self.root.join(relative);
            if let Some(fact) = facts.remove(&path) {
                fact.add_to(&mut parts);
            }
            append(path);
        }
        let entry_facts = fact_count - facts.len();
        for (path, fact) in facts {
            fact.add_to(&mut parts);
            append(path);
        }
        self.facts = if fact_count == 0 || entry_facts != entries.len() {
            FactCheck::ReadGit
        } else {
            FactCheck::Known(parts.finish())
        };
    }
}

// Each record holds the shared byte count and a NUL-terminated suffix.
// Git entries come first. The remaining paths track directories and Git controls.
struct WatchedPaths<'a> {
    records: &'a [u8],
    path:    Vec<u8>,
}

impl WatchedPaths<'_> {
    fn next_path(&mut self) -> &Path {
        let (prefix, tail) = self.records.split_at(size_of::<usize>());
        let mut length = [0; size_of::<usize>()];
        length.copy_from_slice(prefix);
        self.path.truncate(usize::from_le_bytes(length));
        let mut parts = tail.splitn(2, |byte| *byte == 0);
        self.path
            .extend_from_slice(parts.next().unwrap_or_default());
        self.records = parts.next().unwrap_or_default();
        Path::new(OsStr::from_bytes(&self.path))
    }
}

fn add_existing(stats: &mut FileFacts, path: &Path) -> io::Result<()> {
    for candidate in path.ancestors() {
        let fact = FileFact::read(candidate)?;
        let exists = matches!(fact, FileFact::Present { .. });
        stats.entry(candidate.to_owned()).or_insert(fact);
        if exists {
            return Ok(());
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
    fn watch_stats(
        &self,
        scope: &WatchScope,
        excluded: &[PathBuf],
    ) -> Result<FileFacts, ReadError> {
        let ignored = self.ignored()?;
        let ignored: HashSet<_> = paths(&ignored).collect();
        let mut stats = FileFacts::new();
        let mut pending = vec![self.folder.to_owned()];
        while let Some(folder) = pending.pop() {
            stats.insert(folder.clone(), FileFact::read(&folder)?);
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
                    stats.insert(path.clone(), FileFact::read(&path)?);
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

    fn git_stats(&self, stats: &mut FileFacts) -> Result<(), ReadError> {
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
