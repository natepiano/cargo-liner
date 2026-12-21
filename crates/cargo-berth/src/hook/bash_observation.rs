//! Compare successive foreground Bash calls in one worktree.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::fs::File;
use std::io::ErrorKind;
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
        let blob = gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, &bytes)
            .ok()?
            .to_string();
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
    let head = repository.head_object_id().ok().cloned();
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
        files,
        hooked: HashSet::new(),
    };
    storage.save(&next)?;
    let before = saved?;
    let commits = if before.head == next.head {
        changed.extend(
            before
                .files
                .into_keys()
                .filter(|path| !next.files.contains_key(path) && !before.hooked.contains(path)),
        );
        Vec::new()
    } else {
        bash_commits(repository, before.head.as_ref(), next.head.as_ref()).unwrap_or_default()
    };
    if changed.is_empty() && commits.is_empty() {
        return Some(Outcome::Unchanged);
    }
    Some(Outcome::Changed(BashChanges {
        head: next.head,
        commits,
        changed,
        current,
    }))
}

// Require a continuous chain. A missing or expired entry cannot prove a commit.
fn bash_commits(
    repository: &RepositorySnapshot,
    before: Option<&GitObjectId>,
    now: Option<&GitObjectId>,
) -> Option<Vec<GitObjectId>> {
    let mut expected = now?.to_string();
    let start = before.map_or_else(|| "0".repeat(expected.len()), ToString::to_string);
    let log = fs::read(
        repository
            .context()
            .administrative_directory()
            .join("logs/HEAD"),
    )
    .ok()?;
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
            commits.push(expected.parse().ok()?);
        }
        if old == start {
            return Some(commits);
        }
        old.clone_into(&mut expected);
    }
    None
}
