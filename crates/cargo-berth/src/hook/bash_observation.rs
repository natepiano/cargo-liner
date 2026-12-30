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
use std::path::PathBuf;
use std::time::SystemTime;

use serde::Deserialize;
use serde::Serialize;

use super::constants::BASELINE_FILE;
use crate::drift::WorkingTreeFingerprint;
use crate::git::RepositorySnapshot;
use crate::ids::CoordinationRunId;
use crate::ids::ReservationScopePath;
use crate::ledger;
use crate::ledger::CheckoutEntry;
use crate::ledger::WorktreeContext;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::PathCase;

#[derive(Deserialize, Serialize)]
struct Observation {
    hooked: HashMap<ReservationScopePath, CoordinationRunId>,
    files:  Files,
}

#[derive(Default)]
enum BaselineRead {
    #[default]
    NotYet,
    /// No usable baseline existed before the call.
    Missing,
    Saved(Observation),
    /// The next call must compare the files again.
    RetryPending,
}

/// Each observation compares with the first read. A retry checks the last successful save.
#[derive(Default)]
pub(crate) struct PriorBaseline {
    first:      BaselineRead,
    last_saved: Files,
}

impl PriorBaseline {
    /// Whether an observation of this call replaced the saved files.
    pub(super) const fn was_replaced(&self) -> bool { !matches!(self.first, BaselineRead::NotYet) }

    pub(super) const fn retry_pending(&self) -> bool {
        matches!(self.first, BaselineRead::RetryPending)
    }

    /// Restore the first contents once, even if both drift and the incursion check fail.
    /// Keep later Edit marks. Never restore files that became clean or vanished.
    pub(crate) fn restore_for_retry(&mut self, directory: &Path) {
        if !self.was_replaced() || self.retry_pending() {
            return;
        }
        let first = std::mem::replace(&mut self.first, BaselineRead::RetryPending);
        if let Ok(repository) = RepositorySnapshot::discover(directory) {
            update_baseline(&repository, |saved| {
                saved.restore_for_retry(first, &self.last_saved);
            });
        }
    }

    /// Keep the files that the first observation read. An edit hook can add marks between two
    /// observations, so keep the marks of each later read.
    fn observe(&mut self, saved: Option<Observation>) {
        match (&mut self.first, saved) {
            (BaselineRead::NotYet, saved) => {
                self.first = saved.map_or(BaselineRead::Missing, BaselineRead::Saved);
            },
            (BaselineRead::Saved(before), Some(later)) => before.hooked.extend(later.hooked),
            (BaselineRead::Saved(_), None)
            | (BaselineRead::Missing | BaselineRead::RetryPending, _) => {},
        }
    }
}

type Files = HashMap<ReservationScopePath, Content>;

impl Observation {
    /// Keep files that another hook added, changed or removed after this call saved its files.
    fn restore_for_retry(&mut self, mut first: BaselineRead, last_saved: &Files) {
        self.files.retain(|path, stored| {
            let Some(last) = last_saved.get(path) else {
                return true;
            };
            if !stored.same_content(last)
                && !matches!((&*stored, last), (Content::Unknown, Content::Unknown))
            {
                return true;
            }
            match &mut first {
                BaselineRead::Saved(before) => {
                    let Some(prior) = before.files.remove(path) else {
                        return false;
                    };
                    *stored = prior;
                },
                // The next comparison cannot prove or exclude a write to this file.
                BaselineRead::Missing => *stored = Content::Unknown,
                BaselineRead::NotYet | BaselineRead::RetryPending => {},
            }
            true
        });
        if let BaselineRead::Saved(mut before) = first {
            before.hooked.extend(self.hooked.drain());
            self.hooked = before.hooked;
        }
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct FileKey {
    size:     u64,
    modified: SystemTime,
    inode:    u64,
    symlink:  bool,
    changed:  (i64, i64),
}

#[derive(Deserialize, Serialize)]
enum Content {
    Unknown,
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
        if !metadata.is_file() && !metadata.is_symlink() {
            return None;
        }
        let key = FileKey {
            size:     metadata.len(),
            modified: metadata.modified().ok()?,
            inode:    metadata.ino(),
            symlink:  metadata.is_symlink(),
            changed:  (metadata.ctime(), metadata.ctime_nsec()),
        };
        if let Some(Self::Present { key: old, blob }) = previous
            && *old == key
        {
            return Some(Self::Present {
                key,
                blob: blob.clone(),
            });
        }
        let bytes = if key.symlink {
            fs::read_link(path)
                .ok()?
                .into_os_string()
                .into_encoded_bytes()
        } else {
            fs::read(path).ok()?
        };
        let blob = gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, &bytes)
            .ok()?
            .to_string();
        Some(Self::Present { key, blob })
    }

    fn same_content(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Absent, Self::Absent) => true,
            (
                Self::Present { key, blob },
                Self::Present {
                    key: old,
                    blob: previous,
                },
            ) => key.symlink == old.symlink && blob == previous,
            _ => false,
        }
    }
}

/// The baseline file of this checkout identity.
///
/// The old file is newer when it exists: an older program wrote it, or a move failed. It replaces
/// the baseline.
/// After a failed move, the old file stays in use, except when another hook moved it.
fn baseline_path(context: &WorktreeContext) -> Option<PathBuf> {
    let directory = context.administrative_directory();
    let id = ledger::read_worktree_identity(directory).ok()?;
    let entry = CheckoutEntry::for_context(context);
    let path = entry.baseline(id);
    let old = directory.join(BASELINE_FILE);
    if old.is_file()
        && entry
            .prepare()
            .and_then(|()| fs::rename(&old, &path))
            .is_err()
        && old.is_file()
    {
        return Some(old);
    }
    Some(path)
}

/// Serialize marks and comparisons on the checkout baseline file.
struct Storage(File);

impl Storage {
    fn open(path: &Path, create: bool) -> Option<Self> {
        if create {
            fs::create_dir_all(path.parent()?).ok()?;
        }
        let file = fs::File::options()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .open(path)
            .ok()?;
        file.try_lock().ok()?;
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

/// Check for a nonempty baseline file. A failure before comparison can leave an old file.
/// The caller checks for a pending retry.
pub(super) fn has_baseline(context: &WorktreeContext) -> bool {
    baseline_path(context)
        .and_then(|path| fs::metadata(path).ok())
        .is_some_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

/// A failed update must not leave another baseline for the next call.
fn discard_baselines(context: &WorktreeContext) {
    discard_saved_baseline(&context.administrative_directory().join(BASELINE_FILE));
    for path in CheckoutEntry::for_context(context).baselines() {
        discard_saved_baseline(&path);
    }
}

/// Removal needs no lock. If removal fails, try to empty the file.
fn discard_saved_baseline(path: &Path) {
    if fs::remove_file(path).is_err() {
        std::mem::drop(File::options().write(true).truncate(true).open(path));
    }
}

/// Record a successful check until the next Bash observation.
pub(crate) fn mark_hooked(
    repository: &RepositorySnapshot,
    scopes: DeclaredReservationScopeSet,
    run: CoordinationRunId,
) {
    let Some(path) = baseline_path(repository.context()) else {
        return;
    };
    let Some(mut storage) = Storage::open(&path, false) else {
        return;
    };
    let Some(mut saved) = storage.read() else {
        return;
    };
    let paths = scopes.into_exact_file_antichain(PathCase::Sensitive);
    saved.hooked.extend(
        paths
            .as_slice()
            .iter()
            .map(|scope| (scope.path.clone(), run)),
    );
    let _ = storage.save(&saved);
}

/// If no active reservation covers a changed file with an Edit mark, the comparison omits it
/// from `excluded`, `rewritten` and `newly_dirty`.
#[derive(Default)]
pub(crate) struct BashWriteComparison {
    /// Files with unchanged contents or an Edit check that the acting run still covers.
    pub(crate) excluded:    HashSet<ReservationScopePath>,
    /// Files with different known contents and no Edit mark.
    pub(crate) rewritten:   HashSet<ReservationScopePath>,
    /// Files absent from the baseline with known current contents and no Edit mark.
    pub(crate) newly_dirty: HashSet<ReservationScopePath>,
}

/// Save the new baseline before drift uses the comparison.
///
/// `prior_baseline` keeps the baseline that the first observation of a Bash call read. Each later
/// observation of the call also compares with it.
pub(crate) fn compare_bash_writes(
    repository: &RepositorySnapshot,
    current: &WorkingTreeFingerprint,
    prior_baseline: &mut PriorBaseline,
    checked_and_held: impl Fn(&ReservationScopePath, CoordinationRunId) -> bool,
) -> Option<BashWriteComparison> {
    let mut storage = Storage::open(&baseline_path(repository.context())?, true)?;
    let saved = storage.read();
    let next = snapshot(repository, current, saved.as_ref());
    prior_baseline.observe(saved);
    storage.save(&next)?;
    prior_baseline.last_saved = next.files;
    let BaselineRead::Saved(before) = &prior_baseline.first else {
        return None;
    };
    let mut comparison = BashWriteComparison::default();
    for (path, content) in &prior_baseline.last_saved {
        let previous = before.files.get(path);
        let mark = before.hooked.get(path);
        if previous.is_some_and(|old| content.same_content(old))
            || mark.is_some_and(|run| checked_and_held(path, *run))
        {
            comparison.excluded.insert(path.clone());
        } else if mark.is_none() && !matches!(content, Content::Unknown) {
            match previous {
                None => {
                    comparison.newly_dirty.insert(path.clone());
                },
                Some(Content::Unknown) => {},
                Some(_) => {
                    comparison.rewritten.insert(path.clone());
                },
            }
        }
    }
    Some(comparison)
}

/// Remove clean or vanished paths from `Observation::files` and `Observation::hooked`.
/// Do not read the other files again.
/// Keep the contents that Bash observed before the lock, even if another writer changed a file.
pub(crate) fn remove_baseline_paths(
    repository: &RepositorySnapshot,
    remove: impl Fn(&ReservationScopePath) -> bool,
) {
    update_baseline(repository, |saved| {
        saved.files.retain(|path, _| !remove(path));
        saved.hooked.retain(|path, _| !remove(path));
    });
}

/// Direct drift can refresh an existing baseline after it publishes the drift fingerprint.
pub(crate) fn refresh_baseline(repository: &RepositorySnapshot, current: &WorkingTreeFingerprint) {
    update_baseline(repository, |saved| {
        // Keep the saved contents and Edit marks for the next Bash comparison.
        let paths = current.modified_paths();
        saved.files.retain(|path, _| paths.contains(path));
        for path in paths {
            // Keep `Content::Unknown` from a failed first call. If this function saved the current
            // contents, `compare_bash_writes` would exclude that write.
            saved
                .files
                .entry(path.clone())
                .or_insert_with(|| read_file_content(repository, path, None));
        }
    });
}

/// Update the saved `Observation`. If the update fails, call `discard_baselines`.
///
/// Old contents in `Observation::files` can hide an identical write after `WorkingTreeFingerprint`
/// drops a path.
fn update_baseline(repository: &RepositorySnapshot, update: impl FnOnce(&mut Observation)) {
    let context = repository.context();
    let result = baseline_path(context).and_then(|path| {
        let mut storage = Storage::open(&path, false)?;
        let mut saved = storage.read()?;
        update(&mut saved);
        storage.save(&saved)
    });
    if result.is_none() {
        discard_baselines(context);
    }
}

fn read_file_content(
    repository: &RepositorySnapshot,
    path: &ReservationScopePath,
    previous: Option<&Content>,
) -> Content {
    Content::read(&repository.repository_root().join(path.as_str()), previous)
        .unwrap_or(Content::Unknown)
}

fn snapshot(
    repository: &RepositorySnapshot,
    current: &WorkingTreeFingerprint,
    saved: Option<&Observation>,
) -> Observation {
    let mut files = Files::new();
    for path in current.uncommitted_paths() {
        let previous = saved.and_then(|before| before.files.get(path));
        files.insert(path.clone(), read_file_content(repository, path, previous));
    }
    Observation {
        hooked: HashMap::new(),
        files,
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::HashMap;
    use std::fs;

    use super::BaselineRead;
    use super::Content;
    use super::Files;
    use super::Observation;
    use super::PriorBaseline;
    use super::Storage;
    use crate::ids::CoordinationRunId;
    use crate::ids::ReservationScopePath;
    use crate::ids::WorktreeId;
    use crate::ledger;
    use crate::ledger::CheckoutEntry;
    use crate::ledger::WorktreeContext;

    #[test]
    fn retry_restores_only_remaining_files_and_keeps_both_edit_marks() {
        let path = |name: &str| name.parse::<ReservationScopePath>().expect("valid file");
        let earlier = CoordinationRunId::new();
        let later = CoordinationRunId::new();
        let before = Observation {
            hooked: HashMap::from([(path("earlier.rs"), earlier), (path("later.rs"), earlier)]),
            files:  Files::from([
                (path("gone.rs"), Content::Absent),
                (path("changed.rs"), Content::Absent),
            ]),
        };
        let mut saved = Observation {
            hooked: HashMap::from([(path("later.rs"), later)]),
            files:  Files::from([
                (path("new.rs"), Content::Absent),
                (path("other.rs"), Content::Absent),
                (path("changed.rs"), Content::Unknown),
            ]),
        };
        let last_saved = Files::from([
            (path("gone.rs"), Content::Unknown),
            (path("new.rs"), Content::Absent),
            (path("changed.rs"), Content::Unknown),
        ]);
        saved.restore_for_retry(BaselineRead::Saved(before), &last_saved);
        assert_eq!(saved.files.len(), 2);
        assert!(matches!(
            saved.files.get(&path("other.rs")),
            Some(Content::Absent)
        ));
        assert!(matches!(
            saved.files.get(&path("changed.rs")),
            Some(Content::Absent)
        ));
        assert_eq!(
            saved.hooked,
            HashMap::from([(path("earlier.rs"), earlier), (path("later.rs"), later),])
        );
    }

    #[test]
    fn retry_discards_all_baselines_when_the_identity_becomes_invalid() {
        let directory = ledger::scratch_repository();
        let root = directory.path();
        let context = WorktreeContext::discover(root).expect("discover the checkout");
        let admin = context.administrative_directory();
        ledger::worktree_identity(admin, context.worktree_kind()).expect("create the identity");
        let current = super::baseline_path(&context).expect("resolve the baseline");
        let mut storage = Storage::open(&current, true).expect("open the baseline");
        let mut prior = PriorBaseline::default();
        prior.observe(storage.read());
        storage
            .save(&Observation {
                hooked: HashMap::new(),
                files:  Files::new(),
            })
            .expect("save the baseline");
        drop(storage);
        let other = CheckoutEntry::for_context(&context).baseline(WorktreeId::new());
        let old = admin.join(super::BASELINE_FILE);
        fs::copy(&current, &other).expect("save another identity's baseline");
        fs::copy(&current, &old).expect("save the old Git baseline");
        fs::write(admin.join(ledger::WORKTREE_ID_FILE_NAME), "invalid")
            .expect("damage the identity");
        prior.restore_for_retry(root);
        for path in [old, current, other] {
            assert!(
                !path.try_exists().expect("check the baseline"),
                "{}",
                path.display()
            );
        }
    }

    #[test]
    fn a_discard_succeeds_while_another_hook_holds_the_baseline() {
        let directory = tempfile::tempdir().expect("create a directory");
        let baseline = directory.path().join("bash.json");
        fs::write(&baseline, "{}").expect("write the baseline");
        let mut other_hook = Storage::open(&baseline, false).expect("hold the baseline");

        super::discard_saved_baseline(&baseline);
        other_hook
            .save(&Observation {
                hooked: HashMap::new(),
                files:  Files::new(),
            })
            .expect("save the files of the other hook");

        assert!(!baseline.exists());
    }

    /// An edit hook marks `edited.rs` between two observations of one Bash call. The second read
    /// also holds the files that the first observation saved.
    #[test]
    fn a_later_observation_adds_marks_and_keeps_the_first_files() {
        let edited = "edited.rs".parse().expect("parse the edited path");
        let written = "written.rs".parse().expect("parse the written path");
        let mut prior_baseline = PriorBaseline::default();
        prior_baseline.observe(Some(Observation {
            hooked: HashMap::new(),
            files:  Files::new(),
        }));
        prior_baseline.observe(Some(Observation {
            hooked: HashMap::from([(edited, CoordinationRunId::new())]),
            files:  Files::from([(written, Content::Absent)]),
        }));
        let before = match &prior_baseline.first {
            BaselineRead::Saved(before) => Some((before.hooked.len(), before.files.len())),
            BaselineRead::NotYet | BaselineRead::Missing | BaselineRead::RetryPending => None,
        };
        assert_eq!(before, Some((1, 0)));
    }

    #[test]
    fn a_later_observation_does_not_replace_a_missing_baseline() {
        let mut prior_baseline = PriorBaseline::default();
        assert!(!prior_baseline.was_replaced());
        prior_baseline.observe(None);
        prior_baseline.observe(Some(Observation {
            hooked: HashMap::new(),
            files:  Files::new(),
        }));
        assert!(prior_baseline.was_replaced());
        assert!(matches!(prior_baseline.first, BaselineRead::Missing));
    }
}
