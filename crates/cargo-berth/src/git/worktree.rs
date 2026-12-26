//! The native worktree registry and its shared reference snapshot.

const READ_LINKED_WORKTREE_REGISTRATION: &str = "read the linked worktree registration";

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;
use std::path::PathBuf;

use gix::Repository;
use gix::bstr::BStr;
use gix::bstr::BString;
use gix::bstr::ByteSlice as _;
use gix::hash::ObjectId;
use gix::refs::FullName;
use gix::refs::Target;
use gix::refs::packed::Buffer;

use super::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::constants::GIT_MAIN_WORKTREE_HEAD;
use super::constants::READ_PACKED_WORKTREE_REFS;
use super::error::GitError;
use super::read;
use super::read::GitReadRequirement;
use super::read::RepositoryRead;
use super::refs::HeadAttachment;
use crate::ids::GitObjectId;

/// Report linked worktrees from one registry scan and one packed-ref snapshot.
pub(super) fn worktrees(root: &Path) -> Result<RepositoryRead<Vec<u8>>, GitError> {
    let repository = match read::open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let main = repository
        .main_repo()
        .map_err(|error| read::failure(root, "read main worktree", error))?;
    let main_root = std::fs::canonicalize(main.workdir().unwrap_or_else(|| main.git_dir()))
        .map_err(|error| read::failure(root, "resolve main worktree", error))?;
    // Reuse the packed refs from the replacement-ref check in `read::open`.
    let snapshot = repository
        .refs
        .cached_packed_buffer()
        .map_err(|error| read::failure(root, READ_PACKED_WORKTREE_REFS, error))?;
    let packed = snapshot.as_deref().map(|snapshot| &**snapshot);

    let mut bytes = Vec::new();
    append_worktree_root(&mut bytes, &main_root);
    if main.is_bare() {
        bytes.extend_from_slice(b"bare\0\0");
    } else {
        if let RepositoryRead::GitRequired(reason) =
            append_worktree_head(&mut bytes, &main, packed, b"HEAD".as_bstr())?
        {
            return Ok(RepositoryRead::GitRequired(reason));
        }
        bytes.push(0);
    }

    let mut linked = Vec::new();
    for proxy in main
        .worktrees()
        .map_err(|error| read::failure(root, "read worktree registry", error))?
    {
        let Ok(registration) = LinkedWorktree::read(proxy.git_dir()) else {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::ExtendedWorktreeRegistration,
            ));
        };
        linked.push((registration, proxy));
    }
    linked.sort_by(|(left, _), (right, _)| left.root.cmp(&right.root));
    for (registration, proxy) in linked {
        let Some(head_name) = proxy.id().ok().and_then(linked_head_name) else {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::ExtendedWorktreeRegistration,
            ));
        };
        append_worktree_root(&mut bytes, &registration.root);
        match append_worktree_head(&mut bytes, &main, packed, head_name.as_bstr()) {
            Ok(RepositoryRead::InProcess(())) => {},
            Ok(RepositoryRead::GitRequired(reason)) => {
                return Ok(RepositoryRead::GitRequired(reason));
            },
            Err(error) => return linked_head_error(repository.git_dir(), proxy.git_dir(), error),
        }
        if proxy.is_locked() {
            bytes.extend_from_slice(b"locked");
            if let Some(reason) = proxy.lock_reason()
                && !reason.is_empty()
            {
                bytes.push(b' ');
                bytes.extend_from_slice(reason.as_ref());
            }
            bytes.push(0);
        } else if registration.dot_git.symlink_metadata().is_err() {
            bytes.extend_from_slice(b"prunable gitdir file points to non-existent location\0");
        }
        bytes.push(0);
    }
    Ok(RepositoryRead::InProcess(bytes))
}

/// Keep all matches so a duplicate registration cannot prove absence.
#[derive(Default)]
pub(crate) struct RegistrationDirectories {
    by_root: BTreeMap<PathBuf, Vec<PathBuf>>,
}

impl RegistrationDirectories {
    pub(crate) fn lookup(&self, common: &Path, root: &Path) -> Result<PathBuf, String> {
        if common == root.join(".git") {
            return Ok(common.to_path_buf());
        }
        match self.by_root.get(root).map_or(&[][..], Vec::as_slice) {
            [directory] => Ok(directory.clone()),
            [] => Err("unknown Git directory".to_owned()),
            matches => {
                let mut names = matches
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>();
                names.sort();
                Err(format!("multiple Git directories: {}", names.join(", ")))
            },
        }
    }

    /// List the worktree root and the entry folder of each registration that `linked_head_name`
    /// refuses.
    pub(crate) fn refused_entries(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.by_root
            .iter()
            .flat_map(|(root, directories)| {
                directories
                    .iter()
                    .map(move |directory| (root.as_path(), directory.as_path()))
            })
            .filter(|(_, directory)| {
                directory.file_name().is_some_and(|entry_name| {
                    linked_head_name(entry_name.as_encoded_bytes().as_bstr()).is_none()
                })
            })
    }
}

/// Record each read error once. Other registrations can still identify their own blockers.
pub(crate) fn registration_directory(
    common: &Path,
    blockers: &mut Vec<String>,
) -> RegistrationDirectories {
    let worktrees = common.join("worktrees");
    let mut directories = RegistrationDirectories::default();
    let entries = match std::fs::read_dir(&worktrees) {
        Ok(entries) => entries,
        Err(error) => {
            blockers.push(format!("cannot read {}: {error}.", worktrees.display()));
            return directories;
        },
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                blockers.push(format!("cannot read {}: {error}.", worktrees.display()));
                continue;
            },
        };
        let directory = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_file() => continue,
            Ok(_) => {},
            Err(error) => {
                blockers.push(format!(
                    "cannot read the file type of {}: {error}.",
                    directory.display()
                ));
                continue;
            },
        }
        match LinkedWorktree::read(&directory) {
            Ok(registration) => directories
                .by_root
                .entry(registration.root)
                .or_default()
                .push(directory),
            Err(error) => blockers.push(format!("{error}.")),
        }
    }
    directories
}

struct LinkedWorktree {
    root:    PathBuf,
    dot_git: PathBuf,
}

impl LinkedWorktree {
    fn read(administration: &Path) -> Result<Self, GitError> {
        let registration = administration.join("gitdir");
        let gitdir = std::fs::read(&registration).map_err(|error| {
            GitError::file_io(READ_LINKED_WORKTREE_REGISTRATION, &registration, error)
        })?;
        let path = gix::path::from_bstr(gitdir.trim_ascii_end().as_bstr())
            .map_err(|error| read::failure(administration, "read linked worktree path", error))?;
        if path.as_os_str().is_empty() {
            return Err(read::failure(
                administration,
                "read linked worktree path",
                "empty gitdir",
            ));
        }
        let root = if path.file_name() == Some(OsStr::new(".git")) {
            path.parent().unwrap_or_else(|| path.as_ref())
        } else {
            path.as_ref()
        };
        if path.is_absolute() {
            return Ok(Self {
                root:    root.to_path_buf(),
                dot_git: path.into_owned(),
            });
        }
        let resolve = |path: &Path| {
            gix::path::realpath(administration.join(path)).map_err(|error| {
                read::failure(administration, "resolve relative worktree path", error)
            })
        };
        Ok(Self {
            root:    resolve(root)?,
            dot_git: resolve(path.as_ref())?,
        })
    }
}

fn append_worktree_root(output: &mut Vec<u8>, root: &Path) {
    output.extend_from_slice(b"worktree ");
    output.extend_from_slice(root.as_os_str().as_encoded_bytes());
    output.push(0);
}

/// Name the HEAD of a linked worktree in the shared ref store. Git accepts a registration
/// folder that is not a valid reference component, such as `.removing-1`, but
/// `Store::try_find_packed` refuses its name.
fn linked_head_name(entry_name: &BStr) -> Option<FullName> {
    let mut name = BString::from("worktrees/");
    name.extend_from_slice(entry_name);
    name.extend_from_slice(b"/HEAD");
    FullName::try_from(name).ok()
}

/// Keep the error for this checkout. Ask Git to list other linked worktrees.
fn linked_head_error<T>(
    current: &Path,
    linked: &Path,
    error: GitError,
) -> Result<RepositoryRead<T>, GitError> {
    if let (Ok(current), Ok(linked)) = (
        std::fs::canonicalize(current),
        std::fs::canonicalize(linked),
    ) && current == linked
    {
        return Err(error);
    }
    Ok(RepositoryRead::GitRequired(
        GitReadRequirement::ExtendedWorktreeRegistration,
    ))
}

/// The HEAD that a registry read gave for one worktree.
pub(crate) struct ObservedWorktreeHead<'registry> {
    pub(crate) administrative_directory: &'registry Path,
    pub(crate) commit:                   &'registry GitObjectId,
    pub(crate) attachment:               HeadAttachment,
}

/// The result of a second read of the HEAD of each worktree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorktreeHeadComparison {
    /// Each worktree still has its commit and its branch.
    Unchanged,
    /// At least one worktree has a different commit or a different branch.
    Moved,
}

/// Compare the HEAD of each worktree with the commit and the branch that the registry read gave.
///
/// The files of `HEAD` and of the branch give the answer. A branch without its own file needs
/// `packed-refs`. This function opens `packed-refs` one time, after it read the branch files of
/// all worktrees. A buffer from before such a read can miss a commit, because `git pack-refs` can
/// move the branch out of its file at any moment.
pub(super) fn compare_heads(
    root: &Path,
    common_directory: &Path,
    observed: &[ObservedWorktreeHead<'_>],
) -> Result<RepositoryRead<WorktreeHeadComparison>, GitError> {
    let repository = match read::open(root)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let read_head =
        |directory: &Path, packed: Option<&Buffer>, name: &BStr| match read_worktree_head(
            &repository,
            packed,
            name,
        ) {
            Err(error) if directory != common_directory => {
                linked_head_error(repository.git_dir(), directory, error)
            },
            result => result,
        };
    let mut heads_without_branch_file = Vec::new();
    for head in observed {
        let Some(head_name) = registered_head_name(common_directory, head.administrative_directory)
        else {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::ExtendedWorktreeRegistration,
            ));
        };
        let current = match read_head(head.administrative_directory, None, head_name.as_bstr())? {
            RepositoryRead::InProcess(current) => current,
            RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
        };
        if matches!(current, WorktreeHeadReferences::Branch { commit: None, .. }) {
            heads_without_branch_file.push((head, head_name));
        } else if current.compare_with(head) == WorktreeHeadComparison::Moved {
            return Ok(RepositoryRead::InProcess(WorktreeHeadComparison::Moved));
        }
    }
    if heads_without_branch_file.is_empty() {
        return Ok(RepositoryRead::InProcess(WorktreeHeadComparison::Unchanged));
    }

    let packed = repository
        .refs
        .open_packed_buffer()
        .map_err(|error| read::failure(root, READ_PACKED_WORKTREE_REFS, error))?;
    for (head, head_name) in heads_without_branch_file {
        let current = match read_head(
            head.administrative_directory,
            packed.as_ref(),
            head_name.as_bstr(),
        )? {
            RepositoryRead::InProcess(current) => current,
            RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
        };
        if current.compare_with(head) == WorktreeHeadComparison::Moved {
            return Ok(RepositoryRead::InProcess(WorktreeHeadComparison::Moved));
        }
    }
    Ok(RepositoryRead::InProcess(WorktreeHeadComparison::Unchanged))
}

/// Name the HEAD of a worktree from its administrative directory.
fn registered_head_name(
    common_directory: &Path,
    administrative_directory: &Path,
) -> Option<FullName> {
    if administrative_directory == common_directory {
        return FullName::try_from(GIT_MAIN_WORKTREE_HEAD).ok();
    }
    linked_head_name(
        administrative_directory
            .file_name()?
            .as_encoded_bytes()
            .as_bstr(),
    )
}

/// One HEAD, read through the shared ref store.
enum WorktreeHeadReferences {
    Branch {
        branch: FullName,
        /// `None` when the read finds no commit for the branch.
        commit: Option<ObjectId>,
    },
    Detached(ObjectId),
}

impl WorktreeHeadReferences {
    fn compare_with(&self, observed: &ObservedWorktreeHead<'_>) -> WorktreeHeadComparison {
        let commit = match (self, &observed.attachment) {
            (Self::Detached(commit), HeadAttachment::Detached) => Some(commit),
            (Self::Branch { branch, commit }, HeadAttachment::Branch { full_ref })
                if branch.as_bstr().as_bytes() == full_ref.as_str().as_bytes() =>
            {
                commit.as_ref()
            },
            _ => None,
        };
        let observed_commit = ObjectId::from_hex(observed.commit.to_string().as_bytes());
        match (commit, observed_commit) {
            (Some(commit), Ok(observed_commit)) if *commit == observed_commit => {
                WorktreeHeadComparison::Unchanged
            },
            _ => WorktreeHeadComparison::Moved,
        }
    }
}

/// Resolve the HEAD and its shared branch through the same ref store.
fn read_worktree_head(
    repository: &Repository,
    packed: Option<&Buffer>,
    head_name: &BStr,
) -> Result<RepositoryRead<WorktreeHeadReferences>, GitError> {
    let Some(head) = repository
        .refs
        .try_find_packed(head_name, packed)
        .map_err(|error| read::failure(repository.git_dir(), "read worktree HEAD", error))?
    else {
        return Ok(RepositoryRead::GitRequired(
            GitReadRequirement::ExtendedWorktreeRegistration,
        ));
    };
    let branch = match head.target {
        Target::Object(commit) => {
            return Ok(RepositoryRead::InProcess(WorktreeHeadReferences::Detached(
                commit,
            )));
        },
        Target::Symbolic(branch) => branch,
    };
    if !branch
        .as_bstr()
        .starts_with(GIT_LOCAL_BRANCH_REF_PREFIX.as_bytes())
    {
        return Ok(RepositoryRead::GitRequired(
            GitReadRequirement::SymbolicReference,
        ));
    }
    let reference = repository
        .refs
        .try_find_packed(&branch, packed)
        .map_err(|error| read::failure(repository.git_dir(), "read worktree branch", error))?;
    let commit = match reference.map(|reference| reference.target) {
        Some(Target::Object(commit)) => Some(commit),
        Some(Target::Symbolic(_)) => {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::SymbolicReference,
            ));
        },
        None => None,
    };
    Ok(RepositoryRead::InProcess(WorktreeHeadReferences::Branch {
        branch,
        commit,
    }))
}

/// Write the HEAD and its branch in the format of `git worktree list --porcelain`.
fn append_worktree_head(
    output: &mut Vec<u8>,
    main: &Repository,
    packed: Option<&Buffer>,
    head_name: &BStr,
) -> Result<RepositoryRead<()>, GitError> {
    let head = match read_worktree_head(main, packed, head_name)? {
        RepositoryRead::InProcess(head) => head,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let commit = match &head {
        WorktreeHeadReferences::Branch { commit, .. } => {
            commit.unwrap_or_else(|| ObjectId::null(main.object_hash()))
        },
        WorktreeHeadReferences::Detached(commit) => *commit,
    };
    output.extend_from_slice(b"HEAD ");
    output.extend_from_slice(commit.to_string().as_bytes());
    output.push(0);
    match head {
        WorktreeHeadReferences::Branch { branch, .. } => {
            output.extend_from_slice(b"branch ");
            output.extend_from_slice(branch.as_bstr());
        },
        WorktreeHeadReferences::Detached(_) => output.extend_from_slice(b"detached"),
    }
    output.push(0);
    Ok(RepositoryRead::InProcess(()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::path::PathBuf;

    use super::LinkedWorktree;
    use super::ObservedWorktreeHead;
    use super::WorktreeHeadComparison;
    use super::compare_heads;
    use super::registration_directory;
    use super::worktrees;
    use crate::git::RepositorySnapshot;
    use crate::git::command;
    use crate::git::constants::GIT_NUL_TERMINATED_ARG;
    use crate::git::constants::GIT_PORCELAIN_ARG;
    use crate::git::constants::GIT_WORKTREE_COMMAND;
    use crate::git::constants::GIT_WORKTREE_LIST_ARG;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::read::GitReadRequirement;
    use crate::git::read::RepositoryRead;
    use crate::git::refs;
    use crate::git::refs::HeadAttachment;
    use crate::ids::GitObjectId;

    /// The name that an unfinished worktree removal leaves in `.git/worktrees`.
    const LEFT_ENTRY: &str = ".removing-123-0123456789abcdef";

    fn in_process(read: RepositoryRead<Vec<u8>>) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        match read {
            RepositoryRead::InProcess(output) => Ok(output),
            RepositoryRead::GitRequired(reason) => Err(format!("Git fallback: {reason:?}").into()),
        }
    }

    #[test]
    fn in_process_worktrees_preserve_linked_detached_and_unborn_heads() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        let linked = parent.path().join("linked path");
        fixture.git(&[
            "worktree",
            "add",
            "--detach",
            linked.to_str().ok_or("path encoding")?,
        ])?;
        let expected =
            command::git_output(fixture.root(), ["worktree", "list", "--porcelain", "-z"])?;
        assert!(expected.status.success());
        assert_eq!(in_process(worktrees(fixture.root())?)?, expected.stdout);
        fixture.git(&["checkout", "--orphan", "unborn"])?;
        let expected =
            command::git_output(fixture.root(), ["worktree", "list", "--porcelain", "-z"])?;
        assert_eq!(in_process(worktrees(fixture.root())?)?, expected.stdout);
        Ok(())
    }

    #[test]
    fn locked_worktree_registrations_keep_git_lock_reasons() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        let detached = parent.path().join("locked detached");
        let detached = detached.to_str().ok_or("path encoding")?;
        fixture.git(&["worktree", "add", "--detach", detached])?;
        fixture.git(&["worktree", "lock", "--reason", "external disk", detached])?;

        let attached = fixture.root().join("locked-branch");
        let attached = attached.to_str().ok_or("path encoding")?;
        fixture.git(&["worktree", "add", "-b", "locked-branch", attached])?;
        fixture.git(&["pack-refs", "--all"])?;
        fixture.git(&["worktree", "lock", "--reason", "packed branch", attached])?;
        assert_worktree_registration_route(&fixture)?;

        std::fs::write(
            fixture.root().join(".git/worktrees/locked-branch/gitdir"),
            "../../../locked-branch/.git\n",
        )?;
        assert_worktree_registration_route(&fixture)
    }

    #[test]
    fn prunable_worktree_registrations_keep_git_missing_checkout_diagnostics() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        let linked = parent.path().join("missing path");
        fixture.git(&[
            "worktree",
            "add",
            "--detach",
            linked.to_str().ok_or("path encoding")?,
        ])?;
        std::fs::remove_dir_all(&linked)?;
        assert_worktree_registration_route(&fixture)
    }

    #[test]
    fn an_empty_main_head_stops_the_worktree_list() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        std::fs::write(fixture.root().join(".git/HEAD"), [])?;
        assert!(worktrees(fixture.root()).is_err());
        Ok(())
    }

    #[test]
    fn an_empty_linked_head_uses_git_and_keeps_the_worktree() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        let linked = add_linked_worktree(&fixture, parent.path())?;
        let common = fixture.root().join(".git");
        let registration = common.join("worktrees/linked");
        let commit = refs::head_object_id(&linked)?;
        std::fs::write(registration.join("HEAD"), [])?;

        let observed = ObservedWorktreeHead {
            administrative_directory: &registration,
            commit:                   &commit,
            attachment:               HeadAttachment::Detached,
        };
        assert!(matches!(
            compare_heads(fixture.root(), &common, &[observed])?,
            RepositoryRead::GitRequired(GitReadRequirement::ExtendedWorktreeRegistration)
        ));
        assert!(matches!(
            worktrees(fixture.root())?,
            RepositoryRead::GitRequired(GitReadRequirement::ExtendedWorktreeRegistration)
        ));
        let list = git_worktree_list(&fixture)?;
        let field = format!("worktree {}", linked.display());
        assert!(
            list.split(|byte| *byte == 0)
                .any(|entry| entry == field.as_bytes())
        );

        let error = worktrees(&linked)
            .err()
            .ok_or("the linked checkout must report its own HEAD error")?;
        assert!(error.to_string().contains("HEAD"), "{error}");
        Ok(())
    }

    #[test]
    fn registration_folder_with_an_invalid_reference_name_uses_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        add_linked_worktree(&fixture, parent.path())?;
        let registered = git_worktree_list(&fixture)?;
        let registrations = fixture.root().join(".git/worktrees");
        std::fs::rename(registrations.join("linked"), registrations.join(LEFT_ENTRY))?;

        assert!(matches!(
            worktrees(fixture.root())?,
            RepositoryRead::GitRequired(GitReadRequirement::ExtendedWorktreeRegistration)
        ));
        assert_eq!(git_worktree_list(&fixture)?, registered);
        parent.close()?;
        Ok(())
    }

    /// `UNUSED_ENTRY_REMOVAL_ADVICE` relies on the dry run to name the entry in use.
    #[test]
    fn prune_dry_run_names_the_entry_in_use_when_a_left_entry_has_its_path() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        let linked = add_linked_worktree(&fixture, parent.path())?;
        let common = fixture.root().join(".git");
        let registrations = common.join("worktrees");
        let left = registrations.join(LEFT_ENTRY);
        std::fs::create_dir(&left)?;
        std::fs::copy(registrations.join("linked/gitdir"), left.join("gitdir"))?;

        assert_eq!(
            registration_directory(&common, &mut Vec::new())
                .refused_entries()
                .collect::<Vec<_>>(),
            [(linked.as_path(), left.as_path())]
        );
        let dry_run = command::git_output(
            fixture.root(),
            [GIT_WORKTREE_COMMAND, "prune", "--dry-run", "--verbose"],
        )?;
        assert!(dry_run.status.success(), "{dry_run:?}");
        let named = String::from_utf8([dry_run.stdout, dry_run.stderr].concat())?;
        assert!(named.contains("worktrees/linked"), "{named}");
        assert!(!named.contains(LEFT_ENTRY), "{named}");
        Ok(())
    }

    /// Add the detached worktree `linked` in `parent`, and return its root as Git records it.
    fn add_linked_worktree(
        fixture: &PatchEquivalenceFixture,
        parent: &Path,
    ) -> FixtureResult<PathBuf> {
        let linked = parent.canonicalize()?.join("linked");
        fixture.git(&[
            GIT_WORKTREE_COMMAND,
            "add",
            "--detach",
            linked.to_str().ok_or("path encoding")?,
        ])?;
        Ok(linked)
    }

    fn assert_worktree_registration_route(fixture: &PatchEquivalenceFixture) -> FixtureResult {
        let expected = git_worktree_list(fixture)?;
        assert_eq!(in_process(worktrees(fixture.root())?)?, expected);
        Ok(())
    }

    /// Return the worktree list of Git after a check that `RepositorySnapshot` gives the same
    /// bytes.
    fn git_worktree_list(fixture: &PatchEquivalenceFixture) -> FixtureResult<Vec<u8>> {
        let expected = command::git_output(
            fixture.root(),
            [
                GIT_WORKTREE_COMMAND,
                GIT_WORKTREE_LIST_ARG,
                GIT_PORCELAIN_ARG,
                GIT_NUL_TERMINATED_ARG,
            ],
        )?;
        assert!(expected.status.success(), "{expected:?}");
        assert_eq!(
            RepositorySnapshot::discover(fixture.root())?.worktree_list_porcelain()?,
            expected.stdout
        );
        Ok(expected.stdout)
    }

    #[test]
    fn a_second_read_of_the_heads_finds_each_move() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        let linked = add_linked_worktree(&fixture, parent.path())?;
        let common = fixture.root().join(".git");
        let registration = common.join("worktrees/linked");
        let first = refs::head_object_id(fixture.root())?;
        let main = HeadAttachment::Branch {
            full_ref: "refs/heads/main".parse()?,
        };
        let detached = HeadAttachment::Detached;
        let unchanged = |directory: &Path, commit: &GitObjectId, attachment: &HeadAttachment| {
            // The linked worktree must find the main worktree too.
            compare_heads(
                &linked,
                &common,
                &[ObservedWorktreeHead {
                    administrative_directory: directory,
                    commit,
                    attachment: attachment.clone(),
                }],
            )?
            .without_git(&linked)
            .map(|comparison| comparison == WorktreeHeadComparison::Unchanged)
        };

        assert!(unchanged(&common, &first, &main)?);
        assert!(unchanged(&registration, &first, &detached)?);
        assert!(!unchanged(&registration, &first, &main)?);

        fixture.git(&["pack-refs", "--all"])?;
        assert!(!common.join("refs/heads/main").exists());
        assert!(unchanged(&common, &first, &main)?);

        fixture.git(&["commit", "--quiet", "--allow-empty", "-m", "later work"])?;
        let second = refs::head_object_id(fixture.root())?;
        assert!(!unchanged(&common, &first, &main)?);
        assert!(unchanged(&common, &second, &main)?);

        fixture.git(&["switch", "--quiet", "-c", "other"])?;
        assert!(!unchanged(&common, &second, &main)?);
        fixture.git(&["checkout", "--quiet", "--orphan", "unborn"])?;
        let unborn = HeadAttachment::Branch {
            full_ref: "refs/heads/unborn".parse()?,
        };
        assert!(!unchanged(&common, &second, &unborn)?);
        Ok(())
    }

    #[test]
    fn worktree_listing_resolves_main_checkout_aliases_like_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        let alias = parent.path().join("main alias");
        std::os::unix::fs::symlink(fixture.root(), &alias)?;
        let linked = add_linked_worktree(&fixture, parent.path())?;
        for checkout in [&alias, &linked] {
            let expected =
                command::git_output(checkout, ["worktree", "list", "--porcelain", "-z"])?;
            assert!(expected.status.success());
            assert_eq!(in_process(worktrees(checkout)?)?, expected.stdout);
        }
        Ok(())
    }

    #[test]
    fn worktree_listing_orders_paths_independently_of_registration_names() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let parent = tempfile::tempdir()?;
        for path in [parent.path().join("a/z"), parent.path().join("z/a")] {
            std::fs::create_dir_all(path.parent().ok_or("parent path")?)?;
            fixture.git(&[
                "worktree",
                "add",
                "--detach",
                path.to_str().ok_or("path encoding")?,
            ])?;
        }
        let expected =
            command::git_output(fixture.root(), ["worktree", "list", "--porcelain", "-z"])?;
        assert!(expected.status.success());
        assert_eq!(in_process(worktrees(fixture.root())?)?, expected.stdout);
        Ok(())
    }
    #[test]
    fn empty_registration_names_the_linked_worktree() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        std::fs::write(directory.path().join("gitdir"), "")?;
        let error = LinkedWorktree::read(directory.path())
            .err()
            .ok_or("expected an empty registration")?;
        assert_eq!(
            error.to_string(),
            format!(
                "could not read linked worktree path: {}: empty gitdir",
                directory.path().display()
            )
        );
        Ok(())
    }
}
