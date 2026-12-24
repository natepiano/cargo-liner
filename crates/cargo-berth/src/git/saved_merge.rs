//! The paths of finished branch merges, saved beside the ledger for the next call.
//!
//! The commits of the [`MergeComparison`], the settings of the merge and the [`AnswerForm`] of this
//! program decide the answer, so it stays correct after the call that made it. [`MergeSettings`]
//! holds each input that can change the answer. If one of them has no cheap and certain value, the
//! answer comes from Git and is not saved.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::OnceLock;
use std::sync::PoisonError;

use gix::bstr::BString;
use gix::bstr::ByteSlice as _;
use gix::config::File;
use gix::index::entry::Mode;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest as _;
use sha2::Sha256;

use super::constants::ANSWER_VERSION;
use super::constants::ATTRIBUTES_FILE;
use super::constants::DEVELOPER_TOOLS_GIT;
use super::constants::GIT_ATTRIBUTES_FILE_KEY;
use super::constants::GIT_ATTRIBUTES_TREE_KEY;
use super::constants::GIT_BINARY;
use super::constants::GIT_MERGE_RENORMALIZE_KEY;
use super::constants::MAXIMUM_SAVED_BYTES;
use super::constants::MAXIMUM_SAVED_MERGES;
use super::constants::SAVED_MERGES_FILE;
use super::constants::SCRIPT_START;
use super::constants::UNCERTAIN_ENVIRONMENT;
use super::constants::UNRELATED_SECTIONS;
use super::error::GitError;
use super::reachability::BranchMergeSession;
use super::reachability::MergeComparison;
use super::reachability::UnmergedBranchPaths;
use super::read;
use super::read::RepositoryRead;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::publication;

/// One finished merge and the paths that it gave.
#[derive(Clone, Deserialize, Serialize)]
struct SavedMerge {
    settings:   MergeSettings,
    comparison: MergeComparison,
    paths:      Vec<ReservationScopePath>,
}

impl SavedMerge {
    fn answers(&self, settings: MergeSettings, comparison: &MergeComparison) -> bool {
        self.settings == settings && self.comparison == *comparison
    }

    /// The bytes of this answer and its separator in the file. An answer that has no saved form is
    /// above the limit.
    fn saved_bytes(&self) -> usize {
        serde_json::to_vec(self).map_or(MAXIMUM_SAVED_BYTES, |bytes| bytes.len() + 1)
    }
}

/// A digest of the [`AnswerForm`], the Git program, the configuration and the attributes that one
/// checkout merges with.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct MergeSettings([u8; 32]);

/// How one version of cargo-berth asks for a merge and reads the answer.
#[derive(Clone, Copy)]
struct AnswerForm {
    arguments: [&'static str; 6],
    version:   u32,
}

impl AnswerForm {
    const PRESENT: Self = Self {
        arguments: BranchMergeSession::MESSAGES.arguments(),
        version:   ANSWER_VERSION,
    };
}

/// The settings of one checkout, read one time.
type SettingsCell = Arc<OnceLock<Option<MergeSettings>>>;

/// The saved merges that one operation reads, and the merges that it adds.
///
/// The operation writes the file one time, when the last user of its observations ends.
pub(super) struct SavedMerges {
    file:     PathBuf,
    state:    Mutex<OperationMerges>,
    /// Each checkout has its own cell, so a slow read of one does not stop another.
    settings: Mutex<HashMap<PathBuf, SettingsCell>>,
}

/// What one operation knows about the saved merges.
#[derive(Default)]
struct OperationMerges {
    /// The file as the first question found it.
    saved:         Option<Vec<SavedMerge>>,
    /// The merges of this operation, each with the checkout that Git merged in.
    added:         Vec<(PathBuf, SavedMerge)>,
    /// The commits that this operation compared merges with.
    used_compared: HashSet<GitObjectId>,
}

impl OperationMerges {
    fn known_paths(
        &mut self,
        file: &Path,
        settings: MergeSettings,
        comparison: &MergeComparison,
    ) -> Option<Vec<ReservationScopePath>> {
        self.used_compared.insert(comparison.compared.clone());
        self.saved
            .get_or_insert_with(|| read_saved(file))
            .iter()
            .chain(self.added.iter().map(|(_, merge)| merge))
            .find(|merge| merge.answers(settings, comparison))
            .map(|merge| merge.paths.clone())
    }
}

impl SavedMerges {
    pub(super) fn new(ledger_directory: &Path) -> Self {
        Self {
            file:     ledger_directory.join(SAVED_MERGES_FILE),
            state:    Mutex::default(),
            settings: Mutex::default(),
        }
    }

    /// Give the saved paths of this comparison, or merge and keep the paths of a successful merge.
    ///
    /// A merge process reads the settings one time, when it starts. Each merge in a checkout comes
    /// through this function, so the settings of the key are read before that process starts.
    pub(super) fn paths(
        &self,
        checkout: &Path,
        comparison: &MergeComparison,
        merge: impl FnOnce() -> Result<UnmergedBranchPaths, GitError>,
    ) -> Result<UnmergedBranchPaths, GitError> {
        let Some(settings) = self.settings(checkout, MergeSettings::present) else {
            return merge();
        };
        if let Some(paths) = self.known_paths(settings, comparison) {
            return Ok(UnmergedBranchPaths {
                paths,
                git_queries: 0,
            });
        }
        let answer = merge()?;
        self.state().added.push((
            checkout.to_owned(),
            SavedMerge {
                settings,
                comparison: comparison.clone(),
                paths: answer.paths.clone(),
            },
        ));
        Ok(answer)
    }

    /// Whether the paths of this comparison are known without a merge.
    pub(super) fn contains(&self, checkout: &Path, comparison: &MergeComparison) -> bool {
        self.settings(checkout, MergeSettings::present)
            .is_some_and(|settings| self.known_paths(settings, comparison).is_some())
    }

    fn known_paths(
        &self,
        settings: MergeSettings,
        comparison: &MergeComparison,
    ) -> Option<Vec<ReservationScopePath>> {
        self.state().known_paths(&self.file, settings, comparison)
    }

    fn state(&self) -> MutexGuard<'_, OperationMerges> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lock of the map ends before the read starts.
    fn settings(
        &self,
        checkout: &Path,
        read: impl FnOnce(&Path) -> Option<MergeSettings>,
    ) -> Option<MergeSettings> {
        let cell = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(checkout.to_owned())
            .or_default()
            .clone();
        *cell.get_or_init(|| read(checkout))
    }
}

impl Drop for SavedMerges {
    /// Save the merges of the operation. A setting that changed since the first question leaves
    /// the answers of its checkout uncertain, so they are not saved.
    fn drop(&mut self) {
        let OperationMerges {
            added,
            used_compared,
            ..
        } = std::mem::take(&mut *self.state());
        let mut settings = HashMap::new();
        let certain = added
            .into_iter()
            .filter(|(checkout, merge)| {
                *settings
                    .entry(checkout.clone())
                    .or_insert_with(|| MergeSettings::present(checkout))
                    == Some(merge.settings)
            })
            .map(|(_, merge)| merge)
            .collect::<Vec<_>>();
        if !certain.is_empty() {
            save(&self.file, certain, &used_compared);
        }
    }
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
            .any(|merge| saved.answers(merge.settings, &merge.comparison))
    });
    merges.sort_by_key(|merge| used_compared.contains(&merge.comparison.compared));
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

impl MergeSettings {
    fn present(checkout: &Path) -> Option<Self> { Self::read(checkout, AnswerForm::PRESENT) }

    /// `None` means that a setting has no cheap and certain value.
    fn read(checkout: &Path, form: AnswerForm) -> Option<Self> {
        if UNCERTAIN_ENVIRONMENT
            .iter()
            .any(|name| env::var_os(name).is_some())
        {
            return None;
        }
        let Ok(RepositoryRead::InProcess(repository)) = read::open(checkout) else {
            return None;
        };
        // The shallow file and the graft file change the merge base and not the commits.
        if repository.is_shallow().ok()? || repository.common_dir().join("info/grafts").exists() {
            return None;
        }
        let mut inputs = SettingInputs::default();
        inputs.answer_form(form);
        let program = inputs.git_program()?;
        inputs.configuration(repository.config_snapshot().plumbing())?;
        for directory in installation_directories(&program) {
            let file = directory.join("etc/gitattributes");
            inputs.attributes(&file, &file)?;
        }
        let file = user_attributes()?;
        inputs.attributes(&file, &file)?;
        let file = repository.common_dir().join("info/attributes");
        inputs.attributes(&file, &file)?;
        let index = repository.index_or_empty().ok()?;
        let mut folders = BTreeSet::new();
        for entry in index.entries() {
            // A submodule merge reads another repository, and a sparse folder hides its files.
            if entry.mode == Mode::COMMIT || entry.mode == Mode::DIR {
                return None;
            }
            let path = Path::new(OsStr::from_bytes(entry.path(&index)));
            if path.file_name() == Some(OsStr::new(ATTRIBUTES_FILE)) {
                inputs.add(Path::new("/index").join(path), entry.id.as_bytes());
            }
            for folder in path.ancestors().skip(1) {
                if !folders.insert(folder) {
                    break;
                }
            }
        }
        for folder in folders {
            // The relative name lets two checkouts with the same settings share an answer.
            let file = folder.join(ATTRIBUTES_FILE);
            inputs.attributes(&file, &checkout.join(&file))?;
        }
        Some(Self(
            Sha256::digest(format!("{:?}", inputs.0).as_bytes()).into(),
        ))
    }
}

/// The name and the content of each setting, in one stable order.
#[derive(Default)]
struct SettingInputs(Vec<(PathBuf, BString)>);

impl SettingInputs {
    fn add(&mut self, name: impl Into<PathBuf>, content: impl Into<Vec<u8>>) {
        self.0.push((name.into(), content.into().into()));
    }

    fn answer_form(&mut self, form: AnswerForm) {
        self.add("answer version", form.version.to_string());
        self.add("arguments", form.arguments.join(" "));
    }

    /// Find the Git program that a command starts, and use its file identity as the version.
    fn git_program(&mut self) -> Option<PathBuf> {
        let program = env::split_paths(&env::var_os("PATH")?)
            .map(|directory| directory.join(GIT_BINARY))
            .find(|program| {
                fs::metadata(program)
                    .is_ok_and(|metadata| metadata.is_file() && metadata.mode() & 0o111 != 0)
            })?;
        if !program.is_absolute()
            || (cfg!(target_os = "macos") && program == Path::new(DEVELOPER_TOOLS_GIT))
        {
            return None;
        }
        let resolved = fs::canonicalize(&program).ok()?;
        let mut start = [0; SCRIPT_START.len()];
        fs::File::open(&resolved)
            .ok()?
            .read_exact(&mut start)
            .ok()?;
        if start == SCRIPT_START {
            return None;
        }
        let metadata = fs::metadata(&resolved).ok()?;
        self.add(
            resolved,
            format!(
                "{} {} {} {}",
                metadata.ino(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec()
            ),
        );
        Some(program)
    }

    /// Add each section that can change a merge, also one that this module does not know.
    fn configuration(&mut self, configuration: &File) -> Option<()> {
        // `core.attributesFile` and `attr.tree` name content that can change alone, and
        // `merge.renormalize` starts the filter programs of the user.
        if configuration.string(GIT_ATTRIBUTES_FILE_KEY).is_some()
            || configuration.string(GIT_ATTRIBUTES_TREE_KEY).is_some()
            || configuration.boolean(GIT_MERGE_RENORMALIZE_KEY).ok()? == Some(true)
        {
            return None;
        }
        for section in configuration.sections() {
            let header = section.header();
            let name = header.name().to_str().ok()?.to_ascii_lowercase();
            // A merge driver is a program of the user, and its answer can depend on anything.
            if name == "merge" && header.subsection_name().is_some() {
                return None;
            }
            if !UNRELATED_SECTIONS.contains(&name.as_str()) {
                self.add(name, section.to_bstring());
            }
        }
        Some(())
    }

    /// Add one attribute file. An absent file is one of the possible settings.
    fn attributes(&mut self, name: &Path, file: &Path) -> Option<()> {
        match fs::read(file) {
            Ok(content) => self.add(name, content),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {},
            Err(_) => return None,
        }
        Some(())
    }
}

/// The directories whose `etc` can hold the attribute file of the Git installation.
fn installation_directories(program: &Path) -> Vec<PathBuf> {
    let resolved = fs::canonicalize(program).unwrap_or_else(|_| program.to_owned());
    [program, &resolved]
        .into_iter()
        .filter_map(|program| program.parent()?.parent())
        .chain([Path::new("/")])
        .map(Path::to_owned)
        .collect()
}

/// The attribute file that Git reads for a user who names no other file.
fn user_attributes() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|directory| !directory.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|directory| directory.join("git/attributes"))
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

    use super::AnswerForm;
    use super::MAXIMUM_SAVED_BYTES;
    use super::MAXIMUM_SAVED_MERGES;
    use super::MergeComparison;
    use super::MergeSettings;
    use super::SAVED_MERGES_FILE;
    use super::SavedMerge;
    use super::SavedMerges;
    use super::read_saved;
    use super::save;
    use crate::git::RepositorySnapshot;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::git::reachability::MergeTreeMessages;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationScopePath;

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
    fn a_changed_call_or_reading_changes_the_settings() -> FixtureResult {
        let branches = Branches::new()?;
        let root = branches.repository.root();
        let present = MergeSettings::present(root);
        assert!(present.is_some());
        for changed in [
            AnswerForm {
                arguments: MergeTreeMessages::Include.arguments(),
                ..AnswerForm::PRESENT
            },
            AnswerForm {
                version: AnswerForm::PRESENT.version + 1,
                ..AnswerForm::PRESENT
            },
        ] {
            let settings = MergeSettings::read(root, changed);
            assert!(settings.is_some());
            assert_ne!(settings, present);
        }
        assert_eq!(MergeSettings::read(root, AnswerForm::PRESENT), present);
        Ok(())
    }

    #[test]
    fn a_slow_read_of_one_checkout_does_not_stop_another() -> FixtureResult {
        let slow = MergeSettings([1; 32]);
        let other = MergeSettings([2; 32]);
        let directory = tempfile::tempdir()?;
        let saved = &SavedMerges::new(directory.path());
        let (completed, completions) = mpsc::channel();
        std::thread::scope(|scope| {
            let read = saved.settings(Path::new("/slow"), |_| {
                scope.spawn(move || {
                    completed.send(saved.settings(Path::new("/other"), |_| Some(other)))
                });
                let answer = completions.recv_timeout(Duration::from_secs(5));
                assert_eq!(answer, Ok(Some(other)), "the other read waited");
                Some(slow)
            });
            assert_eq!(read, Some(slow));
        });
        assert_eq!(
            saved.settings(Path::new("/slow"), |_| None),
            Some(slow),
            "one read for each checkout"
        );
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
            settings:   MergeSettings([0; 32]),
            comparison: MergeComparison::into_trunk(&commit(trunk)?, &commit(head)?),
            paths:      vec!["p".repeat(path_length).parse()?],
        })
    }

    fn commit(number: usize) -> FixtureResult<GitObjectId> { Ok(format!("{number:040x}").parse()?) }

    fn heads_into(file: &Path, trunk: usize) -> FixtureResult<usize> {
        let trunk = commit(trunk)?;
        Ok(read_saved(file)
            .iter()
            .filter(|merge| merge.comparison.compared == trunk)
            .count())
    }

    #[test]
    fn the_merges_into_the_present_target_stay() -> FixtureResult {
        const HOLDERS: usize = 110;
        const OLD_TARGET: usize = 1;
        const TARGET: usize = 2;
        // The checks of these worktrees fill the file more than one time.
        const ACTING: [usize; 5] = [10, 11, 12, 13, 14];
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        for target in [OLD_TARGET, TARGET] {
            let merges = (1000..1000 + HOLDERS)
                .map(|head| merge(target, head, 1))
                .collect::<FixtureResult<Vec<_>>>()?;
            save(&file, merges, &HashSet::from([commit(target)?]));
        }
        // Each complete check uses the target and compares its own worktree with other worktrees.
        for acting in ACTING {
            let merges = (1000..1000 + HOLDERS)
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
            read_saved(&file)[0].comparison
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
        const ROUNDS: usize = 40;
        let directory = tempfile::tempdir()?;
        let file = directory.path().join(SAVED_MERGES_FILE);
        save(&file, vec![merge(1, 0, 1000)?], &HashSet::new());
        for round in 1..=ROUNDS {
            let before = read_saved(&file).len();
            let merges = [merge(1, 2 * round, 1000)?, merge(1, 2 * round + 1, 1000)?];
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
