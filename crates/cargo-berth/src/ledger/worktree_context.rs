//! Filesystem discovery of a worktree's repository, administrative, and ledger paths.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::fs::FileType;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
#[cfg(test)]
use std::sync::atomic::Ordering;

use uuid::Uuid;

use super::checkout_entry::CheckoutEntry;
use super::constants::COORDINATION_RUN_MARKER_FILE_NAME;
use super::constants::COORDINATION_RUN_MARKER_RETIREMENT_SUFFIX;
use super::constants::LEDGER_DIRECTORY_NAME;
use super::coordination_run_marker::CoordinationRunMarkerAtRetirement;
use super::coordination_run_marker::CoordinationRunMarkerRemoval;
use super::coordination_run_marker::DetachedCoordinationRunMarker;
use super::error::LedgerError;
use super::journal::WorktreeAdministrativeLocator;
use super::publication;
use crate::config::ConfigurationLookup;
use crate::ids::CoordinationRunId;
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

/// The usable coordination run already published by a checkout.
pub(crate) enum ExistingCoordinationRun {
    Present(CoordinationRunId),
    Absent,
}

/// The per-worktree Git directory that owns worktree and run identity markers.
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

    /// Return the files this worktree consults for its configuration.
    ///
    /// A linked worktree's common git directory is the main worktree's `.git`, so the
    /// main worktree root is its parent. A bare repository's common directory carries
    /// no such name and has no main worktree, so only the linked worktree's own file
    /// counts.
    pub(crate) fn configuration_lookup(&self) -> ConfigurationLookup<'_> {
        if self.worktree_kind == WorktreeKind::Linked
            && self.common_git_directory.file_name() == Some(GIT_DIRECTORY_NAME.as_ref())
            && let Some(main_repository_root) = self.common_git_directory.parent()
        {
            return ConfigurationLookup::OwnThenMain {
                repository_root: &self.repository_root,
                main_repository_root,
            };
        }
        ConfigurationLookup::Own {
            repository_root: &self.repository_root,
        }
    }

    /// Atomically publish the successful claimant's coordination-run marker.
    pub(crate) fn publish_coordination_run_marker(
        &self,
        coordination_run_id: CoordinationRunId,
    ) -> Result<(), LedgerError> {
        let marker_path = self
            .administrative_directory
            .0
            .join(COORDINATION_RUN_MARKER_FILE_NAME);
        let publication_attempt_id = Uuid::now_v7();
        let temporary_path = self.administrative_directory.0.join(format!(
            "{COORDINATION_RUN_MARKER_FILE_NAME}.{coordination_run_id}.{publication_attempt_id}.tmp"
        ));
        publication::replace(
            &self.administrative_directory.0,
            &marker_path,
            &temporary_path,
            format!("{coordination_run_id}\n").as_bytes(),
        )
        .map_err(LedgerError::Io)?;
        CheckoutEntry::for_context(self).publish_run(coordination_run_id);
        Ok(())
    }

    /// Read the marker that a newly created cover should join.
    pub(crate) fn existing_coordination_run(&self) -> Result<ExistingCoordinationRun, LedgerError> {
        let marker_path = self
            .administrative_directory
            .0
            .join(COORDINATION_RUN_MARKER_FILE_NAME);
        match fs::read_to_string(&marker_path) {
            Ok(value) => Ok(value.trim().parse().map_or(
                ExistingCoordinationRun::Absent,
                ExistingCoordinationRun::Present,
            )),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Ok(ExistingCoordinationRun::Absent)
            },
            Err(error) => Err(LedgerError::io(
                "read the coordination-run marker",
                &marker_path,
                error,
            )),
        }
    }

    /// Remove the marker only when it still names the released run.
    pub(crate) fn remove_coordination_run_marker(
        &self,
        released_run_id: CoordinationRunId,
    ) -> Result<CoordinationRunMarkerRemoval, LedgerError> {
        let outcome = match self.detach_coordination_run_marker()? {
            CoordinationRunMarkerAtRetirement::AlreadyAbsent => {
                CoordinationRunMarkerRemoval::AlreadyAbsent
            },
            CoordinationRunMarkerAtRetirement::Detached(detached_marker) => {
                detached_marker.retire(released_run_id)?
            },
        };
        if outcome == CoordinationRunMarkerRemoval::Removed {
            self.update_run_copy();
        }
        Ok(outcome)
    }

    // Retirement can restore a different marker or leave a concurrent publication in place.
    fn update_run_copy(&self) {
        let entry = CheckoutEntry::for_context(self);
        match self.existing_coordination_run() {
            Ok(ExistingCoordinationRun::Present(run)) => entry.publish_run(run),
            Ok(ExistingCoordinationRun::Absent) => entry.remove_run(),
            Err(_) => {},
        }
    }

    /// Remove a malformed or inactive marker while preserving an active run's marker.
    pub(crate) fn sweep_coordination_run_marker(
        &self,
        active_run_matches: impl Fn(CoordinationRunId) -> bool,
    ) -> Result<(), LedgerError> {
        let marker_path = self
            .administrative_directory
            .0
            .join(COORDINATION_RUN_MARKER_FILE_NAME);
        if fs::read_to_string(marker_path)
            .ok()
            .and_then(|marker| marker.trim().parse::<CoordinationRunId>().ok())
            .is_some_and(&active_run_matches)
        {
            return Ok(());
        }
        match self.detach_coordination_run_marker()? {
            CoordinationRunMarkerAtRetirement::AlreadyAbsent => Ok(()),
            CoordinationRunMarkerAtRetirement::Detached(detached_marker) => {
                detached_marker.sweep(active_run_matches)?;
                self.update_run_copy();
                Ok(())
            },
        }
    }

    fn detach_coordination_run_marker(
        &self,
    ) -> Result<CoordinationRunMarkerAtRetirement, LedgerError> {
        let marker_path = self
            .administrative_directory
            .0
            .join(COORDINATION_RUN_MARKER_FILE_NAME);
        let retirement_path = self.administrative_directory.0.join(format!(
            "{COORDINATION_RUN_MARKER_FILE_NAME}.{}.{COORDINATION_RUN_MARKER_RETIREMENT_SUFFIX}",
            Uuid::now_v7()
        ));
        match fs::rename(&marker_path, &retirement_path) {
            Ok(()) => Ok(CoordinationRunMarkerAtRetirement::Detached(
                DetachedCoordinationRunMarker {
                    administrative_directory: self.administrative_directory.0.clone(),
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
        Err(error) if error.kind() == ErrorKind::NotFound => {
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
    use std::ffi::OsStr;
    use std::fs;
    use std::fs::Permissions;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use std::path::PathBuf;

    use tempfile::tempdir;

    use super::COORDINATION_RUN_MARKER_FILE_NAME;
    use super::CoordinationRunMarkerAtRetirement;
    use super::CoordinationRunMarkerRemoval;
    use super::DiscoveryCeilings;
    use super::GIT_DIRECTORY_NAME;
    use super::GitFileLocation;
    use super::LEDGER_DIRECTORY_NAME;
    use super::WorktreeContext;
    use super::read_git_administrative_layout;
    use super::read_git_directory_file;
    use crate::ids::CoordinationRunId;
    use crate::ids::WorktreeKind;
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

    #[test]
    fn a_read_only_ledger_keeps_the_git_file_answers() -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        let context = WorktreeContext::discover(repository.path())?;
        let ledger = context.ledger_directory();
        fs::create_dir(&ledger)?;
        let original = fs::metadata(&ledger)?.permissions();
        fs::set_permissions(&ledger, Permissions::from_mode(0o555))?;
        let admin = context.administrative_directory();
        let identity = crate::ledger::worktree_identity(admin, context.worktree_kind())?;
        assert_eq!(crate::ledger::read_worktree_identity(admin)?, identity.id);
        let run = CoordinationRunId::new();
        context.publish_coordination_run_marker(run)?;
        let marker = admin.join(COORDINATION_RUN_MARKER_FILE_NAME);
        assert_eq!(fs::read_to_string(&marker)?.trim(), run.to_string());
        assert_eq!(
            context.remove_coordination_run_marker(run)?,
            CoordinationRunMarkerRemoval::Removed
        );
        assert!(!marker.exists());
        context.publish_coordination_run_marker(run)?;
        context.sweep_coordination_run_marker(|_| false)?;
        assert!(!marker.exists());
        fs::set_permissions(ledger, original)?;
        Ok(())
    }

    #[test]
    fn detached_marker_retirement_preserves_a_concurrent_publication()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository = test_support::scratch_repository();
        let worktree_context =
            WorktreeContext::discover(repository.path()).expect("worktree should be discovered");
        let released_run_id = CoordinationRunId::new();
        let replacement_run_id = CoordinationRunId::new();
        worktree_context
            .publish_coordination_run_marker(released_run_id)
            .expect("released run marker should publish");
        let marker_at_retirement = worktree_context
            .detach_coordination_run_marker()
            .expect("marker should detach");
        let detached_marker = match marker_at_retirement {
            CoordinationRunMarkerAtRetirement::Detached(detached_marker) => detached_marker,
            CoordinationRunMarkerAtRetirement::AlreadyAbsent => {
                return Err(std::io::Error::other(
                    "published marker must be present for retirement",
                )
                .into());
            },
        };
        worktree_context
            .publish_coordination_run_marker(replacement_run_id)
            .expect("replacement run marker should publish");

        let removal = detached_marker
            .retire(released_run_id)
            .expect("detached marker should retire");

        assert_eq!(removal, CoordinationRunMarkerRemoval::Removed);
        assert_eq!(
            fs::read_to_string(
                worktree_context
                    .administrative_directory()
                    .join(COORDINATION_RUN_MARKER_FILE_NAME)
            )
            .expect("replacement marker should remain")
            .trim(),
            replacement_run_id.to_string()
        );
        Ok(())
    }
}
