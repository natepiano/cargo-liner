//! A repository fixture built once per test binary and copied into each test.
//!
//! nextest runs each test in a process of its own, so a fixture held in memory
//! is built again by every test: git init, configuration, a commit and
//! `cargo-berth init`, about 35 processes. A `RepositoryTemplate` keeps the
//! built repository under the fixture cache,
//! keyed by the test binary and the `cargo-berth` it runs, so the first test
//! of a build pays for it and every test copies it into a temporary directory
//! of its own. A template built in the first test makes every test that starts
//! with it wait for that build. The nextest setup script builds a before-run
//! template before tests start, so no test waits.
//!
//! The copy gets what building in place would have given it: each absolute
//! path `cargo-berth init` wrote, as in the `reference-transaction` hook, names
//! the copy; the repository and worktree identities, when the fixture ran
//! `cargo-berth init`, are new; and git's index matches the copied files.

use std::env;
use std::fs;
use std::fs::File;
use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;
use std::io;
use std::io::ErrorKind;
use std::panic::UnwindSafe;
use std::path::Path;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use serde::Deserialize;
use tempfile::TempDir;
use uuid::Uuid;

use super::directory_snapshot::DirectorySnapshot;
use super::fixture_cache;
use super::fixture_directory;
use super::integration_constants::JOURNAL_PATH;
use super::recorded_history;

// Only the setup executable sets this path. The cold probe starts with an empty directory.
// A nested restore and a scheduled build must take the same lock for the same name.
static SETUP_DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
// Only the first builder that fails reports a name. Its callers and other builders cancel.
static FAILED_TEMPLATE: OnceLock<&str> = OnceLock::new();

/// Beside a template's builds, the file whose lock one builder at a time holds.
const BUILD_LOCK_FILE_NAME: &str = "build.lock";
/// The extension of the file written beside a build once the build is complete.
const COMPLETE_EXTENSION: &str = "complete";
/// The ledger directory, relative to the repository root.
const LEDGER_DIRECTORY: &str = ".git/cargo-berth";
/// Rebuild recorded fixtures after 12 hours, well before reservations go stale at 24 hours.
const RECORDED_TEMPLATE_LIFETIME: Duration = Duration::from_hours(12);
/// The repository identity `cargo-berth init` writes, relative to the repository root.
const REPOSITORY_IDENTITY_PATH: &str = ".git/cargo-berth/repo-instance-id";

/// Both storage locations for one fixture checkout.
pub(crate) struct CheckoutFiles {
    pub(crate) identity:        PathBuf,
    pub(crate) legacy_identity: PathBuf,
    pub(crate) legacy_marker:   PathBuf,
    pub(crate) legacy_baseline: PathBuf,
}

#[derive(Deserialize)]
struct EntryIdentity {
    id: String,
}

impl CheckoutFiles {
    pub(crate) fn id(&self) -> io::Result<String> {
        match fs::read_to_string(&self.legacy_identity) {
            Ok(id) => Ok(id.trim().to_owned()),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let saved: EntryIdentity = serde_json::from_slice(&fs::read(&self.identity)?)?;
                Ok(saved.id)
            },
            Err(error) => Err(error),
        }
    }

    pub(crate) fn marker(&self) -> io::Result<PathBuf> {
        Ok(self.identity.with_file_name(format!("run-{}", self.id()?)))
    }

    pub(crate) fn baseline(&self) -> io::Result<PathBuf> {
        Ok(self
            .identity
            .with_file_name(format!("bash-{}.json", self.id()?)))
    }
}

/// Resolve linked paths from the Git locator before a test changes it.
pub(crate) fn checkout_files(admin: &Path) -> io::Result<CheckoutFiles> {
    let entry = match fs::read_to_string(admin.join("commondir")) {
        Ok(relative) => admin
            .join(relative.trim())
            .join("cargo-berth/worktrees")
            .join(
                admin
                    .file_name()
                    .ok_or_else(|| io::Error::other("missing checkout name"))?,
            ),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            admin.join("cargo-berth/main-worktree")
        },
        Err(error) => return Err(error),
    };
    Ok(CheckoutFiles {
        identity:        entry.join("identity.json"),
        legacy_identity: admin.join("cargo-berth-worktree-id"),
        legacy_marker:   admin.join("cargo-berth-run-id"),
        legacy_baseline: admin.join("cargo-berth-bash.json"),
    })
}

/// What journal state a repository template is allowed to keep.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LedgerFixture {
    /// No journal events refer to the template's owners or paths.
    Empty,
    /// Journal events and pending markers are relocated with the checkout.
    Recorded,
}

/// When a template's setup runs relative to nextest's test clocks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TemplateBuildTiming {
    /// The first test builds the template under its clock.
    InTest,
    /// A nextest setup script builds the template before tests start.
    /// Register each test template once in `recorded_templates.rs`.
    BeforeRun,
}

/// A repository template with an explicit journal and setup lifetime.
///
/// Existing empty templates retain their literal API; recorded fixtures opt in
/// here so callers cannot silently inherit permission to copy a live ledger.
#[derive(Clone, Copy)]
pub struct LedgerTemplate {
    /// The repository history and configuration to build.
    pub repository:   RepositoryTemplate,
    /// The journal state the builder may leave behind.
    pub ledger:       LedgerFixture,
    /// Whether nextest prepares this fixture before starting tests.
    pub build_timing: TemplateBuildTiming,
}

/// One renewal map shared by identity files, journal actors and pending markers.
pub(super) struct IdentityRenewal(Vec<(String, String)>);

impl IdentityRenewal {
    pub(super) fn read(root: &Path) -> Self {
        let mut ids = Vec::new();
        let repository = root.join(REPOSITORY_IDENTITY_PATH);
        if repository.is_file() {
            let id = fs::read_to_string(repository).expect("read the repository identity");
            ids.push(id.trim().to_owned());
        }
        let git = root.join(".git");
        let mut add_checkout = |admin: &Path| {
            let files = checkout_files(admin).expect("find the checkout files");
            if files.legacy_identity.is_file() || files.identity.is_file() {
                ids.push(files.id().expect("read the checkout identity"));
            }
        };
        if git.is_dir() {
            add_checkout(&git);
        }
        if let Ok(entries) = fs::read_dir(git.join("worktrees")) {
            for entry in entries {
                let path = entry.expect("read the registration").path();
                if path.is_dir() {
                    add_checkout(&path);
                }
            }
        }
        Self(
            ids.into_iter()
                .map(|id| (id, Uuid::now_v7().to_string()))
                .collect(),
        )
    }

    /// Renew one owner consistently across a repository and its external worktrees.
    pub(super) fn apply_pair(
        self,
        repository: &mut DirectorySnapshot,
        worktrees: &mut DirectorySnapshot,
    ) {
        for (old, new) in self.0 {
            let main = repository.replace_text(&old, &new);
            let linked = worktrees.replace_text(&old, &new);
            assert!(
                !main.is_empty() || !linked.is_empty(),
                "template identity should be replaced"
            );
        }
    }

    pub(super) fn apply(self, snapshot: &mut DirectorySnapshot) {
        for (old, new) in self.0 {
            assert!(
                !snapshot.replace_text(&old, &new).is_empty(),
                "template identity should be replaced"
            );
        }
    }
}

/// A repository built once per build of a test binary, then copied into each
/// test that starts from it.
#[derive(Clone, Copy)]
pub struct RepositoryTemplate {
    /// The test crate's `env!("CARGO_BIN_EXE_cargo-berth")`. A rebuilt binary
    /// starts a new build of every template.
    pub executable: &'static str,
    /// Names this template among the test binary's templates.
    pub name:       &'static str,
    /// Builds the repository at the root it is given: its commits and
    /// configuration, and `cargo-berth init` when the fixture includes it. The
    /// build leaves the journal empty, so the only records that tie a ledger to
    /// this repository are its identities. It must return with no process it
    /// started still running in the root: every test copies the root without a
    /// lock once `.complete` exists. Start git through `git_command` or a
    /// `GitDriver`, and `cargo-berth` through `berth_command`.
    pub build:      fn(&Path),
}

impl RepositoryTemplate {
    /// Copy the built repository into a new temporary directory, building it
    /// first when no test of this build of the test binary has.
    ///
    /// # Panics
    ///
    /// Panics when the template cannot be built, locked, read or copied, when
    /// its journal holds a record, or when its ledger records the template's
    /// own root, which a copy cannot carry to a new root.
    #[must_use]
    pub fn instantiate(self) -> TempDir {
        LedgerTemplate {
            repository:   self,
            ledger:       LedgerFixture::Empty,
            build_timing: TemplateBuildTiming::InTest,
        }
        .instantiate()
    }

    /// Restore an empty-ledger fixture into an existing empty directory.
    ///
    /// Related fixture builders share their base without replaying its Git and
    /// initialization commands. Paths and identities are renewed for the destination.
    ///
    /// # Panics
    /// Panics under the same conditions as [`Self::instantiate`].
    pub fn restore_into(self, root: &Path) {
        LedgerTemplate {
            repository:   self,
            ledger:       LedgerFixture::Empty,
            build_timing: TemplateBuildTiming::InTest,
        }
        .restore_into(root);
    }

    /// This template with an empty ledger, built by the nextest setup script.
    ///
    /// Register the result in `recorded_templates.rs`. Without that
    /// registration, the first test that starts with it builds it.
    #[must_use]
    pub const fn before_run(self) -> LedgerTemplate {
        LedgerTemplate {
            repository:   self,
            ledger:       LedgerFixture::Empty,
            build_timing: TemplateBuildTiming::BeforeRun,
        }
    }

    /// Directory shared by every before-run template built by this executable.
    ///
    /// # Panics
    /// Panics when the running builder or berth executable cannot be inspected.
    #[must_use]
    pub fn before_run_directory(self) -> PathBuf {
        let binary = env::current_exe().expect("builder path should resolve");
        fixture_cache::fixture_cache_root()
            .join("before-run")
            .join(self.key(&binary))
    }

    /// Names a build by the test binary and the `cargo-berth` it ran.
    fn key(self, test_binary: &Path) -> String {
        let mut hasher = DefaultHasher::new();
        for binary in [test_binary, Path::new(self.executable)] {
            let metadata = fs::metadata(binary).expect("binary metadata should read");
            metadata.len().hash(&mut hasher);
            metadata
                .modified()
                .expect("binary modification time should read")
                .hash(&mut hasher);
        }
        format!("{:016x}", hasher.finish())
    }
}

impl LedgerTemplate {
    /// Copy this fixture, renewing all owners and discarding derived replay files.
    ///
    /// # Panics
    /// Panics when the fixture cannot be built, copied or relocated.
    #[must_use]
    pub fn instantiate(self) -> TempDir {
        let repository = fixture_directory::fixture_tempdir("repository-");
        self.restore_into(repository.path());
        repository
    }

    /// Restore this history into an existing directory with fresh owners.
    ///
    /// # Panics
    /// Panics when the template cannot be built, copied, or relocated.
    pub fn restore_into(self, root: &Path) { self.restore_from(&self.built_root(), root); }

    /// Restore a history whose next hook needs a file with the linked worktree ID in its name.
    pub(crate) fn restore_with_worktree_file(
        self,
        root: &Path,
        checkout: &str,
        file: impl Fn(&str) -> PathBuf,
    ) {
        let source = self.built_root();
        let path = |repository: &Path| {
            let admin = repository.join(".git/worktrees").join(checkout);
            let files = checkout_files(&admin).expect("find the checkout files");
            file(&files.id().expect("read the linked identity"))
        };
        let previous = path(&source);
        self.restore_from(&source, root);
        fs::rename(previous, path(root)).expect("the file name should use the new worktree ID");
    }

    /// Restore this template's complete build in `directory` into `root` with fresh owners.
    ///
    /// # Panics
    /// Panics when `directory` holds no complete build of this template, or the copy fails.
    pub(crate) fn restore_prebuilt_into(self, directory: &Path, root: &Path) {
        let template_root = self
            .prebuilt_root(directory)
            .expect("setup should complete the build");
        self.restore_from(&template_root, root);
    }

    /// Restore the build at `template_root`, which must be canonical: Git records
    /// a linked worktree by its canonical path, and only that text is relocated.
    fn restore_from(self, template_root: &Path, root: &Path) {
        let repository_root =
            fs::canonicalize(root).expect("destination repository should canonicalize");
        let mut snapshot = DirectorySnapshot::capture(template_root);
        let relocated = snapshot.replace_text(
            &template_root.to_string_lossy(),
            &repository_root.to_string_lossy(),
        );
        assert!(
            self.ledger == LedgerFixture::Recorded
                || relocated
                    .iter()
                    .all(|path| !path.starts_with(LEDGER_DIRECTORY)),
            "the template ledger records its root in {relocated:?}; build this fixture in place"
        );
        IdentityRenewal::read(template_root).apply(&mut snapshot);
        snapshot.restore(&repository_root);
        if self.ledger == LedgerFixture::Recorded {
            for name in ["reservations.json", "replay-checkpoint.json"] {
                let path = repository_root.join(LEDGER_DIRECTORY).join(name);
                if path.exists() {
                    fs::remove_file(path).expect("derived replay file should remove");
                }
            }
        }
        // The copied index keeps its staged contents. Git refreshes stale stat
        // entries when a later operation reads them; restoring needs no process.
    }

    /// Select one directory for the setup process and all its workers.
    pub(crate) fn use_setup_directory(directory: &Path) {
        SETUP_DIRECTORY
            .set(directory.to_owned())
            .expect("setup selects one directory");
    }

    /// The root of this template's build for the running test binary, built
    /// under the build lock when no complete build exists.
    pub(crate) fn built_root(self) -> PathBuf {
        if let Some(directory) = SETUP_DIRECTORY.get() {
            let Some(root) = self.prebuilt_root(directory) else {
                return self.prepare_root(directory);
            };
            return root;
        }
        if self.build_timing == TemplateBuildTiming::BeforeRun
            && let Some(directory) = env::var_os("CARGO_BERTH_PREBUILT_TEMPLATES")
        {
            let directory = Path::new(&directory);
            if let Some(root) = self.prebuilt_root(directory) {
                return root;
            }
            let name = self.repository.name;
            if !directory.join(name).exists() {
                eprintln!(
                    "Setup missed {name}. Check templates_for_setup in recorded_templates.rs."
                );
            }
        }
        // macOS can name the setup script's `builder` symlink here. Resolve it
        // before using its file name in the cache.
        let test_binary =
            fs::canonicalize(env::current_exe().expect("test binary path should resolve"))
                .expect("test binary should canonicalize");
        let builds = fixture_cache::fixture_cache_root()
            .join(
                test_binary
                    .file_name()
                    .expect("test binary should have a file name"),
            )
            .join(self.repository.name);
        fs::create_dir_all(&builds).expect("template directory should exist");
        let builds = fs::canonicalize(&builds).expect("template directory should canonicalize");
        let root = builds.join(self.repository.key(&test_binary));
        if self.complete(&root) {
            return root;
        }
        let lock = File::create(builds.join(BUILD_LOCK_FILE_NAME))
            .expect("template build lock should open");
        lock.lock().expect("template build lock should be taken");
        if !self.complete(&root) {
            remove_stale_builds(&builds);
            self.build_at(&root);
        }
        root
    }

    /// Copy a recorded history, placing its private linked checkouts beside the repository.
    ///
    /// # Panics
    /// Panics when a checkout cannot be relocated or restored.
    #[must_use]
    pub fn instantiate_with_external_worktrees(self, worktrees: &Path) -> TempDir {
        let repository = self.instantiate();
        let embedded = fs::canonicalize(repository.path().join(".git/fixture-worktrees"))
            .expect("embedded worktree parent should resolve");
        let destination = fs::canonicalize(worktrees).expect("worktree parent should resolve");
        recorded_history::relocate_tree(
            repository.path(),
            &[(
                embedded.to_string_lossy().into_owned(),
                destination.to_string_lossy().into_owned(),
            )],
        );
        fs::rename(&embedded, &destination)
            .or_else(|error| {
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::CrossesDevices
                        | std::io::ErrorKind::DirectoryNotEmpty
                        | std::io::ErrorKind::AlreadyExists
                ) {
                    DirectorySnapshot::capture(&embedded).restore(&destination);
                    fs::remove_dir_all(&embedded)
                } else {
                    Err(error)
                }
            })
            .expect("linked checkout directory should move or copy across filesystems");
        repository
    }

    /// Build under nextest's setup clock, once per executable pair and name.
    ///
    /// # Panics
    /// Panics when setup cannot lock or build its repository.
    pub fn prepare_before_run(self, directory: &Path) { self.prepare_root(directory); }

    fn prepare_root(self, directory: &Path) -> PathBuf {
        let (_lock, root) = self.setup_step(|| {
            fs::create_dir_all(directory).expect("before-run directory should exist");
            let directory =
                fs::canonicalize(directory).expect("before-run directory should canonicalize");
            let lock = File::create(directory.join(format!("{}.lock", self.repository.name)))
                .expect("setup lock should open");
            lock.lock().expect("setup lock should be taken");
            (lock, directory.join(self.repository.name))
        });
        // Check for cancellation after acquiring the lock. Report a failure before releasing it.
        self.setup_step(|| {
            if !self.complete(&root) {
                if root.exists() {
                    fs::remove_dir_all(&root).expect("expired fixture should remove");
                }
                self.build_at(&root);
            }
        });
        root
    }

    fn setup_step<T>(self, step: impl FnOnce() -> T + UnwindSafe) -> T {
        if FAILED_TEMPLATE.get().is_some() {
            std::panic::resume_unwind(Box::new(()));
        }
        match std::panic::catch_unwind(step) {
            Ok(result) => result,
            Err(failure) => {
                if FAILED_TEMPLATE.set(self.repository.name).is_ok() {
                    eprintln!("cargo-berth template failed: {}", self.repository.name);
                }
                std::panic::resume_unwind(failure);
            },
        }
    }

    /// The canonical root of this template's complete build in a before-run directory.
    fn prebuilt_root(self, directory: &Path) -> Option<PathBuf> {
        let root = fs::canonicalize(directory).ok()?.join(self.repository.name);
        self.complete(&root).then_some(root)
    }

    fn complete(self, root: &Path) -> bool {
        fs::metadata(root.with_extension(COMPLETE_EXTENSION)).is_ok_and(|metadata| {
            self.ledger == LedgerFixture::Empty
                || metadata
                    .modified()
                    .expect("completion time should read")
                    .elapsed()
                    .is_ok_and(|age| age < RECORDED_TEMPLATE_LIFETIME)
        })
    }

    fn build_at(self, root: &Path) {
        fs::create_dir(root).expect("template root should exist");
        (self.repository.build)(root);
        if self.ledger == LedgerFixture::Empty {
            assert_eq!(
                fs::metadata(root.join(JOURNAL_PATH)).map_or(0, |journal| journal.len()),
                0,
                "an empty template must leave no journal records"
            );
        }
        File::create(root.with_extension(COMPLETE_EXTENSION)).expect("completion should record");
    }
}

/// Remove every build and completion record beside the build lock: an earlier
/// binary's builds, and a build interrupted before it completed.
fn remove_stale_builds(builds: &Path) {
    fs::read_dir(builds)
        .expect("template directory should read")
        .map(|entry| entry.expect("template directory entry should read"))
        .filter(|entry| entry.file_name() != BUILD_LOCK_FILE_NAME)
        .for_each(|entry| {
            if entry
                .file_type()
                .expect("template entry type should read")
                .is_dir()
            {
                fs::remove_dir_all(entry.path())
            } else {
                fs::remove_file(entry.path())
            }
            .expect("stale template build should remove");
        });
}
