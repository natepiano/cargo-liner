//! Compare successive foreground Bash calls in one worktree.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Seek;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::SystemTime;

use serde::Deserialize;
use serde::Serialize;

use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::drift;
use crate::drift::BashChanges;
use crate::git::ReferenceLookup;
use crate::git::RepositorySnapshot;
use crate::git::WorktreeSettlement;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::PathCase;

pub(super) enum Outcome {
    Skipped,
    Unchanged,
    Changed(BashChanges),
}

#[derive(Deserialize, Serialize)]
struct Observation {
    head:   Option<GitObjectId>,
    cursor: Option<(u64, usize, String)>,
    hooked: HashSet<ReservationScopePath>,
    files:  Files,
}

type Files = HashMap<ReservationScopePath, Content>;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct FileKey {
    size:     u64,
    modified: SystemTime,
    inode:    u64,
}

#[derive(Deserialize, Serialize)]
enum Content {
    Absent,
    Present { key: FileKey, blob: String },
}

impl Content {
    fn read(path: &Path, previous: Option<&Self>) -> Option<Self> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => return Some(Self::Absent),
            Err(_) => return None,
        };
        let key = FileKey {
            size:     metadata.len(),
            modified: metadata.modified().ok()?,
            inode:    metadata.ino(),
        };
        if let Some(Self::Present { key: old, blob }) = previous
            && *old == key
        {
            return Some(Self::Present {
                key,
                blob: blob.clone(),
            });
        }
        let bytes = if metadata.is_symlink() {
            fs::read_link(path)
                .ok()?
                .into_os_string()
                .into_encoded_bytes()
        } else if metadata.is_file() {
            fs::read(path).ok()?
        } else {
            return None;
        };
        let blob = digest(&bytes)?;
        Some(Self::Present { key, blob })
    }

    fn same_content(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Absent, Self::Absent) => true,
            (Self::Present { blob, .. }, Self::Present { blob: previous, .. }) => blob == previous,
            _ => false,
        }
    }
}

/// Serialize marks and comparisons on the worktree's own Git file.
struct Storage(File);

impl Storage {
    fn open(repository: &RepositorySnapshot, create: bool) -> Option<Self> {
        let path = repository
            .context()
            .administrative_directory()
            .join("cargo-berth-bash.json");
        let file = fs::File::options()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .open(path)
            .ok()?;
        file.lock().ok()?;
        Some(Self(file))
    }

    fn read(&self) -> Option<Observation> { serde_json::from_reader(&self.0).ok() }

    fn save(&mut self, observation: &Observation) -> Option<()> {
        let bytes = serde_json::to_vec(observation).ok()?;
        self.0.rewind().ok()?;
        self.0.set_len(0).ok()?;
        self.0.write_all(&bytes).ok()
    }
}

/// A missing baseline already excludes every path from the next comparison.
pub(crate) fn mark_hooked(repository: &RepositorySnapshot, scopes: DeclaredReservationScopeSet) {
    let Some(mut storage) = Storage::open(repository, false) else {
        return;
    };
    let Some(mut saved) = storage.read() else {
        return;
    };
    let paths = scopes.into_exact_file_antichain(PathCase::Sensitive);
    saved
        .hooked
        .extend(paths.as_slice().iter().map(|scope| scope.path.clone()));
    let _ = storage.save(&saved);
}

pub(super) fn observe() -> Outcome {
    let Ok(directory) = std::env::current_dir() else {
        return Outcome::Skipped;
    };
    let Ok(repository) = RepositorySnapshot::discover(&directory) else {
        return Outcome::Skipped;
    };
    let context = repository.context();
    if matches!(
        BerthConfig::read(&context.configuration_lookup()),
        Ok(Enrollment::Unconfigured { .. })
    ) || matches!(
        WorktreeSettlement::observe(context.administrative_directory()),
        WorktreeSettlement::GitOperationInProgress
    ) {
        return Outcome::Skipped;
    }
    compare(&repository).unwrap_or(Outcome::Skipped)
}

fn compare(repository: &RepositorySnapshot) -> Option<Outcome> {
    let mut storage = Storage::open(repository, true)?;
    let saved = storage.read();
    let observed = ReferenceLookup::bash(repository)?;
    let head = match &observed {
        ReferenceLookup::Present(id) => Some(id.clone()),
        ReferenceLookup::Missing => None,
    };
    let mut log = Vec::new();
    let cursor = File::open(
        repository
            .context()
            .administrative_directory()
            .join("logs/HEAD"),
    )
    .ok()
    .and_then(|mut file| {
        let inode = file.metadata().ok()?.ino();
        file.read_to_end(&mut log).ok()?;
        Some((inode, log.len(), digest(&log)?))
    });
    let current = drift::bash_fingerprint(repository)?;
    let mut files = Files::new();
    let mut changed = Vec::new();
    for path in current.tracked_paths.iter().chain(&current.untracked_paths) {
        let previous = saved.as_ref().and_then(|before| before.files.get(path));
        let content = Content::read(&repository.repository_root().join(path.as_str()), previous)?;
        if saved
            .as_ref()
            .is_some_and(|before| !before.hooked.contains(path))
            && !previous.is_some_and(|old| content.same_content(old))
        {
            changed.push(path.clone());
        }
        files.insert(path.clone(), content);
    }
    // Advance even if drift later refuses the write. The next caller must not inherit it.
    let next = Observation {
        head,
        cursor,
        files,
        hooked: HashSet::new(),
    };
    storage.save(&next)?;
    let before = saved?;
    let commits = bash_commits(&before, &next, &log).unwrap_or_default();
    if before.head == next.head {
        changed.extend(
            before
                .files
                .into_keys()
                .filter(|path| !next.files.contains_key(path) && !before.hooked.contains(path)),
        );
    }
    if changed.is_empty() && commits.is_empty() {
        return Some(Outcome::Unchanged);
    }
    Some(Outcome::Changed(BashChanges {
        head: observed,
        commits,
        changed,
        current,
    }))
}

fn digest(bytes: &[u8]) -> Option<String> {
    Some(
        gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, bytes)
            .ok()?
            .to_string(),
    )
}

// The saved prefix distinguishes repeated visits to the same HEAD.
fn bash_commits(
    before: &Observation,
    now: &Observation,
    log: &[u8],
) -> Option<Vec<(GitObjectId, Option<GitObjectId>)>> {
    let (inode, offset, hash) = before.cursor.as_ref()?;
    if *inode != now.cursor.as_ref()?.0 || digest(log.get(..*offset)?)? != *hash {
        return None;
    }
    let log = log.get(*offset..)?;
    let mut expected = now.head.as_ref()?.to_string();
    let start = before
        .head
        .as_ref()
        .map_or_else(|| "0".repeat(expected.len()), ToString::to_string);
    let mut commits = Vec::new();
    for line in log
        .split(|byte| *byte == b'\n')
        .rev()
        .filter(|line| !line.is_empty())
    {
        let mut fields = line.splitn(3, |byte| *byte == b' ');
        let old = std::str::from_utf8(fields.next()?).ok()?;
        if fields.next()? != expected.as_bytes() {
            return None;
        }
        let message = fields
            .next()?
            .splitn(2, |byte| *byte == b'\t')
            .nth(1)
            .unwrap_or_default();
        if message.starts_with(b"commit:")
            || message.starts_with(b"commit (amend):")
            || message.starts_with(b"commit (initial):")
        {
            let parent = if message.starts_with(b"commit (amend):") {
                Some(old.parse().ok()?)
            } else {
                None
            };
            commits.push((expected.parse().ok()?, parent));
        }
        old.clone_into(&mut expected);
    }
    (expected == start).then_some(commits)
}
