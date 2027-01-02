//! Repository reads whose supported forms need no Git child. Unsupported semantics
//! retain a named subprocess route; an unsuccessful read is never a missing fact.

const OPEN_GIT_REPOSITORY: &str = "open the Git repository";

const COMPARE_GIT_TREES: &str = "compare Git trees";

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::env::VarError;
use std::ffi::OsStr;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::io::Error;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

use gix::AttributeStack;
use gix::Commit;
use gix::ObjectId;
use gix::Reference;
use gix::Repository;
use gix::Tree;
use gix::attrs::StateRef;
use gix::bstr::BStr;
use gix::bstr::BString;
use gix::config::File;
use gix::config::Source;
use gix::diff;
use gix::diff::index::Change;
use gix::diff::tree::Recorder;
use gix::diff::tree::State;
use gix::diff::tree::recorder::Change as TreeChange;
use gix::filter::Pipeline;
use gix::fs::Capabilities;
use gix::index::Entry;
use gix::index::entry::Flags;
use gix::index::entry::Mode;
use gix::index::entry::Stat;
use gix::index::entry::stat::Options;
use gix::index::fs::Metadata;
use gix::object::Kind;
use gix::object::tree::EntryMode;
use gix::objs::TreeRefIter;
use gix::progress::Discard;
use gix::remote::Direction;
use gix::sec::Permission;
use gix::status::Item;
use gix::status::Platform;
use gix::status::UntrackedFiles;
use gix::status::index_worktree::iter::Summary;
use gix::status::tree_index::TrackRenames;
use gix::worktree::Index;
use gix::worktree::IndexPersistedOrInMemory;
use gix::worktree::stack::state::attributes;

use super::command;
use super::constants::GIT_BRANCH_CONFIGURATION_SECTION;
use super::constants::GIT_BRANCH_MERGE_KEY;
use super::constants::GIT_BRANCH_REMOTE_KEY;
use super::constants::GIT_CAT_FILE_COMMAND;
use super::constants::GIT_COMMIT_PEEL_SUFFIX;
use super::constants::GIT_CONFIG_COMMAND;
use super::constants::GIT_CONFIG_COUNT_ENVIRONMENT;
use super::constants::GIT_CONFIG_FALSE_VALUE;
use super::constants::GIT_CONFIG_KEY_PREFIX;
use super::constants::GIT_CONFIG_PARAMETERS_ENVIRONMENT;
use super::constants::GIT_CONFIG_VALUE_PREFIX;
use super::constants::GIT_CONFIG_ZERO_VALUE;
use super::constants::GIT_DIFF_COMMAND;
use super::constants::GIT_FILE_TYPE_MASK;
use super::constants::GIT_FILESYSTEM_MONITOR_KEY;
use super::constants::GIT_FILTER_ATTRIBUTE;
use super::constants::GIT_FOR_EACH_REF_COMMAND;
use super::constants::GIT_GC_AUTO_KEY;
use super::constants::GIT_GRAFTS_PATH;
use super::constants::GIT_HEAD_REVISION;
use super::constants::GIT_INHERITED_READ_ENVIRONMENT;
use super::constants::GIT_LITERAL_TOP_PATHSPEC_PREFIX;
use super::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::constants::GIT_LOCAL_REMOTE_VALUE;
use super::constants::GIT_MAINTENANCE_AUTO_KEY;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NO_EXTERNAL_DIFF_ARG;
use super::constants::GIT_NO_RENAMES_ARG;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_OBJECT_FORMAT_KEY;
use super::constants::GIT_PATHSPEC_SEPARATOR;
use super::constants::GIT_REF_STORAGE_KEY;
use super::constants::GIT_REFTABLE_STORAGE_VALUE;
use super::constants::GIT_REMOTE_ADDRESS_KEY;
use super::constants::GIT_REMOTE_CONFIGURATION_SECTION;
use super::constants::GIT_REPOSITORY_ENVIRONMENT;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::constants::GIT_SHA256_OBJECT_FORMAT_VALUE;
use super::constants::GIT_SPARSE_CHECKOUT_KEY;
use super::constants::GIT_SPLIT_INDEX_KEY;
use super::constants::GIT_SYMBOLIC_REF_COMMAND;
use super::constants::GIT_SYMMETRIC_RANGE_INFIX;
use super::constants::MAX_REF_DEPTH;
use super::constants::MAXIMUM_HEAD_LOOKUPS;
use super::constants::MAXIMUM_STATUS_PATHSPECS;
use super::constants::READ_WITHOUT_GIT_PROCESS;
use super::constants::RENAME_TRACKING_ENABLED;
use super::error::GitError;
use super::error::GitOutputSource;
use super::error::GitText;
use super::installation;
use super::merge_base::MergeRequired;
use super::merge_base::SharedHistory;
use super::object::BranchUpstream;
use super::object::CommitObjectResolution;
use super::refs::GIT_SHOW_REF_COMMAND;
use super::refs::HeadAttachment;
use super::refs::ReferenceLookup;
use super::refs::RetentionRefMutation;
use super::snapshot::CheckoutStatus;
use super::snapshot::EditedPathStatus;
use super::snapshot::HolderFilesRequest;
use super::timing::ScopeFallback;
use super::work;
use crate::holder_times;
use crate::holder_times::LockSite;
use crate::holder_times::StatusRead;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

/// Cases outside the in-process reader's compatibility contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GitReadRequirement {
    /// Git interprets repository environment beyond the cleared checkout selectors.
    RepositoryEnvironment,
    /// Command-line configuration is interpreted by Git, including conditional includes.
    ConfigurationEnvironment,
    /// This build reads SHA-1 objects; Git owns repositories using SHA-256.
    Sha256Objects,
    /// Git owns the reftable reference database.
    ReftableReferences,
    /// Git owns its configured filesystem monitor protocol.
    FileSystemMonitor,
    /// Sparse checkout and sparse-index expansion retain Git's status semantics.
    SparseCheckout,
    /// A split index requires Git's shared-index extension handling.
    SplitIndex,
    /// Git computes nested submodule dirtiness and ignore rules.
    SubmoduleStatus,
    /// Git combines the conflict stages into porcelain's seven conflict states.
    UnmergedIndex,
    /// Git treats intent-to-add entries specially in its tree/index comparison.
    IntentToAdd,
    /// `gix` waits for a filter driver without a time limit. A Git process has a time limit.
    FilterDriver,
    /// Git interprets registrations with unavailable metadata.
    ExtendedWorktreeRegistration,
    /// Symbolic refs outside HEAD retain Git's dereferencing and broken-ref behavior.
    SymbolicReference,
    /// Annotated tags require Git's commit-peeling semantics.
    AnnotatedTag,
    /// Revision syntax and abbreviated object names retain the existing batch protocol.
    RevisionExpression,
    /// Git must resolve object and history overrides.
    HistoryOverrides,
    /// Git chooses the first merge ref when a branch configures several upstreams.
    MultipleUpstreamBranches,
    /// Git resolves HEAD when it is configured as a local branch upstream.
    LocalUpstreamHead,
}

/// A successful in-process read or the precise semantics delegated to Git.
#[derive(Debug)]
pub(super) enum RepositoryRead<T> {
    InProcess(T),
    GitRequired(GitReadRequirement),
}

impl GitReadRequirement {
    /// Every unsupported form executes the existing Git read rather than supplying a fact.
    pub(super) fn execute<T>(
        self,
        subprocess: impl FnOnce() -> Result<T, GitError>,
    ) -> Result<T, GitError> {
        match self {
            Self::RepositoryEnvironment
            | Self::ConfigurationEnvironment
            | Self::Sha256Objects
            | Self::ReftableReferences
            | Self::FileSystemMonitor
            | Self::SparseCheckout
            | Self::SplitIndex
            | Self::SubmoduleStatus
            | Self::UnmergedIndex
            | Self::IntentToAdd
            | Self::FilterDriver
            | Self::ExtendedWorktreeRegistration
            | Self::SymbolicReference
            | Self::AnnotatedTag
            | Self::RevisionExpression
            | Self::HistoryOverrides
            | Self::MultipleUpstreamBranches
            | Self::LocalUpstreamHead => subprocess(),
        }
    }
}

impl Display for GitReadRequirement {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::RepositoryEnvironment => "an environment variable selects a different repository",
            Self::ConfigurationEnvironment => "the environment changes the Git configuration",
            Self::Sha256Objects => "the repository uses SHA-256 objects",
            Self::ReftableReferences => "the repository uses reftable references",
            Self::FileSystemMonitor => "the worktree uses a file system monitor",
            Self::SparseCheckout => "the worktree uses a sparse checkout",
            Self::SplitIndex => "the worktree uses a split index",
            Self::SubmoduleStatus => "the index has a submodule",
            Self::UnmergedIndex => "the index has a merge conflict",
            Self::IntentToAdd => "the index has an intent-to-add entry",
            Self::FilterDriver => "the status can start a filter driver",
            Self::ExtendedWorktreeRegistration => "a worktree registration is not readable",
            Self::SymbolicReference => "a symbolic reference has no direct commit",
            Self::AnnotatedTag => "a reference names an annotated tag",
            Self::RevisionExpression => "a revision is not a full reference or a commit",
            Self::HistoryOverrides => {
                "Git must resolve replacement refs, shallow history or grafts"
            },
            Self::MultipleUpstreamBranches => "a branch has more than one upstream branch",
            Self::LocalUpstreamHead => "the upstream branch of a local branch is HEAD",
        })
    }
}

impl<T> RepositoryRead<T> {
    /// Return an error for a read that needs Git, because the caller must not start a process.
    pub(super) fn without_git(self, root: &Path) -> Result<T, GitError> {
        match self {
            Self::InProcess(value) => Ok(value),
            Self::GitRequired(requirement) => {
                Err(failure(root, READ_WITHOUT_GIT_PROCESS, requirement))
            },
        }
    }

    pub(super) fn or_git(
        self,
        subprocess: impl FnOnce() -> Result<T, GitError>,
    ) -> Result<T, GitError> {
        match self {
            Self::InProcess(value) => Ok(value),
            Self::GitRequired(requirement) => requirement.execute(subprocess),
        }
    }
}

/// Open configuration during preparation, but observe each ref only when maintenance commits.
pub(super) struct RetentionRefReader {
    repository: RepositoryRead<Repository>,
}

impl RetentionRefReader {
    pub(super) fn new(root: &Path) -> Result<Self, GitError> {
        Ok(Self {
            repository: open(root)?,
        })
    }

    /// Bypass the mtime cache: packed refs may have been replaced without changing their timestamp.
    pub(super) fn required_writes(
        &self,
        writes: &[RetentionRefMutation],
    ) -> Result<RepositoryRead<Vec<RetentionRefMutation>>, GitError> {
        let repository = match &self.repository {
            RepositoryRead::InProcess(repository) => repository,
            RepositoryRead::GitRequired(requirement) => {
                return Ok(RepositoryRead::GitRequired(*requirement));
            },
        };
        let packed = repository.refs.open_packed_buffer().map_err(|error| {
            failure(
                repository.git_dir(),
                "read current packed retention refs",
                error,
            )
        })?;
        let mut required = Vec::new();
        for write in writes {
            let reference = repository
                .refs
                .try_find_packed(write.reference(), packed.as_ref())
                .map_err(|error| {
                    failure(
                        repository.git_dir(),
                        "look up packed retention reference",
                        error,
                    )
                })?;
            let current = match reference {
                Some(reference) => match reference.target.try_id() {
                    Some(id) => ReferenceLookup::Present(
                        GitOutputSource::InProcess(GIT_SHOW_REF_COMMAND, repository.git_dir())
                            .object_id(&id.to_string())?,
                    ),
                    None => {
                        return Ok(RepositoryRead::GitRequired(
                            GitReadRequirement::SymbolicReference,
                        ));
                    },
                },
                None => ReferenceLookup::Missing,
            };
            if !write.is_satisfied_by(&current) {
                required.push(write.clone());
            }
        }
        Ok(RepositoryRead::InProcess(required))
    }
}

/// Load strict configuration from every Git source, including its installation prefix.
pub(super) fn open(root: &Path) -> Result<RepositoryRead<Repository>, GitError> {
    open_with_allowed_system_config(root, OsStr::new("/dev/null"))
}

/// Allow one exact system path when a hook supplies checkout selectors.
fn open_with_allowed_system_config(
    root: &Path,
    allowed_path: &OsStr,
) -> Result<RepositoryRead<Repository>, GitError> {
    let clear_checkout_environment = GIT_REPOSITORY_ENVIRONMENT
        .iter()
        .any(|name| std::env::var_os(name).is_some());
    let mut system_config = None;
    if clear_checkout_environment {
        for name in GIT_INHERITED_READ_ENVIRONMENT {
            let Some(value) = std::env::var_os(name) else {
                continue;
            };
            if name != "GIT_CONFIG_SYSTEM" || value != allowed_path {
                return Ok(RepositoryRead::GitRequired(
                    GitReadRequirement::RepositoryEnvironment,
                ));
            }
            system_config = Some(value);
        }
    }
    if let RepositoryRead::GitRequired(reason) = configuration_overlay() {
        return Ok(RepositoryRead::GitRequired(reason));
    }
    let mut options = installation::open_options().map_err(GitError::Io)?;
    if clear_checkout_environment {
        // Deny checkout selectors as command::git_command does. This also hides
        // GIT_CONFIG_SYSTEM from gix, so supply the accepted path directly.
        options.permissions.env.git_prefix = Permission::Deny;
        if let Some(path) = system_config {
            options = options.system_config_path(path);
        }
    }
    // Preserve phase 24's spawn boundary even though installation discovery now has
    // an explicit, bounded command and gix receives the discovered file directly.
    work::record_repository_open();
    match LockSite::Open
        .run(|| gix::open_opts(root, options))
        .map_err(|error| GitError::file_io(OPEN_GIT_REPOSITORY, root, error))?
    {
        Ok(repository) => match repository_format(repository.config_snapshot().plumbing()) {
            RepositoryRead::InProcess(()) => {
                // gix 0.89 does not enable Git's default replacement refs. Delegate
                // object semantics whenever replacement history could be selected.
                let references = repository
                    .references()
                    .map_err(|error| failure(root, "open replacement references", error))?;
                let mut replacements = references
                    .prefixed("refs/replace/")
                    .map_err(|error| failure(root, "list replacement references", error))?;
                if std::env::var_os("GIT_REPLACE_REF_BASE").is_some()
                    || replacements.next().is_some()
                {
                    return Ok(RepositoryRead::GitRequired(
                        GitReadRequirement::HistoryOverrides,
                    ));
                }
                drop(replacements);
                drop(references);
                Ok(RepositoryRead::InProcess(repository))
            },
            RepositoryRead::GitRequired(reason) => Ok(RepositoryRead::GitRequired(reason)),
        },
        Err(error) => {
            // SHA-256 is rejected during open, before a repository snapshot exists.
            let (path, _) = gix::discover::upwards(root)
                .map_err(|cause| failure(root, "discover repository", cause))?;
            let (git_dir, _) = path.into_repository_and_work_tree_directories();
            let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
                Ok(relative) => git_dir.join(relative.trim()),
                Err(error) if error.kind() == ErrorKind::NotFound => git_dir,
                Err(error) => return Err(failure(root, "read common directory", error)),
            };
            let config =
                gix::config::File::from_path_no_includes(common_dir.join("config"), Source::Local)
                    .map_err(|error| failure(root, "read repository format", error))?;
            match repository_format(&config) {
                RepositoryRead::GitRequired(reason) => Ok(RepositoryRead::GitRequired(reason)),
                RepositoryRead::InProcess(()) => Err(failure(root, "open repository", error)),
            }
        },
    }
}

/// Maintenance overlays cannot affect these reads; other command configuration stays with Git.
fn configuration_overlay() -> RepositoryRead<()> {
    let unsupported = RepositoryRead::GitRequired(GitReadRequirement::ConfigurationEnvironment);
    if std::env::var_os(GIT_CONFIG_PARAMETERS_ENVIRONMENT).is_some() {
        return unsupported;
    }
    let count = match std::env::var(GIT_CONFIG_COUNT_ENVIRONMENT) {
        Ok(count) => match count.parse::<usize>() {
            Ok(count) => count,
            Err(_) => return unsupported,
        },
        Err(VarError::NotPresent) => return RepositoryRead::InProcess(()),
        Err(VarError::NotUnicode(_)) => return unsupported,
    };
    for index in 0..count {
        let Ok(key) = std::env::var(format!("{GIT_CONFIG_KEY_PREFIX}{index}")) else {
            return unsupported;
        };
        if !(key.eq_ignore_ascii_case(GIT_MAINTENANCE_AUTO_KEY)
            || key.eq_ignore_ascii_case(GIT_GC_AUTO_KEY))
            || std::env::var_os(format!("{GIT_CONFIG_VALUE_PREFIX}{index}")).is_none()
        {
            return unsupported;
        }
    }
    RepositoryRead::InProcess(())
}

/// Recognize storage formats before a missing loose ref can be mistaken for absence.
fn repository_format(config: &File) -> RepositoryRead<()> {
    if config
        .string(GIT_OBJECT_FORMAT_KEY)
        .is_some_and(|format| format.as_slice() == GIT_SHA256_OBJECT_FORMAT_VALUE.as_bytes())
    {
        return RepositoryRead::GitRequired(GitReadRequirement::Sha256Objects);
    }
    if config
        .string(GIT_REF_STORAGE_KEY)
        .is_some_and(|format| format.as_slice() == GIT_REFTABLE_STORAGE_VALUE.as_bytes())
    {
        return RepositoryRead::GitRequired(GitReadRequirement::ReftableReferences);
    }
    RepositoryRead::InProcess(())
}

/// Convert backend failures at the boundary, retaining the failed operation.
pub(super) fn failure(
    root: &Path,
    activity: &'static str,
    error: impl std::fmt::Display,
) -> GitError {
    GitError::RepositoryReadFailed {
        activity,
        diagnostic: format!("{}: {error}", root.display()),
    }
}

/// Identify status settings whose Git behavior requires the subprocess route.
fn status_configuration(config: &File) -> RepositoryRead<()> {
    for (key, reason) in [
        (
            GIT_FILESYSTEM_MONITOR_KEY,
            GitReadRequirement::FileSystemMonitor,
        ),
        (GIT_SPARSE_CHECKOUT_KEY, GitReadRequirement::SparseCheckout),
        (GIT_SPLIT_INDEX_KEY, GitReadRequirement::SplitIndex),
    ] {
        if config.string(key).is_some_and(|value| {
            value.as_slice() != GIT_CONFIG_FALSE_VALUE.as_bytes()
                && value.as_slice() != GIT_CONFIG_ZERO_VALUE.as_bytes()
        }) {
            return RepositoryRead::GitRequired(reason);
        }
    }
    RepositoryRead::InProcess(())
}

#[cfg(test)]
fn status(root: &Path) -> Result<RepositoryRead<Vec<u8>>, GitError> {
    Ok(match status_for_pathspecs(root, &[])? {
        RepositoryRead::InProcess(status) => RepositoryRead::InProcess(status.porcelain),
        RepositoryRead::GitRequired(reason) => RepositoryRead::GitRequired(reason),
    })
}

/// Open a checkout and its index if the status of the checkout needs no Git process.
fn status_index(root: &Path) -> Result<RepositoryRead<(Repository, Index)>, GitError> {
    let repository = match open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    if let RepositoryRead::GitRequired(reason) = status_configuration(&repository.config_snapshot())
    {
        return Ok(RepositoryRead::GitRequired(reason));
    }
    let index = holder_times::index(|| repository.index_or_empty())
        .map_err(|error| failure(root, "read index", error))?;
    if index.entries().iter().any(|entry| entry.stage_raw() != 0) {
        return Ok(RepositoryRead::GitRequired(
            GitReadRequirement::UnmergedIndex,
        ));
    }
    if index
        .entries()
        .iter()
        .any(|entry| entry.mode == Mode::COMMIT)
    {
        return Ok(RepositoryRead::GitRequired(
            GitReadRequirement::SubmoduleStatus,
        ));
    }
    Ok(RepositoryRead::InProcess((repository, index)))
}

/// Open the attributes that a status applies to the files of the checkout.
fn attribute_stack<'repository>(
    root: &Path,
    repository: &'repository Repository,
    index: &Index,
) -> Result<AttributeStack<'repository>, GitError> {
    repository
        .attributes_only(index, attributes::Source::WorktreeThenIdMapping)
        .map_err(|error| failure(root, "configure attributes", error))
}

/// Whether a failed metadata read proves that nothing is at the path.
fn is_absent(error: &Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

/// Whether the `filter` attribute of a file names a configured filter driver.
#[derive(Clone, Copy)]
enum DriverSelection {
    Selected,
    Unselected,
}

impl From<bool> for DriverSelection {
    fn from(selects_driver: bool) -> Self {
        if selects_driver {
            Self::Selected
        } else {
            Self::Unselected
        }
    }
}

/// Require Git if the status of one file can start a filter driver.
///
/// A file with unreadable attributes can select a driver, so an error counts as
/// `DriverSelection::Selected`. An error of the status is not safe here: the holder then counts
/// as not read, and an edit of a file that it did not reserve can pass.
fn filter_driver_read<E>(
    driver_selection: Result<DriverSelection, E>,
    content_read_is_possible: impl FnOnce() -> bool,
) -> RepositoryRead<()> {
    match driver_selection.unwrap_or(DriverSelection::Selected) {
        DriverSelection::Selected if content_read_is_possible() => {
            RepositoryRead::GitRequired(GitReadRequirement::FilterDriver)
        },
        DriverSelection::Selected | DriverSelection::Unselected => RepositoryRead::InProcess(()),
    }
}

/// Require Git if the status of the `pathspecs` can start a filter driver.
///
/// `gix` starts the driver of a file when it reads the content of the file. Without a configured
/// driver, this check reads no file. With one, it reads the attribute files for the tracked files
/// that the `pathspecs` select. It reads the metadata only of a file that selects a driver or whose
/// attributes are not readable.
fn filter_drivers(
    root: &Path,
    repository: &Repository,
    index: &Index,
    pathspecs: &[BString],
) -> Result<RepositoryRead<()>, GitError> {
    let mut drivers = Pipeline::options(repository)
        .map_err(|error| failure(root, "read filter drivers", error))?
        .drivers;
    // `gix` also tries to start an empty command. Git ignores it.
    drivers.retain(|driver| driver.clean.is_some() || driver.process.is_some());
    if drivers.is_empty() {
        return Ok(RepositoryRead::InProcess(()));
    }
    // Without the attributes, each file can select a driver. This read is before the read of the
    // `pathspecs`, so a cause that stops both reads needs Git and is no error.
    let Ok(mut stack) = attribute_stack(root, repository, index) else {
        return Ok(RepositoryRead::GitRequired(
            GitReadRequirement::FilterDriver,
        ));
    };
    let mut pathspec = repository
        .pathspec(
            false,
            pathspecs,
            true,
            index,
            attributes::Source::WorktreeThenIdMapping,
        )
        .map_err(|error| failure(root, "read status pathspecs", error))?;
    let metadata = IndexedMetadata::new(root, repository, index)?;
    let entries = index
        .prefixed_entries(pathspec.search().common_prefix())
        .unwrap_or_default();
    let Some(first) = entries.first() else {
        return Ok(RepositoryRead::InProcess(()));
    };
    // Make `selected` after the first `at_entry`, so that a macro in a root attribute file cannot
    // hide a driver. `status_with_a_filter_driver_in_a_macro_uses_git` tests this case.
    let mut driver_selection = stack
        .at_entry(first.path(index), Some(first.mode))
        .map(|_| DriverSelection::Unselected);
    let mut selected = stack.selected_attribute_matches([GIT_FILTER_ATTRIBUTE]);
    for entry in entries {
        let relative_path = entry.path(index);
        if !pathspec.is_included(relative_path, Some(false)) {
            continue;
        }
        // After an error, the state of `stack` is not known. The error then stays for each later
        // file.
        if driver_selection.is_ok() {
            driver_selection = stack
                .at_entry(relative_path, Some(entry.mode))
                .map(|platform| {
                    let selects_driver = platform.matching_attributes(&mut selected)
                        && selected.iter_selected().any(|attribute| {
                            matches!(
                                attribute.assignment.state,
                                StateRef::Value(name)
                                    if drivers.iter().any(|driver| driver.name == name.as_bstr())
                            )
                        });
                    selects_driver.into()
                });
        }
        let path = gix::path::from_bstr(relative_path)
            .map_err(|error| failure(root, "read an index path", error))?;
        let read = filter_driver_read(driver_selection.as_ref().copied(), || {
            metadata.content_read_is_possible(&path, entry)
        });
        if matches!(read, RepositoryRead::GitRequired(_)) {
            return Ok(read);
        }
    }
    Ok(RepositoryRead::InProcess(()))
}

/// Configure a status that names each untracked file and finds no renames in the worktree. Give
/// the same `pathspecs` to its iterator. The status starts a filter driver only if a file or its
/// attributes change after the check in `filter_drivers`.
fn status_platform<'repository>(
    root: &Path,
    repository: &'repository Repository,
    index: Index,
    pathspecs: &[BString],
) -> Result<RepositoryRead<Platform<'repository, Discard>>, GitError> {
    if let RepositoryRead::GitRequired(reason) =
        filter_drivers(root, repository, &index, pathspecs)?
    {
        return Ok(RepositoryRead::GitRequired(reason));
    }
    let dirwalk = repository
        .dirwalk_options()
        .map_err(|error| failure(root, "configure untracked files", error))?;
    let platform = repository
        .status(Discard)
        .map_err(|error| failure(root, "configure status", error))?
        .index(IndexPersistedOrInMemory::Persisted(index))
        .index_worktree_options_mut(|options| options.dirwalk_options = Some(dirwalk))
        .untracked_files(UntrackedFiles::Files)
        .index_worktree_rewrites(None);
    Ok(RepositoryRead::InProcess(platform))
}

/// Read the no-renames porcelain columns that drift uses.
pub(super) fn status_for_pathspecs(
    root: &Path,
    pathspecs: &[String],
) -> Result<RepositoryRead<CheckoutStatus>, GitError> {
    if pathspecs.is_empty() {
        StatusRead::Complete.record();
    }
    read_pathspecs(root, pathspecs)
}

fn promote_status(root: &Path) -> Result<RepositoryRead<CheckoutStatus>, GitError> {
    StatusRead::Promoted.record();
    read_pathspecs(root, &[])
}

fn read_pathspecs(
    root: &Path,
    pathspecs: &[String],
) -> Result<RepositoryRead<CheckoutStatus>, GitError> {
    let (repository, index) = match status_index(root)? {
        RepositoryRead::InProcess(read) => read,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let pathspecs: Vec<_> = pathspecs
        .iter()
        .map(|pathspec| BString::from(pathspec.as_bytes()))
        .collect();
    let platform = match status_platform(root, &repository, index, &pathspecs)? {
        RepositoryRead::InProcess(platform) => platform,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let changes = platform
        .tree_index_track_renames(TrackRenames::Disabled)
        .into_iter(pathspecs)
        .map_err(|error| failure(root, "read status", error))?;
    let mut columns = StatusColumns::default();
    for change in changes {
        let change = change.map_err(|error| failure(root, "read status entry", error))?;
        let path = change.location().to_vec();
        match change {
            Item::TreeIndex(change) => {
                let column = match change {
                    Change::Addition { .. } => b'A',
                    Change::Deletion { .. } => b'D',
                    Change::Modification {
                        previous_entry_mode,
                        entry_mode,
                        ..
                    } => modification_column(previous_entry_mode.bits(), entry_mode.bits()),
                    Change::Rewrite { .. } => {
                        return Err(failure(root, "read index changes", RENAME_TRACKING_ENABLED));
                    },
                };
                columns.of(path)[0] = column;
            },
            Item::IndexWorktree(change) => {
                if let RepositoryRead::GitRequired(reason) =
                    columns.record_worktree(root, path, change.summary())?
                {
                    return Ok(RepositoryRead::GitRequired(reason));
                }
            },
        }
    }
    Ok(RepositoryRead::InProcess(columns.into_status(root)))
}

/// Whether a symbolic link is in the path from the checkout root to a folder.
#[derive(Clone, Copy, Eq, PartialEq)]
enum FolderPath {
    Real,
    /// The path has a symbolic link, or the folder is not available.
    Linked,
}

/// Proves from file metadata alone that the worktree agrees with the index.
struct IndexedMetadata<'read> {
    root:         &'read Path,
    actual_root:  PathBuf,
    index:        &'read Index,
    stat:         Options,
    filesystem:   Capabilities,
    folder_paths: HashMap<PathBuf, FolderPath>,
}

impl<'read> IndexedMetadata<'read> {
    fn new(
        root: &'read Path,
        repository: &Repository,
        index: &'read Index,
    ) -> Result<Self, GitError> {
        Ok(Self {
            root,
            actual_root: root
                .canonicalize()
                .map_err(|error| failure(root, "resolve the checkout", error))?,
            index,
            stat: repository
                .stat_options()
                .map_err(|error| failure(root, "configure file metadata", error))?,
            filesystem: repository
                .filesystem_options()
                .map_err(|error| failure(root, "configure the file system", error))?,
            folder_paths: HashMap::new(),
        })
    }

    /// Whether the file certainly has no change against its index entry.
    ///
    /// `false` is no proof of a change. Git compares the content of such a file, or its ignore
    /// rules.
    fn agrees(&mut self, file: &ReservationScopePath, entry: Option<&Entry>) -> bool {
        let path = Path::new(file.as_str());
        let Some(entry) = entry else {
            return Metadata::from_path_no_follow(&self.root.join(path))
                .is_err_and(|error| is_absent(&error));
        };
        self.entry_agrees(path, entry) && self.is_in_real_folder(file)
    }

    /// Whether the metadata at this path is the metadata of the index entry. A symbolic link in
    /// the path can lead to a different file.
    fn entry_agrees(&self, path: &Path, entry: &Entry) -> bool {
        let Ok(metadata) = Metadata::from_path_no_follow(&self.root.join(path)) else {
            return false;
        };
        // Git sets the size to zero when the recorded metadata proves nothing.
        entry.stat.size != 0 && self.metadata_agrees(&metadata, entry)
    }

    /// Whether a status of `gix` can read the content of the file. `true` is the answer when this
    /// is not certain.
    fn content_read_is_possible(&self, path: &Path, entry: &Entry) -> bool {
        if entry
            .flags
            .intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE)
        {
            return false;
        }
        let Ok(metadata) = Metadata::from_path_no_follow(&self.root.join(path)) else {
            return true;
        };
        let has_empty_blob = entry.id.is_empty_blob();
        let has_empty_record = entry.stat.size == 0;
        // A different size proves a change, but a record of zero can be a mark that Git set.
        if u64::from(entry.stat.size) != metadata.len() && (has_empty_blob || !has_empty_record) {
            return false;
        }
        // `gix` reads a file again if only one of its blob and its recorded size is empty.
        has_empty_blob != has_empty_record || !self.metadata_agrees(&metadata, entry)
    }

    /// Whether this metadata is the recorded metadata, without a check of a recorded size of zero.
    fn metadata_agrees(&self, metadata: &Metadata, entry: &Entry) -> bool {
        self.stat.check_stat
            && !entry.flags.intersects(
                Flags::INTENT_TO_ADD | Flags::ASSUME_VALID | Flags::SKIP_WORKTREE | Flags::REMOVE,
            )
            && entry
                .mode
                .change_to_match_fs(
                    metadata,
                    self.filesystem.symlink,
                    self.filesystem.executable_bit,
                )
                .is_none()
            && Stat::from_fs(metadata).is_ok_and(|current| {
                current.matches(&entry.stat, self.stat)
                    && !current.is_racy(self.index.timestamp(), self.stat)
            })
    }

    /// A moved folder keeps the metadata of its files. A link at its old place then shows them.
    fn is_in_real_folder(&mut self, file: &ReservationScopePath) -> bool {
        let Some(folder) = Path::new(file.as_str()).parent() else {
            return true;
        };
        if let Some(folder_path) = self.folder_paths.get(folder) {
            return *folder_path == FolderPath::Real;
        }
        let is_real = self
            .root
            .join(folder)
            .canonicalize()
            .is_ok_and(|actual| actual == self.actual_root.join(folder));
        let folder_path = if is_real {
            FolderPath::Real
        } else {
            FolderPath::Linked
        };
        self.folder_paths.insert(folder.to_owned(), folder_path);
        is_real
    }
}

/// Read the porcelain columns of some files. Each file is a literal path from the checkout root.
///
/// A complete status decodes every tree of `HEAD`, reads the metadata of every tracked file and
/// lists every folder. This read does each of these steps only for `files`. A file that its
/// metadata proves unchanged costs one metadata read and one index lookup. While the index has a
/// staged change, each file also costs a lookup in the trees of `HEAD`. Above
/// `MAXIMUM_HEAD_LOOKUPS` of these files or `MAXIMUM_STATUS_PATHSPECS` files without that proof,
/// the complete status is cheaper, and this read returns it.
pub(super) fn status_for_files(
    root: &Path,
    files: &[ReservationScopePath],
) -> Result<RepositoryRead<CheckoutStatus>, GitError> {
    StatusRead::Selected.record();
    let (mut repository, index) = match status_index(root)? {
        RepositoryRead::InProcess(read) => read,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    // The files share most of their parent trees.
    repository
        .object_cache_size_if_unset(repository.compute_object_cache_size_for_tree_diffs(&index));
    let head = repository
        .head_tree()
        .map_err(|error| failure(root, "read the HEAD tree", error))?;
    // Git records in the index which tree it holds, until a staged change ends that record.
    let nothing_staged = index
        .tree()
        .is_some_and(|tree| tree.num_entries.is_some() && tree.id == head.id);
    if !nothing_staged && files.len() > MAXIMUM_HEAD_LOOKUPS {
        return promote_status(root);
    }
    let mut columns = StatusColumns::default();
    let mut metadata = IndexedMetadata::new(root, &repository, &index)?;
    let mut unproven = Vec::new();
    for file in files {
        let entry = index.entry_by_path(file.as_str().into());
        if !metadata.agrees(file, entry) {
            unproven.push(file);
        }
        if nothing_staged {
            continue;
        }
        let committed = head
            .lookup_entry_by_path(file.as_str())
            .map_err(|error| failure(root, "read a HEAD tree entry", error))?
            .filter(|entry| !entry.mode().is_tree())
            .map(|entry| {
                let mode = EntryMode::from(entry.mode().kind());
                (u32::from(mode.value()), entry.object_id())
            });
        let staged = entry
            // Git reports a file with only an intent to add as not staged.
            .filter(|entry| !entry.flags.contains(Flags::INTENT_TO_ADD))
            .map(|entry| (entry.mode.bits(), entry.id));
        let column = match (committed, staged) {
            (None, Some(_)) => b'A',
            (Some(_), None) => b'D',
            (Some(committed), Some(staged)) if committed != staged => {
                modification_column(committed.0, staged.0)
            },
            _ => continue,
        };
        columns.of(file.as_str().into())[0] = column;
    }
    // Git reads an empty pathspec list as every file.
    if unproven.is_empty() {
        return Ok(RepositoryRead::InProcess(columns.into_status(root)));
    }
    if unproven.len() > MAXIMUM_STATUS_PATHSPECS {
        return promote_status(root);
    }
    let pathspecs: Vec<_> = unproven
        .into_iter()
        .map(|file| BString::from(format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{file}")))
        .collect();
    let platform = match status_platform(root, &repository, index, &pathspecs)? {
        RepositoryRead::InProcess(platform) => platform,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let changes = platform
        .into_index_worktree_iter(pathspecs)
        .map_err(|error| failure(root, "read status", error))?;
    for change in changes {
        let change = change.map_err(|error| failure(root, "read status entry", error))?;
        let path = change.rela_path().to_vec();
        if let RepositoryRead::GitRequired(reason) =
            columns.record_worktree(root, path, change.summary())?
        {
            return Ok(RepositoryRead::GitRequired(reason));
        }
    }
    Ok(RepositoryRead::InProcess(columns.into_status(root)))
}

/// The porcelain letter for a file whose recorded mode or content changed.
const fn modification_column(previous_mode: u32, mode: u32) -> u8 {
    if previous_mode & GIT_FILE_TYPE_MASK == mode & GIT_FILE_TYPE_MASK {
        b'M'
    } else {
        b'T'
    }
}

/// The porcelain columns of each tracked change, and each untracked path.
#[derive(Default)]
struct StatusColumns {
    tracked:   BTreeMap<Vec<u8>, [u8; 2]>,
    untracked: BTreeSet<Vec<u8>>,
}

impl StatusColumns {
    fn of(&mut self, path: Vec<u8>) -> &mut [u8; 2] { self.tracked.entry(path).or_insert(*b"  ") }

    /// Record one difference between the index and the worktree, or name why Git must report it.
    fn record_worktree(
        &mut self,
        root: &Path,
        path: Vec<u8>,
        change: Option<Summary>,
    ) -> Result<RepositoryRead<()>, GitError> {
        match change {
            Some(Summary::Added) => {
                self.untracked.insert(path);
            },
            Some(Summary::Removed) => self.of(path)[1] = b'D',
            Some(Summary::TypeChange) => self.of(path)[1] = b'T',
            Some(Summary::Modified) => self.of(path)[1] = b'M',
            Some(Summary::Conflict) => {
                return Ok(RepositoryRead::GitRequired(
                    GitReadRequirement::UnmergedIndex,
                ));
            },
            Some(Summary::IntentToAdd) => {
                return Ok(RepositoryRead::GitRequired(GitReadRequirement::IntentToAdd));
            },
            Some(Summary::Renamed | Summary::Copied) => {
                return Err(failure(
                    root,
                    "read worktree changes",
                    RENAME_TRACKING_ENABLED,
                ));
            },
            None => {},
        }
        Ok(RepositoryRead::InProcess(()))
    }

    fn into_status(self, root: &Path) -> CheckoutStatus {
        checkout_status(root, self.tracked, self.untracked)
    }
}

fn checkout_status(
    root: &Path,
    paths: BTreeMap<Vec<u8>, [u8; 2]>,
    untracked: BTreeSet<Vec<u8>>,
) -> CheckoutStatus {
    let mut bytes = porcelain_status(paths);
    bytes.extend(porcelain_status(
        untracked.into_iter().map(|path| (path, *b"??")).collect(),
    ));
    CheckoutStatus {
        source:    GitOutputSource::InProcess("status", root)
            .description()
            .into_string(),
        porcelain: bytes,
    }
}

/// Serialize tracked changes before untracked paths in Git's NUL-delimited format.
fn porcelain_status(paths: BTreeMap<Vec<u8>, [u8; 2]>) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut paths: Vec<_> = paths.into_iter().collect();
    paths.sort_by_key(|(_, columns)| *columns == *b"??");
    for (path, columns) in paths {
        if columns == *b"  " {
            continue;
        }
        bytes.extend_from_slice(&columns);
        bytes.push(b' ');
        bytes.extend_from_slice(&path);
        bytes.push(0);
    }
    bytes
}

/// Return the `files` whose change a status certainly shows.
///
/// A status is silent about an ignored file, and about a tracked file that the index marks as
/// unchanged without a look at it. No file is in the result when only Git can read the status.
///
/// Without its attributes, a changed file can look unchanged. So no file is in the result when the
/// metadata or the attributes of one of the other `files` are not readable. An absent file needs no
/// attributes, because a status shows its deletion without its content.
pub(crate) fn files_that_status_can_show(
    root: &Path,
    mut files: Vec<ReservationScopePath>,
) -> Result<Vec<ReservationScopePath>, GitError> {
    let RepositoryRead::InProcess((repository, index)) = status_index(root)? else {
        return Ok(Vec::new());
    };
    files.retain(|file| {
        index.entry_by_path(file.as_str().into()).map_or_else(
            || {
                Metadata::from_path_no_follow(&root.join(file.as_str()))
                    .is_err_and(|error| is_absent(&error))
            },
            |entry| {
                !entry
                    .flags
                    .intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE)
            },
        )
    });
    if files.is_empty() {
        return Ok(files);
    }
    let Ok(mut stack) = attribute_stack(root, &repository, &index) else {
        return Ok(Vec::new());
    };
    let attributes_are_known = attributes_are_known(root, &files, |file| {
        stack
            .at_entry(BStr::new(file.as_str()), Some(Mode::FILE))
            .map(|_| ())
    });
    Ok(if attributes_are_known {
        files
    } else {
        Vec::new()
    })
}

/// Whether `read_attributes` and the metadata read succeed for each of the `files` that is there.
fn attributes_are_known<E>(
    root: &Path,
    files: &[ReservationScopePath],
    mut read_attributes: impl FnMut(&ReservationScopePath) -> Result<(), E>,
) -> bool {
    files.iter().all(|file| {
        Metadata::from_path_no_follow(&root.join(file.as_str()))
            .map_or_else(|error| is_absent(&error), |_| read_attributes(file).is_ok())
    })
}

/// Require Git for a history whose parent links the shallow file or [`GIT_GRAFTS_PATH`] replaces.
pub(super) fn history_overrides(repository: &Repository) -> Result<RepositoryRead<()>, GitError> {
    let shallow = repository
        .is_shallow()
        .map_err(|error| failure(repository.git_dir(), "read shallow boundary", error))?;
    Ok(
        if shallow || repository.common_dir().join(GIT_GRAFTS_PATH).exists() {
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        } else {
            RepositoryRead::InProcess(())
        },
    )
}

/// Verify both sides of a ref update without using cached parent links.
pub(crate) fn has_complete_history(root: &Path, tips: &[&GitObjectId]) -> bool {
    let Ok(RepositoryRead::InProcess(repository)) = open(root) else {
        return false;
    };
    let Ok(RepositoryRead::InProcess(())) = history_overrides(&repository) else {
        return false;
    };
    let ids = tips
        .iter()
        .map(|tip| gix::ObjectId::from_hex(tip.to_string().as_bytes()))
        .collect::<Result<Vec<_>, _>>();
    let Ok(ids) = ids else {
        return false;
    };
    let Ok(mut walk) = repository.rev_walk(ids).use_commit_graph(false).all() else {
        return false;
    };
    walk.all(|commit| commit.is_ok())
}

pub(super) fn attachment(root: &Path) -> Result<RepositoryRead<HeadAttachment>, GitError> {
    let repository = match open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let head = repository
        .head()
        .map_err(|error| failure(root, "read HEAD attachment", error))?;
    if matches!(&head.kind, gix::head::Kind::Symbolic(reference) if reference.target.try_id().is_none())
    {
        return Ok(RepositoryRead::GitRequired(
            GitReadRequirement::SymbolicReference,
        ));
    }
    let attachment = match head.referent_name() {
        Some(name) => {
            let reference = name.as_bstr().to_string();
            HeadAttachment::Branch {
                full_ref: GitOutputSource::InProcess(GIT_SYMBOLIC_REF_COMMAND, root)
                    .reference(&reference)?,
            }
        },
        None => HeadAttachment::Detached,
    };
    Ok(RepositoryRead::InProcess(attachment))
}

fn without_commit_peel(expression: &str) -> &str {
    expression
        .strip_suffix(GIT_COMMIT_PEEL_SUFFIX)
        .unwrap_or(expression)
}

pub(super) fn full_reference_name(expression: &str) -> Option<&str> {
    expression
        .starts_with("refs/")
        .then(|| without_commit_peel(expression))
}

// gix also tries longer names when the requested reference does not exist.
fn exact_reference<'repo>(
    repository: &'repo Repository,
    root: &Path,
    name: &str,
    activity: &'static str,
) -> Result<Option<Reference<'repo>>, GitError> {
    let find = |requested: &BStr| {
        repository
            .try_find_reference(requested)
            .map(|found| found.filter(|reference| reference.name().as_bstr() == requested))
            .map_err(|error| failure(root, activity, error))
    };
    let mut current = find(BStr::new(name))?;
    for _ in 1..MAX_REF_DEPTH {
        let Some(reference) = current else {
            return Ok(None);
        };
        let target = reference.target();
        let Some(next) = target.try_name() else {
            return Ok(Some(reference));
        };
        current = find(next.as_bstr())?;
    }
    Ok(current.filter(|reference| reference.try_id().is_some()))
}

pub(super) fn reference(
    root: &Path,
    name: &str,
) -> Result<RepositoryRead<ReferenceLookup>, GitError> {
    let repository = match open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    match exact_reference(&repository, root, name, "read reference")? {
        Some(reference) if reference.name().as_bstr() != BStr::new(name) => Ok(
            RepositoryRead::GitRequired(GitReadRequirement::SymbolicReference),
        ),
        Some(reference) => Ok(RepositoryRead::InProcess(ReferenceLookup::Present(
            GitOutputSource::InProcess(GIT_REV_PARSE_COMMAND, root)
                .object_id(&reference.id().to_string())?,
        ))),
        None => Ok(RepositoryRead::InProcess(ReferenceLookup::Missing)),
    }
}

/// One worker's lazy native repository, dropped with its batch. Unsupported expressions
/// retain Git's existing protocol without opening a native reader.
pub(super) struct CommitRepositoryReader<'root> {
    root:       &'root Path,
    repository: OnceCell<Result<RepositoryRead<Repository>, Arc<GitError>>>,
}

impl<'root> CommitRepositoryReader<'root> {
    pub(super) const fn new(root: &'root Path) -> Self {
        Self {
            root,
            repository: OnceCell::new(),
        }
    }

    pub(super) fn repository(&self) -> Result<&RepositoryRead<Repository>, GitError> {
        self.repository
            .get_or_init(|| open(self.root).map_err(Arc::new))
            .as_ref()
            .map_err(|error| GitError::SnapshotReadFailed(Arc::clone(error)))
    }

    /// Read exact object IDs, full refs and HEAD. Other expressions keep the shared Git batch.
    pub(super) fn commit(
        &self,
        expression: &str,
    ) -> Result<RepositoryRead<CommitObjectResolution>, GitError> {
        let full_reference = full_reference_name(expression);
        let reference_name = full_reference.unwrap_or_else(|| without_commit_peel(expression));
        let exact_object = reference_name.parse::<GitObjectId>().ok();
        if exact_object.is_none() && reference_name != GIT_HEAD_REVISION && full_reference.is_none()
        {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::RevisionExpression,
            ));
        }
        if reference_name
            .bytes()
            .any(|byte| matches!(byte, b'^' | b'~' | b':' | b'*' | b'?'))
            || reference_name.contains("@{")
        {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::RevisionExpression,
            ));
        }
        let repository = match self.repository()? {
            RepositoryRead::InProcess(repository) => repository,
            RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(*reason)),
        };
        let id = if let Some(id) = exact_object {
            Some(
                gix::ObjectId::from_hex(id.to_string().as_bytes())
                    .map_err(|error| failure(self.root, "read exact object id", error))?,
            )
        } else if reference_name == GIT_HEAD_REVISION {
            let head = repository
                .head()
                .map_err(|error| failure(self.root, "read HEAD", error))?;
            if matches!(&head.kind, gix::head::Kind::Symbolic(reference) if reference.target.try_id().is_none())
            {
                return Ok(RepositoryRead::GitRequired(
                    GitReadRequirement::SymbolicReference,
                ));
            }
            head.id().map(gix::Id::detach)
        } else {
            exact_reference(
                repository,
                self.root,
                reference_name,
                "read commit reference",
            )?
            .map(|reference| reference.id().detach())
        };
        let Some(id) = id else {
            return Ok(RepositoryRead::InProcess(CommitObjectResolution::Missing));
        };
        let Some(object) = repository
            .try_find_object(id)
            .map_err(|error| failure(self.root, "read referenced object", error))?
        else {
            return Ok(RepositoryRead::InProcess(CommitObjectResolution::Missing));
        };
        let resolution = match object.kind {
            Kind::Commit => CommitObjectResolution::Resolved(
                GitOutputSource::InProcess(GIT_CAT_FILE_COMMAND, self.root)
                    .object_id(&id.to_string())?,
            ),
            Kind::Tag => {
                return Ok(RepositoryRead::GitRequired(
                    GitReadRequirement::AnnotatedTag,
                ));
            },
            _ if reference_name != expression => {
                return Ok(RepositoryRead::GitRequired(
                    GitReadRequirement::RevisionExpression,
                ));
            },
            kind => CommitObjectResolution::WrongType {
                object_type: kind.to_string(),
            },
        };
        Ok(RepositoryRead::InProcess(resolution))
    }
}

struct LinearSearch {
    tips:    [Option<ObjectId>; 2],
    visited: HashSet<ObjectId>,
}

enum LinearStop {
    Base(ObjectId),
    BranchEnd,
    Unreadable,
}

impl LinearSearch {
    fn new(acting: ObjectId, holder: ObjectId) -> Self {
        Self {
            tips:    [Some(acting), Some(holder)],
            visited: HashSet::new(),
        }
    }

    /// Follow single parents until the lines meet, one reaches a merge or root, or a read fails.
    /// After a merge or root, a second call continues from the remaining tip.
    fn advance(&mut self, repository: &Repository) -> LinearStop {
        'walk: while self.tips.iter().any(Option::is_some) {
            for tip in &mut self.tips {
                let Some(id) = *tip else { continue };
                if !self.visited.insert(id) {
                    return LinearStop::Base(id);
                }
                #[cfg(test)]
                test_work::record(Work::LinearCommitRead);
                let Ok(commit) = repository.find_commit(id) else {
                    return LinearStop::Unreadable;
                };
                let mut parents = commit.parent_ids();
                let (Some(parent), None) = (parents.next(), parents.next()) else {
                    *tip = None;
                    break 'walk;
                };
                *tip = Some(parent.detach());
            }
        }
        // The other tip can already be at the merge or root.
        match self.tips.iter().flatten().next() {
            Some(id) if self.visited.contains(id) => LinearStop::Base(*id),
            _ => LinearStop::BranchEnd,
        }
    }
}

/// Find the one merge base of two commits, first without the shared history.
pub(super) fn unique_merge_base(
    repository: &Repository,
    acting: ObjectId,
    holder: ObjectId,
    shared_history: &Mutex<SharedHistory>,
) -> Result<ObjectId, ScopeFallback> {
    let mut search = LinearSearch::new(acting, holder);
    let stop = search.advance(repository);
    if let LinearStop::Base(base) = stop {
        return Ok(base);
    }
    let result = shared_history
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .unique_merge_base(repository, acting, holder);
    // An older missing commit can hide a base that the remaining line still reaches.
    if result == Err(ScopeFallback::UnreadableHistory)
        && matches!(stop, LinearStop::BranchEnd)
        && let LinearStop::Base(base) = search.advance(repository)
    {
        return Ok(base);
    }
    result
}

/// Compare regular files with one merge base. A directory rename can create a missing path.
/// Git resolves missing entries and conflicting edits when the trees differ.
pub(super) fn dirty_file_changes(
    root: &Path,
    acting: &GitObjectId,
    holder: &GitObjectId,
    requested: &[&ReservationScopePath],
    shared_history: &Mutex<SharedHistory>,
) -> Result<Vec<ReservationScopePath>, MergeRequired> {
    let RepositoryRead::InProcess(repository) = open(root).map_err(|_| MergeRequired)? else {
        return Err(MergeRequired);
    };
    let Ok(RepositoryRead::InProcess(())) = history_overrides(&repository) else {
        return Err(MergeRequired);
    };
    let oid = |id: &GitObjectId| {
        gix::ObjectId::from_hex(id.to_string().as_bytes()).map_err(|_| MergeRequired)
    };
    let local = oid(acting)?;
    let foreign = oid(holder)?;
    let base = unique_merge_base(&repository, local, foreign, shared_history)
        .map_err(|_| MergeRequired)?;
    // When the merge base is the holder commit, the target contains that commit.
    if base == foreign {
        return Ok(Vec::new());
    }
    let tree = |id: ObjectId| {
        repository
            .find_commit(id)
            .and_then(|commit| commit.tree())
            .map_err(|_| MergeRequired)
    };
    let [base, acting, holder] = [tree(base)?, tree(local)?, tree(foreign)?];
    if holder.id == base.id || holder.id == acting.id {
        return Ok(Vec::new());
    }
    let mut changes = Vec::new();
    for &path in requested {
        let entry = |tree: &Tree<'_>| {
            let file = tree
                .lookup_entry_by_path(path.as_str())
                .map_err(|_| MergeRequired)?
                .filter(|entry| entry.mode().is_blob())
                .ok_or(MergeRequired)?;
            Ok::<_, MergeRequired>((file.object_id(), file.mode()))
        };
        let original = entry(&base)?;
        let local = entry(&acting)?;
        let foreign = entry(&holder)?;
        if foreign != original && foreign != local {
            if local != original {
                return Err(MergeRequired);
            }
            changes.push(path.clone());
        }
    }
    Ok(changes)
}

/// The commits that define a comparison with one merge base.
struct ComparisonCommits<'repo> {
    base:   Commit<'repo>,
    target: Commit<'repo>,
    holder: Commit<'repo>,
}

/// Read both tips and the base even when shared history already has their parent links.
fn comparison_commits<'repo>(
    root: &Path,
    repository: &'repo Repository,
    target: &GitObjectId,
    commit: &GitObjectId,
    shared_history: &Mutex<SharedHistory>,
) -> Result<ComparisonCommits<'repo>, (ScopeFallback, GitError)> {
    let unreadable = |error| (ScopeFallback::UnreadableHistory, error);
    let object_id = |id: &GitObjectId| {
        ObjectId::from_hex(id.to_string().as_bytes())
            .map_err(|error| failure(root, "read exact object id", error))
    };
    let target = object_id(target).map_err(unreadable)?;
    let commit = object_id(commit).map_err(unreadable)?;
    let base = unique_merge_base(repository, target, commit, shared_history).map_err(|reason| {
        (
            reason,
            failure(
                root,
                COMPARE_GIT_TREES,
                "a branch of the worktree and its target do not have exactly one merge base",
            ),
        )
    })?;
    let read = |id| {
        repository
            .find_commit(id)
            .map_err(|error| failure(root, "read a commit tree", error))
    };
    Ok(ComparisonCommits {
        base:   read(base).map_err(unreadable)?,
        target: read(target).map_err(unreadable)?,
        holder: read(commit).map_err(unreadable)?,
    })
}

/// Require a complete history with the default object store and diff order.
pub(super) fn check_history_settings(repository: &Repository) -> Result<(), ScopeFallback> {
    let Ok(RepositoryRead::InProcess(())) = history_overrides(repository) else {
        return Err(ScopeFallback::RepositorySettings);
    };
    if repository
        .objects
        .store_ref()
        .replacements()
        .next()
        .is_some()
        || repository.namespace().is_some()
        || repository
            .shallow_file()
            .map_err(|_| ScopeFallback::RepositorySettings)?
            != repository.common_dir().join("shallow")
        || [
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_GRAFT_FILE",
            "GIT_SHALLOW_FILE",
            "GIT_NAMESPACE",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return Err(ScopeFallback::RepositorySettings);
    }
    if repository
        .config_snapshot()
        .plumbing()
        .sections_by_name("diff")
        .is_some_and(|mut sections| {
            sections.any(|section| section.contains_value_name("orderFile"))
        })
    {
        return Err(ScopeFallback::DiffOrder);
    }
    Ok(())
}

/// Compare the merge base with the holder. A squash can give both tips the same tree.
pub(super) fn scope_paths(
    root: &Path,
    target: &GitObjectId,
    head: &GitObjectId,
    shared_history: &Mutex<SharedHistory>,
) -> Result<Vec<ReservationScopePath>, ScopeFallback> {
    let Ok(RepositoryRead::InProcess(repository)) = open(root) else {
        return Err(ScopeFallback::RepositorySettings);
    };
    check_history_settings(&repository)?;
    let ComparisonCommits { base, holder, .. } =
        comparison_commits(root, &repository, target, head, shared_history)
            .map_err(|(reason, _)| reason)?;
    let base = base.tree().map_err(|_| ScopeFallback::UnreadableTree)?;
    let holder = holder.tree().map_err(|_| ScopeFallback::UnreadableTree)?;
    command::with_spawn_lock(|| changed_tree_paths(root, &base, &holder, GitlinkPolicy::RequireGit))
        .map_err(|_| ScopeFallback::SpawnLock)?
        .map_err(|(reason, _)| reason)
}

/// Let Git apply its history and diff settings. Validate every path before scope selection.
pub(super) fn git_scope_paths(
    root: &Path,
    target: &GitObjectId,
    head: &GitObjectId,
) -> Result<Vec<ReservationScopePath>, GitError> {
    let range = format!("{target}{GIT_SYMMETRIC_RANGE_INFIX}{head}");
    let reply = command::query(
        root,
        [
            GIT_DIFF_COMMAND,
            GIT_NO_EXTERNAL_DIFF_ARG,
            GIT_NAME_ONLY_ARG,
            GIT_NO_RENAMES_ARG,
            GIT_NUL_TERMINATED_ARG,
            &range,
            GIT_PATHSPEC_SEPARATOR,
        ],
    )?
    .success()?;
    let source = GitOutputSource::Child(&reply.source);
    source
        .text(reply.output.stdout)?
        .split_terminator('\0')
        .map(|path| source.path(path))
        .collect()
}

/// Judge the requested files in one commit of a holder against the target of the holder.
///
/// This read compares trees and merges nothing, so it starts no Git process. A file that only the
/// target changed is clean.
pub(super) fn committed_files_status(
    request: &HolderFilesRequest<'_>,
    commit: &GitObjectId,
    shared_history: &Mutex<SharedHistory>,
) -> Result<EditedPathStatus, GitError> {
    if commit == request.target {
        return Ok(EditedPathStatus::Clean);
    }
    let root = request.root;
    let repository = open(root)?.without_git(root)?;
    history_overrides(&repository)?.without_git(root)?;
    let ComparisonCommits {
        base,
        target,
        holder,
    } = comparison_commits(root, &repository, request.target, commit, shared_history)
        .map_err(|(_, error)| error)?;
    let tree_error = |error| failure(root, "read a commit tree", error);
    let base = base.tree().map_err(tree_error)?;
    let target = target.tree().map_err(tree_error)?;
    let commit = holder.tree().map_err(tree_error)?;
    command::with_spawn_lock(|| {
        let requested_changes = |from: &Tree<'_>| {
            changed_tree_paths(root, from, &commit, GitlinkPolicy::Include)
                .map_err(|(_, error)| error)
                .map(|mut paths| {
                    paths.retain(|path| request.selects(path));
                    paths
                })
        };
        let unmerged = requested_changes(&target)?;
        if unmerged.is_empty() {
            return Ok(EditedPathStatus::Clean);
        }
        let own = requested_changes(&base)?;
        if unmerged.iter().any(|path| own.contains(path)) {
            return Ok(EditedPathStatus::Changed);
        }
        for scope in request.scopes {
            let is_in = |tree: &Tree<'_>| {
                tree.lookup_entry_by_path(scope.path.as_str())
                    .map(|entry| entry.is_some())
                    .map_err(|error| failure(root, COMPARE_GIT_TREES, error))
            };
            // A rename in the target can move work of the holder to this new file.
            if is_in(&target)? && !is_in(&base)? {
                return Err(failure(
                    root,
                    COMPARE_GIT_TREES,
                    "only the target of the worktree has one of the files",
                ));
            }
        }
        Ok(EditedPathStatus::Clean)
    })
    .map_err(|error| GitError::file_io(COMPARE_GIT_TREES, root, error))?
}

/// Git can hide a changed submodule in a scope comparison.
#[derive(Clone, Copy)]
enum GitlinkPolicy {
    Include,
    RequireGit,
}

/// Name the files that differ between two trees, with both sides of a rename.
///
/// The caller holds the spawn lock.
fn changed_tree_paths(
    root: &Path,
    from: &Tree<'_>,
    to: &Tree<'_>,
    gitlinks: GitlinkPolicy,
) -> Result<Vec<ReservationScopePath>, (ScopeFallback, GitError)> {
    let mut recorder = Recorder::default();
    diff::tree(
        TreeRefIter::from_bytes(&from.data, from.id.kind()),
        TreeRefIter::from_bytes(&to.data, to.id.kind()),
        State::default(),
        &from.repo.objects,
        &mut recorder,
    )
    .map_err(|error| {
        (
            ScopeFallback::UnreadableTree,
            failure(root, COMPARE_GIT_TREES, error),
        )
    })?;
    let source = GitOutputSource::InProcess(GIT_DIFF_COMMAND, root);
    let mut paths = Vec::new();
    for change in recorder.records {
        let (path, mode, previous) = match change {
            TreeChange::Addition {
                path, entry_mode, ..
            }
            | TreeChange::Deletion {
                path, entry_mode, ..
            } => (path, entry_mode, entry_mode),
            TreeChange::Modification {
                path,
                entry_mode,
                previous_entry_mode,
                ..
            } => (path, entry_mode, previous_entry_mode),
        };
        if matches!(gitlinks, GitlinkPolicy::RequireGit)
            && (mode.is_commit() || previous.is_commit())
        {
            return Err((
                ScopeFallback::Gitlink,
                failure(root, COMPARE_GIT_TREES, "changed gitlink"),
            ));
        }
        if !mode.is_tree() {
            paths.push(
                source
                    .text(path.into())
                    .and_then(|name| source.path(&name))
                    .map_err(|error| (ScopeFallback::UnsupportedPath, error))?,
            );
        }
    }
    Ok(paths)
}

/// Compare a commit tree with a merge-result tree, retaining both sides of a rename.
pub(super) fn merge_result_paths(
    root: &Path,
    trunk: &GitObjectId,
    result_tree: &GitObjectId,
) -> Result<RepositoryRead<Vec<ReservationScopePath>>, GitError> {
    let repository = match open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    command::with_spawn_lock(|| {
        let object_id = |id: &GitObjectId, activity| {
            gix::ObjectId::from_hex(id.to_string().as_bytes())
                .map_err(|error| failure(root, activity, error))
        };
        let trunk = repository
            .find_commit(object_id(trunk, "parse trunk commit id")?)
            .map_err(|error| failure(root, "read trunk commit", error))?
            .tree()
            .map_err(|error| failure(root, "read trunk tree", error))?;
        let result = repository
            .find_tree(object_id(result_tree, "parse merge result tree id")?)
            .map_err(|error| failure(root, "read merge result tree", error))?;
        changed_tree_paths(root, &trunk, &result, GitlinkPolicy::Include)
            .map_err(|(_, error)| error)
            .map(RepositoryRead::InProcess)
    })
    .map_err(|error| GitError::file_io(COMPARE_GIT_TREES, root, error))?
}

/// Resolve configured tracking refs without treating an unconfigured upstream as a failed read.
pub(super) fn upstreams(
    root: &Path,
) -> Result<RepositoryRead<BTreeMap<String, BranchUpstream>>, GitError> {
    let repository = match open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let config = repository.config_snapshot();
    let platform = repository
        .references()
        .map_err(|error| failure(root, "read branches for upstreams", error))?;
    let branches = platform
        .prefixed(GIT_LOCAL_BRANCH_REF_PREFIX)
        .map_err(|error| failure(root, "list branches for upstreams", error))?;
    let mut upstreams = BTreeMap::new();
    for branch in branches {
        let branch = branch.map_err(|error| failure(root, "read branch for upstreams", error))?;
        let short = branch.name().shorten();
        if config
            .plumbing()
            .strings_by(
                GIT_BRANCH_CONFIGURATION_SECTION,
                Some(short),
                GIT_BRANCH_MERGE_KEY,
            )
            .is_some_and(|values| values.len() > 1)
        {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::MultipleUpstreamBranches,
            ));
        }
        let upstream = if config
            .plumbing()
            .string_by(
                GIT_BRANCH_CONFIGURATION_SECTION,
                Some(short),
                GIT_BRANCH_REMOTE_KEY,
            )
            .as_deref()
            .is_some_and(|value| value == GIT_LOCAL_REMOTE_VALUE.as_bytes())
        {
            match config.plumbing().string_by(
                GIT_BRANCH_CONFIGURATION_SECTION,
                Some(short),
                GIT_BRANCH_MERGE_KEY,
            ) {
                Some(name) if name == GIT_HEAD_REVISION.as_bytes() => {
                    return Ok(RepositoryRead::GitRequired(
                        GitReadRequirement::LocalUpstreamHead,
                    ));
                },
                Some(name) => BranchUpstream::from_reference(
                    GitOutputSource::InProcess(GIT_FOR_EACH_REF_COMMAND, root),
                    &name.to_string(),
                )?,
                None => BranchUpstream::Unconfigured,
            }
        } else {
            match branch.remote_tracking_ref_name(Direction::Fetch) {
                Some(Ok(name)) => BranchUpstream::from_reference(
                    GitOutputSource::InProcess(GIT_FOR_EACH_REF_COMMAND, root),
                    &name.as_bstr().to_string(),
                )?,
                Some(Err(error)) => return Err(failure(root, "read tracking reference", error)),
                None => unmapped_upstream(config.plumbing(), root, short)?,
            }
        };
        upstreams.insert(branch.name().as_bstr().to_string(), upstream);
    }
    Ok(RepositoryRead::InProcess(upstreams))
}

/// Read the upstream of a branch that no fetch refspec of its remote copies.
fn unmapped_upstream(
    config: &File,
    root: &Path,
    branch: &BStr,
) -> Result<BranchUpstream, GitError> {
    let value = |key| config.string_by(GIT_BRANCH_CONFIGURATION_SECTION, Some(branch), key);
    let (Some(remote), Some(merge)) = (value(GIT_BRANCH_REMOTE_KEY), value(GIT_BRANCH_MERGE_KEY))
    else {
        return Ok(BranchUpstream::Unconfigured);
    };
    if config
        .string_by(
            GIT_REMOTE_CONFIGURATION_SECTION,
            Some(remote.as_ref()),
            GIT_REMOTE_ADDRESS_KEY,
        )
        .is_none()
    {
        return Ok(BranchUpstream::Unconfigured);
    }
    BranchUpstream::unmapped(
        GitOutputSource::InProcess(GIT_CONFIG_COMMAND, root),
        &remote.to_string(),
        &merge.to_string(),
    )
}

/// Match direct local branch tips; symbolic refs and tag objects keep Git's peeling rules.
pub(super) fn branches_at(
    root: &Path,
    tip: &GitObjectId,
) -> Result<RepositoryRead<GitText>, GitError> {
    let repository = match open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let platform = repository
        .references()
        .map_err(|error| failure(root, "read branches for tip matching", error))?;
    let branches = platform
        .prefixed(GIT_LOCAL_BRANCH_REF_PREFIX)
        .map_err(|error| failure(root, "list branches for tip matching", error))?;
    let mut bytes = Vec::new();
    for branch in branches {
        let branch =
            branch.map_err(|error| failure(root, "read branch for tip matching", error))?;
        let Some(id) = branch.try_id() else {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::SymbolicReference,
            ));
        };
        let object = id
            .object()
            .map_err(|error| failure(root, "read branch object", error))?;
        if object.kind == Kind::Tag {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::AnnotatedTag,
            ));
        }
        if id == tip.to_string() {
            bytes.extend_from_slice(branch.name().as_bstr());
            bytes.push(b'\n');
        }
    }
    let source = GitOutputSource::InProcess(GIT_FOR_EACH_REF_COMMAND, root);
    GitText::decode(source.description().into_string(), bytes).map(RepositoryRead::InProcess)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::ffi::OsStr;
    use std::ffi::OsString;
    use std::io::Error;
    use std::io::ErrorKind;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::path::PathBuf;
    use std::process::Command;
    use std::process::Stdio;
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::time::Duration;
    use std::time::SystemTime;

    use gix::config::Source;

    use super::COMPARE_GIT_TREES;
    use super::CommitRepositoryReader;
    use super::DriverSelection;
    use super::GitOutputSource;
    use super::GitReadRequirement;
    use super::MAXIMUM_HEAD_LOOKUPS;
    use super::MAXIMUM_STATUS_PATHSPECS;
    use super::READ_WITHOUT_GIT_PROCESS;
    use super::RepositoryRead;
    use super::ScopeFallback;
    use super::SharedHistory;
    use super::attributes_are_known;
    use super::dirty_file_changes;
    use super::filter_driver_read;
    use super::status;
    use crate::coordination_identity;
    use crate::fixtures;
    use crate::fixtures::FixtureCommand;
    use crate::git;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::MergePurpose;
    use crate::git::SpawnContention;
    use crate::git::child::ChildProcess;
    use crate::git::command;
    use crate::git::constants::ATTRIBUTES_FILE;
    use crate::git::constants::GIT_ATTRIBUTES_FILE_KEY;
    use crate::git::constants::GIT_COMMAND_DEADLINE;
    use crate::git::constants::GIT_CONFIG_COMMAND;
    use crate::git::fixture;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::SCRIPT_PATH;
    use crate::git::fixture::SECONDARY_PATH;
    use crate::git::object::BranchUpstream;
    use crate::git::object::CommitObjectResolution;
    use crate::git::object::OperationObjectReader;
    use crate::git::refs;
    use crate::git::refs::IntegrationProofRef;
    use crate::git::refs::ReferenceLookup;
    use crate::git::snapshot::RepositorySnapshot;
    use crate::git::worktree;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationScopePath;
    use crate::reservation::HolderScopeChanges;
    use crate::reservation::ScopeChangeEvidence;
    use crate::scope::PathCase;

    /// The one modification time of the files that a test compares by their metadata.
    const FIXED_MODIFICATION_TIME: Duration = Duration::from_secs(1_000_000_000);

    enum EnvironmentTestRole {
        Child,
        ParentFinished,
    }

    #[test]
    fn malformed_replies_name_the_running_command() -> FixtureResult {
        let root = Path::new("/repo");
        let head = RepositorySnapshot::decode_attachment(command::command_fixture(
            root,
            "symbolic-ref",
            0,
            b"refs/heads/bad name\n",
            b"",
        )?)
        .err()
        .ok_or("expected invalid reference")?;
        assert_eq!(
            head.to_string(),
            format!(
                r#"git symbolic-ref at {}: invalid full git reference name: "refs/heads/bad name""#,
                root.display()
            )
        );
        let error = OperationObjectReader::decode_upstreams(command::command_fixture(
            root,
            "for-each-ref",
            0,
            b"broken\n",
            b"",
        )?)
        .err()
        .ok_or("expected invalid record")?;
        assert_eq!(
            error.to_string(),
            format!(
                r#"git for-each-ref at {}: invalid record: "broken""#,
                root.display()
            )
        );
        let error = command::command_fixture(root, "rev-parse", 1, b"", b"refused\n")?
            .success()
            .err()
            .ok_or("expected command failure")?;
        assert_eq!(
            error.to_string(),
            format!("git rev-parse at {} failed: refused", root.display())
        );
        Ok(())
    }

    #[test]
    fn required_commit_names_the_lookup_directory() -> FixtureResult {
        for (resolution, expected) in [
            (CommitObjectResolution::Missing, "does not resolve"),
            (CommitObjectResolution::Ambiguous, "is ambiguous"),
            (
                CommitObjectResolution::WrongType {
                    object_type: "tree".into(),
                },
                "resolves to a tree object",
            ),
        ] {
            let error = resolution
                .required(Path::new("/repo"), "HEAD")
                .err()
                .ok_or("expected a failed lookup")?;
            assert_eq!(
                error.to_string(),
                format!(r#"Commit lookup at /repo: expression "HEAD" {expected}"#)
            );
        }
        Ok(())
    }

    #[test]
    fn invalid_reference_inputs_name_the_operation() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        let error = crate::git::reference_lookup(root, "bad name")
            .err()
            .ok_or("invalid reference")?;
        assert_eq!(
            error.to_string(),
            format!(
                r#"Reference lookup at {}: invalid full git reference name: "bad name""#,
                root.display()
            )
        );
        let objects = OperationObjectReader::new(root);
        let error = IntegrationProofRef::resolve(&objects, "bad name")
            .err()
            .ok_or("invalid branch")?;
        assert_eq!(
            error.to_string(),
            format!(
                r#"Integration branch selection at {}: invalid full git reference name: "refs/heads/bad name""#,
                root.display()
            )
        );
        Ok(())
    }

    #[test]
    fn failed_discovery_names_the_requested_checkout() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("absent");
        let cause = gix::discover::upwards(&root)
            .err()
            .ok_or("expected discovery failure")?;
        let error = super::open(&root)
            .err()
            .ok_or("expected repository failure")?;
        assert_eq!(
            error.to_string(),
            format!("could not discover repository: {}: {cause}", root.display())
        );
        Ok(())
    }

    #[test]
    fn read_failure_names_the_step_and_directory() {
        let path = std::path::Path::new("/repo");
        let error = Error::from(ErrorKind::PermissionDenied);
        for activity in [
            COMPARE_GIT_TREES,
            READ_WITHOUT_GIT_PROCESS,
            "configure status",
            "configure untracked files",
            "discover repository",
            "list branches for upstreams",
            "list branches for tip matching",
            "list replacement references",
            "list retention references",
            "look up packed retention reference",
            "open replacement references",
            "open repository",
            "open retention references",
            "parse recorded HEAD",
            "parse recorded HEAD reference",
            "prepare history walk",
            "read HEAD",
            "read HEAD attachment",
            "read branch for upstreams",
            "read branch for tip matching",
            "read branch object",
            "read branches for upstreams",
            "read branches for tip matching",
            "read a commit tree",
            "read commit reference",
            "read common directory",
            "read current packed retention refs",
            "read exact object id",
            "read history object id",
            "read history parents",
            "read index",
            "read index changes",
            "read linked worktree path",
            "read main worktree",
            "read merge result tree",
            "read packed worktree refs",
            "read reference",
            "read referenced object",
            "read repository format",
            "read retention reference",
            "read shallow boundary",
            "read status",
            "read status entry",
            "read tracking reference",
            "parse trunk commit id",
            "parse merge result tree id",
            "read trunk commit",
            "read trunk tree",
            "read worktree HEAD",
            "read worktree branch",
            "read worktree changes",
            "read worktree registry",
            "resolve main worktree",
            "resolve relative worktree path",
            "verify recorded HEAD",
        ] {
            assert_eq!(
                super::failure(path, activity, &error).to_string(),
                format!("could not {activity}: {}: {error}", path.display())
            );
        }
    }

    fn git_shim_path(directory: &Path, setup: &str) -> FixtureResult<OsString> {
        let path = std::env::var_os("PATH").ok_or("PATH missing")?;
        let git = std::env::split_paths(&path)
            .map(|directory| directory.join("git"))
            .find(|candidate| candidate.is_file())
            .ok_or("git missing")?;
        let executable = directory.join("git");
        let git =
            coordination_identity::shell_quote(git.to_str().ok_or("Git executable path encoding")?);
        std::fs::write(
            &executable,
            format!("#!/bin/sh\n{setup}\nexec {git} \"$@\"\n"),
        )?;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))?;
        Ok(std::env::join_paths(
            std::iter::once(directory.to_path_buf()).chain(std::env::split_paths(&path)),
        )?)
    }

    fn in_process<T>(read: RepositoryRead<T>) -> Result<T, Box<dyn std::error::Error>> {
        match read {
            RepositoryRead::InProcess(value) => Ok(value),
            RepositoryRead::GitRequired(reason) => {
                Err(format!("unexpected Git route: {reason:?}").into())
            },
        }
    }

    fn set_fixed_modification_time(
        fixture: &PatchEquivalenceFixture,
        path: &str,
    ) -> std::io::Result<()> {
        std::fs::File::options()
            .write(true)
            .open(fixture.root().join(path))?
            .set_modified(SystemTime::UNIX_EPOCH + FIXED_MODIFICATION_TIME)
    }

    fn git_status(fixture: &PatchEquivalenceFixture) -> FixtureResult<Vec<u8>> {
        let output = command::git_output(
            fixture.root(),
            [
                "status",
                "--porcelain",
                "-z",
                "--no-renames",
                "--untracked-files=all",
            ],
        )?;
        assert!(output.status.success(), "{output:?}");
        Ok(output.stdout)
    }

    fn assert_status_route(
        fixture: &PatchEquivalenceFixture,
        reason: GitReadRequirement,
    ) -> FixtureResult {
        assert!(
            matches!(status(fixture.root())?, RepositoryRead::GitRequired(actual) if actual == reason)
        );
        assert_eq!(
            RepositorySnapshot::discover(fixture.root())?
                .working_tree_status()?
                .porcelain,
            git_status(fixture)?
        );
        Ok(())
    }

    #[test]
    fn in_process_status_preserves_staged_unstaged_untracked_deleted_and_ignored_paths()
    -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "staged\n")?;
        fixture.git(&["add", PRIMARY_PATH])?;
        fixture.write(PRIMARY_PATH, "unstaged\n")?;
        fixture.remove("src/secondary.rs")?;
        fixture.write("new file\nwith newline", "untracked\n")?;
        fixture.write(".gitignore", "ignored.txt\n")?;
        fixture.write("ignored.txt", "ignored\n")?;
        assert_eq!(in_process(status(fixture.root())?)?, git_status(&fixture)?);
        Ok(())
    }

    #[test]
    fn the_status_of_some_files_agrees_with_the_complete_status() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        for path in [
            "clean",
            "deep/er/file",
            "gone",
            "kept",
            "linked/child",
            "mode",
            "odd[1]*.rs",
            "to-file/child",
            "to-folder",
            "to-link",
        ] {
            fixture.write(path, "committed\n")?;
            // The index then proves an unchanged file by its metadata.
            set_fixed_modification_time(&fixture, path)?;
        }
        fixture.commit("before the changes")?;
        fixture.write(PRIMARY_PATH, "staged\n")?;
        fixture.write("added", "staged\n")?;
        fixture.git(&["add", PRIMARY_PATH, "added"])?;
        fixture.write(PRIMARY_PATH, "unstaged\n")?;
        fixture.git(&["rm", "--quiet", "--cached", "kept"])?;
        fixture.git(&["rm", "--quiet", "gone"])?;
        fixture.set_executable("mode")?;
        fixture.write("deep/er/file", "changed\n")?;
        fixture.write("deep/er/new", "untracked\n")?;
        fixture.remove("to-folder")?;
        fixture.write("to-folder/child", "untracked\n")?;
        fixture.write("odd[1]*.rs", "changed\n")?;
        fixture.remove("to-file/child")?;
        std::fs::remove_dir(fixture.root().join("to-file"))?;
        fixture.write("to-file", "untracked\n")?;
        fixture.remove("to-link")?;
        std::os::unix::fs::symlink("clean", fixture.root().join("to-link"))?;
        std::fs::rename(fixture.root().join("linked"), fixture.root().join("moved"))?;
        std::os::unix::fs::symlink("moved", fixture.root().join("linked"))?;
        fixture.write("intended", "not added\n")?;
        fixture.git(&["add", "--intent-to-add", "intended"])?;
        fixture.remove("intended")?;
        fixture.write(".gitignore", "ignored\n")?;
        fixture.write("ignored", "ignored\n")?;
        let complete = git_status(&fixture)?;
        let complete = String::from_utf8(complete)?;
        let records = |porcelain: &str, path: &str| {
            porcelain
                .split_terminator('\0')
                .filter(|record| record.get(3..) == Some(path))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let paths = [
            PRIMARY_PATH,
            "added",
            "clean",
            "deep/er/file",
            "deep/er/new",
            "gone",
            "ignored",
            "intended",
            "kept",
            "linked",
            "linked/child",
            "missing",
            "missing/child",
            "clean/child",
            "mode",
            "odd[1]*.rs",
            "to-file",
            "to-file/child",
            "to-folder",
            "to-folder/child",
            "to-link",
        ];
        let files = paths
            .iter()
            .map(|path| path.parse())
            .collect::<Result<Vec<_>, _>>()?;
        let together = in_process(super::status_for_files(fixture.root(), &files)?)?;
        let together = String::from_utf8(together.porcelain)?;
        for (path, file) in paths.into_iter().zip(files) {
            let alone = in_process(super::status_for_files(fixture.root(), &[file])?)?;
            let alone = String::from_utf8(alone.porcelain)?;
            assert_eq!(records(&alone, path), records(&complete, path), "{path}");
            assert_eq!(records(&together, path), records(&complete, path), "{path}");
        }
        Ok(())
    }

    /// The status of `file` alone must agree with the complete status. Return its record.
    fn agreed_record(fixture: &PatchEquivalenceFixture, file: &str) -> FixtureResult<String> {
        let alone = in_process(super::status_for_files(fixture.root(), &[file.parse()?])?)?;
        let complete = git_status(fixture)?;
        assert_eq!(alone.porcelain, complete, "{file}");
        Ok(String::from_utf8(complete)?)
    }

    /// Git reports a changed file as unchanged while its entry has one of these flags. The status
    /// shows the change again when the flag is removed.
    #[test]
    fn a_flagged_entry_hides_its_change_as_in_the_complete_status() -> FixtureResult {
        for (set, clear) in [
            ("--skip-worktree", "--no-skip-worktree"),
            ("--assume-unchanged", "--no-assume-unchanged"),
        ] {
            let fixture = PatchEquivalenceFixture::new()?;
            fixture.git(&["update-index", set, PRIMARY_PATH])?;
            fixture.write(PRIMARY_PATH, "changed\n")?;
            assert_eq!(agreed_record(&fixture, PRIMARY_PATH)?, "", "{set}");
            fixture.remove(PRIMARY_PATH)?;
            assert_eq!(agreed_record(&fixture, PRIMARY_PATH)?, "", "{set}");
            fixture.write(PRIMARY_PATH, "changed\n")?;
            fixture.git(&["update-index", clear, PRIMARY_PATH])?;
            assert_eq!(
                agreed_record(&fixture, PRIMARY_PATH)?,
                format!(" M {PRIMARY_PATH}\0"),
                "{clear}"
            );
        }
        Ok(())
    }

    /// A write in the second of the index file can keep each metadata value of the entry. Later,
    /// Git records the size zero for this entry when it writes the index again.
    #[test]
    fn a_racy_entry_with_equal_metadata_shows_its_change() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        // The change time of a file cannot be set, so the comparison must not read it.
        fixture.git(&["config", "core.trustctime", "false"])?;
        fixture.write("racy", "before\n")?;
        set_fixed_modification_time(&fixture, "racy")?;
        fixture.commit("the file before the racy write")?;
        fixture.write("racy", "after!\n")?;
        set_fixed_modification_time(&fixture, "racy")?;
        set_fixed_modification_time(&fixture, ".git/index")?;
        let status = in_process(super::status_for_files(fixture.root(), &["racy".parse()?])?)?;
        assert_eq!(status.porcelain, b" M racy\0");

        fixture.git(&["update-index", "--force-write-index"])?;
        assert_eq!(agreed_record(&fixture, "racy")?, " M racy\0");
        Ok(())
    }

    /// Only the complete status names the file that no caller asked for.
    #[test]
    fn a_status_of_more_files_than_the_lookup_limit_is_complete_beside_a_staged_change()
    -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("other", "untracked\n")?;
        let files = (0..=MAXIMUM_HEAD_LOOKUPS)
            .map(|number| format!("missing-{number}").parse())
            .collect::<Result<Vec<_>, _>>()?;
        let at_limit = files.get(..MAXIMUM_HEAD_LOOKUPS).ok_or("too few files")?;
        let names_other = |files: &[_]| -> FixtureResult<bool> {
            let status = in_process(super::status_for_files(fixture.root(), files)?)?;
            Ok(status.porcelain.ends_with(b"?? other\0"))
        };
        assert!(!names_other(&files)?);
        fixture.write("staged", "staged\n")?;
        fixture.git(&["add", "staged"])?;
        assert!(!names_other(at_limit)?);
        assert!(names_other(&files)?);
        Ok(())
    }

    #[test]
    fn a_status_of_more_changed_files_than_the_pathspec_limit_is_complete() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("other", "untracked\n")?;
        let mut files = Vec::new();
        for number in 0..=MAXIMUM_STATUS_PATHSPECS {
            let path = format!("changed-{number}");
            fixture.write(&path, "untracked\n")?;
            files.push(path.parse()?);
        }
        let records = |files: &[_]| -> FixtureResult<usize> {
            let status = RepositorySnapshot::file_status_at(fixture.root(), files)?;
            Ok(status.porcelain.split(|byte| *byte == 0).count() - 1)
        };
        let at_limit = files
            .get(..MAXIMUM_STATUS_PATHSPECS)
            .ok_or("too few files")?;
        // Git answers for a sparse checkout.
        for sparse in ["false", "true"] {
            fixture.git(&["config", "core.sparseCheckout", sparse])?;
            assert_eq!(records(at_limit)?, MAXIMUM_STATUS_PATHSPECS);
            assert_eq!(records(&files)?, files.len() + 1);
        }
        Ok(())
    }

    #[test]
    fn dirty_file_comparisons_match_full_merges_for_foreign_changes() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = &fixture.phase_start_head;
        fixture.remove(PRIMARY_PATH)?;
        let deletion = fixture.commit("delete the file")?;
        fixture.reset_to(base)?;
        fixture.set_executable(PRIMARY_PATH)?;
        let executable = fixture.commit("change the mode")?;
        fixture.reset_to(base)?;
        fixture.remove(PRIMARY_PATH)?;
        std::os::unix::fs::symlink("secondary.rs", fixture.root().join(PRIMARY_PATH))?;
        let link = fixture.commit("replace the file with a symlink")?;
        fixture.reset_to(base)?;
        fixture.write("other.rs", "other work")?;
        let other = fixture.commit("other work")?;
        fixture.git(&["merge", "--no-edit", &executable.to_string()])?;
        let left = crate::git::refs::head_object_id(fixture.root())?;
        fixture.reset_to(&executable)?;
        fixture.git(&["merge", "--no-edit", &other.to_string()])?;
        fixture.write(PRIMARY_PATH, "after both merges")?;
        let right = fixture.commit("change the file after the merge")?;
        let path = PRIMARY_PATH.parse()?;
        for (acting, holder) in [
            (&other, &deletion),
            (&other, &executable),
            (&other, &link),
            (&left, &right),
        ] {
            let shortcut = RepositorySnapshot::discover(fixture.root())?;
            let (dirty, _) = shortcut.dirty_file_remainders(acting, holder, &[&path])?;
            let full = RepositorySnapshot::discover(fixture.root())?;
            let (merged, _) = full.unmerged_branch_paths(
                fixture.root(),
                acting,
                holder,
                MergePurpose::Containment,
            )?;
            assert_eq!(
                dirty.contains(&path),
                merged.contains(&path),
                "{acting} and {holder}"
            );
        }
        Ok(())
    }

    #[test]
    fn dirty_file_changes_require_a_merge_for_missing_paths_unless_the_trees_match() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = &fixture.phase_start_head;
        fixture.write("old/b.rs", "holder work")?;
        let holder = fixture.commit("holder change")?;
        let history = Mutex::new(SharedHistory::default());
        let missing = "new/b.rs".parse()?;
        assert!(dirty_file_changes(fixture.root(), base, &holder, &[&missing], &history).is_err());

        let target = fixture.amend("same tree on the target")?;
        let added = "old/b.rs".parse()?;
        assert!(
            dirty_file_changes(fixture.root(), &target, &holder, &[&added], &history)
                .is_ok_and(|paths| paths.is_empty())
        );
        Ok(())
    }

    #[test]
    fn dirty_file_comparisons_refuse_a_changed_history() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = &fixture.phase_start_head;
        fixture.write(PRIMARY_PATH, "later")?;
        let later = fixture.commit("later")?;
        let path = PRIMARY_PATH.parse()?;
        let shared_history = Mutex::new(SharedHistory::default());
        let is_decided =
            || dirty_file_changes(fixture.root(), base, &later, &[&path], &shared_history).is_ok();
        assert!(is_decided());
        for file in [".git/shallow", ".git/info/grafts"] {
            let file = fixture.root().join(file);
            std::fs::write(&file, format!("{later}\n"))?;
            assert!(!is_decided(), "{}", file.display());
            std::fs::remove_file(file)?;
            assert!(is_decided());
        }
        Ok(())
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ScopeRoute {
        InProcess,
        Git(ScopeFallback),
        GitFailure(ScopeFallback),
    }

    #[track_caller]
    fn assert_scope_paths(
        snapshot: &RepositorySnapshot,
        root: &Path,
        target: &GitObjectId,
        head: &GitObjectId,
        expected: ScopeRoute,
    ) -> FixtureResult<Vec<ReservationScopePath>> {
        let history = Mutex::new(SharedHistory::default());
        let direct = super::scope_paths(root, target, head, &history);
        assert_eq!(
            direct.as_ref().err().copied(),
            match expected {
                ScopeRoute::InProcess => None,
                ScopeRoute::Git(reason) | ScopeRoute::GitFailure(reason) => Some(reason),
            },
            "{target}...{head}"
        );
        let actual = snapshot.committed_scope_paths(root, target, head);
        let git = command::query(
            root,
            [
                "diff",
                "--no-ext-diff",
                "--name-only",
                "--no-renames",
                "-z",
                &format!("{target}...{head}"),
                "--",
            ],
        )?
        .success()
        .and_then(|reply| {
            let source = GitOutputSource::Child(&reply.source);
            source
                .text(reply.output.stdout)?
                .split_terminator('\0')
                .map(|name| source.path(name))
                .collect::<Result<Vec<_>, _>>()
        });
        assert_eq!(
            git.is_err(),
            matches!(expected, ScopeRoute::GitFailure(_)),
            "{target}...{head}: {git:?}"
        );
        if let Err(error) = git {
            assert_eq!(
                actual
                    .err()
                    .ok_or("expected a failed comparison")?
                    .to_string(),
                error.to_string()
            );
            return Ok(Vec::new());
        }
        let actual = actual?;
        let expected = git?.into_iter().collect::<HashSet<_>>();
        if let Ok(direct) = direct {
            assert_eq!(
                direct.into_iter().collect::<HashSet<_>>(),
                expected,
                "{target}...{head}"
            );
        }
        assert_eq!(
            actual.iter().cloned().collect::<HashSet<_>>(),
            expected,
            "{target}...{head}"
        );
        Ok(actual)
    }

    #[test]
    fn scope_paths_follow_the_holder_from_one_merge_base() -> FixtureResult {
        let checkout = tempfile::tempdir()?;
        let root = checkout.path();
        let commits = fixture::import_commits(
            root,
            &[
                (&[], &[("file", "base")]),
                (&[1], &[("file", "holder")]),
                (&[1], &[("target", "only")]),
                (&[1], &[("file", "holder")]),
                (&[4], &[("file", "base")]),
                (&[2, 3], &[("target", "only")]),
                (&[3, 2], &[]),
                (&[], &[("other", "root")]),
            ],
        )?;
        let snapshot = RepositorySnapshot::discover(root)?;
        // The numbers are fast-import marks. Mark 4 squashes mark 2. Mark 5 reverts it.
        for (target, head, route) in [
            (1, 1, ScopeRoute::InProcess),
            (1, 2, ScopeRoute::InProcess),
            (2, 1, ScopeRoute::InProcess),
            (3, 2, ScopeRoute::InProcess),
            (4, 2, ScopeRoute::InProcess),
            (5, 2, ScopeRoute::InProcess),
            (2, 5, ScopeRoute::InProcess),
            (3, 6, ScopeRoute::InProcess),
            (6, 7, ScopeRoute::Git(ScopeFallback::SeveralMergeBases)),
            (8, 2, ScopeRoute::GitFailure(ScopeFallback::NoMergeBase)),
        ] {
            assert_scope_paths(
                &snapshot,
                root,
                &commits[target - 1],
                &commits[head - 1],
                route,
            )?;
        }
        Ok(())
    }

    #[test]
    fn scope_paths_recheck_history_overrides_and_path_order() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        let base = &fixture.phase_start_head;
        fixture.write(PRIMARY_PATH, "work")?;
        fixture.write(SECONDARY_PATH, "other")?;
        let head = fixture.commit("work")?;
        let snapshot = RepositorySnapshot::discover(root)?;
        let check = |route| assert_scope_paths(&snapshot, root, base, &head, route);
        for file in [".git/info/grafts", ".git/shallow"] {
            fixture.write(file, &format!("{head}\n"))?;
            check(ScopeRoute::GitFailure(ScopeFallback::RepositorySettings))?;
            fixture.remove(file)?;
            check(ScopeRoute::InProcess)?;
        }
        fixture.git(&["replace", &head.to_string(), &base.to_string()])?;
        check(ScopeRoute::GitFailure(ScopeFallback::RepositorySettings))?;
        fixture.git(&["replace", "-d", &head.to_string()])?;
        fixture.git(&["config", "diff.orderFile", "order"])?;
        fixture.write("order", &format!("{SECONDARY_PATH}\n"))?;
        let ordered = check(ScopeRoute::Git(ScopeFallback::DiffOrder))?;
        assert_eq!(
            ordered
                .iter()
                .map(ReservationScopePath::as_str)
                .collect::<Vec<_>>(),
            [SECONDARY_PATH, PRIMARY_PATH]
        );
        fixture.remove("order")?;
        check(ScopeRoute::GitFailure(ScopeFallback::DiffOrder))?;
        Ok(())
    }

    #[test]
    fn scope_paths_use_git_for_a_custom_replacement_namespace() -> FixtureResult {
        if let Some(root) = std::env::var_os("CARGO_BERTH_SCOPE_ROOT") {
            let root = Path::new(&root);
            let snapshot = RepositorySnapshot::discover(root)?;
            let base = std::env::var("CARGO_BERTH_SCOPE_BASE")?.parse()?;
            let head = std::env::var("CARGO_BERTH_SCOPE_HEAD")?.parse()?;
            let route = if std::env::var_os("CARGO_BERTH_SCOPE_SHELL").is_some() {
                ScopeRoute::InProcess
            } else {
                ScopeRoute::Git(ScopeFallback::RepositorySettings)
            };
            assert_scope_paths(&snapshot, root, &base, &head, route)?;
            return Ok(());
        }
        let fixture = PatchEquivalenceFixture::new()?;
        let base = &fixture.phase_start_head;
        fixture.write("added", "work")?;
        let head = fixture.commit("holder")?;
        fixture.reset_to_phase_start()?;
        fixture.write("added", "work")?;
        let target = fixture.commit("target")?;
        let directory = tempfile::tempdir()?;
        let linked = directory.path().join("linked");
        let root = linked.to_str().ok_or("linked path")?;
        fixture.git(&["worktree", "add", "--detach", root, &head.to_string()])?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let check = |route| assert_scope_paths(&snapshot, &linked, &target, &head, route);
        check(ScopeRoute::InProcess)?;
        let tree = |id: &GitObjectId| -> FixtureResult<String> {
            let reply =
                command::query(&linked, ["rev-parse", &format!("{id}^{{tree}}")])?.success()?;
            Ok(String::from_utf8(reply.output.stdout)?.trim().to_owned())
        };
        let old = tree(base)?;
        let new = tree(&head)?;
        fixture.git(&["update-ref", &format!("refs/custom/{old}"), &new])?;
        let boundary = directory.path().join("boundary");
        std::fs::write(&boundary, format!("{base}\n"))?;
        let boundary = boundary.to_str().ok_or("boundary path")?;
        check_scope_environment(&fixture, root, &target, &head, boundary)?;
        fixture.git(&["config", "extensions.worktreeConfig", "true"])?;
        let configure = |key: &str, value: &str| -> FixtureResult {
            command::query(&linked, ["config", "--worktree", key, value])?.success()?;
            Ok(())
        };
        configure("core.useReplaceRefs", "false")?;
        configure("gitoxide.objects.replaceRefBase", "refs/custom/")?;
        assert_eq!(
            check(ScopeRoute::Git(ScopeFallback::RepositorySettings))?[0].as_str(),
            "added"
        );
        command::query(
            &linked,
            [
                "config",
                "--worktree",
                "--unset",
                "gitoxide.objects.replaceRefBase",
            ],
        )?
        .success()?;
        configure("core.useReplaceRefs", "true")?;
        configure("gitoxide.core.shallowFile", &format!("{boundary}-absent"))?;
        check(ScopeRoute::Git(ScopeFallback::RepositorySettings))?;
        configure("gitoxide.core.shallowFile", boundary)?;
        fixture.write(".git/shallow", &format!("{head}\n"))?;
        check(ScopeRoute::GitFailure(ScopeFallback::RepositorySettings))?;
        fixture.remove(".git/shallow")?;
        command::query(
            &linked,
            [
                "config",
                "--worktree",
                "--unset",
                "gitoxide.core.shallowFile",
            ],
        )?
        .success()?;
        configure("gitoxide.core.refsNamespace", "custom")?;
        fixture.git(&["update-ref", &format!("refs/replace/{old}"), &new])?;
        check(ScopeRoute::Git(ScopeFallback::RepositorySettings))?;
        Ok(())
    }

    fn check_scope_environment(
        fixture: &PatchEquivalenceFixture,
        root: &str,
        target: &GitObjectId,
        head: &GitObjectId,
        boundary: &str,
    ) -> FixtureResult {
        const TEST: &str = "scope_paths_use_git_for_a_custom_replacement_namespace";
        let objects = fixture.root().join(".git/objects");
        let objects = objects.to_str().ok_or("objects path")?;
        for (key, value) in [
            ("CARGO_BERTH_SCOPE_SHELL", "1"),
            ("GIT_REPLACE_REF_BASE", "refs/custom/"),
            ("GIT_GRAFT_FILE", boundary),
            ("GIT_SHALLOW_FILE", boundary),
            ("GIT_NAMESPACE", "custom"),
            ("GIT_OBJECT_DIRECTORY", objects),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects),
        ] {
            environment_child(
                TEST,
                &[
                    ("TERM", "xterm"),
                    ("EDITOR", "vi"),
                    ("GIT_TERMINAL_PROMPT", "0"),
                    ("NO_PROXY", "localhost"),
                    ("CARGO_BERTH_SCOPE_ROOT", root),
                    ("CARGO_BERTH_SCOPE_BASE", &target.to_string()),
                    ("CARGO_BERTH_SCOPE_HEAD", &head.to_string()),
                    (key, value),
                ],
            )?;
        }
        Ok(())
    }

    #[test]
    fn scope_paths_recheck_missing_objects_after_a_successful_read() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        let base = &fixture.phase_start_head;
        fixture.write(PRIMARY_PATH, "work")?;
        let side = fixture.commit("side")?;
        fixture.reset_to_phase_start()?;
        fixture.write("other", "other")?;
        fixture.commit("other")?;
        fixture.git(&["merge", "--no-edit", &side.to_string()])?;
        let head = refs::head_object_id(root)?;
        fixture.reset_to_phase_start()?;
        fixture.write("target", "target")?;
        let target = fixture.commit("target")?;
        let snapshot = RepositorySnapshot::discover(root)?;
        let check = |route| assert_scope_paths(&snapshot, root, &target, &head, route);
        let history = ScopeFallback::UnreadableHistory;
        let tree = ScopeFallback::UnreadableTree;
        for (expression, reason) in [
            (head.to_string(), history),
            (format!("{head}^{{tree}}"), tree),
            (format!("{head}:src"), tree),
            (base.to_string(), history),
            (format!("{base}^{{tree}}"), tree),
            (target.to_string(), history),
        ] {
            let output = command::git_output(root, ["rev-parse", &expression])?;
            assert!(output.status.success(), "{output:?}");
            let id = String::from_utf8(output.stdout)?;
            let (prefix, suffix) = id.trim().split_at(2);
            let object = root.join(".git/objects").join(prefix).join(suffix);
            let saved = root.join(".git/saved-object");
            check(ScopeRoute::InProcess)?;
            std::fs::rename(&object, &saved)?;
            check(ScopeRoute::GitFailure(reason))?;
            std::fs::rename(saved, object)?;
        }
        check(ScopeRoute::InProcess)?;
        Ok(())
    }

    #[test]
    fn scope_paths_delegate_gitlinks_on_either_side_to_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        let base = &fixture.phase_start_head;
        let entry = format!("160000,{base},module");
        fixture.git(&["update-index", "--add", "--cacheinfo", &entry])?;
        fixture.git(&["commit", "--quiet", "-m", "submodule"])?;
        let link = refs::head_object_id(root)?;
        let snapshot = RepositorySnapshot::discover(root)?;
        let check = |expected: &[&str]| -> FixtureResult {
            let paths = assert_scope_paths(
                &snapshot,
                root,
                base,
                &link,
                ScopeRoute::Git(ScopeFallback::Gitlink),
            )?;
            assert_eq!(
                paths
                    .iter()
                    .map(ReservationScopePath::as_str)
                    .collect::<Vec<_>>(),
                expected
            );
            Ok(())
        };
        check(&["module"])?;
        fixture.git(&["config", "diff.ignoreSubmodules", "all"])?;
        check(&[])?;
        fixture.git(&["config", "--unset", "diff.ignoreSubmodules"])?;
        fixture.write(
            ".gitmodules",
            "[submodule \"module\"]\npath = module\nignore = all\n",
        )?;
        check(&[])?;
        fixture.remove(".gitmodules")?;
        fixture.git(&["rm", "--cached", "module"])?;
        fixture.write("module", "regular file")?;
        let file = fixture.commit("replace the gitlink with a file")?;
        assert_scope_paths(
            &snapshot,
            root,
            &link,
            &file,
            ScopeRoute::Git(ScopeFallback::Gitlink),
        )?;
        Ok(())
    }

    #[test]
    fn scope_paths_validate_every_name_before_scope_selection() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        let base = &fixture.phase_start_head;
        fixture.remove(SECONDARY_PATH)?;
        fixture.set_executable(SCRIPT_PATH)?;
        fixture.write(PRIMARY_PATH, "modified")?;
        fixture.write("tab\tname", "tab")?;
        fixture.write("line\nbreak", "newline")?;
        std::os::unix::fs::symlink(PRIMARY_PATH, root.join("link"))?;
        let head = fixture.commit("file changes")?;
        let snapshot = RepositorySnapshot::discover(root)?;
        assert_scope_paths(&snapshot, root, base, &head, ScopeRoute::InProcess)?;
        let blob =
            command::query(root, ["rev-parse", &format!("HEAD:{PRIMARY_PATH}")])?.success()?;
        let blob = String::from_utf8(blob.output.stdout)?;
        for name in [b"outside\\scope".as_slice(), b"outside\xff"] {
            command::query(
                root,
                [
                    OsStr::new("update-index"),
                    OsStr::new("--add"),
                    OsStr::new("--cacheinfo"),
                    OsStr::new("100644"),
                    OsStr::new(blob.trim()),
                    OsStr::from_bytes(name),
                ],
            )?
            .success()?;
            fixture.git(&["commit", "-qm", "invalid name"])?;
            let invalid = refs::head_object_id(root)?;
            assert_scope_paths(
                &snapshot,
                root,
                &head,
                &invalid,
                ScopeRoute::GitFailure(ScopeFallback::UnsupportedPath),
            )?;
            let observation = HolderScopeChanges::observe(&snapshot, root, &head, &invalid);
            assert!(observation.is_err());
            fixture.git(&["reset", "--mixed", &head.to_string()])?;
        }
        Ok(())
    }

    #[test]
    fn scope_observation_keeps_staged_imports_configuration_and_case_changes() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        let configuration = ".claude/config/berth.toml";
        fixture.write(configuration, "# original\n")?;
        let base = fixture.commit("policy")?;
        fixture.write("import.rs", "target work")?;
        let target = fixture.commit("target")?;
        fixture.reset_to(&base)?;
        fixture.git(&["mv", PRIMARY_PATH, "temporary"])?;
        fixture.git(&["mv", "temporary", "src/Primary.rs"])?;
        let head = fixture.commit("change letter case")?;
        fixture.git(&["checkout", &target.to_string(), "--", "import.rs"])?;
        fixture.write(configuration, "# local edit\n")?;
        fixture.write(SECONDARY_PATH, "staged")?;
        fixture.git(&["add", SECONDARY_PATH])?;
        fixture.write(SECONDARY_PATH, "secondary\n")?;
        for route in [
            ScopeRoute::InProcess,
            ScopeRoute::Git(ScopeFallback::DiffOrder),
        ] {
            if route == ScopeRoute::Git(ScopeFallback::DiffOrder) {
                fixture.git(&["config", "diff.orderFile", "/dev/null"])?;
            }
            let snapshot = RepositorySnapshot::discover(root)?;
            assert_scope_paths(&snapshot, root, &target, &head, route)?;
            let changes = HolderScopeChanges::observe(&snapshot, root, &target, &head)?;
            for path in [
                PRIMARY_PATH,
                "src/Primary.rs",
                SECONDARY_PATH,
                "import.rs",
                configuration,
            ] {
                let scopes = fixture::file_scopes(&[path])?;
                assert!(
                    matches!(
                        changes.for_scopes(&scopes, PathCase::Sensitive),
                        ScopeChangeEvidence::Changed
                    ),
                    "{path}"
                );
            }
            let scopes = fixture::file_scopes(&["SRC/PRIMARY.RS"])?;
            assert!(matches!(
                changes.for_scopes(&scopes, PathCase::Insensitive),
                ScopeChangeEvidence::Changed
            ));
            assert!(matches!(
                changes.for_scopes(&scopes, PathCase::Sensitive),
                ScopeChangeEvidence::Unchanged(_)
            ));
        }
        Ok(())
    }

    #[test]
    fn merge_result_paths_match_git_for_renames_and_file_directory_transitions() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("was-file", "file\n")?;
        fixture.write("was-directory/child", "child\n")?;
        let trunk = fixture.commit("before path transitions")?;
        fixture.git(&["mv", PRIMARY_PATH, "renamed file"])?;
        fixture.remove("was-file")?;
        fixture.write("was-file/child", "new child\n")?;
        std::fs::remove_dir_all(fixture.root().join("was-directory"))?;
        fixture.write("was-directory", "new file\n")?;
        let head = fixture.commit("after path transitions")?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        assert_scope_paths(
            &snapshot,
            fixture.root(),
            &trunk,
            &head,
            ScopeRoute::InProcess,
        )?;
        let tree_expression = format!("{head}^{{tree}}");
        let tree = command::git_output(fixture.root(), ["rev-parse", &tree_expression])?;
        assert!(tree.status.success(), "{tree:?}");
        let tree = String::from_utf8(tree.stdout)?.trim().parse()?;
        let mut actual = in_process(super::merge_result_paths(fixture.root(), &trunk, &tree)?)?
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        actual.sort();
        let expected = command::git_output(
            fixture.root(),
            [
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                &trunk.to_string(),
                &head.to_string(),
                "--",
            ],
        )?;
        assert!(expected.status.success(), "{expected:?}");
        let expected = String::from_utf8(expected.stdout)?;
        let expected = expected.split_terminator('\0').collect::<Vec<_>>();
        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 6);
        let observed = HolderScopeChanges::observe(&snapshot, fixture.root(), &trunk, &head)?;
        for path in [PRIMARY_PATH, "renamed file"] {
            assert!(matches!(
                observed.for_scopes(&fixture::file_scopes(&[path])?, PathCase::Sensitive),
                ScopeChangeEvidence::Changed
            ));
        }
        Ok(())
    }

    #[test]
    fn in_process_status_reads_an_unborn_index_and_a_staged_deletion() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["rm", "src/secondary.rs"])?;
        assert_eq!(in_process(status(fixture.root())?)?, git_status(&fixture)?);
        fixture.git(&["checkout", "--orphan", "unborn"])?;
        assert_eq!(in_process(status(fixture.root())?)?, git_status(&fixture)?);
        Ok(())
    }

    #[test]
    fn untracked_files_are_reported_even_when_repository_status_hides_them() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["config", "status.showUntrackedFiles", "no"])?;
        fixture.write("untracked.txt", "untracked\n")?;
        let expected = git_status(&fixture)?;
        assert_eq!(expected, b"?? untracked.txt\0");
        assert_eq!(in_process(status(fixture.root())?)?, expected);
        Ok(())
    }

    #[test]
    fn removing_a_file_from_the_index_keeps_both_deleted_and_untracked_records() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["rm", "--cached", PRIMARY_PATH])?;
        let expected = git_status(&fixture)?;
        assert_eq!(expected, b"D  src/primary.rs\0?? src/primary.rs\0");
        assert_eq!(in_process(status(fixture.root())?)?, expected);
        Ok(())
    }

    #[test]
    fn chained_symbolic_head_reads_keep_git_commit_attachment_and_worktree_semantics()
    -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"])?;
        fixture.git(&["symbolic-ref", "HEAD", "refs/heads/alias"])?;
        assert!(matches!(
            CommitRepositoryReader::new(fixture.root()).commit("HEAD")?,
            RepositoryRead::GitRequired(GitReadRequirement::SymbolicReference)
        ));
        assert!(matches!(
            super::attachment(fixture.root())?,
            RepositoryRead::GitRequired(GitReadRequirement::SymbolicReference)
        ));
        assert!(matches!(
            worktree::worktrees(fixture.root())?,
            RepositoryRead::GitRequired(GitReadRequirement::SymbolicReference)
        ));
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let expected = command::git_output(fixture.root(), ["rev-parse", "HEAD"])?;
        assert!(expected.status.success(), "{expected:?}");
        assert_eq!(
            snapshot.head_object_id()?.to_string(),
            String::from_utf8(expected.stdout)?.trim()
        );
        let expected = command::git_output(fixture.root(), ["symbolic-ref", "--quiet", "HEAD"])?;
        assert!(expected.status.success(), "{expected:?}");
        let crate::git::refs::HeadAttachment::Branch { full_ref } = snapshot.head_attachment()?
        else {
            return Err("expected attached HEAD".into());
        };
        assert_eq!(
            full_ref.to_string(),
            String::from_utf8(expected.stdout)?.trim()
        );
        let expected =
            command::git_output(fixture.root(), ["worktree", "list", "--porcelain", "-z"])?;
        assert!(expected.status.success(), "{expected:?}");
        assert_eq!(snapshot.worktree_list_porcelain()?, expected.stdout);
        Ok(())
    }

    #[test]
    fn test_scripts_hide_system_config_from_git_and_gix() -> FixtureResult {
        const TEST: &str = "test_scripts_hide_system_config_from_git_and_gix";
        const ROOT: &str = "CARGO_BERTH_SYSTEM_CONFIG_PROOF";
        const KEY: &str = "berth.systemProbe";
        const CONTROL: &str = "CARGO_BERTH_SYSTEM_CONFIG_CONTROL";
        if let Some(root) = std::env::var_os(ROOT) {
            let root = Path::new(&root);
            assert!(std::env::var_os("GIT_DIR").is_some());
            if let Some(path) = std::env::var_os(CONTROL) {
                assert!(matches!(
                    super::open(root)?,
                    RepositoryRead::GitRequired(GitReadRequirement::RepositoryEnvironment)
                ));
                // Only the control accepts the temporary file on the hook route.
                let repository = in_process(super::open_with_allowed_system_config(root, &path)?)?;
                let value = repository
                    .config_snapshot()
                    .plumbing()
                    .string_filter(KEY, |meta| meta.source == Source::System)
                    .ok_or("missing system config control")?;
                assert_eq!(value.as_slice(), b"visible");
                return Ok(());
            }
            assert_eq!(std::env::var("GIT_CONFIG_SYSTEM")?, "/dev/null");
            let output = command::git_output(root, ["config", "--get", KEY])?;
            assert_eq!(output.status.code(), Some(1), "{output:?}");
            assert_eq!(output.stdout, b"");
            let repository = in_process(super::open(root)?)?;
            assert!(repository.config_snapshot().string(KEY).is_none());
            return Ok(());
        }

        let proof = tempfile::tempdir()?;
        let config = proof.path().join("gitconfig");
        std::fs::write(&config, "[berth]\nsystemProbe = visible\n")?;
        let control = fixtures::fixture_git_command()
            .args(["config", "--system", "--get", KEY])
            .env("GIT_CONFIG_SYSTEM", &config)
            .env_remove("GIT_CONFIG_NOSYSTEM")
            .bounded_output()?;
        assert!(control.status.success(), "{control:?}");
        assert_eq!(control.stdout, b"visible\n");

        let fixture = PatchEquivalenceFixture::new()?;
        let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let builder = proof.path().join("builder");
        std::fs::write(
            &builder,
            format!("#!/bin/sh\nexec \"$PROOF_BINARY\" {TEST} --nocapture\n"),
        )?;
        std::fs::set_permissions(&builder, std::fs::Permissions::from_mode(0o700))?;
        for script in [
            "control",
            "check-test-scratch.sh",
            "setup-recorded-templates.sh",
        ] {
            let mut command = if script == "control" {
                let mut control = FixtureCommand::new(&builder);
                // Keep the installation probe from supplying the same file on a Mac.
                let path = git_shim_path(proof.path(), "export GIT_CONFIG_SYSTEM=/dev/null")?;
                control.env(CONTROL, &config).env("PATH", path);
                control
            } else {
                let mut wrapped = FixtureCommand::new(scripts.join(script));
                wrapped.arg(&builder).env_remove(CONTROL);
                wrapped
            };
            let output = command
                .env("CARGO_BERTH_TEMPLATE_BUILDER", &builder)
                .env("CARGO_BERTH_FIXTURE_ROOT", proof.path().join("cache"))
                .env("PROOF_BINARY", std::env::current_exe()?)
                .env(ROOT, fixture.root())
                .env("GIT_DIR", "/missing/inherited/repository")
                .env("GIT_CONFIG_SYSTEM", &config)
                .bounded_output()?;
            assert!(output.status.success(), "{script}: {output:?}");
            assert!(
                String::from_utf8_lossy(&output.stdout).contains("running 1 test"),
                "{script}: {output:?}"
            );
        }
        Ok(())
    }

    fn run_test_child(name: &str, configure: impl FnOnce(&mut Command)) -> FixtureResult {
        // The test can run several Git commands. Each command keeps its own deadline.
        const TEST_WATCHDOG: Duration = Duration::from_secs(120);
        let mut test = Command::new(std::env::current_exe()?);
        test.args([name, "--nocapture"]).stdin(Stdio::null());
        configure(&mut test);
        let process = command::spawn_with_piped_output(&mut test)?;
        let output = process.output(Vec::new(), TEST_WATCHDOG, ChildProcess::stop)?;
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("running 1 test"),
            "{output:?}"
        );
        Ok(())
    }

    #[test]
    fn installation_configuration_excludes_the_same_paths_as_git() -> FixtureResult {
        const TEST: &str = "installation_configuration_excludes_the_same_paths_as_git";
        if std::env::var("CARGO_BERTH_READ_ENVIRONMENT_TEST").as_deref() == Ok(TEST) {
            let fixture = PatchEquivalenceFixture::new()?;
            fixture.write("installation.ignored", "ignored by installation only\n")?;
            fixture.write("visible.txt", "visible\n")?;
            let expected = git_status(&fixture)?;
            assert_eq!(expected, b"?? visible.txt\0");
            assert_eq!(in_process(status(fixture.root())?)?, expected);
            return Ok(());
        }
        // Select a private system configuration at the executable boundary, for both Git's
        // installation probe and its actual status command. No repository config sets the rule.
        let installation = tempfile::tempdir()?;
        let root = installation.path();
        std::fs::write(root.join("excludes"), "*.ignored\n")?;
        let config = root.join("gitconfig");
        let mut configure = fixtures::fixture_git_command();
        let output = configure
            .args(["config", "--file"])
            .arg(&config)
            .arg("core.excludesFile")
            .arg(root.join("excludes"))
            .bounded_output()?;
        assert!(output.status.success(), "{output:?}");
        let config = coordination_identity::shell_quote(
            config.to_str().ok_or("Git system config path encoding")?,
        );
        let path = git_shim_path(root, &format!("export GIT_CONFIG_SYSTEM={config}"))?;
        run_test_child(TEST, |test| {
            test.env("CARGO_BERTH_READ_ENVIRONMENT_TEST", TEST)
                .env("PATH", path)
                .env_remove("GIT_CONFIG_SYSTEM")
                .env_remove("GIT_CONFIG_NOSYSTEM");
        })
    }

    #[test]
    fn installation_probe_seals_its_pipes_before_another_git_child_starts() -> FixtureResult {
        const TEST: &str = "installation_probe_seals_its_pipes_before_another_git_child_starts";
        if let Some(root) = std::env::var_os("CARGO_BERTH_PROBE_SERIALIZATION_ROOT") {
            return check_installation_probe_serialization(Path::new(&root));
        }
        let fixture = PatchEquivalenceFixture::new()?;
        let shim = tempfile::tempdir()?;
        let git = std::env::split_paths(&std::env::var_os("PATH").ok_or("PATH missing")?)
            .map(|path| path.join("git"))
            .find(|path| path.is_file())
            .ok_or("git missing")?;
        let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
        let executable = shim.path().join("git");
        std::fs::write(
            &executable,
            format!(
                "#!/bin/sh\nif [ \"$1\" = config ]; then\n  : > {}\n  while [ ! -e {} ]; do sleep 0.005; done\nfi\nexec {} \"$@\"\n",
                quote(&shim.path().join("ready")),
                quote(&shim.path().join("continue")),
                quote(&git),
            ),
        )?;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755))?;
        let path = std::env::join_paths(std::iter::once(shim.path().to_path_buf()).chain(
            std::env::split_paths(&std::env::var_os("PATH").ok_or("PATH missing")?),
        ))?;
        run_test_child(TEST, |test| {
            test.env("CARGO_BERTH_PROBE_SERIALIZATION_ROOT", fixture.root())
                .env("CARGO_BERTH_PROBE_SERIALIZATION_SHIM", shim.path())
                .env("PATH", path);
        })
    }

    fn check_installation_probe_serialization(root: &Path) -> FixtureResult {
        let shim = std::path::PathBuf::from(
            std::env::var_os("CARGO_BERTH_PROBE_SERIALIZATION_SHIM").ok_or("shim missing")?,
        );
        std::thread::scope(|scope| -> FixtureResult {
            let observation = scope.spawn(|| crate::git::worktree::worktrees(root));
            // The shim marks the spawn boundary: the probe child runs and waits for `continue`.
            while !shim.join("ready").exists() {
                if observation.is_finished() {
                    return Err("installation probe did not start".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let (attempting, attempted) = mpsc::channel();
            let other = scope.spawn(move || {
                git::observe_spawn_contention(attempting, || {
                    let mut git = command::git_command(root)?;
                    git.arg("--version");
                    command::spawn_with_piped_output(&mut git)?.output(
                        Vec::new(),
                        GIT_COMMAND_DEADLINE,
                        |_| {},
                    )
                })
            });
            let contended = attempted.recv();
            // Always continue before asserting, so a failing proof also joins both workers.
            std::fs::write(shim.join("continue"), "")?;
            let observed = observation.join().map_err(|_| "observation panicked")?;
            let output = other.join().map_err(|_| "Git worker panicked")??;
            assert_eq!(
                contended?,
                SpawnContention::Waiting,
                "another child could start during the installation probe"
            );
            assert!(output.status.success(), "{output:?}");
            assert_ne!(in_process(observed?)?, [] as [u8; 0]);
            Ok(())
        })
    }

    #[test]
    fn sha256_repository_status_uses_git_and_keeps_untracked_paths() -> FixtureResult {
        let repository = tempfile::tempdir()?;
        let root = repository.path();
        let output = command::git_output(root, ["init", "--object-format=sha256"])?;
        assert!(output.status.success(), "{output:?}");
        std::fs::write(root.join("untracked.txt"), "untracked\n")?;
        assert!(matches!(
            status(root)?,
            RepositoryRead::GitRequired(GitReadRequirement::Sha256Objects)
        ));
        assert_eq!(
            RepositorySnapshot::discover(root)?
                .working_tree_status()?
                .porcelain,
            b"?? untracked.txt\0"
        );
        Ok(())
    }

    #[test]
    fn reftable_reference_lookup_uses_git_and_preserves_present_and_missing_refs() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["refs", "migrate", "--ref-format=reftable"])?;
        assert!(matches!(
            super::reference(fixture.root(), "refs/heads/main")?,
            RepositoryRead::GitRequired(GitReadRequirement::ReftableReferences)
        ));
        assert_eq!(
            crate::git::reference_lookup(fixture.root(), "refs/heads/main")?,
            ReferenceLookup::Present(fixture.phase_start_head.clone())
        );
        assert_eq!(
            crate::git::reference_lookup(fixture.root(), "refs/heads/missing")?,
            ReferenceLookup::Missing
        );
        fixture.git(&["update-ref", "refs/heads/refs/heads/missing", "HEAD"])?;
        assert_eq!(
            OperationObjectReader::new(fixture.root()).resolve(&[
                "HEAD~0".to_owned(),
                "refs/heads/missing^{commit}".to_owned(),
                "refs/heads/main".to_owned(),
            ])?,
            [
                CommitObjectResolution::Resolved(fixture.phase_start_head.clone()),
                CommitObjectResolution::Missing,
                CommitObjectResolution::Resolved(fixture.phase_start_head),
            ]
        );
        Ok(())
    }

    #[test]
    fn filesystem_monitor_status_uses_git_and_keeps_dirty_paths() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let hook = ".git/fixture-fsmonitor";
        fixture.write(
            hook,
            "#!/bin/sh\nprintf '%s\\000%s\\000' fixture-token src/primary.rs\n",
        )?;
        fixture.set_executable(hook)?;
        fixture.git(&["config", "core.fsmonitor", hook])?;
        fixture.write(PRIMARY_PATH, "dirty\n")?;

        assert!(matches!(
            status(fixture.root())?,
            RepositoryRead::GitRequired(GitReadRequirement::FileSystemMonitor)
        ));
        assert_eq!(
            RepositorySnapshot::discover(fixture.root())?
                .working_tree_status()?
                .porcelain,
            b" M src/primary.rs\0"
        );
        Ok(())
    }

    #[test]
    fn sparse_checkout_status_uses_git_and_keeps_visible_changes() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["sparse-checkout", "set", "--no-cone", "src/"])?;
        fixture.write(PRIMARY_PATH, "dirty\n")?;
        assert_status_route(&fixture, GitReadRequirement::SparseCheckout)
    }

    #[test]
    fn split_index_status_uses_git_and_keeps_staged_changes() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["config", "core.splitIndex", "true"])?;
        fixture.git(&["update-index", "--split-index"])?;
        fixture.write(PRIMARY_PATH, "dirty\n")?;
        fixture.git(&["add", PRIMARY_PATH])?;
        assert_status_route(&fixture, GitReadRequirement::SplitIndex)
    }

    /// Configure a filter driver and change `PRIMARY_PATH` with `attributes` in the commit.
    /// The new content has the size of the committed content, so a status must read the file.
    /// The driver ends by itself. Return the file that it writes when it starts.
    fn change_with_filter_driver(
        fixture: &PatchEquivalenceFixture,
        attributes: &str,
    ) -> FixtureResult<PathBuf> {
        let started = fixture.root().join(".git/filter-started");
        fixture.write(ATTRIBUTES_FILE, attributes)?;
        fixture.write(PRIMARY_PATH, "committed\n")?;
        fixture.commit("attributes")?;
        let command = format!(
            "tee {}",
            coordination_identity::shell_quote(started.to_str().ok_or("path encoding")?)
        );
        fixture.git(&["config", "filter.fixture.clean", &command])?;
        fixture.write(PRIMARY_PATH, "different\n")?;
        Ok(started)
    }

    /// `gix` starts a filter driver and waits for it without a time limit.
    #[test]
    fn status_of_a_changed_file_with_a_filter_driver_uses_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let started =
            change_with_filter_driver(&fixture, &format!("{PRIMARY_PATH} filter=fixture\n"))?;

        let complete = status(fixture.root())?;
        assert!(!started.exists(), "the status started the filter driver");
        assert!(matches!(
            complete,
            RepositoryRead::GitRequired(GitReadRequirement::FilterDriver)
        ));

        let scoped = super::status_for_files(fixture.root(), &[PRIMARY_PATH.parse()?])?;
        assert!(!started.exists(), "the status started the filter driver");
        assert!(matches!(
            scoped,
            RepositoryRead::GitRequired(GitReadRequirement::FilterDriver)
        ));
        assert_status_route(&fixture, GitReadRequirement::FilterDriver)
    }

    /// The user file and the repository define the same macro. The macro of the repository applies.
    #[test]
    fn status_with_a_filter_driver_in_a_macro_uses_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let user_attributes = ".git/user-attributes";
        fixture.write(user_attributes, "[attr]media -text\n*.psd filter=fixture\n")?;
        let user_file = fixture.root().join(user_attributes);
        fixture.git(&[
            GIT_CONFIG_COMMAND,
            GIT_ATTRIBUTES_FILE_KEY,
            user_file.to_str().ok_or("path encoding")?,
        ])?;
        let started = change_with_filter_driver(
            &fixture,
            &format!("[attr]media filter=fixture -text\n{PRIMARY_PATH} media\n"),
        )?;

        let complete = status(fixture.root())?;
        assert!(!started.exists(), "the status started the filter driver");
        assert!(matches!(
            complete,
            RepositoryRead::GitRequired(GitReadRequirement::FilterDriver)
        ));
        Ok(())
    }

    /// If `filter_drivers` gives an error, the merge extent of the holder becomes `Unavailable` and
    /// can protect nothing. The edit of a different worktree then passes. A file whose metadata
    /// decides needs no Git, so its change stays visible.
    #[test]
    fn a_file_with_unreadable_attributes_needs_the_status_from_git() {
        let error = Error::from(ErrorKind::PermissionDenied);

        assert!(matches!(
            filter_driver_read(Err(error), || true),
            RepositoryRead::GitRequired(GitReadRequirement::FilterDriver)
        ));

        let error = Error::from(ErrorKind::PermissionDenied);
        assert!(matches!(
            filter_driver_read(Err(error), || false),
            RepositoryRead::InProcess(())
        ));
    }

    /// A status shows the deletion of an absent file without its attributes.
    #[test]
    fn one_present_file_with_unreadable_attributes_is_sufficient_to_know_nothing() -> FixtureResult
    {
        let folder = tempfile::tempdir()?;
        for name in ["readable.rs", "unreadable.rs"] {
            std::fs::write(folder.path().join(name), "")?;
        }
        let are_known = |names: &[&str]| -> FixtureResult<bool> {
            let files = names
                .iter()
                .map(|name| name.parse())
                .collect::<Result<Vec<ReservationScopePath>, _>>()?;
            Ok(attributes_are_known(folder.path(), &files, |file| {
                if file.as_str() == "readable.rs" {
                    Ok(())
                } else {
                    Err(Error::from(ErrorKind::PermissionDenied))
                }
            }))
        };

        assert!(are_known(&["readable.rs", "absent.rs"])?);
        assert!(!are_known(&["readable.rs", "unreadable.rs"])?);
        Ok(())
    }

    #[test]
    fn a_file_without_a_filter_driver_stays_in_process() {
        assert!(matches!(
            filter_driver_read(Ok::<_, Error>(DriverSelection::Unselected), || true),
            RepositoryRead::InProcess(())
        ));
    }

    /// `gix` reads such a file again although its metadata agrees with the entry.
    #[test]
    fn status_of_an_empty_blob_from_a_filter_driver_uses_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["config", "filter.fixture.clean", "cat > /dev/null"])?;
        fixture.write(ATTRIBUTES_FILE, "emptied filter=fixture\n")?;
        fixture.write("emptied", "content\n")?;
        set_fixed_modification_time(&fixture, "emptied")?;
        fixture.commit("a file that the driver makes empty")?;

        assert_status_route(&fixture, GitReadRequirement::FilterDriver)
    }

    /// The size proves the change, so `gix` does not read the file.
    #[test]
    fn status_of_a_file_with_a_filter_driver_and_a_different_size_stays_in_process() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        let started =
            change_with_filter_driver(&fixture, &format!("{PRIMARY_PATH} filter=fixture\n"))?;
        fixture.write(PRIMARY_PATH, "a different size\n")?;

        assert_eq!(in_process(status(fixture.root())?)?, b" M src/primary.rs\0");
        assert!(!started.exists(), "the status started the filter driver");
        Ok(())
    }

    #[test]
    fn status_of_an_unchanged_empty_file_with_a_filter_driver_stays_in_process() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("empty", "")?;
        set_fixed_modification_time(&fixture, "empty")?;
        let started = change_with_filter_driver(&fixture, "empty filter=fixture\n")?;

        assert_eq!(in_process(status(fixture.root())?)?, b" M src/primary.rs\0");
        assert!(!started.exists(), "the status started the filter driver");
        Ok(())
    }

    #[test]
    fn status_of_a_flagged_file_with_a_filter_driver_stays_in_process() -> FixtureResult {
        for flag in ["--skip-worktree", "--assume-unchanged"] {
            let fixture = PatchEquivalenceFixture::new()?;
            change_with_filter_driver(&fixture, &format!("{PRIMARY_PATH} filter=fixture\n"))?;
            fixture.git(&["update-index", flag, PRIMARY_PATH])?;

            assert_eq!(in_process(status(fixture.root())?)?, b"", "{flag}");
        }
        Ok(())
    }

    /// A global configuration can define a driver, such as `git-lfs`, for each repository.
    #[test]
    fn status_with_an_unselected_filter_driver_stays_in_process() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let started = change_with_filter_driver(&fixture, "other filter=fixture\n")?;

        assert_eq!(in_process(status(fixture.root())?)?, b" M src/primary.rs\0");
        assert!(!started.exists());
        Ok(())
    }

    #[test]
    fn submodule_status_uses_git_and_reports_the_gitlink() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let cacheinfo = format!("160000,{},submodule", fixture.phase_start_head);
        fixture.git(&["update-index", "--add", "--cacheinfo", &cacheinfo])?;
        assert_status_route(&fixture, GitReadRequirement::SubmoduleStatus)
    }

    #[test]
    fn conflicted_index_status_uses_git_and_preserves_conflict_columns() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["checkout", "-b", "other"])?;
        fixture.write(PRIMARY_PATH, "other\n")?;
        fixture.commit("other")?;
        fixture.git(&["checkout", "main"])?;
        fixture.write(PRIMARY_PATH, "main\n")?;
        fixture.commit("main")?;
        let output = command::git_output(fixture.root(), ["merge", "--no-ff", "other"])?;
        assert!(!output.status.success());
        assert!(git_status(&fixture)?.starts_with(b"UU "), "{output:?}");
        assert_status_route(&fixture, GitReadRequirement::UnmergedIndex)
    }

    #[test]
    fn intent_to_add_status_uses_git_and_keeps_the_unstaged_addition() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("intent.txt", "intent\n")?;
        fixture.git(&["add", "--intent-to-add", "intent.txt"])?;
        assert_status_route(&fixture, GitReadRequirement::IntentToAdd)
    }

    #[test]
    fn in_process_reference_lookup_distinguishes_packed_missing_and_failed_reads() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["pack-refs", "--all"])?;
        assert_eq!(
            in_process(super::reference(fixture.root(), "refs/heads/main")?)?,
            ReferenceLookup::Present(fixture.phase_start_head.clone())
        );
        assert_eq!(
            in_process(super::reference(fixture.root(), "refs/heads/missing")?)?,
            ReferenceLookup::Missing
        );
        std::fs::write(
            fixture.root().join(".git/refs/heads/corrupt"),
            "not an object\n",
        )?;
        assert!(super::reference(fixture.root(), "refs/heads/corrupt").is_err());
        Ok(())
    }

    #[test]
    fn a_full_reference_name_selects_only_the_exact_branch() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        for name in ["refs/heads/topic", "refs/heads/user@topic"] {
            fixture.git(&["update-ref", &format!("refs/heads/{name}"), "HEAD"])?;
            assert_eq!(
                in_process(CommitRepositoryReader::new(fixture.root()).commit(name)?)?,
                CommitObjectResolution::Missing
            );
            assert_eq!(
                in_process(super::reference(fixture.root(), name)?)?,
                ReferenceLookup::Missing
            );
        }

        let name = "refs/heads/topic";
        fixture.write(PRIMARY_PATH, "topic work\n")?;
        let tip = fixture.commit("topic work")?;
        fixture.git(&["update-ref", name, "HEAD"])?;
        assert_eq!(
            in_process(CommitRepositoryReader::new(fixture.root()).commit(name)?)?,
            CommitObjectResolution::Resolved(tip.clone())
        );
        assert_eq!(
            in_process(super::reference(fixture.root(), name)?)?,
            ReferenceLookup::Present(tip)
        );
        Ok(())
    }

    #[test]
    fn a_dangling_symbolic_reference_cannot_select_another_branch() -> FixtureResult {
        let alias = "refs/heads/alias";
        for reftable in [false, true] {
            let fixture = PatchEquivalenceFixture::new()?;
            if reftable {
                fixture.git(&["refs", "migrate", "--ref-format=reftable"])?;
            }
            fixture.git(&["symbolic-ref", alias, "refs/heads/absent"])?;
            fixture.git(&["update-ref", "refs/heads/refs/heads/alias", "HEAD"])?;
            fixture.git(&["update-ref", "refs/heads/refs/heads/absent", "HEAD"])?;
            if reftable {
                assert_eq!(
                    OperationObjectReader::new(fixture.root()).resolve(&[alias.to_owned()])?,
                    [CommitObjectResolution::Missing]
                );
            } else {
                assert_eq!(
                    in_process(CommitRepositoryReader::new(fixture.root()).commit(alias)?)?,
                    CommitObjectResolution::Missing
                );
            }
        }
        Ok(())
    }

    #[test]
    fn git_reports_a_corrupt_reference_as_a_missing_commit() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["commit", "--allow-empty", "-m", "replacement"])?;
        fixture.git(&["replace", "HEAD", "HEAD^"])?;
        let name = "refs/heads/corrupt";
        std::fs::write(fixture.root().join(".git").join(name), "not an object\n")?;
        assert_eq!(
            OperationObjectReader::new(fixture.root()).resolve(&[name.to_owned()])?,
            [CommitObjectResolution::Missing]
        );
        Ok(())
    }

    #[test]
    fn symbolic_reference_lookup_uses_git_without_peeling_annotated_objects() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"])?;
        assert!(matches!(
            super::reference(fixture.root(), "refs/heads/alias")?,
            RepositoryRead::GitRequired(GitReadRequirement::SymbolicReference)
        ));
        assert_eq!(
            crate::git::reference_lookup(fixture.root(), "refs/heads/alias")?,
            ReferenceLookup::Present(fixture.phase_start_head)
        );
        Ok(())
    }

    #[test]
    fn annotated_tag_commit_reads_delegate_peeling_to_the_git_batch() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["tag", "--annotate", "annotated", "--message", "tag object"])?;
        assert!(matches!(
            CommitRepositoryReader::new(fixture.root()).commit("refs/tags/annotated^{commit}")?,
            RepositoryRead::GitRequired(GitReadRequirement::AnnotatedTag)
        ));
        let objects = OperationObjectReader::new(fixture.root());
        assert_eq!(
            objects.commit("refs/tags/annotated^{commit}")?,
            fixture.phase_start_head
        );
        assert!(
            matches!(objects.commit("refs/tags/annotated"), Err(crate::git::error::GitError::WrongCommitExpressionType { object_type, .. }) if object_type == "tag")
        );
        Ok(())
    }

    #[test]
    fn revision_expression_reads_keep_git_ancestry_and_missing_object_semantics() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["commit", "--allow-empty", "-m", "next"])?;
        assert!(matches!(
            CommitRepositoryReader::new(fixture.root()).commit("HEAD~1")?,
            RepositoryRead::GitRequired(GitReadRequirement::RevisionExpression)
        ));
        assert_eq!(
            OperationObjectReader::new(fixture.root()).commit("HEAD~1")?,
            fixture.phase_start_head
        );
        assert_eq!(
            in_process(CommitRepositoryReader::new(fixture.root()).commit("refs/heads/missing")?)?,
            CommitObjectResolution::Missing
        );
        Ok(())
    }

    #[test]
    fn staged_executable_changes_are_modifications_and_symlink_changes_are_type_changes()
    -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.set_executable(PRIMARY_PATH)?;
        fixture.git(&["add", PRIMARY_PATH])?;
        assert_eq!(in_process(status(fixture.root())?)?, git_status(&fixture)?);
        fixture.remove("src/secondary.rs")?;
        std::os::unix::fs::symlink("primary.rs", fixture.root().join("src/secondary.rs"))?;
        fixture.git(&["add", "src/secondary.rs"])?;
        assert_eq!(in_process(status(fixture.root())?)?, git_status(&fixture)?);
        Ok(())
    }

    #[test]
    fn an_invalid_merge_ref_on_another_branch_prevents_the_tracking_read() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["branch", "other"])?;
        fixture.git(&["config", "branch.other.merge", "refs/heads/bad..name"])?;
        assert!(matches!(
            super::upstreams(fixture.root()),
            Err(super::GitError::RepositoryReadFailed {
                activity: "read tracking reference",
                ..
            })
        ));
        fixture.git(&[
            "for-each-ref",
            "--format=%(refname) %(upstream)",
            "refs/heads/",
        ])?;
        Ok(())
    }

    #[test]
    fn tracking_reference_reads_preserve_remote_local_and_unconfigured_upstreams() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["branch", "local"])?;
        fixture.git(&["branch", "unconfigured"])?;
        fixture.git(&["config", "branch.local.remote", "."])?;
        fixture.git(&["config", "branch.local.merge", "refs/heads/main"])?;
        fixture.git(&["config", "remote.origin.url", "."])?;
        fixture.git(&[
            "config",
            "remote.origin.fetch",
            "+refs/heads/*:refs/remotes/origin/*",
        ])?;
        fixture.git(&["config", "branch.main.remote", "origin"])?;
        fixture.git(&["config", "branch.main.merge", "refs/heads/trunk"])?;
        let upstreams = in_process(super::upstreams(fixture.root())?)?;
        assert_eq!(
            upstreams["refs/heads/main"],
            BranchUpstream::Configured("refs/remotes/origin/trunk".parse()?)
        );
        assert_eq!(
            upstreams["refs/heads/local"],
            BranchUpstream::Configured("refs/heads/main".parse()?)
        );
        assert_eq!(
            upstreams["refs/heads/unconfigured"],
            BranchUpstream::Unconfigured
        );
        fixture.git(&["config", "--add", "branch.main.merge", "refs/heads/trunk"])?;
        assert!(matches!(
            super::upstreams(fixture.root())?,
            RepositoryRead::GitRequired(GitReadRequirement::MultipleUpstreamBranches)
        ));
        let objects = OperationObjectReader::new(fixture.root());
        assert_eq!(objects.upstream_references()?, &upstreams);
        assert!(matches!(
            crate::git::local_target_upstream(&objects, "unconfigured")?,
            crate::git::LocalTargetUpstream::Unavailable
        ));
        assert!(matches!(
            crate::git::local_target_upstream(&objects, "local")?,
            crate::git::LocalTargetUpstream::Available(commit) if commit == fixture.phase_start_head
        ));
        Ok(())
    }

    #[test]
    fn a_remote_branch_without_a_fetch_refspec_is_an_upstream() -> FixtureResult {
        for refspec in [None, Some("+refs/heads/other:refs/remotes/origin/other")] {
            let fixture = PatchEquivalenceFixture::new()?;
            fixture.git(&["branch", "address"])?;
            fixture.git(&["config", "remote.origin.url", "."])?;
            if let Some(refspec) = refspec {
                fixture.git(&["config", "remote.origin.fetch", refspec])?;
            }
            fixture.git(&["config", "branch.main.remote", "origin"])?;
            fixture.git(&["config", "branch.main.merge", "refs/heads/trunk"])?;
            fixture.git(&[
                "config",
                "branch.address.remote",
                "https://example.invalid/r",
            ])?;
            fixture.git(&["config", "branch.address.merge", "refs/heads/trunk"])?;
            let upstreams = in_process(super::upstreams(fixture.root())?)?;
            assert_eq!(
                upstreams["refs/heads/main"],
                BranchUpstream::Unmapped("refs/remotes/origin/trunk".parse()?)
            );
            // No remote name exists for the copy of a branch at an address.
            assert_eq!(
                upstreams["refs/heads/address"],
                BranchUpstream::Unconfigured
            );

            fixture.git(&["config", "--add", "branch.main.merge", "refs/heads/trunk"])?;
            assert!(matches!(
                super::upstreams(fixture.root())?,
                RepositoryRead::GitRequired(GitReadRequirement::MultipleUpstreamBranches)
            ));
            assert_eq!(
                OperationObjectReader::new(fixture.root()).upstream_references()?,
                &upstreams
            );
        }
        Ok(())
    }

    #[test]
    fn local_head_upstream_uses_git_resolution_instead_of_an_invalid_ref() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["config", "branch.main.remote", "."])?;
        fixture.git(&["config", "branch.main.merge", "HEAD"])?;
        let expected = command::git_output(
            fixture.root(),
            ["for-each-ref", "--format=%(upstream)", "refs/heads/main"],
        )?;
        assert!(expected.status.success(), "{expected:?}");
        let expected = String::from_utf8(expected.stdout)?;
        let objects = OperationObjectReader::new(fixture.root());
        assert_eq!(
            objects.upstream_references()?["refs/heads/main"],
            BranchUpstream::from_reference(
                GitOutputSource::Child(&format!(
                    "git for-each-ref at {}",
                    fixture.root().display()
                )),
                expected.trim()
            )?
        );
        assert!(matches!(
            super::upstreams(fixture.root())?,
            RepositoryRead::GitRequired(GitReadRequirement::LocalUpstreamHead)
        ));
        assert!(
            matches!(crate::git::local_target_upstream(&objects, "main")?, crate::git::LocalTargetUpstream::Available(commit) if commit == fixture.phase_start_head)
        );
        Ok(())
    }

    #[test]
    fn multiple_merge_refs_use_git_first_upstream_instead_of_the_last_config_value() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["config", "branch.main.remote", "."])?;
        fixture.git(&["config", "--add", "branch.main.merge", "refs/heads/first"])?;
        fixture.git(&["config", "--add", "branch.main.merge", "refs/heads/second"])?;
        assert!(matches!(
            super::upstreams(fixture.root())?,
            RepositoryRead::GitRequired(GitReadRequirement::MultipleUpstreamBranches)
        ));
        assert_eq!(
            OperationObjectReader::new(fixture.root()).upstream_references()?["refs/heads/main"],
            BranchUpstream::Configured("refs/heads/first".parse()?)
        );
        Ok(())
    }

    #[test]
    fn direct_branch_tip_listing_and_detached_attachment_match_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["branch", "same"])?;
        let expected = command::git_output(
            fixture.root(),
            [
                "for-each-ref",
                &format!("--points-at={}", fixture.phase_start_head),
                "--format=%(refname)",
                "refs/heads/",
            ],
        )?;
        assert!(expected.status.success());
        assert_eq!(
            in_process(super::branches_at(
                fixture.root(),
                &fixture.phase_start_head
            )?)?
            .text
            .as_bytes(),
            expected.stdout
        );
        assert!(matches!(
            in_process(super::attachment(fixture.root())?)?,
            crate::git::refs::HeadAttachment::Branch { .. }
        ));
        fixture.git(&["checkout", "--detach"])?;
        assert!(matches!(
            in_process(super::attachment(fixture.root())?)?,
            crate::git::refs::HeadAttachment::Detached
        ));
        Ok(())
    }

    fn environment_child(
        name: &str,
        environment: &[(&str, &str)],
    ) -> FixtureResult<EnvironmentTestRole> {
        if std::env::var("CARGO_BERTH_READ_ENVIRONMENT_TEST").as_deref() == Ok(name) {
            return Ok(EnvironmentTestRole::Child);
        }
        // Isolate Git config at the executable boundary so only the test selects the read route.
        let shim = tempfile::tempdir()?;
        let home = shim.path().join("home");
        std::fs::create_dir(&home)?;
        let path = git_shim_path(
            shim.path(),
            "export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null",
        )?;
        run_test_child(name, |test| {
            test.env("CARGO_BERTH_READ_ENVIRONMENT_TEST", name)
                .env("PATH", path)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &home)
                .env_remove("GIT_CONFIG_NOSYSTEM")
                .env_remove("GIT_CONFIG_GLOBAL")
                .envs(environment.iter().copied());
        })?;
        Ok(EnvironmentTestRole::ParentFinished)
    }

    #[test]
    fn inherited_repository_selectors_keep_reads_in_the_requested_checkout() -> FixtureResult {
        if let Some(root) = std::env::var_os("CARGO_BERTH_READ_REQUESTED_ROOT") {
            let root = std::path::Path::new(&root);
            let native = status(root)?;
            let redirected_objects = std::env::var_os("GIT_OBJECT_DIRECTORY").is_some();
            let native = if redirected_objects {
                assert!(matches!(
                    native,
                    RepositoryRead::GitRequired(GitReadRequirement::RepositoryEnvironment)
                ));
                let expected_commit = command::git_output(root, ["rev-parse", "HEAD"])?;
                assert!(expected_commit.status.success(), "{expected_commit:?}");
                let expected_commit = String::from_utf8(expected_commit.stdout)?;
                assert_eq!(
                    OperationObjectReader::new(root).commit("HEAD")?.to_string(),
                    expected_commit.trim()
                );
                Vec::new()
            } else {
                in_process(native)?
            };
            let snapshot = RepositorySnapshot::discover(root)?;
            let actual = &snapshot.working_tree_status()?.porcelain;
            let expected = command::git_output(
                root,
                [
                    "status",
                    "--porcelain",
                    "-z",
                    "--no-renames",
                    "--untracked-files=all",
                ],
            )?;
            assert!(expected.status.success(), "{expected:?}");
            assert_eq!(actual, &expected.stdout);
            if !redirected_objects {
                assert_eq!(native, expected.stdout);
            }
            assert_eq!(actual.as_slice(), b" M src/primary.rs\0");
            return Ok(());
        }
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "requested checkout\n")?;
        let object_directory = tempfile::tempdir()?;
        for redirect_objects in [false, true] {
            if redirect_objects {
                std::fs::rename(
                    fixture.root().join(".git/objects"),
                    object_directory.path().join("objects"),
                )?;
                std::fs::create_dir(fixture.root().join(".git/objects"))?;
            }
            let mut environment = vec![
                ("GIT_DIR", "/missing/inherited/repository"),
                ("GIT_WORK_TREE", "/missing/inherited/worktree"),
                ("GIT_INDEX_FILE", "/missing/inherited/index"),
                ("GIT_COMMON_DIR", "/missing/inherited/common"),
                ("GIT_PREFIX", "foreign-prefix/"),
                (
                    "CARGO_BERTH_READ_REQUESTED_ROOT",
                    fixture.root().to_str().ok_or("fixture path encoding")?,
                ),
            ];
            let objects = object_directory.path().join("objects");
            if redirect_objects {
                environment.push((
                    "GIT_OBJECT_DIRECTORY",
                    objects.to_str().ok_or("object path encoding")?,
                ));
            }
            environment_child(
                "inherited_repository_selectors_keep_reads_in_the_requested_checkout",
                &environment,
            )?;
        }
        Ok(())
    }

    #[test]
    fn maintenance_configuration_keeps_status_and_worktree_reads_in_process() -> FixtureResult {
        if matches!(
            environment_child(
                "maintenance_configuration_keeps_status_and_worktree_reads_in_process",
                &[
                    ("GIT_CONFIG_COUNT", "2"),
                    ("GIT_CONFIG_KEY_0", "maintenance.auto"),
                    ("GIT_CONFIG_VALUE_0", "false"),
                    ("GIT_CONFIG_KEY_1", "gc.auto"),
                    ("GIT_CONFIG_VALUE_1", "0"),
                ],
            )?,
            EnvironmentTestRole::ParentFinished
        ) {
            return Ok(());
        }
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "dirty\n")?;
        assert_eq!(in_process(status(fixture.root())?)?, git_status(&fixture)?);
        let expected =
            command::git_output(fixture.root(), ["worktree", "list", "--porcelain", "-z"])?;
        assert!(expected.status.success(), "{expected:?}");
        assert_eq!(
            in_process(worktree::worktrees(fixture.root())?)?,
            expected.stdout
        );
        Ok(())
    }

    #[test]
    fn empty_configuration_overlay_keeps_reference_reads_in_process() -> FixtureResult {
        if matches!(
            environment_child(
                "empty_configuration_overlay_keeps_reference_reads_in_process",
                &[("GIT_CONFIG_COUNT", "0")],
            )?,
            EnvironmentTestRole::ParentFinished
        ) {
            return Ok(());
        }
        let fixture = PatchEquivalenceFixture::new()?;
        assert_eq!(
            in_process(super::reference(fixture.root(), "refs/heads/main")?)?,
            ReferenceLookup::Present(fixture.phase_start_head.clone())
        );
        assert_eq!(
            in_process(super::reference(fixture.root(), "refs/heads/missing")?)?,
            ReferenceLookup::Missing
        );
        Ok(())
    }

    #[test]
    fn inherited_configuration_uses_git_and_preserves_its_status_rules() -> FixtureResult {
        if matches!(
            environment_child(
                "inherited_configuration_uses_git_and_preserves_its_status_rules",
                &[
                    ("GIT_CONFIG_COUNT", "1"),
                    ("GIT_CONFIG_KEY_0", "core.filemode"),
                    ("GIT_CONFIG_VALUE_0", "false"),
                ],
            )?,
            EnvironmentTestRole::ParentFinished
        ) {
            return Ok(());
        }
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.set_executable(PRIMARY_PATH)?;
        assert_status_route(&fixture, GitReadRequirement::ConfigurationEnvironment)?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        assert_scope_paths(
            &snapshot,
            fixture.root(),
            &fixture.phase_start_head,
            &fixture.phase_start_head,
            ScopeRoute::Git(ScopeFallback::RepositorySettings),
        )?;
        Ok(())
    }
}
