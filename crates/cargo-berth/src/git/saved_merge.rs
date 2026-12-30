//! [`SavedMerges`] saves merge results and orphan history answers beside the ledger.
//!
//! The commits of the [`MergeComparison`] and the [`MergeSettings`] decide the answer, so it stays
//! correct after the call that made it. If a setting has no cheap and certain value, the answer
//! applies only to the current call.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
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

/// The paths from one successful comparison.
#[derive(Clone, Deserialize, Serialize)]
struct SavedMerge {
    settings:         MergeSettings,
    #[serde(rename = "comparison")]
    merge_comparison: MergeComparison,
    paths:            Vec<ReservationScopePath>,
}

impl SavedMerge {
    fn answers(&self, settings: MergeSettings, merge_comparison: &MergeComparison) -> bool {
        self.settings == settings && self.merge_comparison == *merge_comparison
    }

    /// The bytes of this answer and its separator in the file. An answer that has no saved form is
    /// above the limit.
    fn saved_bytes(&self) -> usize {
        serde_json::to_vec(self).map_or(MAXIMUM_SAVED_BYTES, |bytes| bytes.len() + 1)
    }
}

/// What one operation knows about the saved merges.
#[derive(Default)]
struct OperationMerges {
    /// The file as the first question found it.
    saved:         Option<Vec<SavedMerge>>,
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
    ) -> Option<Vec<ReservationScopePath>> {
        self.used_compared.insert(merge_comparison.compared.clone());
        self.saved
            .get_or_insert_with(|| read_saved(file))
            .iter()
            .chain(self.added.iter().map(|(_, merge)| merge))
            .find(|merge| merge.answers(settings, merge_comparison))
            .map(|merge| merge.paths.clone())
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
                paths,
                git_queries: 0,
            });
        }
        let answer = compare()?;
        self.operation_merges().added.push((
            checkout.to_owned(),
            SavedMerge {
                settings,
                merge_comparison: merge_comparison.clone(),
                paths: answer.paths.clone(),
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
    ) -> Option<Vec<ReservationScopePath>> {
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
    fn save_certain(
        &mut self,
        read: impl Fn(&Path) -> Result<MergeSettings, UncertainSetting> + Sync,
    ) {
        let OperationMerges {
            mut added,
            used_compared,
            ..
        } = std::mem::take(&mut *self.operation_merges());
        let settings = current_settings(&added, read);
        added.retain(|(checkout, merge)| settings.get(checkout) == Some(&merge.settings));
        if !added.is_empty() {
            let certain = added.into_iter().map(|(_, merge)| merge).collect();
            save(&self.file, certain, &used_compared);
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

/// Read the saved merges. A file that is not readable or not valid has none.
fn read_saved(file: &Path) -> Vec<SavedMerge> {
    fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Add merges to the file as it is now. A failure loses only saved answers: when two writers
/// replace the file at one moment, the merges of the first are absent.
///
/// The file order is the use order of the compared commits. The merges for a commit that no writer
/// used for the longest time leave first. Each complete check uses the present target, so the
/// merges into it stay.
fn save(file: &Path, mut added: Vec<SavedMerge>, used_compared: &HashSet<GitObjectId>) {
    // One answer above the limit must not remove the others.
    added.retain(|merge| merge.saved_bytes() < MAXIMUM_SAVED_BYTES);
    if added.is_empty() {
        return;
    }
    let mut merges = read_saved(file);
    merges.retain(|saved| {
        !added
            .iter()
            .any(|merge| saved.answers(merge.settings, &merge.merge_comparison))
    });
    merges.sort_by_key(|merge| used_compared.contains(&merge.merge_comparison.compared));
    merges.extend(added);
    let mut bytes = 0;
    let kept = merges
        .iter()
        .rev()
        .take(MAXIMUM_SAVED_MERGES)
        .take_while(|merge| {
            bytes += merge.saved_bytes();
            bytes < MAXIMUM_SAVED_BYTES
        })
        .count();
    merges.drain(..merges.len() - kept);
    publication::publish_record(file, &merges);
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::error::Error;
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::Barrier;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::MAXIMUM_SAVED_BYTES;
    use super::MAXIMUM_SAVED_MERGES;
    use super::MergeComparison;
    use super::MergeSettings;
    use super::SAVED_MERGES_FILE;
    use super::SavedMerge;
    use super::SavedMerges;
    use super::UncertainSetting;
    use super::read_saved;
    use super::save;
    use crate::git::RepositorySnapshot;
    use crate::git::WarningHistory;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationScopePath;
    use crate::test_work::ReaderStart;
    use crate::test_work::WorkCounter;

    /// The checks of these worktrees fill the file more than one time.
    const ACTING: [usize; 5] = [10, 11, 12, 13, 14];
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
            let (paths, starts) =
                RepositorySnapshot::discover(root)?.unmerged_branch_paths(root, trunk, head)?;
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
        let mut saved = read_saved(&branches.saved_file());
        assert_eq!(saved.len(), 1);
        saved[0].paths = scope_paths(&["saved.txt"])?;
        fs::write(branches.saved_file(), serde_json::to_vec(&saved)?)?;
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
        let mut saved = two_checkouts(directory.path())?;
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
        let mut saved = two_checkouts(directory.path())?;
        let start = ReaderStart::new(2);
        saved.save_certain(|_| {
            start.wait();
            Ok(MergeSettings([0; 32]))
        });
        assert_eq!(read_saved(&saved.file).len(), 2);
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
        call.unmerged_branch_paths(root, &branches.trunk, &branches.head)?;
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
                .unmerged_branch_paths(root, &branches.trunk, &UNAVAILABLE_OBJECT_ID.parse()?)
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
        Ok(SavedMerge {
            settings:         MergeSettings([0; 32]),
            merge_comparison: MergeComparison::into_trunk(&commit(trunk)?, &commit(head)?),
            paths:            vec!["p".repeat(path_length).parse()?],
        })
    }

    fn commit(number: usize) -> FixtureResult<GitObjectId> { Ok(format!("{number:040x}").parse()?) }

    fn heads_into(file: &Path, trunk: usize) -> FixtureResult<usize> {
        let trunk = commit(trunk)?;
        Ok(read_saved(file)
            .iter()
            .filter(|merge| merge.merge_comparison.compared == trunk)
            .count())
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
        for acting in ACTING {
            let merges = (FIRST_HEAD..FIRST_HEAD + HOLDERS)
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
        assert_eq!(read_saved(&file).len(), MAXIMUM_SAVED_MERGES);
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
        assert_eq!(read_saved(&file).len(), MAXIMUM_SAVED_MERGES);
        assert!(
            read_saved(&file)[0].merge_comparison
                == MergeComparison::into_trunk(&commit(1)?, &commit(1)?)
        );

        save(&file, vec![merge(2, 1, MAXIMUM_SAVED_BYTES)?], &used);
        assert_eq!(fs::read(&file)?, saved, "one large answer removes nothing");
        for (head, large_place) in [(1, 0), (2, 1)] {
            let mut added = vec![merge(3, head, 1)?];
            added.insert(large_place, merge(2, 1, MAXIMUM_SAVED_BYTES)?);
            save(&file, added, &used);
            assert_eq!(read_saved(&file).len(), MAXIMUM_SAVED_MERGES);
            assert_eq!(heads_into(&file, 2)?, 0, "the large answer is not saved");
            assert_eq!(heads_into(&file, 3)?, head, "the small answer is saved");
        }

        let half = MAXIMUM_SAVED_BYTES / 2;
        save(&file, vec![merge(2, 1, half)?], &used);
        save(&file, vec![merge(2, 2, half)?], &used);
        assert_eq!(read_saved(&file).len(), 1, "two large answers are too many");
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
            let before = read_saved(&file).len();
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
                    assert!(read_saved(file).len() >= before, "an answer is absent");
                }
            });
            assert!(read_saved(file).len() > before, "both answers are absent");
        }
        let names = fs::read_dir(directory.path())?.count();
        assert_eq!(names, 1, "each temporary file replaced the saved file");
        Ok(())
    }

    fn size(file: &Path) -> Result<usize, Box<dyn Error>> {
        Ok(usize::try_from(fs::metadata(file)?.len())?)
    }
}
