//! Repository facts used to validate claims.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;

use super::failure::ClaimError;
use super::request::ClaimRunValidation;
use crate::config::BerthConfig;
use crate::git;
use crate::git::HeadAttachment;
use crate::git::ReferenceLookup;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ledger;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimHeadCommit;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::ClaimTarget;
use crate::ledger::FullRefName;
use crate::ledger::LedgerError;
use crate::ledger::TargetSelectionRequest;
use crate::ledger::TrunkObservationAtClaim;
use crate::ledger::WorktreeContext;

pub(super) struct ClaimRepositoryFacts {
    pub(super) repository:    Arc<RepositorySnapshot>,
    pub(super) head_snapshot: ClaimHeadSnapshot,
    pub(super) current_head:  GitObjectId,
    pub(super) worktree_root: CanonicalWorktreeRoot,
}

#[derive(Clone, Copy)]
struct SymbolicReferenceDepth(u8);

impl SymbolicReferenceDepth {
    const MAXIMUM: u8 = 32;
    const ROOT: Self = Self(0);

    fn descend(self, root: &Path, reference: &str) -> Result<Self, ClaimError> {
        if self.0 >= Self::MAXIMUM {
            return Err(ClaimError::SymbolicReferenceDepthExceeded {
                root:      root.to_owned(),
                reference: reference.to_owned(),
                maximum:   Self::MAXIMUM,
            });
        }
        Ok(Self(self.0 + 1))
    }
}

enum FilesystemReferenceResolution {
    Resolved(GitObjectId),
    RequiresGitResolution {
        rejection_if_git_reports_missing: ClaimError,
    },
}

impl ClaimRepositoryFacts {
    pub(super) fn read(
        worktree_context: &WorktreeContext,
        run_validation: ClaimRunValidation,
    ) -> Result<Self, ClaimError> {
        Self::read_from_repository(
            git::RepositorySnapshot::new(worktree_context.clone()),
            run_validation,
        )
    }

    pub(super) fn read_from_repository(
        repository: RepositorySnapshot,
        run_validation: ClaimRunValidation,
    ) -> Result<Self, ClaimError> {
        let repository = Arc::new(repository);
        let worktree_context = repository.context();
        let (current_head, head_snapshot) = if run_validation.requires_live_head_revalidation() {
            read_live_head_snapshot(&repository)?
        } else {
            read_head_snapshot_from_files(&repository)?
        };
        let worktree_root = worktree_context
            .repository_root()
            .to_str()
            .ok_or_else(|| {
                ClaimError::NonUtf8WorktreeRoot(worktree_context.repository_root().to_owned())
            })?
            .parse()
            .map_err(|_| {
                ClaimError::InvalidCanonicalWorktreeRoot(
                    worktree_context.repository_root().to_owned(),
                )
            })?;
        Ok(Self {
            repository,
            head_snapshot,
            current_head,
            worktree_root,
        })
    }
}

fn read_live_head_snapshot(
    repository: &RepositorySnapshot,
) -> Result<(GitObjectId, ClaimHeadSnapshot), ClaimError> {
    let current_head = repository.head_object_id()?.clone();
    let head_snapshot = match repository.head_attachment()?.clone() {
        HeadAttachment::Branch { full_ref } => ClaimHeadSnapshot::Branch {
            full_ref,
            head: ClaimHeadCommit::from(current_head.clone()),
        },
        HeadAttachment::Detached => ClaimHeadSnapshot::Detached {
            head: ClaimHeadCommit::from(current_head.clone()),
        },
    };
    Ok((current_head, head_snapshot))
}

fn read_trunk_commit(
    worktree_context: &WorktreeContext,
    trunk: &FullRefName,
) -> Result<TrunkObservationAtClaim, ClaimError> {
    match read_reference(worktree_context, trunk.as_str()) {
        Ok(trunk_commit) => Ok(TrunkObservationAtClaim::from(trunk_commit)),
        Err(ClaimError::MissingReference(..)) => Ok(TrunkObservationAtClaim::from(trunk.clone())),
        Err(error) => Err(error),
    }
}

pub(super) fn selected_target_and_tip(
    worktree_context: &WorktreeContext,
    head_snapshot: &ClaimHeadSnapshot,
    request: TargetSelectionRequest<'_>,
    berth_config: &BerthConfig,
) -> Result<(ClaimTarget, TrunkObservationAtClaim), ClaimError> {
    let target = select_target(worktree_context, head_snapshot, request, berth_config)?;
    let tip = read_trunk_commit(worktree_context, target.target.reference())?;
    Ok((target, tip))
}

fn select_target(
    worktree_context: &WorktreeContext,
    head_snapshot: &ClaimHeadSnapshot,
    request: TargetSelectionRequest<'_>,
    berth_config: &BerthConfig,
) -> Result<ClaimTarget, ClaimError> {
    let claimant_branch = match head_snapshot {
        ClaimHeadSnapshot::Branch { full_ref, .. } => Some(full_ref),
        ClaimHeadSnapshot::Detached { .. } => None,
    };
    let repository_trunk = berth_config
        .repository_trunk()
        .map_err(ClaimError::InvalidRepositoryTrunk)?;
    ledger::resolve_claim_target(
        worktree_context.common_git_directory(),
        claimant_branch,
        request,
        &repository_trunk,
        |target| read_reference(worktree_context, target.reference().as_str()).is_ok(),
    )
    .map_err(ClaimError::InvalidTarget)
}

fn read_claim_head(path: &Path) -> Result<String, LedgerError> {
    fs::read_to_string(path).map_err(LedgerError::io_at("read the worktree HEAD", path))
}

fn read_head_snapshot_from_files(
    repository: &RepositorySnapshot,
) -> Result<(GitObjectId, ClaimHeadSnapshot), ClaimError> {
    let worktree_context = repository.context();
    let path = worktree_context.administrative_directory().join("HEAD");
    let head = read_claim_head(&path)?;
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref: ") {
        let full_ref = reference
            .parse()
            .or_else(|_| match repository.head_attachment() {
                Ok(HeadAttachment::Branch { full_ref }) => Ok(full_ref.clone()),
                Ok(HeadAttachment::Detached) | Err(_) => {
                    Err(ClaimError::InvalidHeadReference(path, reference.to_owned()))
                },
            })?;
        let current_head = read_reference(worktree_context, &full_ref.to_string())?;
        return Ok((
            current_head.clone(),
            ClaimHeadSnapshot::Branch {
                full_ref,
                head: ClaimHeadCommit::from(current_head),
            },
        ));
    }
    let current_head: GitObjectId = head.parse().map_err(ClaimError::InvalidGitObjectId)?;
    Ok((
        current_head.clone(),
        ClaimHeadSnapshot::Detached {
            head: ClaimHeadCommit::from(current_head),
        },
    ))
}

pub(in crate::verb) fn read_reference(
    worktree_context: &WorktreeContext,
    reference: &str,
) -> Result<GitObjectId, ClaimError> {
    match read_reference_from_files(worktree_context.common_git_directory(), reference) {
        FilesystemReferenceResolution::Resolved(object_id) => Ok(object_id),
        FilesystemReferenceResolution::RequiresGitResolution {
            rejection_if_git_reports_missing,
        } => resolve_reference_through_git(
            worktree_context,
            reference,
            rejection_if_git_reports_missing,
        ),
    }
}

fn resolve_reference_through_git(
    worktree_context: &WorktreeContext,
    reference: &str,
    rejection_if_git_reports_missing: ClaimError,
) -> Result<GitObjectId, ClaimError> {
    match git::reference_lookup(worktree_context.repository_root(), reference)? {
        ReferenceLookup::Present(object_id) => Ok(object_id),
        ReferenceLookup::Missing => Err(rejection_if_git_reports_missing),
    }
}

fn read_reference_from_files(
    common_git_directory: &Path,
    reference: &str,
) -> FilesystemReferenceResolution {
    read_reference_from_files_at_depth(
        common_git_directory,
        reference,
        SymbolicReferenceDepth::ROOT,
    )
}

/// Resolve a local branch from loose or packed refs without starting Git.
pub(crate) fn reference_tip_from_files(
    common_git_directory: &Path,
    reference: &str,
) -> Result<Option<GitObjectId>, ()> {
    match read_reference_from_files(common_git_directory, reference) {
        FilesystemReferenceResolution::Resolved(commit) => Ok(Some(commit)),
        FilesystemReferenceResolution::RequiresGitResolution {
            rejection_if_git_reports_missing: ClaimError::MissingReference(..),
        } => Ok(None),
        FilesystemReferenceResolution::RequiresGitResolution { .. } => Err(()),
    }
}

fn read_reference_from_files_at_depth(
    common_git_directory: &Path,
    reference: &str,
    depth: SymbolicReferenceDepth,
) -> FilesystemReferenceResolution {
    let path = common_git_directory.join(reference);
    match fs::read_to_string(&path) {
        Ok(value) => parse_reference_value(common_git_directory, reference, &value, depth),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            match read_packed_reference(common_git_directory, reference) {
                Ok(object_id) => FilesystemReferenceResolution::Resolved(object_id),
                Err(error) => FilesystemReferenceResolution::RequiresGitResolution {
                    rejection_if_git_reports_missing: error,
                },
            }
        },
        Err(error) if error.kind() == ErrorKind::NotADirectory => {
            FilesystemReferenceResolution::RequiresGitResolution {
                rejection_if_git_reports_missing: ClaimError::MissingReference(
                    common_git_directory.to_owned(),
                    reference.to_owned(),
                ),
            }
        },
        Err(error) => FilesystemReferenceResolution::RequiresGitResolution {
            rejection_if_git_reports_missing: LedgerError::io(
                "read the Git reference",
                &path,
                error,
            )
            .into(),
        },
    }
}

fn parse_reference_value(
    common_git_directory: &Path,
    reference: &str,
    value: &str,
    depth: SymbolicReferenceDepth,
) -> FilesystemReferenceResolution {
    let value = value.trim();
    if let Some(target) = value.strip_prefix("ref: ") {
        return match depth.descend(common_git_directory, reference) {
            Ok(depth) => read_reference_from_files_at_depth(common_git_directory, target, depth),
            Err(error) => FilesystemReferenceResolution::RequiresGitResolution {
                rejection_if_git_reports_missing: error,
            },
        };
    }
    value.parse().map_or_else(
        |_| FilesystemReferenceResolution::RequiresGitResolution {
            rejection_if_git_reports_missing: ClaimError::InvalidStoredReference(
                common_git_directory.to_owned(),
                reference.to_owned(),
            ),
        },
        FilesystemReferenceResolution::Resolved,
    )
}

fn read_packed_reference(
    common_git_directory: &Path,
    reference: &str,
) -> Result<GitObjectId, ClaimError> {
    let path = common_git_directory.join("packed-refs");
    let packed_references = match fs::read_to_string(&path) {
        Ok(packed_references) => packed_references,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Err(ClaimError::MissingReference(
                common_git_directory.to_owned(),
                reference.to_owned(),
            ));
        },
        Err(error) => {
            return Err(LedgerError::io("read the packed Git references", &path, error).into());
        },
    };
    let object_id = packed_references.lines().find_map(|line| {
        let (object_id, name) = line.split_once(' ')?;
        (name == reference).then_some(object_id)
    });
    object_id.map_or_else(
        || {
            Err(ClaimError::MissingReference(
                common_git_directory.to_owned(),
                reference.to_owned(),
            ))
        },
        |object_id| {
            object_id.parse().map_err(|_| {
                ClaimError::InvalidStoredReference(
                    common_git_directory.to_owned(),
                    reference.to_owned(),
                )
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use super::ClaimError;
    use super::FilesystemReferenceResolution;
    use super::read_claim_head;
    use super::read_packed_reference;
    use super::read_reference_from_files;
    use crate::git::RepositorySnapshot;

    #[test]
    fn claim_failures_name_the_reference_directory() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let path = root.join("branch");
        let place = root.display();
        for (value, expected) in [
            (
                "",
                format!("Reference lookup at {place}: git reference branch does not exist"),
            ),
            (
                "broken",
                format!(
                    "Reference lookup at {place}: git reference branch does not contain a full object id"
                ),
            ),
            (
                "ref: branch",
                format!(
                    "git symbolic reference resolution reached its maximum depth of 32 at branch in {place}"
                ),
            ),
        ] {
            if !value.is_empty() {
                fs::write(&path, value)?;
            }
            let FilesystemReferenceResolution::RequiresGitResolution {
                rejection_if_git_reports_missing,
            } = read_reference_from_files(root, "branch")
            else {
                return Err("expected a failed reference lookup".into());
            };
            assert_eq!(rejection_if_git_reports_missing.to_string(), expected);
        }
        assert_eq!(
            ClaimError::FullReconciliationRequired(root.to_owned()).to_string(),
            format!("this edit requires a complete repository observation at {place}")
        );
        Ok(())
    }

    #[test]
    fn invalid_head_names_the_file_and_reference() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let admin = root.join(".git");
        fs::create_dir_all(admin.join("objects"))?;
        fs::create_dir(admin.join("refs"))?;
        let path = admin.join("HEAD");
        fs::write(&path, "ref: refs/heads/bad name\n")?;
        let repository = RepositorySnapshot::discover(&root)?;
        let error = super::read_head_snapshot_from_files(&repository)
            .err()
            .ok_or("expected an invalid HEAD")?;
        assert_eq!(
            error.to_string(),
            format!(
                r#"invalid HEAD reference in {}: "refs/heads/bad name""#,
                path.display()
            )
        );
        Ok(())
    }

    #[test]
    fn claim_reads_name_the_git_file_and_operation() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let head = root.join("HEAD");
        let missing = fs::read_to_string(&head).err().ok_or("HEAD is absent")?;
        let failure = read_claim_head(&head).err().ok_or("HEAD is absent")?;
        assert_eq!(
            failure.to_string(),
            format!(
                "Cannot read the worktree HEAD at {}: {missing}",
                head.display()
            )
        );
        let reference = root.join("refs/heads/topic");
        fs::create_dir_all(&reference)?;
        let FilesystemReferenceResolution::RequiresGitResolution {
            rejection_if_git_reports_missing,
        } = read_reference_from_files(root, "refs/heads/topic")
        else {
            return Err("a directory cannot supply a reference".into());
        };
        let cause = fs::read_to_string(&reference)
            .err()
            .ok_or("the reference is a directory")?;
        assert_eq!(
            rejection_if_git_reports_missing.to_string(),
            format!(
                "Cannot read the Git reference at {}: {cause}",
                reference.display()
            )
        );
        let packed = root.join("packed-refs");
        fs::create_dir(&packed)?;
        let failure = read_packed_reference(root, "refs/heads/topic")
            .err()
            .ok_or("packed-refs is a directory")?;
        assert_eq!(
            failure.to_string(),
            format!(
                "Cannot read the packed Git references at {}: {cause}",
                packed.display()
            )
        );
        Ok(())
    }
}
