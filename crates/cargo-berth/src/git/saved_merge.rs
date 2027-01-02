//! [`SavedMerges`] saves merge results and orphan history answers beside the ledger.
//!
//! The commits of the [`MergeComparison`] and the [`MergeSettings`] decide the answer, so it stays
//! correct after the call that made it. If a setting has no cheap and certain value, the answer
//! applies only to the current call.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::thread;

use serde::Deserialize;
use serde::Serialize;

use super::constants::MAXIMUM_SAVED_BYTES;
use super::constants::MAXIMUM_SAVED_MERGES;
use super::constants::OLD_SAVED_MERGES_FILE;
use super::constants::SAVED_MERGES_FILE;
use super::error::GitError;
use super::merge_settings::MergeSettings;
use super::merge_settings::UncertainSetting;
use super::reachability::MergeComparison;
use super::reachability::UnmergedBranchPaths;
use crate::constants::CONCURRENT_HOLDER_OBSERVATIONS;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::publication;

type SharedPaths = Arc<[Arc<ReservationScopePath>]>;

/// The paths from one successful comparison.
struct SavedMerge {
    settings:         MergeSettings,
    merge_comparison: MergeComparison,
    paths:            SharedPaths,
}

/// Older programs stored a separate path list in each answer.
#[derive(Clone, Deserialize, Serialize)]
struct OldMerge {
    settings:   MergeSettings,
    comparison: MergeComparison,
    paths:      Vec<ReservationScopePath>,
}

impl From<OldMerge> for SavedMerge {
    fn from(old: OldMerge) -> Self {
        Self {
            settings:         old.settings,
            merge_comparison: old.comparison,
            paths:            old.paths.into_iter().map(Arc::new).collect(),
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct SettingsNumber(usize);

#[derive(Clone, Copy, Deserialize, Serialize)]
struct PathNumber(usize);

#[derive(Clone, Copy, Deserialize, Serialize)]
struct ListNumber(usize);

#[derive(Deserialize, Serialize)]
struct Answer {
    settings:   SettingsNumber,
    comparison: MergeComparison,
    list:       ListNumber,
}

#[derive(Default, Deserialize, Serialize)]
struct MergeFile {
    settings: Vec<MergeSettings>,
    paths:    Vec<ReservationScopePath>,
    lists:    Vec<Vec<PathNumber>>,
    answers:  Vec<Answer>,
}

/// Check even the lists that no answer uses.
fn decode(file: MergeFile) -> Option<Vec<SavedMerge>> {
    let paths = file.paths.into_iter().map(Arc::new).collect::<Vec<_>>();
    let mut lists = Vec::with_capacity(file.lists.len());
    for row in file.lists {
        let list = row
            .into_iter()
            .map(|number| paths.get(number.0).cloned())
            .collect::<Option<SharedPaths>>()?;
        lists.push(list);
    }
    file.answers
        .into_iter()
        .map(|answer| {
            Some(SavedMerge {
                settings:         *file.settings.get(answer.settings.0)?,
                merge_comparison: answer.comparison,
                paths:            Arc::clone(lists.get(answer.list.0)?),
            })
        })
        .collect()
}

/// Count one comma for each entry. This reserves at most four extra bytes.
fn entry_bytes(entry: &impl Serialize) -> usize {
    serde_json::to_vec(entry).map_or(MAXIMUM_SAVED_BYTES, |bytes| bytes.len() + 1)
}

/// Add the newest answers first. Stop at the first answer that does not fit.
/// Only the last candidate can leave unused rows. Remove those rows before publication.
fn encode(merges: &[SavedMerge]) -> MergeFile {
    let mut file = MergeFile::default();
    let mut bytes = entry_bytes(&file) - 1;
    let mut settings = HashMap::new();
    let mut paths = HashMap::new();
    let mut lists = HashMap::new();
    let mut allocations = HashMap::new();
    for merge in merges.iter().rev().take(MAXIMUM_SAVED_MERGES) {
        let previous = (file.settings.len(), file.paths.len(), file.lists.len());
        let setting = settings.entry(merge.settings).or_insert_with(|| {
            let number = SettingsNumber(file.settings.len());
            bytes += entry_bytes(&merge.settings);
            file.settings.push(merge.settings);
            number
        });
        // Each merge keeps its list alive until encoding ends.
        let list = allocations
            .entry(Arc::as_ptr(&merge.paths))
            .or_insert_with(|| {
                *lists.entry(merge.paths.as_ref()).or_insert_with(|| {
                    let number = ListNumber(file.lists.len());
                    let row = merge
                        .paths
                        .iter()
                        .map(|path| {
                            let path = path.as_ref();
                            *paths.entry(path).or_insert_with(|| {
                                let index = PathNumber(file.paths.len());
                                bytes += entry_bytes(path);
                                file.paths.push(path.clone());
                                index
                            })
                        })
                        .collect::<Vec<_>>();
                    bytes += entry_bytes(&row);
                    file.lists.push(row);
                    number
                })
            });
        let answer = Answer {
            settings:   *setting,
            comparison: merge.merge_comparison.clone(),
            list:       *list,
        };
        bytes += entry_bytes(&answer);
        if bytes > MAXIMUM_SAVED_BYTES {
            file.settings.truncate(previous.0);
            file.paths.truncate(previous.1);
            file.lists.truncate(previous.2);
            break;
        }
        file.answers.push(answer);
    }
    file.answers.reverse();
    file
}

/// A JSON byte needs at most six bytes after escaping. Reserve 24 bytes per path for quotes,
/// separators and its number. The header, digest and three commit IDs fit in 1 KiB.
/// Only an answer near the limit needs a separate encoding.
fn fits_alone(merge: &SavedMerge) -> bool {
    let bound = merge
        .paths
        .iter()
        .fold(1024, |bytes, path| bytes + 24 + 6 * path.as_str().len());
    bound <= MAXIMUM_SAVED_BYTES || !encode(std::slice::from_ref(merge)).answers.is_empty()
}

type MergeIndex = HashMap<(MergeSettings, MergeComparison), usize>;

fn merge_index(merges: &[SavedMerge]) -> MergeIndex {
    let mut index = MergeIndex::with_capacity(merges.len());
    for (number, merge) in merges.iter().enumerate() {
        index
            .entry((merge.settings, merge.merge_comparison.clone()))
            .or_insert(number);
    }
    index
}

/// What one operation knows about the saved merges.
#[derive(Default)]
struct OperationMerges {
    /// The file as the first question found it.
    saved:         Option<Vec<SavedMerge>>,
    index:         MergeIndex,
    /// The comparisons of this operation and their checkouts.
    added:         Vec<(PathBuf, SavedMerge)>,
    /// The commits that this operation compared merges with.
    used_compared: HashSet<GitObjectId>,
}

impl OperationMerges {
    fn known_paths(
        &mut self,
        file: &Path,
        settings: MergeSettings,
        merge_comparison: &MergeComparison,
    ) -> Option<SharedPaths> {
        self.used_compared.insert(merge_comparison.compared.clone());
        let saved = self.saved.get_or_insert_with(|| {
            let merges = read_saved(file);
            self.index = merge_index(&merges);
            merges
        });
        self.index
            .get(&(settings, merge_comparison.clone()))
            .map(|number| &saved[*number])
            .or_else(|| {
                self.added.iter().map(|(_, merge)| merge).find(|merge| {
                    merge.settings == settings && merge.merge_comparison == *merge_comparison
                })
            })
            .map(|merge| Arc::clone(&merge.paths))
    }
}

/// The settings of one checkout, read one time.
type SettingsCell = Arc<OnceLock<Result<MergeSettings, UncertainSetting>>>;

/// The saved merges that one operation reads, and the merges that it adds.
///
/// The operation writes the file one time, when the last user of its observations ends.
pub(super) struct SavedMerges {
    file:             PathBuf,
    operation_merges: Mutex<OperationMerges>,
    /// Each checkout has its own [`SettingsCell`], so a slow read of one does not stop another.
    settings:         Mutex<HashMap<PathBuf, SettingsCell>>,
}

impl SavedMerges {
    pub(super) fn new(ledger_directory: &Path) -> Self {
        Self {
            file:             ledger_directory.join(SAVED_MERGES_FILE),
            operation_merges: Mutex::default(),
            settings:         Mutex::default(),
        }
    }

    /// Return the saved paths or save a successful answer from a history check or a merge.
    ///
    /// A merge process reads the settings one time, when it starts. Each merge in a checkout comes
    /// through this function, so the settings of the key are read before that process starts.
    pub(super) fn paths(
        &self,
        checkout: &Path,
        merge_comparison: &MergeComparison,
        compare: impl FnOnce() -> Result<UnmergedBranchPaths, GitError>,
    ) -> Result<UnmergedBranchPaths, GitError> {
        let Ok(settings) = self.settings(checkout, MergeSettings::present) else {
            return compare();
        };
        if let Some(paths) = self.known_paths(settings, merge_comparison) {
            return Ok(UnmergedBranchPaths {
                paths:       paths.iter().map(|path| path.as_ref().clone()).collect(),
                git_queries: 0,
            });
        }
        let answer = compare()?;
        self.operation_merges().added.push((
            checkout.to_owned(),
            SavedMerge {
                settings,
                merge_comparison: merge_comparison.clone(),
                paths: answer.paths.iter().cloned().map(Arc::new).collect(),
            },
        ));
        Ok(answer)
    }

    /// Whether the paths of this comparison are known without a merge.
    pub(super) fn contains(&self, checkout: &Path, merge_comparison: &MergeComparison) -> bool {
        self.settings(checkout, MergeSettings::present)
            .is_ok_and(|settings| self.known_paths(settings, merge_comparison).is_some())
    }

    fn known_paths(
        &self,
        settings: MergeSettings,
        merge_comparison: &MergeComparison,
    ) -> Option<SharedPaths> {
        self.operation_merges()
            .known_paths(&self.file, settings, merge_comparison)
    }

    fn operation_merges(&self) -> MutexGuard<'_, OperationMerges> {
        self.operation_merges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The lock of the `SavedMerges::settings` map ends before `read` starts.
    pub(super) fn settings(
        &self,
        checkout: &Path,
        read: impl FnOnce(&Path) -> Result<MergeSettings, UncertainSetting>,
    ) -> Result<MergeSettings, UncertainSetting> {
        let settings_cell = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(checkout.to_owned())
            .or_default()
            .clone();
        *settings_cell.get_or_init(|| read(checkout))
    }

    /// Read each checkout with new answers once more. Keep the order of the added answers.
    fn save_certain(&self, read: impl Fn(&Path) -> Result<MergeSettings, UncertainSetting> + Sync) {
        let OperationMerges {
            mut added,
            saved,
            used_compared,
            ..
        } = std::mem::take(&mut *self.operation_merges());
        let settings = current_settings(&added, read);
        added.retain(|(checkout, merge)| settings.get(checkout) == Some(&merge.settings));
        if !added.is_empty() {
            let certain = added.into_iter().map(|(_, merge)| merge).collect();
            save(
                &self.file,
                certain,
                &used_compared,
                saved.unwrap_or_default(),
            );
        }
    }
}

impl Drop for SavedMerges {
    fn drop(&mut self) { self.save_certain(MergeSettings::present); }
}

/// The queue lock ends before each read. Only workers that finish return their answers.
fn current_settings(
    added: &[(PathBuf, SavedMerge)],
    read: impl Fn(&Path) -> Result<MergeSettings, UncertainSetting> + Sync,
) -> HashMap<PathBuf, MergeSettings> {
    let checkouts = added
        .iter()
        .map(|(checkout, _)| checkout.as_path())
        .collect::<HashSet<_>>();
    let workers = checkouts.len().min(CONCURRENT_HOLDER_OBSERVATIONS);
    let mut settings = HashMap::with_capacity(checkouts.len());
    let remaining = Mutex::new(checkouts.into_iter());
    let next = || {
        remaining
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next()
    };
    let observe = || {
        let mut answers = Vec::new();
        while let Some(checkout) = next() {
            if let Ok(value) = read(checkout) {
                answers.push((checkout.to_owned(), value));
            }
        }
        answers
    };
    if workers <= 1 {
        settings.extend(observe());
    } else {
        thread::scope(|scope| {
            let mut readers = Vec::with_capacity(workers);
            for _ in 0..workers {
                if let Ok(reader) = thread::Builder::new().spawn_scoped(scope, observe) {
                    readers.push(reader);
                }
            }
            for reader in readers {
                if let Ok(answers) = reader.join() {
                    settings.extend(answers);
                }
            }
        });
    }
    settings
}

/// Only a missing file permits a read of the old format.
fn read_saved(file: &Path) -> Vec<SavedMerge> {
    read_current(file, || {
        fs::read(file.with_file_name(OLD_SAVED_MERGES_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<OldMerge>>(&bytes).ok())
            .map_or_default(|old| {
                old.into_iter()
                    .map(SavedMerge::from)
                    .filter(fits_alone)
                    .collect()
            })
    })
}

fn read_current(file: &Path, missing: impl FnOnce() -> Vec<SavedMerge>) -> Vec<SavedMerge> {
    match fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .ok()
            .and_then(decode)
            .unwrap_or_default(),
        Err(error) if error.kind() == ErrorKind::NotFound => missing(),
        Err(_) => Vec::new(),
    }
}

/// Add merges to the file as it is now. A failure loses only saved answers: when two writers
/// replace the file at one moment, the merges of the first are absent.
///
/// The file order is the use order of the compared commits. The merges for a commit that no writer
/// used for the longest time leave first. Each complete check uses the present target, so the
/// merges into it stay.
fn save(
    file: &Path,
    mut added: Vec<SavedMerge>,
    used_compared: &HashSet<GitObjectId>,
    initial: Vec<SavedMerge>,
) {
    added.retain(fits_alone);
    if added.is_empty() {
        return;
    }
    let mut merges = read_current(file, || initial);
    let replacements = added
        .iter()
        .map(|merge| (merge.settings, &merge.merge_comparison))
        .collect::<HashSet<_>>();
    merges.retain(|saved| !replacements.contains(&(saved.settings, &saved.merge_comparison)));
    merges.sort_by_key(|merge| used_compared.contains(&merge.merge_comparison.compared));
    merges.extend(added);
    publication::publish_record(file, &encode(&merges));
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::error::Error;
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Barrier;
    use std::sync::mpsc;
    use std::time::Duration;
    use std::time::Instant;

    use serde_json::Value;

    use super::ListNumber;
    use super::MAXIMUM_SAVED_BYTES;
    use super::MAXIMUM_SAVED_MERGES;
    use super::MergeComparison;
    use super::MergeFile;
    use super::MergeSettings;
    use super::OLD_SAVED_MERGES_FILE;
    use super::OldMerge;
    use super::PathNumber;
    use super::SAVED_MERGES_FILE;
    use super::SavedMerge;
    use super::SavedMerges;
    use super::SettingsNumber;
    use super::UncertainSetting;
    use crate::git::MergePurpose;
    use crate::git::RepositorySnapshot;
    use crate::git::WarningHistory;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationScopePath;
    use crate::test_work::ReaderStart;
    use crate::test_work::WorkCounter;

    fn save(file: &Path, added: Vec<SavedMerge>, used: &HashSet<GitObjectId>) {
        super::save(file, added, used, Vec::new());
    }

    const FIRST_HEAD: usize = 1000;
    const HOLDERS: usize = 110;
    const OLD_TARGET: usize = 1;
    /// The longest wait for the settings of another checkout.
    const OTHER_READ_LIMIT: Duration = Duration::from_secs(5);
    const TARGET: usize = 2;
    const WRITER_PATH_LENGTH: usize = 1000;
    const WRITER_ROUNDS: usize = 40;

    /// A branch commit beside a trunk commit, in a repository with a ledger directory.
    struct Branches {
        repository: PatchEquivalenceFixture,
        trunk:      GitObjectId,
        head:       GitObjectId,
    }

    impl Branches {
        fn new() -> FixtureResult<Self> {
            let repository = PatchEquivalenceFixture::new()?;
            let base = repository.phase_start_head.clone();
            repository.write("branch.txt", "branch")?;
            let head = repository.commit("branch")?;
            repository.reset_to(&base)?;
            repository.write("trunk/file.txt", "trunk")?;
            let trunk = repository.commit("trunk")?;
            fs::create_dir_all(repository.root().join(".git/cargo-berth"))?;
            Ok(Self {
                repository,
                trunk,
                head,
            })
        }

        /// Merge the branch into the trunk, with one change that Git does not make.
        fn hand_merge(&self) -> FixtureResult<GitObjectId> {
            let head = self.head.to_string();
            self.repository
                .git(&["merge", "--no-ff", "--no-commit", &head])?;
            self.repository.write("hand.txt", "hand")?;
            self.repository.commit("merge with a hand change")
        }

        fn saved_file(&self) -> PathBuf {
            self.repository
                .root()
                .join(".git/cargo-berth")
                .join(SAVED_MERGES_FILE)
        }

        /// Read one pair as a new call does, and return the merge processes that it started.
        fn starts(
            &self,
            trunk: &GitObjectId,
            head: &GitObjectId,
            expected: &[&str],
        ) -> FixtureResult<u64> {
            let root = self.repository.root();
            let (paths, starts) = RepositorySnapshot::discover(root)?.unmerged_branch_paths(
                root,
                trunk,
                head,
                MergePurpose::HolderFiles,
            )?;
            assert_eq!(paths, scope_paths(expected)?);
            Ok(starts)
        }

        fn branch_starts(&self) -> FixtureResult<u64> {
            self.starts(&self.trunk, &self.head, &["branch.txt"])
        }
    }

    fn scope_paths(paths: &[&str]) -> Result<Vec<ReservationScopePath>, Box<dyn Error>> {
        paths.iter().map(|path| Ok(path.parse()?)).collect()
    }

    #[test]
    fn a_later_call_skips_history_only_for_an_orphan_in_the_target() -> FixtureResult {
        let branches = Branches::new()?;
        let repository = &branches.repository;
        let head = &repository.phase_start_head;
        assert_eq!(branches.starts(&branches.trunk, head, &[])?, 0);
        assert!(!branches.saved_file().try_exists()?);

        let check = |target: &GitObjectId, reads: usize| -> FixtureResult {
            let work = WorkCounter::start();
            let snapshot = RepositorySnapshot::discover(repository.root())?;
            let (paths, queries) = snapshot.unmerged_orphan_paths(target, head)?;
            assert_eq!(paths, Vec::<ReservationScopePath>::new());
            assert_eq!(queries, 0);
            assert_eq!(work.finish().history_reads, reads);
            Ok(())
        };
        check(&branches.trunk, 1)?;
        check(&branches.trunk, 0)?;
        repository.write("moved.txt", "moved")?;
        check(&repository.commit("move target")?, 1)
    }

    #[test]
    fn a_saved_warning_comparison_skips_the_second_history_read() -> FixtureResult {
        let branches = Branches::new()?;
        let root = branches.repository.root();
        let target = &branches.repository.phase_start_head;
        for reads in [1, 0] {
            let snapshot = RepositorySnapshot::discover(root)?;
            let history = WarningHistory::new(root);
            let work = WorkCounter::start();
            let paths = snapshot.uncovered_paths(&branches.trunk, target, || {
                history.contains(&branches.trunk, target)
            })?;
            assert_eq!(paths, Vec::<ReservationScopePath>::new());
            assert_eq!(work.finish().history_reads, reads);
        }
        Ok(())
    }

    #[test]
    fn a_later_call_merges_only_a_new_pair() -> FixtureResult {
        let branches = Branches::new()?;
        assert_eq!(branches.branch_starts()?, 1);
        assert_eq!(
            branches.branch_starts()?,
            0,
            "the second call has the answer"
        );

        let repository = &branches.repository;
        repository.write("moved.txt", "moved")?;
        let moved_trunk = repository.commit("moved trunk")?;
        assert_eq!(
            branches.starts(&moved_trunk, &branches.head, &["branch.txt"])?,
            1
        );

        repository.reset_to(&branches.head)?;
        repository.write("second.txt", "second")?;
        let new_head = repository.commit("new head")?;
        let both = ["branch.txt", "second.txt"];
        assert_eq!(branches.starts(&branches.trunk, &new_head, &both)?, 1);
        assert_eq!(branches.starts(&branches.trunk, &new_head, &both)?, 0);
        Ok(())
    }

    #[test]
    fn a_later_call_uses_the_saved_answer_for_a_merge_commit() -> FixtureResult {
        let branches = Branches::new()?;
        let merge = branches.hand_merge()?;
        let hand_merged = || {
            RepositorySnapshot::discover(branches.repository.root())?
                .hand_merged_paths(&merge, [&branches.trunk, &branches.head])
                .map_err(Box::<dyn Error>::from)
        };
        assert_eq!(hand_merged()?, scope_paths(&["hand.txt"])?);

        // A changed answer in the file shows that the next call reads it.
        let mut saved = super::read_saved(&branches.saved_file());
        assert_eq!(saved.len(), 1);
        saved[0].paths = scope_paths(&["saved.txt"])?
            .into_iter()
            .map(Arc::new)
            .collect();
        fs::write(
            branches.saved_file(),
            serde_json::to_vec(&super::encode(&saved))?,
        )?;
        assert_eq!(hand_merged()?, scope_paths(&["saved.txt"])?);
        Ok(())
    }

    #[test]
    fn a_changed_setting_merges_again() -> FixtureResult {
        let branches = Branches::new()?;
        let root = branches.repository.root();
        assert_eq!(branches.branch_starts()?, 1);
        for arguments in [
            ["config", "merge.renames", "false"],
            ["config", "diff.renameLimit", "7"],
            ["config", "core.bigFileThreshold", "1m"],
        ] {
            branches.repository.git(&arguments)?;
            assert_eq!(branches.branch_starts()?, 1, "{arguments:?}");
            assert_eq!(branches.branch_starts()?, 0, "{arguments:?}");
        }
        for file in [
            ".gitattributes",
            "trunk/.gitattributes",
            ".git/info/attributes",
        ] {
            let file = root.join(file);
            if let Some(directory) = file.parent() {
                fs::create_dir_all(directory)?;
            }
            for attributes in ["*.txt merge=union\n", "*.txt binary\n"] {
                fs::write(&file, attributes)?;
                assert_eq!(branches.branch_starts()?, 1, "{}", file.display());
                assert_eq!(branches.branch_starts()?, 0, "{}", file.display());
            }
        }
        branches
            .repository
            .git(&["config", "branch.other.merge", "refs/heads/main"])?;
        assert_eq!(
            branches.branch_starts()?,
            0,
            "a branch record is no setting"
        );
        Ok(())
    }

    #[test]
    fn a_slow_read_of_one_checkout_does_not_stop_another() -> FixtureResult {
        let slow = MergeSettings([1; 32]);
        let other = MergeSettings([2; 32]);
        let directory = tempfile::tempdir()?;
        let saved_merges = &SavedMerges::new(directory.path());
        let (completed, completions) = mpsc::channel();
        std::thread::scope(|scope| {
            let read = saved_merges.settings(Path::new("/slow"), |_| {
                scope.spawn(move || {
                    completed.send(saved_merges.settings(Path::new("/other"), |_| Ok(other)))
                });
                let answer = completions.recv_timeout(OTHER_READ_LIMIT);
                assert_eq!(answer, Ok(Ok(other)), "the other read waited");
                Ok(slow)
            });
            assert_eq!(read, Ok(slow));
        });
        assert_eq!(
            saved_merges.settings(Path::new("/slow"), |_| Err(UncertainSetting)),
            Ok(slow),
            "one read for each checkout"
        );
        Ok(())
    }

    fn two_checkouts(directory: &Path) -> FixtureResult<SavedMerges> {
        let saved = SavedMerges::new(directory);
        saved.operation_merges().added = vec![
            (directory.join("first"), merge(OLD_TARGET, FIRST_HEAD, 1)?),
            (directory.join("second"), merge(TARGET, FIRST_HEAD, 1)?),
        ];
        Ok(saved)
    }

    #[test]
    fn only_the_checkout_with_unchanged_settings_saves_its_answer() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let saved = two_checkouts(directory.path())?;
        saved.save_certain(|checkout| {
            Ok(if checkout.ends_with("first") {
                MergeSettings([1; 32])
            } else {
                MergeSettings([0; 32])
            })
        });
        assert_eq!(heads_into(&saved.file, OLD_TARGET)?, 0);
        assert_eq!(heads_into(&saved.file, TARGET)?, 1);
        Ok(())
    }

    #[test]
    fn second_settings_reads_run_together() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let saved = two_checkouts(directory.path())?;
        let start = ReaderStart::new(2);
        saved.save_certain(|_| {
            start.wait();
            Ok(MergeSettings([0; 32]))
        });
        assert_eq!(super::read_saved(&saved.file).len(), 2);
        Ok(())
    }

    #[test]
    fn a_setting_change_after_the_first_merge_of_a_call_saves_nothing() -> FixtureResult {
        let branches = Branches::new()?;
        let root = branches.repository.root();
        let merge = branches.hand_merge()?;
        let call = RepositorySnapshot::discover(root)?;
        call.hand_merged_paths(&merge, [&branches.trunk, &branches.head])?;
        // The merge process of this call keeps the old setting.
        branches
            .repository
            .git(&["config", "merge.renames", "false"])?;
        call.unmerged_branch_paths(
            root,
            &branches.trunk,
            &branches.head,
            MergePurpose::HolderFiles,
        )?;
        drop(call);
        assert!(!branches.saved_file().exists());
        assert_eq!(branches.branch_starts()?, 1);
        Ok(())
    }

    #[test]
    fn a_setting_without_a_certain_value_saves_no_answer() -> FixtureResult {
        type Setting = fn(&Branches) -> io::Result<()>;
        let settings: [(&str, Setting); 8] = [
            ("merge driver", |branches| {
                branches
                    .repository
                    .git(&["config", "merge.program.driver", "true"])
            }),
            ("attributes file", |branches| {
                branches
                    .repository
                    .git(&["config", "core.attributesFile", "/dev/null"])
            }),
            ("attributes commit", |branches| {
                branches.repository.git(&["config", "attr.tree", "HEAD"])
            }),
            ("filter programs", |branches| {
                branches
                    .repository
                    .git(&["config", "merge.renormalize", "true"])
            }),
            ("shallow", |branches| {
                let base = &branches.repository.phase_start_head;
                branches
                    .repository
                    .write(".git/shallow", &format!("{base}\n"))
            }),
            ("grafts", |branches| {
                branches.repository.write(".git/info/grafts", "")
            }),
            ("replaced commit", |branches| {
                let replaced = format!("refs/replace/{UNAVAILABLE_OBJECT_ID}");
                branches
                    .repository
                    .git(&["update-ref", &replaced, &branches.trunk.to_string()])
            }),
            ("submodule", |branches| {
                let entry = format!("160000,{},submodule", branches.trunk);
                branches
                    .repository
                    .git(&["update-index", "--add", "--cacheinfo", &entry])
            }),
        ];
        for (name, set) in settings {
            let branches = Branches::new()?;
            set(&branches)?;
            // A repository with a replaced commit also compares the trees with Git.
            let queries = branches.branch_starts()?;
            assert_ne!(queries, 0, "{name}");
            assert_eq!(branches.branch_starts()?, queries, "{name}");
            assert!(!branches.saved_file().exists(), "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_damaged_file_gives_the_answer_of_git() -> FixtureResult {
        let branches = Branches::new()?;
        assert_eq!(branches.branch_starts()?, 1);
        let complete = fs::read(branches.saved_file())?;
        for damaged in [&complete[..complete.len() / 2], b"[{}]", b"\xff", b""] {
            fs::write(branches.saved_file(), damaged)?;
            assert_eq!(branches.branch_starts()?, 1);
            assert_eq!(
                branches.branch_starts()?,
                0,
                "the next answer replaces the file"
            );
        }
        Ok(())
    }

    #[test]
    fn a_failed_merge_and_a_failed_write_save_nothing() -> FixtureResult {
        let branches = Branches::new()?;
        let root = branches.repository.root();
        assert!(
            RepositorySnapshot::discover(root)?
                .unmerged_branch_paths(
                    root,
                    &branches.trunk,
                    &UNAVAILABLE_OBJECT_ID.parse()?,
                    MergePurpose::HolderFiles
                )
                .is_err()
        );
        assert!(!branches.saved_file().exists());

        // A directory at the name of the file makes the read and the rename fail.
        fs::create_dir(branches.saved_file())?;
        assert_eq!(branches.branch_starts()?, 1);
        assert_eq!(branches.branch_starts()?, 1);
        let names = fs::read_dir(root.join(".git/cargo-berth"))?.count();
        assert_eq!(names, 1, "a failed write leaves no temporary file");
        Ok(())
    }

    /// A merge of a numbered head into a numbered trunk, with one path of this length.
    fn merge(trunk: usize, head: usize, path_length: usize) -> FixtureResult<SavedMerge> {
        Ok(old_merge(trunk, head, path_length)?.into())
    }

    fn old_merge(trunk: usize, head: usize, path_length: usize) -> FixtureResult<OldMerge> {
        Ok(OldMerge {
            settings:   MergeSettings([0; 32]),
            comparison: MergeComparison::into_trunk(&commit(trunk)?, &commit(head)?),
            paths:      vec!["p".repeat(path_length).parse()?],
        })
    }

    fn commit(number: usize) -> FixtureResult<GitObjectId> { Ok(format!("{number:040x}").parse()?) }

    fn heads_into(file: &Path, trunk: usize) -> FixtureResult<usize> {
        let trunk = commit(trunk)?;
        Ok(super::read_saved(file)
            .iter()
            .filter(|merge| merge.merge_comparison.compared == trunk)
            .count())
    }

    #[test]
    fn the_trunk_and_two_heads_share_long_paths() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        let paths = (0..40)
            .map(|number| Ok(format!("{}/{number}", "p".repeat(160)).parse()?))
            .collect::<FixtureResult<Vec<ReservationScopePath>>>()?;
        for (target, count) in [(TARGET, HOLDERS), (10, 57), (11, 57)] {
            let merges = (FIRST_HEAD..FIRST_HEAD + count)
                .map(|head| {
                    let mut answer = merge(target, head, 1)?;
                    answer.paths = paths.iter().cloned().map(Arc::new).collect();
                    Ok(answer)
                })
                .collect::<FixtureResult<Vec<_>>>()?;
            save(
                &file,
                merges,
                &HashSet::from([commit(TARGET)?, commit(target)?]),
            );
        }
        assert_eq!(heads_into(&file, TARGET)?, HOLDERS);
        assert_eq!(heads_into(&file, 10)?, 57);
        assert_eq!(heads_into(&file, 11)?, 57);
        assert!(size(&file)? < MAXIMUM_SAVED_BYTES);
        let bytes = fs::read(file)?;
        let record: MergeFile = serde_json::from_slice(&bytes)?;
        assert_eq!(record.paths, paths);
        assert_eq!(record.settings.len(), 1);
        assert_eq!(record.lists.len(), 1);
        let mut saved = super::decode(record).ok_or("invalid number")?;
        assert!(
            saved
                .iter()
                .all(|answer| Arc::ptr_eq(&answer.paths, &saved[0].paths))
        );
        assert_eq!(serde_json::to_vec(&super::encode(&saved))?, bytes);
        saved[0].paths = Arc::from(&saved[1].paths[..1]);
        saved[2].paths = Arc::clone(&saved[0].paths);
        let distinct = super::decode(super::encode(&saved)).ok_or("invalid number")?;
        assert!(
            distinct
                .iter()
                .zip(&saved)
                .all(|(decoded, answer)| decoded.paths == answer.paths)
        );
        assert!(Arc::ptr_eq(&distinct[0].paths[0], &distinct[1].paths[0]));
        Ok(())
    }

    #[test]
    fn the_first_save_keeps_old_answers_and_separates_the_writers() -> FixtureResult {
        let branches = Branches::new()?;
        let file = branches.saved_file();
        let old = file.with_file_name("merge-answers.json");
        let settings = MergeSettings::present(branches.repository.root())
            .map_err(|_| "settings")?
            .0;
        let answer = |trunk: &GitObjectId| {
            serde_json::json!({
                "settings": settings,
                "comparison": {"compared": trunk.to_string(), "ours": trunk.to_string(),
                               "theirs": branches.head.to_string()},
                "paths": ["branch.txt"]
            })
        };
        let original = serde_json::to_vec(&[answer(&branches.trunk)])?;
        fs::write(&old, &original)?;
        assert_eq!(branches.branch_starts()?, 0);
        assert!(!file.try_exists()?);
        branches.repository.write("moved.txt", "moved")?;
        let moved = branches.repository.commit("moved")?;
        let new_pair = || branches.starts(&moved, &branches.head, &["branch.txt"]);
        assert_eq!(new_pair()?, 1);
        assert_eq!(fs::read(&old)?, original);
        let current = fs::read(&file)?;
        assert_eq!(super::read_saved(&file).len(), 2);

        // The old reader must repeat the merge for the new pair.
        let rows: Vec<Value> = serde_json::from_slice(&fs::read(&old)?)?;
        let next = answer(&moved);
        assert!(
            !rows.iter().any(|row| row["settings"] == next["settings"]
                && row["comparison"] == next["comparison"])
        );
        branches.repository.git(&[
            "merge-tree",
            "--write-tree",
            &moved.to_string(),
            &branches.head.to_string(),
        ])?;
        fs::write(&old, serde_json::to_vec(&[next])?)?;
        assert_eq!(fs::read(&file)?, current);
        assert_eq!(branches.branch_starts()?, 0);
        assert_eq!(new_pair()?, 0);
        assert_eq!(super::read_saved(&file).len(), 2);
        Ok(())
    }

    #[test]
    fn an_oversized_import_keeps_the_small_answers() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        let mut large = old_merge(2, 3, 1)?;
        large.paths = (0..20_000)
            .map(|number| format!("{number:047}").parse::<ReservationScopePath>())
            .collect::<Result<_, _>>()?;
        let old = serde_json::to_vec(&[old_merge(1, 2, 1)?, large, old_merge(1, 3, 1)?])?;
        assert!(old.len() < MAXIMUM_SAVED_BYTES);
        fs::write(file.with_file_name("merge-answers.json"), old)?;
        let initial = super::read_saved(&file);
        super::save(&file, vec![merge(3, 4, 1)?], &HashSet::new(), initial);
        assert_eq!(heads_into(&file, 1)?, 2);
        assert_eq!(heads_into(&file, 2)?, 0);
        assert_eq!(heads_into(&file, 3)?, 1);
        Ok(())
    }

    #[test]
    fn a_bad_number_discards_all_answers_until_the_next_save() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        let answers = [old_merge(1, 1, 1)?, old_merge(2, 2, 2)?];
        fs::write(
            file.with_file_name(OLD_SAVED_MERGES_FILE),
            serde_json::to_vec(&answers)?,
        )?;
        let answers = answers.map(SavedMerge::from);
        for table in ["settings", "paths", "lists"] {
            let mut record = super::encode(&answers);
            match table {
                "settings" => {
                    record.answers[1].settings = SettingsNumber(record.settings.len());
                },
                "paths" => record.lists[0][0] = PathNumber(record.paths.len()),
                _ => record.answers[1].list = ListNumber(record.lists.len()),
            }
            fs::write(&file, serde_json::to_vec(&record)?)?;
            assert_eq!(super::read_saved(&file).len(), 0, "{table}");
            save(&file, vec![merge(3, 3, 3)?], &HashSet::new());
            assert_eq!(heads_into(&file, 3)?, 1);
            assert_eq!(super::read_saved(&file).len(), 1);
        }
        Ok(())
    }

    #[test]
    fn eviction_preserves_each_answer_and_its_order() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        let half = MAXIMUM_SAVED_BYTES / 2;
        let mut answers = [
            merge(1, 10, half + 1)?,
            merge(1, 11, half)?,
            merge(1, 12, 1)?,
            merge(1, 13, half)?,
            merge(1, 14, 1)?,
        ];
        for index in [0, 2, 3] {
            answers[index].settings = MergeSettings([1; 32]);
        }

        let record = super::encode(&answers);
        assert_eq!(record.lists.len(), 2);
        assert_eq!(record.paths.len(), 2);
        fs::write(&file, serde_json::to_vec(&record)?)?;
        let saved = super::read_saved(&file);
        let kept = &answers[1..];
        assert_eq!(saved.len(), kept.len());
        for (actual, expected) in saved.iter().zip(kept) {
            assert_eq!(actual.settings, expected.settings);
            assert!(actual.merge_comparison == expected.merge_comparison);
            assert_eq!(actual.paths, expected.paths);
        }
        Ok(())
    }

    #[test]
    #[ignore = "Set BERTH_OLD_MERGES to the old file for the timing run"]
    fn measure_saved_merges() -> FixtureResult {
        fn median(mut operation: impl FnMut() -> FixtureResult) -> FixtureResult<Duration> {
            let mut samples = Vec::new();
            for _ in 0..50 {
                let start = Instant::now();
                operation()?;
                samples.push(start.elapsed());
            }
            samples.sort_unstable();
            Ok((samples[24] + samples[25]) / 2)
        }

        let source = PathBuf::from(std::env::var_os("BERTH_OLD_MERGES").ok_or("missing path")?);
        let original: Vec<OldMerge> = serde_json::from_slice(&fs::read(&source)?)?;
        let answers = original
            .iter()
            .cloned()
            .map(SavedMerge::from)
            .collect::<Vec<_>>();
        let directory = tempfile::tempdir_in(source.parent().ok_or("missing directory")?)?;
        let file = directory.path().join("answers");
        let temporary = directory.path().join("temporary");
        let measure =
            |old: bool, input: &[SavedMerge], kept: usize| -> FixtureResult<(Duration, Duration)> {
                let write = median(|| {
                    let bytes = if old {
                        serde_json::to_vec(&original)?
                    } else {
                        serde_json::to_vec(&super::encode(input))?
                    };
                    fs::write(&temporary, bytes)?;
                    fs::rename(&temporary, &file)?;
                    Ok(())
                })?;
                let read = median(|| {
                    let bytes = fs::read(&file)?;
                    if old {
                        let saved: Vec<OldMerge> = serde_json::from_slice(&bytes)?;
                        assert_eq!(saved.len(), kept);
                    } else {
                        let saved = super::decode(serde_json::from_slice(&bytes)?)
                            .ok_or("invalid number")?;
                        assert_eq!(saved.len(), kept);
                        std::hint::black_box(super::merge_index(&saved));
                    }
                    Ok(())
                })?;
                Ok((read, write))
            };
        for old in [true, false] {
            let (read, write) = measure(old, &answers, answers.len())?;
            let format = if old { "old" } else { "new" };
            println!("{format} read {read:?}, write {write:?}");
        }

        // One extra answer guarantees eviction even if the byte limit permits all the rows.
        let mut full = Vec::with_capacity(MAXIMUM_SAVED_MERGES + 1);
        for (number, answer) in answers
            .iter()
            .cycle()
            .take(MAXIMUM_SAVED_MERGES + 1)
            .enumerate()
        {
            let mut comparison = answer.merge_comparison.clone();
            comparison.compared = commit(FIRST_HEAD + number)?;
            full.push(SavedMerge {
                settings:         answer.settings,
                merge_comparison: comparison,
                paths:            Arc::clone(&answer.paths),
            });
        }
        let kept = super::encode(&full).answers.len();
        assert!(kept > 0 && kept < full.len());
        let (read, write) = measure(false, &full, kept)?;
        let bytes = size(&file)?;
        println!("full {kept} answers, {bytes} bytes, read {read:?}, write {write:?}");
        Ok(())
    }

    #[test]
    fn the_merges_into_the_present_target_stay() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        for target in [OLD_TARGET, TARGET] {
            let merges = (FIRST_HEAD..FIRST_HEAD + HOLDERS)
                .map(|head| merge(target, head, 1))
                .collect::<FixtureResult<Vec<_>>>()?;
            save(&file, merges, &HashSet::from([commit(target)?]));
        }
        // Each complete check uses the target and compares its own worktree with other worktrees.
        for acting in 10..15 {
            let merges = (FIRST_HEAD..FIRST_HEAD + MAXIMUM_SAVED_MERGES / 4)
                .map(|head| merge(acting, head, 1))
                .collect::<FixtureResult<Vec<_>>>()?;
            save(
                &file,
                merges,
                &HashSet::from([commit(TARGET)?, commit(acting)?]),
            );
            assert_eq!(heads_into(&file, TARGET)?, HOLDERS);
        }
        assert_eq!(heads_into(&file, OLD_TARGET)?, 0);
        assert_eq!(super::read_saved(&file).len(), MAXIMUM_SAVED_MERGES);
        Ok(())
    }

    #[test]
    fn the_file_stays_within_both_limits() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        let used = HashSet::new();
        let full = (0..MAXIMUM_SAVED_MERGES)
            .map(|head| merge(1, head, 1))
            .collect::<FixtureResult<Vec<_>>>()?;
        save(&file, full, &used);
        save(&file, vec![merge(1, MAXIMUM_SAVED_MERGES, 1)?], &used);
        let saved = fs::read(&file)?;
        assert_eq!(super::read_saved(&file).len(), MAXIMUM_SAVED_MERGES);
        assert!(
            super::read_saved(&file)[0].merge_comparison
                == MergeComparison::into_trunk(&commit(1)?, &commit(1)?)
        );

        save(&file, vec![merge(2, 1, MAXIMUM_SAVED_BYTES)?], &used);
        assert_eq!(fs::read(&file)?, saved, "one large answer removes nothing");
        for (head, large_place) in [(1, 0), (2, 1)] {
            let mut added = vec![merge(3, head, 1)?];
            added.insert(large_place, merge(2, 1, MAXIMUM_SAVED_BYTES)?);
            save(&file, added, &used);
            assert_eq!(super::read_saved(&file).len(), MAXIMUM_SAVED_MERGES);
            assert_eq!(heads_into(&file, 2)?, 0, "the large answer is not saved");
            assert_eq!(heads_into(&file, 3)?, head, "the small answer is saved");
        }

        let half = MAXIMUM_SAVED_BYTES / 2;
        save(&file, vec![merge(2, 1, half)?], &used);
        save(&file, vec![merge(2, 2, half + 1)?], &used);
        assert_eq!(
            super::read_saved(&file).len(),
            1,
            "two large answers are too many"
        );
        assert!(size(&file)? <= MAXIMUM_SAVED_BYTES);
        Ok(())
    }

    /// A writer shares only the file with another writer, so a thread shows the same as a process.
    #[test]
    fn two_writers_lose_at_most_one_answer_and_a_reader_sees_no_half_file() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        save(
            &file,
            vec![merge(1, 0, WRITER_PATH_LENGTH)?],
            &HashSet::new(),
        );
        for round in 1..=WRITER_ROUNDS {
            let before = super::read_saved(&file).len();
            let merges = [
                merge(1, 2 * round, WRITER_PATH_LENGTH)?,
                merge(1, 2 * round + 1, WRITER_PATH_LENGTH)?,
            ];
            let start = &Barrier::new(merges.len() + 1);
            let file = &file;
            std::thread::scope(|scope| {
                let writers = merges.map(|merge| {
                    scope.spawn(move || {
                        start.wait();
                        save(file, vec![merge], &HashSet::new());
                    })
                });
                start.wait();
                while writers.iter().any(|writer| !writer.is_finished()) {
                    assert!(
                        super::read_saved(file).len() >= before,
                        "an answer is absent"
                    );
                }
            });
            assert!(
                super::read_saved(file).len() > before,
                "both answers are absent"
            );
        }
        let names = fs::read_dir(directory.path())?.count();
        assert_eq!(names, 1, "each temporary file replaced the saved file");
        Ok(())
    }

    fn size(file: &Path) -> Result<usize, Box<dyn Error>> {
        Ok(usize::try_from(fs::metadata(file)?.len())?)
    }
}
