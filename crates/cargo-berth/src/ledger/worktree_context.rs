//! Filesystem discovery of a worktree's repository, administrative, and ledger paths.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::fs::FileType;
use std::io;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
#[cfg(test)]
use std::sync::atomic::Ordering;

use rustix::fs as unix_fs;
use rustix::fs::AtFlags;
use uuid::Uuid;

use super::birth_mark::Registration;
use super::checkout_entry;
use super::checkout_entry::CheckoutEntry;
use super::checkout_entry::CheckoutRepairs;
use super::checkout_entry::ResolvedCheckout;
use super::checkout_names::COORDINATION_RUN_MARKER_FILE_NAME;
use super::checkout_names::LEDGER_DIRECTORY_NAME;
use super::constants::COORDINATION_RUN_MARKER_RETIREMENT_SUFFIX;
use super::coordination_run_marker::CoordinationRunMarkerAtRetirement;
use super::coordination_run_marker::CoordinationRunMarkerRemoval;
use super::coordination_run_marker::DetachedCoordinationRunMarker;
use super::coordination_run_marker::MarkerDisposition;
use super::error::LedgerError;
use super::identity::IdentityLookup;
use super::journal::WorktreeAdministrativeLocator;
use super::publication;
use super::publication::FileCreation;
#[cfg(test)]
use super::publication::sync_tests;
#[cfg(test)]
use super::publication::sync_tests::MarkerStep;
use crate::config::ConfigurationLookup;
use crate::ids::CoordinationRunId;
use crate::ids::WorktreeId;
use crate::ids::WorktreeKind;

/// The name of the administrative directory or file at a worktree root.
const GIT_DIRECTORY_NAME: &str = ".git";

/// Ceiling directories that bound filesystem worktree discovery, canonicalized as git canonicalizes
/// them.
struct DiscoveryCeilings(Vec<PathBuf>);

impl DiscoveryCeilings {
    fn from_environment() -> Self {
        Self::from(
            env::var_os("GIT_CEILING_DIRECTORIES")
                .unwrap_or_default()
                .as_os_str(),
        )
    }

    fn contains(&self, directory: &Path) -> bool {
        self.0.iter().any(|ceiling| ceiling == directory)
    }
}

impl From<&OsStr> for DiscoveryCeilings {
    /// Parse a path list as git does, through `env::split_paths`.
    fn from(list: &OsStr) -> Self { env::split_paths(list).collect() }
}

impl FromIterator<PathBuf> for DiscoveryCeilings {
    /// Drop relative entries. Drop empty entries and keep later absolute entries as given.
    /// Canonicalize earlier absolute entries, keeping them as given on failure.
    /// This follows git's `setup.c` `canonicalize_ceiling_entry`, except on failure.
    fn from_iter<Paths: IntoIterator<Item = PathBuf>>(paths: Paths) -> Self {
        let mut paths = paths.into_iter();
        let mut ceilings: Vec<PathBuf> = paths
            .by_ref()
            .take_while(|path| !path.as_os_str().is_empty())
            .filter(|path| path.is_absolute())
            .map(|path| fs::canonicalize(&path).unwrap_or(path))
            .collect();
        ceilings.extend(paths.filter(|path| path.is_absolute()));
        Self(ceilings)
    }
}

#[cfg(test)]
static REGISTERED_PATH_READS: AtomicUsize = AtomicUsize::new(0);

fn registered_path_type(path: &Path) -> Option<FileType> {
    #[cfg(test)]
    REGISTERED_PATH_READS.fetch_add(1, Ordering::Relaxed);
    fs::metadata(path).ok().map(|metadata| metadata.file_type())
}

fn is_git_directory(directory: &Path) -> bool {
    directory.is_dir()
        && directory.join("HEAD").is_file()
        && directory.join("objects").is_dir()
        && directory.join("refs").is_dir()
}

/// Some filesystems preserve the caller's spelling when they resolve a directory.
fn is_case_alias(directory: &Path, name: &OsStr, expected: &str) -> bool {
    name != expected
        && name.eq_ignore_ascii_case(OsStr::new(expected))
        && matches!(
            (fs::metadata(directory.join(name)), fs::metadata(directory.join(expected))),
            (Ok(actual), Ok(named)) if actual.dev() == named.dev() && actual.ino() == named.ino()
        )
}

/// The location of a resolved file inside the selected worktree.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum GitFileLocation {
    Worktree,
    Metadata,
    Ledger,
}

impl GitFileLocation {
    fn resolve(directory: &Path, relative_path: &Path) -> Self {
        if let Some(name) = relative_path.iter().next()
            && is_case_alias(directory, name, LEDGER_DIRECTORY_NAME)
        {
            return Self::Ledger;
        }
        Self::within_git(relative_path)
    }

    fn within_git(relative_path: &Path) -> Self {
        if relative_path.starts_with(LEDGER_DIRECTORY_NAME) {
            Self::Ledger
        } else {
            Self::Metadata
        }
    }
}

/// Repository and administrative paths discovered without executing git.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorktreeContext {
    repository_root:          PathBuf,
    administrative_directory: WorktreeAdministrativeDirectory,
    common_git_directory:     PathBuf,
    shared_ledger_directory:  SharedLedgerDirectory,
    administrative_locator:   WorktreeAdministrativeLocator,
    worktree_kind:            WorktreeKind,
}

/// The first marker that the checkout reader finds, including its location.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MarkerObservation {
    Present(MarkerSource, CoordinationRunId),
    Absent,
    Malformed(MarkerSource),
    Unreadable(MarkerSource),
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum MarkerRestore {
    Published,
    Changed,
    Unreadable,
    OtherGitRun,
    DamagedGit,
}

pub(super) enum MarkerUpdate {
    Stop(MarkerRestore),
    Create,
    Repair,
    Replace,
}

impl MarkerObservation {
    fn restore_result(self, run: CoordinationRunId) -> MarkerRestore {
        match self {
            Self::Unreadable(_) => MarkerRestore::Unreadable,
            Self::Present(_, current) if current == run => MarkerRestore::Published,
            _ => MarkerRestore::Changed,
        }
    }

    pub(crate) fn names(self, run: CoordinationRunId) -> bool {
        matches!(self, Self::Present(_, found) if found == run)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MarkerSource {
    Git,
    Entry,
}

/// The usable coordination run already published by a checkout.
pub(crate) enum ExistingCoordinationRun {
    Present(CoordinationRunId),
    Absent,
}

/// The Git directory can hold files from an older program.
#[derive(Clone, Debug, Eq, PartialEq)]
struct WorktreeAdministrativeDirectory(PathBuf);

/// The common cargo-berth directory that owns the journal and session mappings.
#[derive(Clone, Debug, Eq, PartialEq)]
struct SharedLedgerDirectory(PathBuf);

/// The relationship between a `.git` file target and any shared git directory.
enum GitAdministrativeLayout {
    /// The target is the complete administrative directory for a main worktree.
    Main,
    /// The target belongs to a linked worktree and names its shared directory.
    Linked { common_git_directory: PathBuf },
}

/// Whether a root from Git's registry has readable administrative metadata.
pub(crate) enum RegisteredWorktreeAvailability {
    /// The root has a validated administrative layout for this repository.
    Readable(WorktreeContext),
    /// The root disappeared, became unreadable, or now names another repository.
    Unavailable,
}

impl WorktreeContext {
    /// Discover the containing worktree using only `.git` filesystem metadata.
    pub(crate) fn discover(invocation_directory: &Path) -> Result<Self, LedgerError> {
        let ceilings = DiscoveryCeilings::from_environment();
        Self::discover_with_ceilings(invocation_directory, &ceilings)
    }

    fn discover_with_ceilings(
        invocation_directory: &Path,
        ceilings: &DiscoveryCeilings,
    ) -> Result<Self, LedgerError> {
        let invocation_directory = fs::canonicalize(invocation_directory).map_err(
            LedgerError::io_at("resolve the invocation directory", invocation_directory),
        )?;
        for repository_root in invocation_directory.ancestors() {
            if repository_root != invocation_directory && ceilings.contains(repository_root) {
                break;
            }
            let dot_git = repository_root.join(GIT_DIRECTORY_NAME);
            if is_git_directory(&dot_git) {
                let common_git_directory = fs::canonicalize(&dot_git)
                    .map_err(LedgerError::io_at("resolve the Git directory", &dot_git))?;
                return Self::build(
                    repository_root,
                    common_git_directory.clone(),
                    common_git_directory,
                    WorktreeKind::Main,
                );
            }
            if dot_git.is_file() {
                let worktree_administrative_directory = read_git_directory_file(&dot_git)?;
                return match read_git_administrative_layout(&worktree_administrative_directory)? {
                    GitAdministrativeLayout::Main => Self::build(
                        repository_root,
                        worktree_administrative_directory.clone(),
                        worktree_administrative_directory,
                        WorktreeKind::Main,
                    ),
                    GitAdministrativeLayout::Linked {
                        common_git_directory,
                    } => Self::build(
                        repository_root,
                        worktree_administrative_directory,
                        common_git_directory,
                        WorktreeKind::Linked,
                    ),
                };
            }
        }
        Err(LedgerError::RepositoryNotFound(invocation_directory))
    }

    #[cfg(test)]
    pub(crate) fn registered_path_reads() -> usize { REGISTERED_PATH_READS.load(Ordering::Relaxed) }

    /// Validate one root already returned by Git's worktree registry.
    pub(crate) fn from_registered_root(
        repository_root: &Path,
        common_git_directory: &Path,
    ) -> Result<RegisteredWorktreeAvailability, LedgerError> {
        let Ok(repository_root) = fs::canonicalize(repository_root) else {
            return Ok(RegisteredWorktreeAvailability::Unavailable);
        };
        let dot_git = repository_root.join(GIT_DIRECTORY_NAME);
        let Some(kind) = registered_path_type(&dot_git) else {
            return Ok(RegisteredWorktreeAvailability::Unavailable);
        };
        if kind.is_dir() {
            let Ok(registered_git_directory) = fs::canonicalize(&dot_git) else {
                return Ok(RegisteredWorktreeAvailability::Unavailable);
            };
            if registered_git_directory != common_git_directory {
                return Ok(RegisteredWorktreeAvailability::Unavailable);
            }
            return Self::build_registered(
                &repository_root,
                registered_git_directory.clone(),
                registered_git_directory,
                WorktreeKind::Main,
            )
            .map(RegisteredWorktreeAvailability::Readable);
        }
        if kind.is_file() {
            let Ok(administrative_directory) = read_git_directory_file(&dot_git) else {
                return Ok(RegisteredWorktreeAvailability::Unavailable);
            };
            let Ok(administrative_layout) =
                read_git_administrative_layout(&administrative_directory)
            else {
                return Ok(RegisteredWorktreeAvailability::Unavailable);
            };
            return match administrative_layout {
                GitAdministrativeLayout::Main
                    if administrative_directory == common_git_directory =>
                {
                    Self::build_registered(
                        &repository_root,
                        administrative_directory.clone(),
                        administrative_directory,
                        WorktreeKind::Main,
                    )
                    .map(RegisteredWorktreeAvailability::Readable)
                },
                GitAdministrativeLayout::Linked {
                    common_git_directory: registered_common_git_directory,
                } if registered_common_git_directory == common_git_directory => {
                    Self::build_registered(
                        &repository_root,
                        administrative_directory,
                        registered_common_git_directory,
                        WorktreeKind::Linked,
                    )
                    .map(RegisteredWorktreeAvailability::Readable)
                },
                GitAdministrativeLayout::Main | GitAdministrativeLayout::Linked { .. } => {
                    Ok(RegisteredWorktreeAvailability::Unavailable)
                },
            };
        }
        Ok(RegisteredWorktreeAvailability::Unavailable)
    }

    fn build(
        repository_root: &Path,
        worktree_administrative_directory: PathBuf,
        common_git_directory: PathBuf,
        worktree_kind: WorktreeKind,
    ) -> Result<Self, LedgerError> {
        let repository_root = fs::canonicalize(repository_root).map_err(LedgerError::io_at(
            "resolve the worktree root",
            repository_root,
        ))?;
        let locator = match worktree_kind {
            WorktreeKind::Main => ".".to_owned(),
            WorktreeKind::Linked => worktree_administrative_directory
                .strip_prefix(&common_git_directory)
                .map_err(
                    |_| LedgerError::AdministrativeDirectoryOutsideCommonGitDirectory {
                        administrative: worktree_administrative_directory.clone(),
                        common:         common_git_directory.clone(),
                    },
                )?
                .to_str()
                .ok_or_else(|| {
                    LedgerError::NonUtf8GitPath(worktree_administrative_directory.clone())
                })?
                .to_owned(),
        };
        let administrative_locator =
            WorktreeAdministrativeLocator::from_str(&locator).map_err(|_| {
                LedgerError::InvalidAdministrativeLocator(
                    repository_root.join(GIT_DIRECTORY_NAME),
                    locator,
                )
            })?;
        let shared_ledger_directory =
            SharedLedgerDirectory(common_git_directory.join(LEDGER_DIRECTORY_NAME));
        Ok(Self {
            repository_root,
            administrative_directory: WorktreeAdministrativeDirectory(
                worktree_administrative_directory,
            ),
            common_git_directory,
            shared_ledger_directory,
            administrative_locator,
            worktree_kind,
        })
    }

    fn build_registered(
        repository_root: &Path,
        worktree_administrative_directory: PathBuf,
        common_git_directory: PathBuf,
        worktree_kind: WorktreeKind,
    ) -> Result<Self, LedgerError> {
        let locator = match worktree_kind {
            WorktreeKind::Main => ".".to_owned(),
            WorktreeKind::Linked => worktree_administrative_directory
                .strip_prefix(&common_git_directory)
                .map_err(
                    |_| LedgerError::AdministrativeDirectoryOutsideCommonGitDirectory {
                        administrative: worktree_administrative_directory.clone(),
                        common:         common_git_directory.clone(),
                    },
                )?
                .to_str()
                .ok_or_else(|| {
                    LedgerError::NonUtf8GitPath(worktree_administrative_directory.clone())
                })?
                .to_owned(),
        };
        let administrative_locator =
            WorktreeAdministrativeLocator::from_str(&locator).map_err(|_| {
                LedgerError::InvalidAdministrativeLocator(
                    repository_root.join(GIT_DIRECTORY_NAME),
                    locator,
                )
            })?;
        let shared_ledger_directory =
            SharedLedgerDirectory(common_git_directory.join(LEDGER_DIRECTORY_NAME));
        Ok(Self {
            repository_root: repository_root.to_path_buf(),
            administrative_directory: WorktreeAdministrativeDirectory(
                worktree_administrative_directory,
            ),
            common_git_directory,
            shared_ledger_directory,
            administrative_locator,
            worktree_kind,
        })
    }

    /// Return the canonical repository worktree root.
    pub(crate) fn repository_root(&self) -> &Path { &self.repository_root }

    /// Return the administrative directory for this worktree.
    pub(crate) fn administrative_directory(&self) -> &Path { &self.administrative_directory.0 }

    /// Check the known Git directory first. Verify nested repositories with the discovery rules.
    pub(crate) fn git_file_location(&self, resolved_path: &Path) -> GitFileLocation {
        // A linked worktree can itself sit inside the common Git directory.
        if self
            .common_git_directory()
            .starts_with(self.repository_root())
            && let Ok(relative_path) = resolved_path.strip_prefix(self.common_git_directory())
        {
            return GitFileLocation::resolve(self.common_git_directory(), relative_path);
        }
        for ancestor in resolved_path.ancestors().skip(1) {
            if ancestor == self.repository_root() {
                break;
            }
            if let Some(name) = ancestor.file_name()
                && let Some(parent) = ancestor.parent()
                && (name == GIT_DIRECTORY_NAME || is_case_alias(parent, name, GIT_DIRECTORY_NAME))
                && is_git_directory(ancestor)
                && let Ok(relative_path) = resolved_path.strip_prefix(ancestor)
            {
                return GitFileLocation::resolve(ancestor, relative_path);
            }
        }
        GitFileLocation::Worktree
    }

    /// Return the common git directory shared by every linked worktree.
    pub(crate) fn common_git_directory(&self) -> &Path { &self.common_git_directory }

    /// Return the shared cargo-berth ledger directory.
    pub(crate) fn ledger_directory(&self) -> PathBuf { self.shared_ledger_directory.0.clone() }

    /// Return the shared journal path for this worktree.
    pub(crate) fn journal_path(&self) -> PathBuf {
        self.shared_ledger_directory
            .0
            .join(super::JOURNAL_FILE_NAME)
    }

    /// Return the common-directory-relative worktree administrative locator.
    pub(crate) const fn administrative_locator(&self) -> &WorktreeAdministrativeLocator {
        &self.administrative_locator
    }

    /// Return whether this is the main or a linked worktree.
    pub(crate) const fn worktree_kind(&self) -> WorktreeKind { self.worktree_kind }

    /// Check the main file first. Use the linked file only if the main file is missing.
    /// The parent of the common `.git` directory is the main worktree root.
    /// A bare repository has no main worktree, so each worktree uses only its own file.
    pub(crate) fn configuration_lookup(&self) -> ConfigurationLookup<'_> {
        if self.worktree_kind == WorktreeKind::Linked
            && self.common_git_directory.file_name() == Some(GIT_DIRECTORY_NAME.as_ref())
            && let Some(main_repository_root) = self.common_git_directory.parent()
        {
            return ConfigurationLookup::MainThenOwn {
                repository_root: &self.repository_root,
                main_repository_root,
            };
        }
        ConfigurationLookup::Own {
            repository_root: &self.repository_root,
        }
    }

    pub(super) fn git_marker(&self) -> PathBuf {
        self.administrative_directory()
            .join(COORDINATION_RUN_MARKER_FILE_NAME)
    }

    fn entry_marker(&self, worktree_id: WorktreeId) -> Result<PathBuf, LedgerError> {
        Ok(CheckoutEntry::for_context(self)?.run_marker(worktree_id))
    }

    pub(super) fn probe_marker<T>(
        &self,
        worktree_id: WorktreeId,
        absent: T,
        mut probe: impl FnMut(&Path) -> io::Result<T>,
    ) -> Result<T, LedgerError> {
        self.probe_marker_sources(worktree_id, absent, |_, path| {
            probe(path).map(ControlFlow::Break)
        })
    }

    /// An older writer can publish in Git and remove the entry between the first two probes.
    pub(super) fn probe_marker_sources<T>(
        &self,
        worktree_id: WorktreeId,
        absent: T,
        mut probe: impl FnMut(MarkerSource, &Path) -> io::Result<ControlFlow<T>>,
    ) -> Result<T, LedgerError> {
        let operation = "read the coordination-run marker";
        for source in [MarkerSource::Git, MarkerSource::Entry, MarkerSource::Git] {
            let path = match source {
                MarkerSource::Git => self.git_marker(),
                MarkerSource::Entry => self.entry_marker(worktree_id)?,
            };
            match probe(source, &path) {
                Ok(ControlFlow::Break(value)) => return Ok(value),
                Ok(ControlFlow::Continue(())) => {},
                Err(error) if error.kind() == ErrorKind::NotFound && !path.is_symlink() => {},
                Err(error) => return Err(LedgerError::io(operation, &path, error)),
            }
        }
        Ok(absent)
    }

    /// The caller holds the ledger lock through migration and publication.
    pub(crate) fn publish_coordination_run_marker(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
    ) -> Result<(), LedgerError> {
        self.publish_marker_if(worktree_id, coordination_run_id, |_| MarkerUpdate::Replace)
            .map(drop)
    }

    pub(crate) fn restore_marker_if_current(
        &self,
        worktree: WorktreeId,
        run: CoordinationRunId,
        observed: MarkerObservation,
    ) -> Result<MarkerRestore, LedgerError> {
        // A held check takes no lock. Never stage a replacement for its own run.
        if observed.names(run) {
            return Ok(self.observe_marker(worktree).restore_result(run));
        }
        // Only a lock holder can remove a marker that an older program wrote in Git.
        match observed {
            MarkerObservation::Present(MarkerSource::Git, _) => {
                return Ok(MarkerRestore::OtherGitRun);
            },
            MarkerObservation::Malformed(MarkerSource::Git) => {
                return Ok(MarkerRestore::DamagedGit);
            },
            MarkerObservation::Unreadable(_) => return Ok(MarkerRestore::Unreadable),
            _ => {},
        }
        let entry = CheckoutEntry::for_context(self)?;
        self.update_marker(&entry, worktree, run, || {
            let current = self.observe_marker(worktree);
            Ok(if current != observed {
                MarkerUpdate::Stop(current.restore_result(run))
            } else if current == MarkerObservation::Absent {
                MarkerUpdate::Create
            } else {
                MarkerUpdate::Replace
            })
        })
    }

    pub(crate) fn publish_cover_marker(
        &self,
        worktree: WorktreeId,
        run: CoordinationRunId,
        repairs: &mut CheckoutRepairs,
        active: impl Fn(CoordinationRunId) -> bool,
    ) -> Result<(), LedgerError> {
        self.publish_marker_if(worktree, run, |checkout| {
            checkout
                .cover_update(|current| current != run && active(current))
                .unwrap_or_else(|error| {
                    repairs.marker_failure(self.administrative_directory(), &error);
                    MarkerUpdate::Stop(MarkerRestore::Unreadable)
                })
        })
        .map(drop)
    }

    fn publish_marker_if(
        &self,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        mut decide: impl FnMut(ResolvedCheckout<'_>) -> MarkerUpdate,
    ) -> Result<MarkerRestore, LedgerError> {
        let directory = self.administrative_directory();
        let registration = Registration::read(directory, self.worktree_kind())?;
        let entry = CheckoutEntry::registered(self.common_git_directory(), registration)?;
        let checkout = ResolvedCheckout {
            context: self,
            id: worktree_id,
            registration,
        };
        let git = self.git_marker();
        let has_git_marker = !git
            .symlink_metadata()
            .is_err_and(|error| error.kind() == ErrorKind::NotFound);
        if let MarkerUpdate::Stop(reason) = decide(checkout) {
            return Ok(reason);
        }
        if has_git_marker || !entry.identity_path().is_file() {
            checkout.prepare_publication(&entry)?;
        }
        let result = self.update_marker(&entry, worktree_id, coordination_run_id, || {
            Ok(decide(checkout))
        })?;
        if result == MarkerRestore::Published {
            checkout.finish_publication(&entry, coordination_run_id, decide)?;
        }
        Ok(result)
    }

    pub(super) fn copy_marker(
        &self,
        entry: &CheckoutEntry,
        id: WorktreeId,
        run: CoordinationRunId,
    ) -> Result<(), LedgerError> {
        self.update_marker(entry, id, run, || Ok(MarkerUpdate::Replace))
            .map(drop)
    }

    pub(super) fn create_missing_marker(
        &self,
        entry: &CheckoutEntry,
        id: WorktreeId,
        run: CoordinationRunId,
    ) -> Result<(), LedgerError> {
        self.update_marker(entry, id, run, || Ok(MarkerUpdate::Repair))
            .map(drop)
    }

    fn update_marker(
        &self,
        entry: &CheckoutEntry,
        worktree_id: WorktreeId,
        coordination_run_id: CoordinationRunId,
        decide: impl FnOnce() -> Result<MarkerUpdate, LedgerError>,
    ) -> Result<MarkerRestore, LedgerError> {
        let marker_path = entry.run_marker(worktree_id);
        let temporary_path = marker_path.with_extension(format!("{}.tmp", Uuid::now_v7()));
        let staged = publication::StagedFile::write(
            &marker_path,
            &temporary_path,
            format!("{coordination_run_id}\n").as_bytes(),
        )
        .map_err(LedgerError::Io)?;
        let update = decide()?;
        #[cfg(test)]
        sync_tests::marker_step(MarkerStep::Decision);
        match update {
            MarkerUpdate::Stop(result) => return Ok(result),
            action @ (MarkerUpdate::Create | MarkerUpdate::Repair) => {
                return match staged.create(entry.directory()).map_err(LedgerError::Io)? {
                    FileCreation::Created => Ok(MarkerRestore::Published),
                    FileCreation::Occupied if matches!(action, MarkerUpdate::Repair) => {
                        Ok(MarkerRestore::Changed)
                    },
                    FileCreation::Occupied => Ok(self
                        .observe_marker(worktree_id)
                        .restore_result(coordination_run_id)),
                };
            },
            MarkerUpdate::Replace => {},
        }
        staged.commit(entry.directory()).map_err(LedgerError::Io)?;
        Ok(MarkerRestore::Published)
    }

    /// Malformed text ends the search even when another path has a valid marker.
    pub(crate) fn existing_coordination_run(
        &self,
        worktree_id: WorktreeId,
    ) -> Result<ExistingCoordinationRun, LedgerError> {
        let marker = self.read_marker(worktree_id).map_err(|(_, error)| error)?;
        Ok(match marker {
            MarkerObservation::Present(_, run) => ExistingCoordinationRun::Present(run),
            MarkerObservation::Absent
            | MarkerObservation::Malformed(_)
            | MarkerObservation::Unreadable(_) => ExistingCoordinationRun::Absent,
        })
    }

    pub(crate) fn observe_marker(&self, worktree_id: WorktreeId) -> MarkerObservation {
        self.read_marker(worktree_id)
            .unwrap_or_else(|(source, _)| MarkerObservation::Unreadable(source))
    }

    pub(super) fn read_marker(
        &self,
        worktree_id: WorktreeId,
    ) -> Result<MarkerObservation, (MarkerSource, LedgerError)> {
        let mut location = MarkerSource::Git;
        self.probe_marker_sources(worktree_id, MarkerObservation::Absent, |source, path| {
            location = source;
            let value = fs::read_to_string(path)?;
            let marker = value
                .trim()
                .parse()
                .map_or(MarkerObservation::Malformed(source), |run| {
                    MarkerObservation::Present(source, run)
                });
            Ok(ControlFlow::Break(marker))
        })
        .map_err(|error| (location, error))
    }

    /// Try the entry first, then Git. Return the first error after both attempts.
    pub(crate) fn remove_coordination_run_marker(
        &self,
        worktree_id: WorktreeId,
        released_run_id: CoordinationRunId,
    ) -> Result<CoordinationRunMarkerRemoval, LedgerError> {
        let entry = self
            .entry_marker(worktree_id)
            .and_then(|path| Self::retire_marker_if_matching(path, released_run_id));
        let git = Self::retire_marker_if_matching(self.git_marker(), released_run_id);
        let entry = entry?;
        Ok(CoordinationRunMarkerRemoval::combined(git?, entry))
    }

    fn retire_marker_if_matching(
        path: PathBuf,
        released_run_id: CoordinationRunId,
    ) -> Result<CoordinationRunMarkerRemoval, LedgerError> {
        // A stop after the rename could hide another run's marker.
        // Restoration could recreate an entry that a publisher removed.
        let marker = match fs::read_to_string(&path) {
            Ok(marker) => marker,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(CoordinationRunMarkerRemoval::AlreadyAbsent);
            },
            Err(error) => {
                return Err(LedgerError::io(
                    "read the checkout run marker",
                    &path,
                    error,
                ));
            },
        };
        match MarkerDisposition::for_run(&marker, released_run_id) {
            MarkerDisposition::Remove => Self::retire_marker(path, released_run_id),
            MarkerDisposition::PreserveDifferentRun => {
                Ok(CoordinationRunMarkerRemoval::PreservedDifferentRun)
            },
            MarkerDisposition::PreserveMalformed => {
                Ok(CoordinationRunMarkerRemoval::PreservedMalformed)
            },
        }
    }

    fn retire_marker(
        path: PathBuf,
        released_run_id: CoordinationRunId,
    ) -> Result<CoordinationRunMarkerRemoval, LedgerError> {
        // A publisher can replace the marker between the read and the rename.
        match Self::detach_coordination_run_marker(path)? {
            CoordinationRunMarkerAtRetirement::AlreadyAbsent => {
                Ok(CoordinationRunMarkerRemoval::AlreadyAbsent)
            },
            CoordinationRunMarkerAtRetirement::Detached(marker) => marker.retire(released_run_id),
        }
    }

    /// Only a confirmed missing identity permits removal of the unidentified Git marker.
    pub(crate) fn sweep_unidentified_git_marker(
        &self,
        registration: Registration,
        repairs: &mut CheckoutRepairs,
    ) {
        if let Err(error) = self.sweep_git_marker(registration, |_| false) {
            repairs.marker_failure(self.administrative_directory(), &error);
        }
    }

    pub(crate) fn sweep_coordination_run_marker(
        &self,
        worktree_id: WorktreeId,
        active_run_matches: impl Fn(CoordinationRunId) -> bool,
    ) -> Result<(), LedgerError> {
        let Ok(IdentityLookup::Found(current, registration)) = IdentityLookup::observe(self) else {
            return Ok(());
        };
        if current != worktree_id {
            return Ok(());
        }
        let [entry, git] =
            self.sweep_checkout_markers(registration, worktree_id, active_run_matches);
        entry.and(git)
    }

    pub(crate) fn sweep_checkout_markers(
        &self,
        registration: Registration,
        worktree_id: WorktreeId,
        active_run_matches: impl Fn(CoordinationRunId) -> bool,
    ) -> [Result<(), LedgerError>; 2] {
        let entry = registration.checkout(self).run_marker(worktree_id);
        [
            Self::sweep_marker(entry, &active_run_matches),
            self.sweep_git_marker(registration, active_run_matches),
        ]
    }

    // Keep the checked folder open from detachment through restoration or removal.
    fn sweep_git_marker(
        &self,
        registration: Registration,
        active: impl Fn(CoordinationRunId) -> bool,
    ) -> Result<(), LedgerError> {
        let path = self.git_marker();
        if !Self::obsolete(&path, &active)? {
            return Ok(());
        }
        let Ok(folder) = registration.open_checked(self.administrative_directory()) else {
            return Ok(());
        };
        let name = COORDINATION_RUN_MARKER_FILE_NAME;
        let private = format!(
            "{name}.{}.{COORDINATION_RUN_MARKER_RETIREMENT_SUFFIX}",
            Uuid::now_v7()
        );
        let sweep = || -> io::Result<()> {
            match unix_fs::renameat(&folder, name, &folder, private.as_str()) {
                Err(rustix::io::Errno::NOENT) => return Ok(()),
                other => other?,
            }
            let result =
                checkout_entry::file_at(&folder, private.as_str()).and_then(io::read_to_string);
            let restore = result
                .as_ref()
                .map_or(true, |text| text.trim().parse().is_ok_and(active));
            if restore {
                match unix_fs::linkat(&folder, private.as_str(), &folder, name, AtFlags::empty()) {
                    Err(rustix::io::Errno::EXIST) => {},
                    other => other?,
                }
            }
            unix_fs::unlinkat(&folder, private.as_str(), AtFlags::empty())?;
            folder.sync_all()?;
            result.map(drop)
        };
        sweep().map_err(LedgerError::io_at("sweep the checkout run marker", &path))
    }

    fn obsolete(
        path: &Path,
        active: impl Fn(CoordinationRunId) -> bool,
    ) -> Result<bool, LedgerError> {
        let mut read = fs::read_to_string(path);
        if matches!(&read, Err(error) if error.kind() == ErrorKind::NotFound) {
            match path.symlink_metadata() {
                Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
                Ok(metadata) if metadata.is_file() => read = fs::read_to_string(path),
                _ => {},
            }
        }
        match read {
            Ok(text) => Ok(!text.trim().parse().is_ok_and(active)),
            Err(error) => Err(LedgerError::io("read the checkout run marker", path, error)),
        }
    }

    fn sweep_marker(
        path: PathBuf,
        active_run_matches: impl Fn(CoordinationRunId) -> bool,
    ) -> Result<(), LedgerError> {
        if !Self::obsolete(&path, &active_run_matches)? {
            return Ok(());
        }
        match Self::detach_coordination_run_marker(path)? {
            CoordinationRunMarkerAtRetirement::AlreadyAbsent => Ok(()),
            CoordinationRunMarkerAtRetirement::Detached(marker) => marker.sweep(active_run_matches),
        }
    }

    fn detach_coordination_run_marker(
        marker_path: PathBuf,
    ) -> Result<CoordinationRunMarkerAtRetirement, LedgerError> {
        let mut marker_directory = marker_path.clone();
        marker_directory.pop();
        let retirement_path = marker_path.with_extension(format!(
            "{}.{COORDINATION_RUN_MARKER_RETIREMENT_SUFFIX}",
            Uuid::now_v7()
        ));
        match fs::rename(&marker_path, &retirement_path) {
            Ok(()) => Ok(CoordinationRunMarkerAtRetirement::Detached(
                DetachedCoordinationRunMarker {
                    marker_directory,
                    marker_path,
                    retirement_path,
                },
            )),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Ok(CoordinationRunMarkerAtRetirement::AlreadyAbsent)
            },
            Err(error) => Err(LedgerError::io(
                "detach the coordination-run marker",
                &marker_path,
                error,
            )),
        }
    }
}

fn read_git_directory_file(dot_git_path: &Path) -> Result<PathBuf, LedgerError> {
    let contents = fs::read_to_string(dot_git_path).map_err(LedgerError::io_at(
        "read the worktree Git locator",
        dot_git_path,
    ))?;
    let locator = contents
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|locator| !locator.is_empty())
        .ok_or_else(|| LedgerError::InvalidGitDirectoryFile(dot_git_path.to_owned()))?;
    let locator = PathBuf::from(locator);
    let repository_root = dot_git_path
        .parent()
        .ok_or_else(|| LedgerError::InvalidGitDirectoryFile(dot_git_path.to_owned()))?;
    let administrative_directory = if locator.is_absolute() {
        locator
    } else {
        repository_root.join(locator)
    };
    fs::canonicalize(&administrative_directory).map_err(LedgerError::io_at(
        "resolve the worktree administrative directory",
        &administrative_directory,
    ))
}

fn read_git_administrative_layout(
    worktree_administrative_directory: &Path,
) -> Result<GitAdministrativeLayout, LedgerError> {
    let common_directory_file = worktree_administrative_directory.join("commondir");
    let contents = match fs::read_to_string(&common_directory_file) {
        Ok(contents) => contents,
        Err(error)
            if error.kind() == ErrorKind::NotFound
                && !worktree_administrative_directory.join("gitdir").is_file() =>
        {
            return Ok(GitAdministrativeLayout::Main);
        },
        Err(error) => {
            return Err(LedgerError::io(
                "read the common Git directory locator",
                &common_directory_file,
                error,
            ));
        },
    };
    let locator = contents.trim();
    if locator.is_empty() {
        return Err(LedgerError::InvalidCommonDirectoryFile(
            common_directory_file,
        ));
    }
    let common_directory = worktree_administrative_directory.join(locator);
    fs::canonicalize(&common_directory)
        .map(|common_git_directory| GitAdministrativeLayout::Linked {
            common_git_directory,
        })
        .map_err(LedgerError::io_at(
            "resolve the common Git directory",
            &common_directory,
        ))
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::env;
    use std::error::Error;
    use std::ffi::OsStr;
    use std::fs;
    use std::fs::File;
    use std::io;
    use std::io::Result as IoResult;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::path::PathBuf;
    use std::time::UNIX_EPOCH;

    use tempfile::tempdir;

    use super::CheckoutEntry;
    use super::CoordinationRunMarkerAtRetirement;
    use super::CoordinationRunMarkerRemoval;
    use super::DiscoveryCeilings;
    use super::ExistingCoordinationRun;
    use super::GIT_DIRECTORY_NAME;
    use super::GitFileLocation;
    use super::LEDGER_DIRECTORY_NAME;
    use super::MarkerRestore;
    use super::MarkerUpdate;
    use super::RegisteredWorktreeAvailability;
    use super::WorktreeContext;
    use super::read_git_administrative_layout;
    use super::read_git_directory_file;
    use crate::ids::CoordinationRunId;
    use crate::ids::WorktreeId;
    use crate::ids::WorktreeKind;
    use crate::ledger::CheckoutRepairs;
    use crate::ledger::LedgerError;
    use crate::ledger::test_support;

    #[test]
    fn git_folder_ledger_boundary() {
        let ledger = Path::new(LEDGER_DIRECTORY_NAME);
        assert_eq!(GitFileLocation::within_git(ledger), GitFileLocation::Ledger);
        assert_eq!(
            GitFileLocation::within_git(&ledger.join("new")),
            GitFileLocation::Ledger
        );
        assert_eq!(
            GitFileLocation::within_git(Path::new(&format!("{LEDGER_DIRECTORY_NAME}-notes"))),
            GitFileLocation::Metadata
        );
    }

    #[test]
    fn worktree_context_failures_name_the_administrative_paths() {
        let common = PathBuf::from("/repository/.git");
        let outside = PathBuf::from("/other/.git/worktrees/linked");
        let result = WorktreeContext::build_registered(
            Path::new("/linked"),
            outside,
            common.clone(),
            WorktreeKind::Linked,
        );
        assert_eq!(
            result.as_ref().err().map(ToString::to_string).as_deref(),
            Some(
                "worktree administrative directory /other/.git/worktrees/linked is outside common git directory /repository/.git"
            ),
        );

        let error =
            LedgerError::NonUtf8GitPath(common.join(OsStr::from_bytes(b"worktrees/bad\xff")));
        assert_eq!(
            error.to_string(),
            "Git path /repository/.git/worktrees/bad\\xff is not UTF-8"
        );
    }

    #[test]
    fn linked_locator_names_the_checkout_file() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let root = directory.path().canonicalize()?;
        let admin = root.join("admin");
        fs::create_dir(&admin)?;
        fs::write(root.join(".git"), "gitdir: admin")?;
        fs::write(admin.join("commondir"), ".")?;
        let error = WorktreeContext::discover(&root)
            .err()
            .ok_or("expected an empty locator")?;
        assert_eq!(
            error.to_string(),
            format!(
                "invalid worktree administrative locator in {}: \"\"",
                root.join(".git").display()
            )
        );
        Ok(())
    }

    #[test]
    fn malformed_worktree_locators_name_the_files() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        let dot_git = directory.path().join(".git");
        let common_directory_file = directory.path().join("commondir");
        fs::write(&dot_git, "gitdir: \n")?;
        fs::write(&common_directory_file, "\n")?;
        let Err(gitdir_error) = read_git_directory_file(&dot_git) else {
            return Err("expected an invalid gitdir locator".into());
        };
        let Err(common_directory_error) = read_git_administrative_layout(directory.path()) else {
            return Err("expected an invalid commondir locator".into());
        };
        assert_eq!(
            gitdir_error.to_string(),
            format!(
                "Worktree file {} has no valid gitdir locator.",
                dot_git.display()
            )
        );
        assert_eq!(
            common_directory_error.to_string(),
            format!(
                "Worktree file {} has no common directory locator.",
                common_directory_file.display()
            )
        );
        Ok(())
    }

    #[test]
    fn an_empty_git_directory_is_not_a_repository() {
        let temporary_directory = tempdir().expect("temporary directory should exist");
        fs::create_dir(temporary_directory.path().join(".git"))
            .expect("empty git directory should exist");
        let child = temporary_directory.path().join("child");
        fs::create_dir(&child).expect("child directory should exist");
        let parent = temporary_directory
            .path()
            .parent()
            .expect("temporary directory should have a parent");
        let ceilings = DiscoveryCeilings::from_iter([parent.to_path_buf()]);

        assert!(matches!(
            WorktreeContext::discover_with_ceilings(&child, &ceilings),
            Err(LedgerError::RepositoryNotFound(_))
        ));
    }

    #[test]
    fn discovery_stops_at_the_ceiling() {
        let repository = test_support::scratch_repository();
        let ceiling = repository.path().join("ceiling");
        let child = ceiling.join("child");
        fs::create_dir_all(&child).expect("child directory should exist");
        let ceilings = DiscoveryCeilings::from_iter([ceiling]);

        assert!(matches!(
            WorktreeContext::discover_with_ceilings(&child, &ceilings),
            Err(LedgerError::RepositoryNotFound(_))
        ));
    }

    #[test]
    fn a_ceiling_named_through_a_symlink_stops_the_walk() {
        let repository = test_support::scratch_repository();
        let ceiling = repository.path().join("ceiling");
        let child = ceiling.join("child");
        fs::create_dir_all(&child).expect("child directory should exist");
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let link = temporary_directory.path().join("link");
        symlink(&ceiling, &link).expect("ceiling symlink should exist");
        let ceilings = DiscoveryCeilings::from_iter([link]);

        assert!(matches!(
            WorktreeContext::discover_with_ceilings(&child, &ceilings),
            Err(LedgerError::RepositoryNotFound(_))
        ));
    }

    #[test]
    fn a_ceiling_after_an_empty_entry_is_kept_as_given() {
        let repository = test_support::scratch_repository();
        let ceiling = repository.path().join("ceiling");
        let child = ceiling.join("child");
        fs::create_dir_all(&child).expect("child directory should exist");
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let link = temporary_directory.path().join("link");
        symlink(&ceiling, &link).expect("ceiling symlink should exist");
        let list =
            env::join_paths([PathBuf::new(), link.clone()]).expect("ceiling list should join");
        let ceilings = DiscoveryCeilings::from(list.as_os_str());

        let context = WorktreeContext::discover_with_ceilings(&child, &ceilings)
            .expect("an unresolved symlink ceiling should not stop discovery");

        assert_eq!(ceilings.0, [link]);
        assert_eq!(
            context.repository_root(),
            fs::canonicalize(repository.path()).expect("repository should canonicalize")
        );
    }

    #[test]
    fn a_ceiling_that_cannot_canonicalize_is_kept_as_given() {
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let missing_ceiling = temporary_directory.path().join("missing");

        let ceilings = DiscoveryCeilings::from_iter([missing_ceiling.clone()]);

        assert_eq!(ceilings.0, [missing_ceiling]);
    }

    #[test]
    fn a_relative_ceiling_is_dropped() {
        let ceilings = DiscoveryCeilings::from_iter([PathBuf::from("relative")]);

        assert_eq!(ceilings.0, Vec::<PathBuf>::new());
    }

    #[test]
    fn the_invocation_directory_is_examined_even_at_the_ceiling() {
        let repository = test_support::scratch_repository();
        let ceilings = DiscoveryCeilings::from_iter([repository.path().to_path_buf()]);

        let context = WorktreeContext::discover_with_ceilings(repository.path(), &ceilings)
            .expect("invocation directory should be discovered");

        assert_eq!(
            context.repository_root(),
            fs::canonicalize(repository.path()).expect("repository should canonicalize")
        );
    }

    #[test]
    fn a_ceiling_at_the_invocation_directory_does_not_stop_the_walk() {
        let repository = test_support::scratch_repository();
        let child = repository.path().join("child");
        fs::create_dir(&child).expect("child directory should exist");
        let ceilings = DiscoveryCeilings::from_iter([child.clone()]);

        let context = WorktreeContext::discover_with_ceilings(&child, &ceilings)
            .expect("the repository above the invocation directory should be discovered");

        assert_eq!(
            context.repository_root(),
            fs::canonicalize(repository.path()).expect("repository should canonicalize")
        );
    }

    #[test]
    fn a_ceiling_list_entry_that_is_not_utf8_leaves_the_other_ceilings() {
        let repository = test_support::scratch_repository();
        let ceiling = repository.path().join("ceiling");
        let child = ceiling.join("child");
        fs::create_dir_all(&child).expect("child directory should exist");
        let mut list = ceiling.into_os_string();
        list.push(":");
        list.push(OsStr::from_bytes(b"/\xff"));

        assert!(matches!(
            WorktreeContext::discover_with_ceilings(
                &child,
                &DiscoveryCeilings::from(list.as_os_str())
            ),
            Err(LedgerError::RepositoryNotFound(_))
        ));
    }

    #[test]
    fn git_file_without_common_directory_is_a_main_worktree() {
        let temporary_directory = tempdir().expect("temporary directory should exist");
        let repository_root = temporary_directory.path().join("worktree");
        let administrative_directory = temporary_directory.path().join("external-git");
        fs::create_dir(&repository_root).expect("worktree directory should exist");
        fs::create_dir(&administrative_directory).expect("administrative directory should exist");
        fs::write(
            repository_root.join(GIT_DIRECTORY_NAME),
            format!("gitdir: {}\n", administrative_directory.display()),
        )
        .expect("git directory file should write");

        let worktree_context =
            WorktreeContext::discover(&repository_root).expect("worktree should be discovered");
        let canonical_administrative_directory = fs::canonicalize(&administrative_directory)
            .expect("administrative directory should canonicalize");

        assert_eq!(worktree_context.worktree_kind(), WorktreeKind::Main);
        assert_eq!(
            worktree_context.administrative_directory(),
            canonical_administrative_directory
        );
        assert_eq!(
            worktree_context.common_git_directory(),
            canonical_administrative_directory
        );
    }

    impl WorktreeContext {
        pub(crate) fn test_entry_marker(
            &self,
            worktree: WorktreeId,
        ) -> Result<PathBuf, LedgerError> {
            self.entry_marker(worktree)
        }

        pub(crate) fn move_marker_to_git(&self, worktree: WorktreeId) -> IoResult<()> {
            let entry = CheckoutEntry::for_context(self).map_err(io::Error::other)?;
            entry.prepare()?;
            fs::rename(entry.run_marker(worktree), self.git_marker())
        }

        pub(crate) fn for_cover_test(
            root: &Path,
            worktree: WorktreeId,
        ) -> Result<(Self, PathBuf, PathBuf), Box<dyn Error>> {
            let git = root.join(GIT_DIRECTORY_NAME);
            fs::create_dir(&git)?;
            let RegisteredWorktreeAvailability::Readable(context) =
                Self::from_registered_root(root, &git.canonicalize()?)?
            else {
                return Err("missing checkout".into());
            };
            CheckoutEntry::for_context(&context)?.prepare()?;
            let git = context.git_marker();
            let entry = context.entry_marker(worktree)?;
            Ok((context, git, entry))
        }
    }

    fn main_context(root: &Path) -> Result<WorktreeContext, LedgerError> {
        WorktreeContext::build_registered(
            root,
            root.to_owned(),
            root.to_owned(),
            WorktreeKind::Main,
        )
    }

    #[test]
    fn git_marker_takes_priority_over_the_entry() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let context = main_context(root.path())?;
        let id = WorktreeId::new();
        let run = CoordinationRunId::new();
        let git = context.git_marker();
        let entry = context.entry_marker(id)?;
        CheckoutEntry::for_context(&context)?.prepare()?;
        fs::write(&entry, CoordinationRunId::new().to_string())?;
        fs::write(&git, run.to_string())?;
        assert!(matches!(
            context.existing_coordination_run(id)?,
            ExistingCoordinationRun::Present(found) if found == run
        ));
        fs::write(git, "invalid")?;
        assert!(matches!(
            context.existing_coordination_run(id)?,
            ExistingCoordinationRun::Absent
        ));
        Ok(())
    }

    #[test]
    fn marker_probe_retries_git_after_publication() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let context = main_context(root.path())?;
        let id = WorktreeId::new();
        let run = CoordinationRunId::new().to_string();
        let git = context.git_marker();
        let entry = context.entry_marker(id)?;
        CheckoutEntry::for_context(&context)?.prepare()?;
        fs::write(&entry, &run)?;
        let mut probes = Vec::new();
        let found = context.probe_marker(id, String::new(), |path| {
            probes.push(path.to_owned());
            let result = fs::read_to_string(path);
            if probes.len() == 1 {
                fs::write(&git, &run)?;
                fs::remove_file(&entry)?;
            }
            result
        })?;
        assert_eq!(probes, [git.clone(), entry, git]);
        assert_eq!(found, run);
        Ok(())
    }

    #[test]
    fn failed_entry_publication_keeps_the_git_marker() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let context = main_context(root.path())?;
        let id = WorktreeId::new();
        let run = CoordinationRunId::new();
        let entry = context.entry_marker(id)?;
        fs::create_dir_all(&entry)?;
        fs::write(entry.join("child"), "keep")?;
        fs::write(context.git_marker(), run.to_string())?;
        assert!(
            context
                .publish_coordination_run_marker(id, CoordinationRunId::new())
                .is_err()
        );
        assert!(entry.is_dir());
        assert!(matches!(
            context.existing_coordination_run(id)?,
            ExistingCoordinationRun::Present(found) if found == run
        ));
        assert!(context.remove_coordination_run_marker(id, run).is_err());
        assert!(!context.git_marker().try_exists()?);
        assert_eq!(fs::read_to_string(entry.join("child"))?, "keep");
        Ok(())
    }

    #[test]
    fn sweep_does_not_rename_an_unreadable_marker() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let context = main_context(root.path())?;
        let marker = context.git_marker();
        fs::write(&marker, [0xff])?;
        let directory = File::open(root.path())?;
        directory.set_modified(UNIX_EPOCH)?;
        let mut repairs = CheckoutRepairs::default();
        context.sweep_unidentified_git_marker(super::Registration::Main, &mut repairs);
        assert_eq!(repairs.failures.len(), 1);
        assert_eq!(repairs.failures[0].0, marker);
        assert_eq!(directory.metadata()?.modified()?, UNIX_EPOCH);
        assert_eq!(fs::read(&marker)?, [0xff]);
        fs::write(&marker, "damaged")?;
        let mut repaired = CheckoutRepairs::default();
        context.sweep_unidentified_git_marker(super::Registration::Main, &mut repaired);
        assert_eq!(repaired.failures, [] as [(PathBuf, String); 0]);
        assert!(!marker.try_exists()?);
        Ok(())
    }

    #[test]
    fn retirement_reports_the_first_preserved_marker() -> Result<(), Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let context = main_context(root.path())?;
        let id = WorktreeId::new();
        let released = CoordinationRunId::new();
        let same = released.to_string();
        let other = CoordinationRunId::new().to_string();
        let (same, other) = (same.as_str(), other.as_str());
        let invalid = "invalid";
        let git = context.git_marker();
        let entry = context.entry_marker(id)?;
        CheckoutEntry::for_context(&context)?.prepare()?;
        let entry_directory = File::open(entry.parent().ok_or("missing entry directory")?)?;
        let git_directory = File::open(context.administrative_directory())?;
        let removed = CoordinationRunMarkerRemoval::Removed;
        let different = CoordinationRunMarkerRemoval::PreservedDifferentRun;
        let malformed = CoordinationRunMarkerRemoval::PreservedMalformed;
        for (primary, fallback, expected) in [
            (same, same, removed),
            (same, other, different),
            (same, invalid, malformed),
            (other, same, different),
            (other, other, different),
            (other, invalid, different),
            (invalid, same, malformed),
            (invalid, other, malformed),
            (invalid, invalid, malformed),
        ] {
            fs::write(&git, primary)?;
            fs::write(&entry, fallback)?;
            // A rename changes the directory time even if a hard link restores the same inode.
            entry_directory.set_modified(UNIX_EPOCH)?;
            git_directory.set_modified(UNIX_EPOCH)?;
            assert_eq!(
                context.remove_coordination_run_marker(id, released)?,
                expected
            );
            for (path, contents, directory) in [
                (&git, primary, &git_directory),
                (&entry, fallback, &entry_directory),
            ] {
                if contents == same {
                    assert!(!path.try_exists()?);
                } else {
                    assert_eq!(
                        directory.metadata()?.modified()?,
                        UNIX_EPOCH,
                        "retirement changed the directory of a preserved marker at {}",
                        path.display()
                    );
                    assert_eq!(fs::read_to_string(path)?, contents);
                }
            }
        }
        fs::write(&entry, same)?;
        fs::write(&git, [0xff])?;
        git_directory.set_modified(UNIX_EPOCH)?;
        assert!(
            context
                .remove_coordination_run_marker(id, released)
                .is_err()
        );
        assert!(!entry.try_exists()?);
        assert_eq!(git_directory.metadata()?.modified()?, UNIX_EPOCH);
        Ok(())
    }

    #[test]
    fn detached_marker_retirement_preserves_a_concurrent_publication()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let id = WorktreeId::new();
        let (context, git, entry) = WorktreeContext::for_cover_test(root.path(), id)?;
        let released = CoordinationRunId::new();
        let replacement = CoordinationRunId::new();
        for path in [&git, &entry] {
            let publish = |run| -> Result<(), Box<dyn Error>> {
                context.publish_coordination_run_marker(id, run)?;
                if path == &git {
                    context.move_marker_to_git(id)?;
                }
                Ok(())
            };
            publish(released)?;
            let CoordinationRunMarkerAtRetirement::Detached(detached) =
                WorktreeContext::detach_coordination_run_marker(path.to_owned())?
            else {
                return Err("missing marker at retirement".into());
            };
            if path == &entry {
                // Another publisher fills the gap after the held check's last read.
                let checkout = CheckoutEntry::for_context(&context)?;
                let restored = context.update_marker(&checkout, id, released, || {
                    context.publish_coordination_run_marker(id, replacement)?;
                    Ok(MarkerUpdate::Create)
                })?;
                assert_eq!(restored, MarkerRestore::Changed);
            } else {
                publish(replacement)?;
            }
            assert_eq!(
                detached.retire(released)?,
                CoordinationRunMarkerRemoval::Removed
            );
            assert_eq!(fs::read_to_string(path)?.trim(), replacement.to_string());
            fs::remove_file(path)?;
        }
        Ok(())
    }
}
