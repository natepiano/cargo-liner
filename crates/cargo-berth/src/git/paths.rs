//! Which paths a batch of commits touched.
//!
//! Read paths for checkpoint proofs and drift attribution.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Write;
use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::checkpoint_evidence::CheckpointEvidence;
use super::checkpoint_evidence::CheckpointEvidenceStep;
use super::command;
use super::command::GitReply;
use super::constants::GIT_ANCESTOR_RANGE_INFIX;
use super::constants::GIT_DENSE_COMBINED_ARG;
use super::constants::GIT_DIFF_TREE_COMMAND;
use super::constants::GIT_EXCLUDE_REVISION_PREFIX;
use super::constants::GIT_FIRST_PARENT_ARG;
use super::constants::GIT_FIRST_PARENT_MERGE_DIFF_ARG;
use super::constants::GIT_FULL_HISTORY_ARG;
use super::constants::GIT_IGNORE_NO_SUBMODULES_ARG;
use super::constants::GIT_LITERAL_TOP_PATHSPEC_PREFIX;
use super::constants::GIT_LOG_COMMAND;
use super::constants::GIT_MAX_COUNT_ARG_PREFIX;
use super::constants::GIT_MERGE_BASE_COMMAND;
use super::constants::GIT_MERGE_DIFF_PER_PARENT_ARG;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NAME_STATUS_ARG;
use super::constants::GIT_NO_COMMIT_FORMAT_ARG;
use super::constants::GIT_NO_COMMIT_HEADER_ARG;
use super::constants::GIT_NO_FOLLOW_ARG;
use super::constants::GIT_NO_MERGE_BASE_EXIT_CODE;
use super::constants::GIT_NO_MERGES_ARG;
use super::constants::GIT_NO_RENAMES_ARG;
use super::constants::GIT_NO_SHOW_SIGNATURE_ARG;
use super::constants::GIT_NOT_ANCESTOR_EXIT_CODE;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_PARENTS_ARG;
use super::constants::GIT_PATHSPEC_SEPARATOR;
use super::constants::GIT_RANGE_COMMIT_RECORD_MARKER;
use super::constants::GIT_RECURSIVE_ARG;
use super::constants::GIT_REV_LIST_COMMAND;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::constants::GIT_REVERSE_ARG;
use super::constants::GIT_ROOT_ARG;
use super::constants::GIT_STDIN_ARG;
use super::constants::GIT_SYMMETRIC_RANGE_INFIX;
use super::error::GitError;
use super::error::GitOutputSource;
use super::error::GitText;
use super::object::CommitObjectResolution;
use super::object::OperationObjectReader;
use super::reachability;
use super::reachability::MergeTreeMessages;
use super::reachability::MergeTreeProcess;
use super::reachability::MergeTreeReply;
use super::reachability::MergeTreeStatus;
use super::reachability::PathLogRange;
use super::read;
use super::read::RepositoryRead;
use super::saved_log;
use super::saved_log::SavedLog;
use super::saved_log::SavedReply;
use super::snapshot::RepositorySnapshot;
use super::timing;
use super::timing::LogContext;
use super::timing::LogExtent;
use super::timing::LogKind;
use super::timing::LogLookup;
use super::timing::LogReason;
use super::timing::LogSave;
use super::timing::PathLogHistory;
use super::timing::SlowLog;
use crate::constants::SLOW_LOG_LIMIT;
use crate::constants::SLOW_LOG_LIMIT_ENVIRONMENT;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger;
use crate::ledger::FullRefName;
use crate::worktree::WorktreeHead;

/// Check every changed path in the candidate range, including changes a later commit reverts.
pub(crate) fn commit_range_touches_only(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    owns_path: impl Fn(&[u8]) -> Result<bool, CheckpointRefusal>,
) -> Result<bool, CheckpointRefusal> {
    let range = format!("{start}..{end}");
    let step = CheckpointEvidenceStep::CommitPaths;
    let output = command::query(
        repository_root,
        [
            GIT_LOG_COMMAND,
            GIT_NO_COMMIT_FORMAT_ARG,
            GIT_NAME_ONLY_ARG,
            GIT_NUL_TERMINATED_ARG,
            GIT_NO_RENAMES_ARG,
            GIT_NO_SHOW_SIGNATURE_ARG,
            GIT_IGNORE_NO_SUBMODULES_ARG,
            GIT_FIRST_PARENT_MERGE_DIFF_ARG,
            &range,
            GIT_PATHSPEC_SEPARATOR,
        ],
    );
    let reply = step.git_output(&range, output)?;
    if reply.output.stdout.is_empty() {
        return Ok(false);
    }
    let paths = terminated_paths(step, &range, &reply)?;
    for path in paths.split(|byte| *byte == 0) {
        if !owns_path(path)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Why the checkpoint proof could not establish ownership.
#[derive(Debug)]
pub(crate) enum CheckpointRefusal {
    UnsupportedGit {
        version: String,
    },
    UnavailableEvidence(CheckpointEvidence),
    Ownership {
        unowned_paths:   Vec<UnownedCheckpointPath>,
        foreign_work:    Vec<ForeignCheckpointWork>,
        /// The claims that prevent the acceptance of a path that no claim of the unit holds.
        blocking_claims: Vec<BlockingCheckpointClaim>,
    },
}

/// A claim of another unit in the same worktree that can own a commit of the checkpoint range.
#[derive(Debug)]
pub(crate) enum BlockingCheckpointClaim {
    Open(ReservationId),
    /// The claim ended, and no proof shows its work on the target of the checkpoint.
    Ended(ReservationId, UnprovedEndedWork),
}

/// Why no proof shows the work of an ended claim on the target of a checkpoint.
#[derive(Debug)]
pub(crate) enum UnprovedEndedWork {
    /// Git compared the work with the target, and the target does not have all of it.
    NotOnTarget,
    /// berth recorded no commit of the claim.
    NoRecordedCommit,
    /// The repository does not have this commit of the claim.
    MissingCommit(GitObjectId),
    /// Git could not compare the work with the target. The text is the Git failure.
    GitFailed(String),
}

impl UnprovedEndedWork {
    /// Keep the first cause that is not `NotOnTarget`, because it leaves the comparison open.
    pub(crate) fn or(self, other: Self) -> Self {
        match self {
            Self::NotOnTarget => other,
            Self::NoRecordedCommit | Self::MissingCommit(_) | Self::GitFailed(_) => self,
        }
    }
}

impl CheckpointRefusal {
    pub(crate) fn check_ownership(
        unowned_paths: Vec<UnownedCheckpointPath>,
        foreign_work: Vec<ForeignCheckpointWork>,
    ) -> Result<(), Self> {
        if unowned_paths.is_empty() && foreign_work.is_empty() {
            return Ok(());
        }
        Err(Self::Ownership {
            unowned_paths,
            foreign_work,
            blocking_claims: Vec::new(),
        })
    }
}

/// The checkpoint check that found an unowned path.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "checkpoint_ownership_check")]
#[serde(tag = "check", rename_all = "snake_case")]
pub(crate) enum CheckpointOwnershipCheck {
    OrdinaryCommit,
    MergeConflict,
    MergeResolution,
    MergeAttribution,
    MergeFirstParent,
    LaterClaimSuffix,
    ProtectedByOtherWork { reservation_id: ReservationId },
}

impl CheckpointOwnershipCheck {
    /// The other reservation that this check found.
    pub(crate) const fn protecting_reservation(self) -> Option<ReservationId> {
        match self {
            Self::ProtectedByOtherWork { reservation_id } => Some(reservation_id),
            Self::OrdinaryCommit
            | Self::MergeConflict
            | Self::MergeResolution
            | Self::MergeAttribution
            | Self::MergeFirstParent
            | Self::LaterClaimSuffix => None,
        }
    }
}

/// The check that reads the changed paths of one commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommitPathCheck {
    OrdinaryCommit,
    MergeConflict,
    MergeResolution,
    MergeAttribution,
    MergeFirstParent,
}

impl From<CommitPathCheck> for CheckpointOwnershipCheck {
    fn from(commit_path_check: CommitPathCheck) -> Self {
        match commit_path_check {
            CommitPathCheck::OrdinaryCommit => Self::OrdinaryCommit,
            CommitPathCheck::MergeConflict => Self::MergeConflict,
            CommitPathCheck::MergeResolution => Self::MergeResolution,
            CommitPathCheck::MergeAttribution => Self::MergeAttribution,
            CommitPathCheck::MergeFirstParent => Self::MergeFirstParent,
        }
    }
}

/// Why the ownership proof does not accept a path.
#[derive(Debug)]
enum UnownedPathCause {
    /// The `PhaseGroup` does not hold the path.
    OutsideGroup {
        check:            CommitPathCheck,
        /// The other claim of this checkout that protects the path.
        protecting_claim: Option<ReservationId>,
    },
    /// The later claim does not hold the path alone.
    OutsideLaterClaim,
    /// The work of this other claim protects the path.
    ProtectedByOtherWork { reservation_id: ReservationId },
}

impl UnownedPathCause {
    /// The finding for a `path` of `commit` with this cause.
    fn finding(self, commit: &GitObjectId, path: ReservationScopePath) -> UnownedCheckpointPath {
        UnownedCheckpointPath {
            commit: commit.clone(),
            path,
            cause: self,
        }
    }
}

/// A path that prevents the ownership proof at a checked commit.
#[derive(Debug)]
pub(crate) struct UnownedCheckpointPath {
    pub(crate) commit: GitObjectId,
    pub(crate) path:   ReservationScopePath,
    cause:             UnownedPathCause,
}

impl UnownedCheckpointPath {
    /// The finding for a `path` of `commit` that the work of `reservation_id` protects.
    pub(crate) fn protected_by(
        reservation_id: ReservationId,
        commit: &GitObjectId,
        path: ReservationScopePath,
    ) -> Self {
        UnownedPathCause::ProtectedByOtherWork { reservation_id }.finding(commit, path)
    }

    /// The check that found the path.
    pub(crate) fn check(&self) -> CheckpointOwnershipCheck {
        match self.cause {
            UnownedPathCause::OutsideGroup { check, .. } => check.into(),
            UnownedPathCause::OutsideLaterClaim => CheckpointOwnershipCheck::LaterClaimSuffix,
            UnownedPathCause::ProtectedByOtherWork { reservation_id } => {
                CheckpointOwnershipCheck::ProtectedByOtherWork { reservation_id }
            },
        }
    }

    /// The other claim of this checkout that protects the path.
    pub(crate) const fn protecting_claim(&self) -> Option<ReservationId> {
        match self.cause {
            UnownedPathCause::OutsideGroup {
                protecting_claim, ..
            } => protecting_claim,
            UnownedPathCause::OutsideLaterClaim => None,
            UnownedPathCause::ProtectedByOtherWork { reservation_id } => Some(reservation_id),
        }
    }
}

/// A shared unlanded commit that another reservation protects.
#[derive(Debug)]
pub(crate) struct ForeignCheckpointWork {
    pub(crate) reservation_id: ReservationId,
    pub(crate) commit:         GitObjectId,
    pub(crate) open_owner:     Option<OpenCheckpointOwner>,
}

/// The tip and optional unit of an open reservation.
#[derive(Debug)]
pub(crate) struct OpenCheckpointOwner {
    pub(crate) unit: Option<String>,
    pub(crate) tip:  GitObjectId,
}

/// The scope proof for one repository path.
pub(crate) enum CheckpointPathOwnership {
    Owned,
    /// The unit changed the path in its own commit, and no other open claim can own it.
    Unreserved(ReservationScopePath),
    OutsideGroup {
        path:             ReservationScopePath,
        protecting_claim: Option<ReservationId>,
    },
    OutsideLaterClaim(ReservationScopePath),
    ProtectedByOtherWork {
        path:           ReservationScopePath,
        reservation_id: ReservationId,
    },
}

/// Assess one path of one checked commit.
type AssessCheckpointPath<'assessment> =
    dyn Fn(&GitObjectId, &[u8]) -> Result<CheckpointPathOwnership, CheckpointRefusal> + 'assessment;

struct CheckpointPathProof<'assessment> {
    assess:           &'assessment AssessCheckpointPath<'assessment>,
    unowned_paths:    Vec<UnownedCheckpointPath>,
    unreserved_paths: Vec<ReservationScopePath>,
}

impl CheckpointPathProof<'_> {
    fn record(
        &mut self,
        commit: &GitObjectId,
        check: CommitPathCheck,
        paths: impl IntoIterator<Item = impl AsRef<[u8]>>,
    ) -> Result<(), CheckpointRefusal> {
        for path in paths {
            match (self.assess)(commit, path.as_ref())? {
                CheckpointPathOwnership::Owned => {},
                CheckpointPathOwnership::Unreserved(path) => {
                    if !self.unreserved_paths.contains(&path) {
                        self.unreserved_paths.push(path);
                    }
                },
                CheckpointPathOwnership::OutsideGroup {
                    path,
                    protecting_claim,
                } => {
                    let cause = UnownedPathCause::OutsideGroup {
                        check,
                        protecting_claim,
                    };
                    self.unowned_paths.push(cause.finding(commit, path));
                },
                CheckpointPathOwnership::OutsideLaterClaim(path) => {
                    self.unowned_paths
                        .push(UnownedPathCause::OutsideLaterClaim.finding(commit, path));
                },
                CheckpointPathOwnership::ProtectedByOtherWork {
                    path,
                    reservation_id,
                } => {
                    self.unowned_paths.push(UnownedCheckpointPath::protected_by(
                        reservation_id,
                        commit,
                        path,
                    ));
                },
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<Vec<ReservationScopePath>, CheckpointRefusal> {
        CheckpointRefusal::check_ownership(self.unowned_paths, Vec::new())?;
        Ok(self.unreserved_paths)
    }
}

/// Check every commit outside `start` and `landed`, including edits a later commit reverts.
///
/// Return the accepted paths that the reservation does not hold.
pub(crate) fn unlanded_commit_paths_fit(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    landed: &[&GitObjectId],
    assess: impl Fn(&GitObjectId, &[u8]) -> Result<CheckpointPathOwnership, CheckpointRefusal>,
) -> Result<Vec<ReservationScopePath>, CheckpointRefusal> {
    let mut proof = CheckpointPathProof {
        assess:           &assess,
        unowned_paths:    Vec::new(),
        unreserved_paths: Vec::new(),
    };
    let mut revisions = vec![
        end.to_string(),
        format!("{GIT_EXCLUDE_REVISION_PREFIX}{start}"),
    ];
    revisions.extend(
        landed
            .iter()
            .map(|tip| format!("{GIT_EXCLUDE_REVISION_PREFIX}{tip}")),
    );
    record_ordinary_commit_paths(repository_root, &revisions, &mut proof)?;

    let subject = revisions.join(" ");
    let arguments: Vec<_> = [
        GIT_REV_LIST_COMMAND,
        "--topo-order",
        GIT_REVERSE_ARG,
        GIT_NO_COMMIT_HEADER_ARG,
        "--format=%H %T %P",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(revisions)
    .collect();
    let step = CheckpointEvidenceStep::MergeHistory;
    let history = revision_lines(repository_root, &arguments, step, &subject)?;
    record_merge_history(repository_root, &history, &subject, &mut proof)?;
    proof.finish()
}

/// The content a parent inherits from excluded commits and their imports.
#[derive(Clone)]
enum InheritedTree<'history> {
    AtCommit(&'history str),
    FromMerge(GitObjectId),
    /// The range holds the root commit, so its line inherits no file.
    Empty,
}

/// Check each merge of `history`.
///
/// Berth does not repeat a merge of more than two parents. When such a merge has the tree of its
/// first parent, it is equal to one two-parent merge after the other, each with that tree.
fn record_merge_history(
    repository_root: &Path,
    history: &GitText,
    revisions: &str,
    proof: &mut CheckpointPathProof<'_>,
) -> Result<(), CheckpointRefusal> {
    let step = CheckpointEvidenceStep::MergeHistory;
    let mut inherited_trees = HashMap::new();
    let mut merge_process = None;
    for line in history.text.lines() {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        match fields.as_slice() {
            [commit, _, parent] => {
                let inherited = inherited_tree(&inherited_trees, parent);
                inherited_trees.insert(*commit, inherited);
            },
            [commit, _] => {
                inherited_trees.insert(*commit, InheritedTree::Empty);
            },
            [commit, tree, first, merged @ ..] => {
                let commit_id = commit
                    .parse()
                    .map_err(|error| git_returned(step, commit, &history.source, error))?;
                if merged.len() > 1 && commit_tree(repository_root, first)?.to_string() != *tree {
                    return Err(step.refusal(
                        commit,
                        "the merge has more than two parents and changes files",
                    ));
                }
                let process = if let Some(process) = &mut merge_process {
                    process
                } else {
                    merge_process.insert(open_checkpoint_merge(repository_root, &commit_id)?)
                };
                let mut inherited = inherited_tree(&inherited_trees, first);
                for parent in merged {
                    let parents = [
                        MergeParent {
                            commit: first,
                            inherited,
                        },
                        MergeParent {
                            commit:    parent,
                            inherited: inherited_tree(&inherited_trees, parent),
                        },
                    ];
                    inherited = InheritedTree::FromMerge(record_merge_paths(
                        repository_root,
                        process,
                        &commit_id,
                        tree,
                        parents,
                        proof,
                    )?);
                }
                // A merge that only repeats Git's own result inherits its full tree.
                if let InheritedTree::FromMerge(merged_tree) = &inherited
                    && merged_tree.to_string() == *tree
                {
                    continue;
                }
                inherited_trees.insert(*commit, inherited);
            },
            _ => {
                return Err(step.refusal(
                    revisions,
                    format_args!("{} returned an invalid record {line:?}", history.source),
                ));
            },
        }
    }
    Ok(())
}

/// The content that `commit` inherits. A commit outside the history keeps its full tree.
fn inherited_tree<'history>(
    inherited_trees: &HashMap<&'history str, InheritedTree<'history>>,
    commit: &'history str,
) -> InheritedTree<'history> {
    inherited_trees
        .get(commit)
        .cloned()
        .unwrap_or(InheritedTree::AtCommit(commit))
}

fn open_checkpoint_merge(
    repository_root: &Path,
    commit: &GitObjectId,
) -> Result<MergeTreeProcess, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::GitVersion;
    let root = repository_root.display();
    let reply = step.git_output(&root, command::query(repository_root, ["--version"]))?;
    check_version(repository_root, &reply)?;
    MergeTreeProcess::open(repository_root, MergeTreeMessages::Include)
        .map_err(|error| CheckpointEvidenceStep::MergeReplay.refusal(commit, error))
}

fn check_version(repository_root: &Path, reply: &GitReply) -> Result<(), CheckpointRefusal> {
    let step = CheckpointEvidenceStep::GitVersion;
    let root = repository_root.display();
    let version = std::str::from_utf8(&reply.output.stdout)
        .ok()
        .and_then(|line| line.trim().strip_prefix("git version "))
        .ok_or_else(|| step.refusal(&root, format_args!("{} returned no version", reply.source)))?;
    let mut components = version.split('.');
    let major = components
        .next()
        .and_then(|major| major.parse::<u32>().ok());
    let minor = components
        .next()
        .and_then(|minor| minor.parse::<u32>().ok());
    let (Some(major), Some(minor)) = (major, minor) else {
        return Err(step.refusal(
            root,
            format_args!("{} returned an invalid version {version:?}", reply.source),
        ));
    };
    // Git 2.39 added merge-tree --stdin.
    if (major, minor) < (2, 39) {
        return Err(CheckpointRefusal::UnsupportedGit {
            version: version.to_owned(),
        });
    }
    Ok(())
}

fn record_ordinary_commit_paths(
    repository_root: &Path,
    revisions: &[String],
    proof: &mut CheckpointPathProof<'_>,
) -> Result<(), CheckpointRefusal> {
    let format = format!("--format=%x00{GIT_RANGE_COMMIT_RECORD_MARKER}%x00%H");
    let arguments: Vec<_> = [
        GIT_LOG_COMMAND,
        &format,
        "--topo-order",
        GIT_REVERSE_ARG,
        GIT_NAME_ONLY_ARG,
        GIT_NUL_TERMINATED_ARG,
        GIT_NO_RENAMES_ARG,
        GIT_IGNORE_NO_SUBMODULES_ARG,
        GIT_NO_MERGES_ARG,
        GIT_ROOT_ARG,
        GIT_NO_SHOW_SIGNATURE_ARG,
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(revisions.iter().cloned())
    .chain([GIT_PATHSPEC_SEPARATOR.to_owned()])
    .collect();
    let step = CheckpointEvidenceStep::CommitPaths;
    let subject = revisions.join(" ");
    let reply = step.git_output(&subject, command::query(repository_root, &arguments))?;
    let records = marked_log_records::<1>(&reply.output.stdout, GIT_RANGE_COMMIT_RECORD_MARKER)
        .map_err(|error| step.refusal(&subject, format_args!("{} {error}", reply.source)))?;
    for record in records {
        let [commit] = record.fields;
        let commit = parse_log_object_id(commit, &subject, &reply.source)?;
        proof.record(&commit, CommitPathCheck::OrdinaryCommit, record.paths)?;
    }
    Ok(())
}

fn read_tree_changes(
    repository_root: &Path,
    before: &str,
    after: &str,
) -> Result<Vec<Vec<u8>>, CheckpointRefusal> {
    if before == after {
        return Ok(Vec::new());
    }
    let step = CheckpointEvidenceStep::TreeChanges;
    let subject = format_args!("{before} and {after}");
    let reply = step.git_output(
        subject,
        command::query(
            repository_root,
            [
                GIT_DIFF_TREE_COMMAND,
                "--no-commit-id",
                GIT_RECURSIVE_ARG,
                GIT_NAME_ONLY_ARG,
                GIT_NUL_TERMINATED_ARG,
                GIT_NO_RENAMES_ARG,
                GIT_IGNORE_NO_SUBMODULES_ARG,
                before,
                after,
                GIT_PATHSPEC_SEPARATOR,
            ],
        ),
    )?;
    tree_changes(subject, &reply)
}

fn terminated_paths(
    step: CheckpointEvidenceStep,
    subject: impl Display,
    reply: &GitReply,
) -> Result<&[u8], CheckpointRefusal> {
    reply.output.stdout.strip_suffix(&[0]).ok_or_else(|| {
        step.refusal(
            subject,
            format_args!("{} omitted the final path terminator", reply.source),
        )
    })
}

fn tree_changes(
    subject: impl Display + Copy,
    reply: &GitReply,
) -> Result<Vec<Vec<u8>>, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::TreeChanges;
    if reply.output.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let paths = terminated_paths(step, subject, reply)?;
    paths
        .split(|byte| *byte == 0)
        .map(|path| {
            if path.is_empty() {
                return Err(step.refusal(
                    subject,
                    format_args!("{} returned an empty path", reply.source),
                ));
            }
            Ok(path.to_vec())
        })
        .collect()
}

struct MergeParent<'history> {
    commit:    &'history str,
    inherited: InheritedTree<'history>,
}

/// Check the real merge, then compare it with a merge of the inherited parts of both parents.
fn record_merge_paths(
    repository_root: &Path,
    process: &mut MergeTreeProcess,
    commit: &GitObjectId,
    recorded_tree: &str,
    [first, second]: [MergeParent<'_>; 2],
    proof: &mut CheckpointPathProof<'_>,
) -> Result<GitObjectId, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::MergeReplay;
    let first_commit = first.commit.parse().map_err(|error| {
        step.refusal(
            commit,
            format_args!("invalid first parent {:?}: {error}", first.commit),
        )
    })?;
    let second_commit = second.commit.parse().map_err(|error| {
        step.refusal(
            commit,
            format_args!("invalid second parent {:?}: {error}", second.commit),
        )
    })?;
    let expected = process
        .merge(&first_commit, &second_commit)
        .map_err(|error| {
            step.refusal(
                format_args!("{commit} with parents {first_commit} and {second_commit}"),
                error,
            )
        })?;
    let real_conflicts = merge_conflict_paths(process.source(), commit, &expected)?;
    proof.record(
        commit,
        CommitPathCheck::MergeConflict,
        real_conflicts.iter().copied(),
    )?;
    proof.record(
        commit,
        CommitPathCheck::MergeResolution,
        read_tree_changes(repository_root, &expected.tree.to_string(), recorded_tree)?,
    )?;

    let inherited_first = first.inherited_commit(repository_root, &first_commit)?;
    let inherited_second = second.inherited_commit(repository_root, &second_commit)?;
    if inherited_first == first_commit && inherited_second == second_commit {
        return Ok(expected.tree);
    }
    let inherited = process
        .merge(&inherited_first, &inherited_second)
        .map_err(|error| {
            step.refusal(
                format_args!(
                    "{commit} with inherited parents {inherited_first} and {inherited_second}"
                ),
                error,
            )
        })?;
    proof.record(
        commit,
        CommitPathCheck::MergeAttribution,
        read_tree_changes(
            repository_root,
            &inherited.tree.to_string(),
            &expected.tree.to_string(),
        )?,
    )?;
    proof.record(
        commit,
        CommitPathCheck::MergeConflict,
        merge_conflict_paths(process.source(), commit, &inherited)?
            .difference(&real_conflicts)
            .copied(),
    )?;
    Ok(inherited.tree)
}

impl MergeParent<'_> {
    /// Attach a changed tree to its real parent so Git can calculate the original merge bases.
    fn inherited_commit(
        &self,
        repository_root: &Path,
        parent: &GitObjectId,
    ) -> Result<GitObjectId, CheckpointRefusal> {
        let tree = match &self.inherited {
            InheritedTree::AtCommit(commit) if *commit == self.commit => return Ok(parent.clone()),
            InheritedTree::AtCommit(commit) => commit_tree(repository_root, commit)?,
            InheritedTree::FromMerge(tree) => tree.clone(),
            InheritedTree::Empty => read_object_id(
                CheckpointEvidenceStep::InheritedTree,
                "the root commit",
                hash_object(repository_root, "tree", b""),
            )?,
        };
        let identity = "cargo-berth <cargo-berth@localhost> 0 +0000";
        let content = format!(
            "tree {tree}\nparent {parent}\nauthor {identity}\ncommitter {identity}\n\nCheckpoint parent without range edits\n"
        );
        read_object_id(
            CheckpointEvidenceStep::InheritedCommit,
            format_args!("parent {parent} and tree {tree}"),
            hash_object(repository_root, "commit", content.as_bytes()),
        )
    }
}

fn commit_tree(repository_root: &Path, commit: &str) -> Result<GitObjectId, CheckpointRefusal> {
    let expression = format!("{commit}^{{tree}}");
    read_object_id(
        CheckpointEvidenceStep::InheritedTree,
        &expression,
        command::query(
            repository_root,
            [GIT_REV_PARSE_COMMAND, "--verify", &expression],
        ),
    )
}

/// Write one Git object of `kind` with `content`.
fn hash_object(repository_root: &Path, kind: &str, content: &[u8]) -> Result<GitReply, GitError> {
    let arguments = ["hash-object", "-t", kind, "-w", GIT_STDIN_ARG].map(str::to_owned);
    command::query_with_input(repository_root, &arguments, content)
}

fn read_object_id(
    step: CheckpointEvidenceStep,
    subject: impl Display + Copy,
    output: Result<GitReply, GitError>,
) -> Result<GitObjectId, CheckpointRefusal> {
    let reply = step.git_output(subject, output)?;
    let command = &reply.source;
    let text = std::str::from_utf8(&reply.output.stdout)
        .map_err(|error| git_returned(step, subject, command, error))?;
    text.trim()
        .parse()
        .map_err(|error| git_returned(step, subject, command, error))
}

fn git_returned(
    step: CheckpointEvidenceStep,
    subject: impl Display,
    command: &str,
    error: impl Display,
) -> CheckpointRefusal {
    step.refusal(subject, format_args!("{command} returned {error}"))
}

/// Require an owned file for each conflict message. A directory conflict can omit staged files.
fn merge_conflict_paths<'reply>(
    source: &str,
    commit: &GitObjectId,
    expected: &'reply MergeTreeReply,
) -> Result<BTreeSet<&'reply [u8]>, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::MergeConflicts;
    let subject = format_args!("{commit} and replay tree {}", expected.tree);
    if matches!(expected.status, MergeTreeStatus::Clean) {
        return expected
            .conflict_paths
            .is_empty()
            .then(BTreeSet::new)
            .ok_or_else(|| {
                step.refusal(
                    subject,
                    format_args!("{source} reported conflict paths for a clean merge"),
                )
            });
    }
    if expected.conflict_paths.is_empty() {
        return Err(step.refusal(
            subject,
            format_args!("{source} reported a conflict without paths"),
        ));
    }
    let mut paths = expected
        .conflict_paths
        .iter()
        .map(Vec::as_slice)
        .collect::<BTreeSet<_>>();
    let conflicts = expected
        .messages
        .iter()
        .filter(|message| message.kind.starts_with(b"CONFLICT"))
        .collect::<Vec<_>>();
    if conflicts.is_empty() {
        return Err(step.refusal(subject, format_args!("{source} omitted conflict messages")));
    }
    for message in conflicts {
        if !message
            .paths
            .iter()
            .any(|path| expected.conflict_paths.contains(path))
        {
            return Err(step.refusal(
                subject,
                format_args!(
                    "{source} reported {} without a matching conflict path",
                    message.kind.escape_ascii(),
                ),
            ));
        }
        paths.extend(message.paths.iter().map(Vec::as_slice));
    }
    Ok(paths)
}

/// The parents of one commit. The range walk follows the `first` parent.
enum CommitParents {
    /// A root commit.
    Root,
    One {
        first: GitObjectId,
    },
    /// A merge of two or more commits.
    Merge {
        first:  GitObjectId,
        /// The other parents.
        merged: Vec<GitObjectId>,
    },
}

/// One commit and the paths it changed against its first parent, or against the empty tree.
pub(crate) struct CommitPaths {
    pub(crate) id:    GitObjectId,
    parents:          CommitParents,
    /// The repository paths the commit changed.
    pub(crate) paths: Vec<Vec<u8>>,
}

impl CommitPaths {
    /// The parent that the range walk follows. A root commit has none.
    pub(crate) const fn first_parent(&self) -> Option<&GitObjectId> {
        match &self.parents {
            CommitParents::Root => None,
            CommitParents::One { first } | CommitParents::Merge { first, .. } => Some(first),
        }
    }

    /// The check that reads the changed paths of this commit.
    pub(crate) const fn check(&self) -> CommitPathCheck {
        match &self.parents {
            CommitParents::Root | CommitParents::One { .. } => CommitPathCheck::OrdinaryCommit,
            CommitParents::Merge { .. } => CommitPathCheck::MergeFirstParent,
        }
    }

    /// The finding for a `path` of this commit that no claim holds.
    pub(crate) fn unheld_path(&self, path: ReservationScopePath) -> UnownedCheckpointPath {
        UnownedPathCause::OutsideGroup {
            check:            self.check(),
            protecting_claim: None,
        }
        .finding(&self.id, path)
    }

    /// The commit with only the paths that are phase work, or `None` when it needs no owner.
    ///
    /// In a merge of one commit that `target` reaches, a file equal to Git's own merge of the
    /// parents is not phase work. If Git cannot repeat that merge, every path counts. In a merge of
    /// more commits, every path counts too, because berth does not repeat such a merge.
    ///
    /// A commit without a path is work of no claim. A merge is an exception when `target` does not
    /// reach each merged commit, because the merge brings the other commits into the range.
    pub(crate) fn phase_work(
        mut self,
        repository: &RepositorySnapshot,
        target: &GitObjectId,
    ) -> Result<Option<Self>, CheckpointRefusal> {
        if let CommitParents::Merge { first, merged } = &self.parents {
            for commit in merged {
                if !checkpoint_ancestry(repository.repository_root(), commit, target)? {
                    return Ok(Some(self));
                }
            }
            if let [merged] = merged.as_slice()
                && let Ok(by_hand) = repository.hand_merged_paths(&self.id, [first, merged])
            {
                self.paths.retain(|path| {
                    by_hand
                        .iter()
                        .any(|written| written.as_str().as_bytes() == path)
                });
            }
        }
        Ok((!self.paths.is_empty()).then_some(self))
    }
}

/// Read each first-parent commit after `start` through `end`, oldest first, with its paths.
///
/// A commit that a tip of `landed` reaches is not listed: a fast-forward to that tip brought it, so
/// it is not phase work. A root commit has no first parent, and each file in it is a changed file.
pub(crate) fn first_parent_commit_paths(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    landed: &[&GitObjectId],
) -> Result<Vec<CommitPaths>, CheckpointRefusal> {
    let mut revisions = vec![format!("{start}..{end}")];
    revisions.extend(
        landed
            .iter()
            .map(|tip| format!("{GIT_EXCLUDE_REVISION_PREFIX}{tip}")),
    );
    read_commit_paths(
        repository_root,
        &revisions.join(" "),
        std::iter::once(GIT_FIRST_PARENT_ARG).chain(revisions.iter().map(String::as_str)),
    )
}

fn read_commit_paths<'argument>(
    repository_root: &Path,
    subject: &str,
    range_arguments: impl IntoIterator<Item = &'argument str>,
) -> Result<Vec<CommitPaths>, CheckpointRefusal> {
    let record_format = format!("--format=%x00{GIT_RANGE_COMMIT_RECORD_MARKER}%x00%H%x00%P");
    let arguments: Vec<_> = [
        GIT_LOG_COMMAND,
        GIT_REVERSE_ARG,
        &record_format,
        GIT_NAME_ONLY_ARG,
        GIT_NUL_TERMINATED_ARG,
        GIT_NO_RENAMES_ARG,
        GIT_IGNORE_NO_SUBMODULES_ARG,
        GIT_FIRST_PARENT_MERGE_DIFF_ARG,
        GIT_ROOT_ARG,
        GIT_NO_SHOW_SIGNATURE_ARG,
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(range_arguments.into_iter().map(str::to_owned))
    .chain([GIT_PATHSPEC_SEPARATOR.to_owned()])
    .collect();
    let reply = CheckpointEvidenceStep::CommitPaths
        .git_output(subject, command::query(repository_root, &arguments))?;
    parse_commit_paths(&reply.output.stdout, subject, &reply.source)
}

/// Parse the range log into commits, each with its parents.
fn parse_commit_paths(
    bytes: &[u8],
    subject: &str,
    source: &str,
) -> Result<Vec<CommitPaths>, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::CommitPaths;
    marked_log_records::<2>(bytes, GIT_RANGE_COMMIT_RECORD_MARKER)
        .map_err(|error| step.refusal(subject, format_args!("{source} {error}")))?
        .into_iter()
        .map(|record| {
            let [id, parents] = record.fields;
            let id = parse_log_object_id(id, subject, source)?;
            let mut parents = std::str::from_utf8(parents)
                .map_err(|error| {
                    step.refusal(
                        &id,
                        format_args!("{source} returned invalid parent text: {error}"),
                    )
                })?
                .split_ascii_whitespace();
            let parse_parent = |parent: &str, position| {
                parent.parse::<GitObjectId>().map_err(|error| {
                    step.refusal(
                        &id,
                        format_args!("{source} returned an invalid {position} parent: {error}"),
                    )
                })
            };
            let first_parent = parents
                .next()
                .map(|parent| parse_parent(parent, "first"))
                .transpose()?;
            let merged = parents
                .map(|parent| parse_parent(parent, "merged"))
                .collect::<Result<Vec<_>, _>>()?;
            let parents = match first_parent {
                None => CommitParents::Root,
                Some(first) if merged.is_empty() => CommitParents::One { first },
                Some(first) => CommitParents::Merge { first, merged },
            };
            let paths = record.paths.into_iter().map(<[u8]>::to_vec).collect();
            Ok(CommitPaths { id, parents, paths })
        })
        .collect()
}

fn parse_log_object_id(
    bytes: &[u8],
    subject: &str,
    source: &str,
) -> Result<GitObjectId, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::CommitPaths;
    let id = std::str::from_utf8(bytes).map_err(|error| {
        step.refusal(
            subject,
            format_args!("{source} returned invalid commit text: {error}"),
        )
    })?;
    id.parse()
        .map_err(|error| git_returned(step, subject, source, error))
}

/// One record of a `git log -z --name-only` output whose format starts with a marker.
pub(crate) struct MarkedLogRecord<'bytes, const FIELDS: usize> {
    /// The format fields after the marker, in order.
    pub(crate) fields: [&'bytes [u8]; FIELDS],
    /// The paths after the format fields.
    pub(crate) paths:  Vec<&'bytes [u8]>,
}

/// A marked log output that does not have the record shape.
pub(crate) enum MarkedLogError {
    /// A record does not start with the marker.
    MissingMarker,
    /// The output ends before the format field at `index`.
    MissingField { index: usize },
}

impl Display for MarkedLogError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingMarker => formatter.write_str("omitted the commit record marker"),
            Self::MissingField { index } => {
                write!(formatter, "omitted commit record field {index}")
            },
        }
    }
}

/// Split `<NUL><marker><NUL><field>…<NUL><LF><path><NUL>…` output into records.
///
/// An empty field ends the paths of a record when the output ends or the marker follows it.
pub(crate) fn marked_log_records<'bytes, const FIELDS: usize>(
    bytes: &'bytes [u8],
    marker: &str,
) -> Result<Vec<MarkedLogRecord<'bytes, FIELDS>>, MarkedLogError> {
    let mut fields = bytes.split(|byte| *byte == 0).peekable();
    let mut records = Vec::new();
    while let Some(field) = fields.next() {
        if field.is_empty() {
            continue;
        }
        if field != marker.as_bytes() {
            return Err(MarkedLogError::MissingMarker);
        }
        let mut header = [&[][..]; FIELDS];
        for (index, slot) in header.iter_mut().enumerate() {
            *slot = fields
                .next()
                .ok_or(MarkedLogError::MissingField { index })?;
        }
        let mut paths = Vec::new();
        loop {
            if let Some(path) = fields.next_if(|field| !field.is_empty()) {
                let path = if paths.is_empty() {
                    path.strip_prefix(b"\n").unwrap_or(path)
                } else {
                    path
                };
                paths.push(path);
                continue;
            }
            if fields.next().is_none()
                || fields.peek().is_none_or(|next| *next == marker.as_bytes())
            {
                break;
            }
        }
        records.push(MarkedLogRecord {
            fields: header,
            paths,
        });
    }
    Ok(records)
}

/// The intersection of two checkpoint ranges after excluding landed and inherited commits.
pub(crate) enum CheckpointRangeIntersection {
    Disjoint,
    SharedUnlandedCommit(GitObjectId),
}

/// Find a commit that two ranges share outside the excluded histories.
pub(crate) fn checkpoint_range_intersection(
    repository_root: &Path,
    left: &GitObjectId,
    right: &GitObjectId,
    holder: ReservationId,
    excluded: &[&GitObjectId],
) -> Result<CheckpointRangeIntersection, CheckpointRefusal> {
    let bases = merge_bases(
        repository_root,
        &left.to_string(),
        &right.to_string(),
        holder,
    )?;
    if bases.is_empty() {
        return Ok(CheckpointRangeIntersection::Disjoint);
    }
    unlanded_commit(repository_root, bases.lines(), excluded)
}

/// The merge bases of `left` and `right`, one in each line. Unrelated commits give no line.
pub(crate) fn merge_bases(
    repository_root: &Path,
    left: &str,
    right: &str,
    holder: ReservationId,
) -> Result<String, CheckpointRefusal> {
    let subject = format_args!("{left} and {right}");
    let bases = command::query(
        repository_root,
        [GIT_MERGE_BASE_COMMAND, "--all", left, right],
    );
    if bases
        .as_ref()
        .is_ok_and(|reply| reply.output.status.code() == Some(GIT_NO_MERGE_BASE_EXIT_CODE))
    {
        return Ok(String::new());
    }
    let step = if bases
        .as_ref()
        .is_ok_and(|reply| !reply.output.status.success())
        && matches!(
            OperationObjectReader::new(repository_root)
                .resolve(&[right.to_owned()])
                .as_deref(),
            Ok([CommitObjectResolution::Missing])
        ) {
        CheckpointEvidenceStep::MissingHolderCommit { holder }
    } else {
        CheckpointEvidenceStep::MergeBases { holder }
    };
    let bases = step.git_output(subject, bases)?;
    decode_bases(step, subject, bases)
}

fn decode_bases(
    step: CheckpointEvidenceStep,
    subject: impl Display + Copy,
    bases: GitReply,
) -> Result<String, CheckpointRefusal> {
    if bases.output.stdout.is_empty() {
        return Err(step.refusal(subject, format_args!("{} returned no commit", bases.source)));
    }
    String::from_utf8(bases.output.stdout)
        .map_err(|error| git_returned(step, subject, &bases.source, error))
}

/// Refuse a checkpoint when Git cannot prove the required ancestry.
pub(crate) fn require_checkpoint_ancestry(
    repository_root: &Path,
    ancestor: &GitObjectId,
    tip: &GitObjectId,
) -> Result<(), CheckpointRefusal> {
    if checkpoint_ancestry(repository_root, ancestor, tip)? {
        return Ok(());
    }
    Err(CheckpointEvidenceStep::Ancestry.refusal(
        format_args!("{tip} from {ancestor}"),
        format_args!("{tip} does not descend from {ancestor}"),
    ))
}

/// Read checkpoint ancestry and retain Git errors.
pub(crate) fn checkpoint_ancestry(
    repository_root: &Path,
    ancestor: &GitObjectId,
    tip: &GitObjectId,
) -> Result<bool, CheckpointRefusal> {
    if ancestor == tip {
        return Ok(true);
    }
    let step = CheckpointEvidenceStep::Ancestry;
    let subject = format_args!("{tip} from {ancestor}");
    let output =
        reachability::ancestry_output(repository_root, &ancestor.to_string(), &tip.to_string());
    if let Ok(reply) = &output
        && reply.output.status.code() == Some(GIT_NOT_ANCESTOR_EXIT_CODE)
        && reply.output.stderr.is_empty()
    {
        return Ok(false);
    }
    step.git_output(subject, output)?;
    Ok(true)
}

/// Whether one of `excluded` reaches each of `commits`.
fn every_commit_reached<'commit>(
    repository_root: &Path,
    commits: impl IntoIterator<Item = &'commit str>,
    excluded: &[&GitObjectId],
) -> Result<bool, CheckpointRefusal> {
    Ok(matches!(
        unlanded_commit(repository_root, commits, excluded)?,
        CheckpointRangeIntersection::Disjoint,
    ))
}

fn unlanded_commit<'commit>(
    repository_root: &Path,
    commits: impl IntoIterator<Item = &'commit str>,
    excluded: &[&GitObjectId],
) -> Result<CheckpointRangeIntersection, CheckpointRefusal> {
    let mut arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        format!("{GIT_MAX_COUNT_ARG_PREFIX}1"),
    ];
    arguments.extend(commits.into_iter().map(str::to_owned));
    arguments.extend(
        excluded
            .iter()
            .map(|commit| format!("{GIT_EXCLUDE_REVISION_PREFIX}{commit}")),
    );
    let output = command::query(repository_root, &arguments);
    if output
        .as_ref()
        .is_ok_and(|reply| reply.output.status.success() && reply.output.stdout.is_empty())
    {
        return Ok(CheckpointRangeIntersection::Disjoint);
    }
    read_object_id(
        CheckpointEvidenceStep::UnlandedCommit,
        &arguments[2..].join(" "),
        output,
    )
    .map(CheckpointRangeIntersection::SharedUnlandedCommit)
}

/// Prove that a foreign checkout obtained a linear candidate only through merge parents.
///
/// The candidate is linear along its first parents. A candidate merge's other parents must be
/// landed. A merge from a landed parent brings no foreign work.
pub(crate) fn checkout_imported_linear_candidate(
    repository_root: &Path,
    candidate_start: &GitObjectId,
    candidate: &GitObjectId,
    foreign_tip: &GitObjectId,
    landed: &[&GitObjectId],
    excluded: &[&GitObjectId],
) -> Result<bool, CheckpointRefusal> {
    let candidate_revision = candidate.to_string();
    let candidate_start_revision = candidate_start.to_string();
    let candidate_history = revision_parents(
        repository_root,
        candidate,
        &[candidate_start],
        ParentWalk::First,
    )?;
    let mut candidate_commits = HashSet::new();
    let mut merged_parents = Vec::new();
    let mut next = candidate_revision.as_str();
    for line in candidate_history.lines() {
        let mut fields = line.split_ascii_whitespace();
        let (Some(commit), Some(parent)) = (fields.next(), fields.next()) else {
            return Ok(false);
        };
        if commit != next {
            return Ok(false);
        }
        candidate_commits.insert(commit);
        merged_parents.extend(fields);
        next = parent;
    }
    if next != candidate_start_revision
        || candidate_commits.contains(foreign_tip.to_string().as_str())
        || !merged_parents.is_empty()
            && !every_commit_reached(repository_root, merged_parents, landed)?
    {
        return Ok(false);
    }

    let mut boundaries = vec![candidate];
    boundaries.extend_from_slice(excluded);
    let foreign_history =
        revision_parents(repository_root, foreign_tip, &boundaries, ParentWalk::Every)?;
    let mut import_edges = 0;
    for line in foreign_history.lines() {
        let mut parents = line.split_ascii_whitespace().skip(1);
        if parents
            .next()
            .is_some_and(|parent| candidate_commits.contains(parent))
        {
            return Ok(false);
        }
        import_edges += parents
            .filter(|parent| candidate_commits.contains(parent))
            .count();
    }
    Ok(import_edges != 0)
}

/// Which commits a parent listing walks.
#[derive(Clone, Copy)]
enum ParentWalk {
    /// Every commit reached from the tip.
    Every,
    /// Only the first-parent chain of the tip.
    First,
}

/// List each walked commit from `tip` back to `excluded`, with all of its parents.
fn revision_parents(
    repository_root: &Path,
    tip: &GitObjectId,
    excluded: &[&GitObjectId],
    walk: ParentWalk,
) -> Result<String, CheckpointRefusal> {
    let mut arguments = vec![GIT_REV_LIST_COMMAND.to_owned()];
    if matches!(walk, ParentWalk::First) {
        arguments.push(GIT_FIRST_PARENT_ARG.to_owned());
    }
    arguments.extend([GIT_PARENTS_ARG.to_owned(), tip.to_string()]);
    arguments.extend(
        excluded
            .iter()
            .map(|commit| format!("{GIT_EXCLUDE_REVISION_PREFIX}{commit}")),
    );
    revision_lines(
        repository_root,
        &arguments,
        CheckpointEvidenceStep::MergeHistory,
        tip,
    )
    .map(|history| history.text)
}

fn revision_lines(
    repository_root: &Path,
    arguments: &[String],
    step: CheckpointEvidenceStep,
    subject: impl Display + Copy,
) -> Result<GitText, CheckpointRefusal> {
    let reply = step.git_output(subject, command::query(repository_root, arguments))?;
    let text = String::from_utf8(reply.output.stdout)
        .map_err(|error| git_returned(step, subject, &reply.source, error))?;
    Ok(GitText {
        source: reply.source,
        text,
    })
}

/// Compare every readable phase start with one target, and read what the target itself
/// introduced, in a single git invocation.
///
/// `diff-tree --stdin` prefixes every non-empty result with the first supplied
/// object, so each pair line starts with its distinct phase-start anchor and the
/// lone target line starts with the target. Empty comparisons emit no record and
/// remain distinguishable because callers initialize every requested anchor before
/// parsing the output.
///
/// An anchor already standing at the target is dropped rather than compared with
/// itself: that comparison is empty by construction, and asking it would key two
/// different questions to one object. The record under the target is always the
/// target's own diff, so a caller that anchors there supplies the empty range itself.
pub(crate) fn phase_committed_path_diffs(
    repository_root: &Path,
    anchors: &[GitObjectId],
    target: &GitObjectId,
) -> Result<GitReply, GitError> {
    let mut input = anchors.iter().filter(|anchor| *anchor != target).fold(
        String::new(),
        |mut input, anchor| {
            let _ = writeln!(input, "{anchor} {target}");
            input
        },
    );
    let _ = writeln!(input, "{target}");
    let arguments = [
        GIT_DIFF_TREE_COMMAND.to_owned(),
        GIT_STDIN_ARG.to_owned(),
        GIT_RECURSIVE_ARG.to_owned(),
        GIT_NAME_STATUS_ARG.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
        GIT_NO_RENAMES_ARG.to_owned(),
        GIT_DENSE_COMBINED_ARG.to_owned(),
        GIT_ROOT_ARG.to_owned(),
    ];
    command::query_with_input(repository_root, &arguments, input.as_bytes())
}

pub(super) fn incursion_record_format() -> String {
    format!("--format=%x00{INCURSION_ATTRIBUTION_RECORD_MARKER}%x00%H%x00%ct%x00%s")
}

fn mark(value: impl Hash) -> String {
    // The constructor uses fixed keys across processes of the same build.
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    format!("{:012x}", hash.finish() >> 16)
}

fn question(head: Option<&GitObjectId>, arguments: &[String]) -> String {
    mark((head, saved_log::ordered_arguments(arguments)))
}

fn slow_log_limit() -> Duration {
    static LIMIT: OnceLock<Duration> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        ledger::shortened_by_environment(SLOW_LOG_LIMIT_ENVIRONMENT, SLOW_LOG_LIMIT)
    })
}

fn query_log(
    root: &Path,
    arguments: &[String],
    paths: usize,
    context: LogContext,
    head: Option<&GitObjectId>,
    extent: LogExtent,
    limit: Duration,
) -> Result<GitReply, GitError> {
    let saved = SavedLog::prepare(root, arguments);
    let lookup = match saved.as_ref().map(|log| log.reply(root)) {
        Some(SavedReply::Found(reply)) => {
            timing::record_lookup(LogLookup::Found);
            return Ok(reply);
        },
        Some(SavedReply::Missing) => LogLookup::Missing,
        Some(SavedReply::FailedRead) => LogLookup::FailedRead,
        None => LogLookup::NotPossible,
    };
    timing::record_lookup(lookup);
    let live = saved.as_ref().map_or(arguments, SavedLog::arguments);
    timing::LAST_PROCESS_TIME.set(None);
    let result = command::query(root, live);
    let Some(elapsed) = timing::LAST_PROCESS_TIME.take() else {
        return result;
    };
    if elapsed >= limit {
        // Check the settings again after Git finishes. A log can take several seconds.
        let save = if let (Some(log), Ok(reply)) = (&saved, &result)
            && reply.output.status.success()
            && SavedLog::prepare(root, live).as_ref() == Some(log)
        {
            log.save(&reply.output.stdout)
        } else {
            LogSave::NotPossible
        };
        timing::record_log(elapsed, save, || SlowLog {
            context,
            lookup,
            save,
            elapsed,
            paths,
            extent: if matches!(&result, Ok(reply) if reply.output.status.success()) {
                extent
            } else {
                extent.failed()
            },
            checkout: mark(root),
            question: question(head, arguments),
        });
    }
    result
}

/// Read commits for the selected paths. For attribution,
/// `IncursionAnchorAttribution::range_commits` then selects the commits of each anchor.
///
/// Each record gives the commit, its committer time in whole seconds, its subject and the selected
/// paths it changed. The range limits the walk.
///
/// With `PathLogHistory::Simplified`, Git can omit a merge side that has no effect on the selected
/// paths in the merge result, also when that side changed them. A log with more paths can name more
/// commits for one path and cannot replace a log with fewer paths.
pub(crate) fn incursion_path_log(
    root: &Path,
    target: &GitObjectId,
    range: &PathLogRange,
    paths: &[ReservationScopePath],
    history: PathLogHistory,
    kind: LogKind,
    reason: LogReason,
) -> Result<GitReply, GitError> {
    // Both exclusions and start counts depend on agreement about parents.
    let (boundary, extent) = if matches!(read::open(root), Ok(RepositoryRead::InProcess(repository))
            if read::check_history_settings(&repository).is_ok())
    {
        (range.excluded(), range.extent())
    } else {
        (&[][..], LogExtent::HISTORY_SETTINGS)
    };
    let args = path_log_arguments(target, boundary, paths, history);
    query_log(
        root,
        &args,
        paths.len(),
        LogContext {
            kind,
            reason,
            history,
        },
        Some(target),
        extent,
        slow_log_limit(),
    )
}

pub(super) fn path_log_arguments(
    target: &GitObjectId,
    boundary: &[GitObjectId],
    reservation_scope_paths: &[ReservationScopePath],
    path_log_history: PathLogHistory,
) -> Vec<String> {
    let mut arguments = Vec::with_capacity(boundary.len() + reservation_scope_paths.len() + 10);
    arguments.extend([
        GIT_LOG_COMMAND.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
        GIT_NAME_ONLY_ARG.to_owned(),
        GIT_NO_RENAMES_ARG.to_owned(),
        GIT_NO_SHOW_SIGNATURE_ARG.to_owned(),
        GIT_DENSE_COMBINED_ARG.to_owned(),
        incursion_record_format(),
    ]);
    if matches!(path_log_history, PathLogHistory::AllParents) {
        arguments.push(GIT_FULL_HISTORY_ARG.to_owned());
    }
    arguments.push(target.to_string());
    arguments.extend(
        boundary
            .iter()
            .map(|commit| format!("{GIT_EXCLUDE_REVISION_PREFIX}{commit}")),
    );
    arguments.push(GIT_PATHSPEC_SEPARATOR.to_owned());
    arguments.extend(
        reservation_scope_paths
            .iter()
            .map(|path| format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{path}")),
    );
    arguments
}

#[derive(Clone, Copy)]
enum FileLog<'a> {
    Changes,
    Removal {
        reason: LogReason,
        head:   &'a WorktreeHead,
    },
}

/// Return the `files` that no commit between `start` and `branch` touches, with one Git call.
///
/// The range also holds the commits of `start` that `branch` does not contain. A file stays out of
/// the result when a commit changed it and a later commit gave it back its first content.
pub(crate) fn files_without_commits_since(
    repository_root: &Path,
    start: &GitObjectId,
    branch: &FullRefName,
    mut files: Vec<ReservationScopePath>,
    reason: LogReason,
    head: &WorktreeHead,
) -> Result<Vec<ReservationScopePath>, GitError> {
    let reply = touched_file_log(
        repository_root,
        GIT_MERGE_DIFF_PER_PARENT_ARG,
        format!("{start}{GIT_SYMMETRIC_RANGE_INFIX}{branch}"),
        &files,
        FileLog::Removal { reason, head },
    )?;
    let touched = touched_file_names(&reply).collect::<HashSet<_>>();
    files.retain(|file| !touched.contains(file.as_str().as_bytes()));
    Ok(files)
}

/// Return each file that a commit changed. The commits are those of `end` that `start` does not
/// have.
///
/// A file stays in the result when a later commit removed it or gave it back its first content. A
/// merge adds only the files that differ from all its parents.
pub(crate) fn files_changed_since(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
) -> Result<Vec<ReservationScopePath>, GitError> {
    let reply = touched_file_log(
        repository_root,
        GIT_DENSE_COMBINED_ARG,
        format!("{start}{GIT_ANCESTOR_RANGE_INFIX}{end}"),
        &[],
        FileLog::Changes,
    )?;
    touched_file_names(&reply)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|name| GitOutputSource::Child(&reply.source).file_name(name))
        .collect()
}

/// Read the files that each commit of `range` touches. An empty list of `files` selects all files.
fn touched_file_log(
    root: &Path,
    merge_diff: &str,
    range: String,
    files: &[ReservationScopePath],
    query: FileLog<'_>,
) -> Result<GitReply, GitError> {
    let mut arguments = [
        GIT_LOG_COMMAND,
        GIT_NO_COMMIT_FORMAT_ARG,
        GIT_FULL_HISTORY_ARG,
        merge_diff,
        GIT_NAME_ONLY_ARG,
        GIT_NUL_TERMINATED_ARG,
        GIT_NO_RENAMES_ARG,
        GIT_IGNORE_NO_SUBMODULES_ARG,
        GIT_ROOT_ARG,
        GIT_NO_FOLLOW_ARG,
        GIT_NO_SHOW_SIGNATURE_ARG,
    ]
    .map(str::to_owned)
    .to_vec();
    arguments.push(range);
    arguments.push(GIT_PATHSPEC_SEPARATOR.to_owned());
    arguments.extend(
        files
            .iter()
            .map(|file| format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{file}")),
    );
    match query {
        FileLog::Removal { reason, head } => {
            let head = match head {
                WorktreeHead::Resolved(id) => Some(id),
                WorktreeHead::Unavailable => None,
            };
            let context = LogContext {
                kind: LogKind::ReservationRemoval,
                reason,
                history: PathLogHistory::AllParents,
            };
            query_log(
                root,
                &arguments,
                files.len(),
                context,
                head,
                LogExtent::default(),
                slow_log_limit(),
            )
        },
        FileLog::Changes => command::query(root, arguments),
    }?
    .success()
}

/// The file names of a [`touched_file_log`] reply.
fn touched_file_names(reply: &GitReply) -> impl Iterator<Item = &[u8]> {
    reply
        .output
        .stdout
        .split(|byte| *byte == 0)
        .map(|name| {
            // Git puts a line end between a commit and its files.
            let start = name.iter().take_while(|byte| **byte == b'\n').count();
            &name[start..]
        })
        .filter(|name| !name.is_empty())
}

/// The record boundary emitted by the batched incursion-attribution log.
pub(crate) const INCURSION_ATTRIBUTION_RECORD_MARKER: &str = "cargo-berth-incursion-commit";

#[cfg(test)]
mod tests {
    use std::fs;
    use std::fs::OpenOptions;
    use std::io::Write as _;
    use std::path::Path;
    use std::time::Duration;

    use super::CheckpointEvidenceStep;
    use super::CheckpointOwnershipCheck;
    use super::CheckpointPathOwnership;
    use super::CheckpointPathProof;
    use super::CheckpointRefusal;
    use super::GitText;
    use super::checkout_imported_linear_candidate;
    use super::commit_range_touches_only;
    use super::first_parent_commit_paths;
    use super::merge_bases;
    use super::merge_conflict_paths;
    use super::require_checkpoint_ancestry;
    use super::timing;
    use super::timing::GitWork;
    use super::timing::LogContext;
    use super::timing::LogExtent;
    use super::timing::LogKind;
    use super::timing::LogLookup;
    use super::timing::LogReason;
    use super::timing::LogSave;
    use super::timing::PathLogHistory;
    use super::timing::SlowLog;
    use super::unlanded_commit_paths_fit;
    use crate::git;
    use crate::git::RepositorySnapshot;
    use crate::git::ScopedPatchComparison;
    use crate::git::constants::HISTORY_LOG_DIRECTORY;
    use crate::git::constants::SAVED_MERGES_FILE;
    use crate::git::fixture;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::git::reachability::CompleteHistory;
    use crate::git::reachability::MergeTreeMessage;
    use crate::git::reachability::MergeTreeReply;
    use crate::git::reachability::MergeTreeStatus;
    use crate::git::reachability::PathLogRange;
    use crate::git::refs;
    use crate::git::saved_log::SavedLog;
    use crate::git::slow_log_fixture;
    use crate::git::timing::LogStarts;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;

    fn run_then_reuse_log(root: &Path, arguments: &[String]) -> FixtureResult<String> {
        let context = LogContext {
            kind:    LogKind::UnitWrites,
            reason:  LogReason::Requested,
            history: PathLogHistory::Simplified,
        };
        let read = || -> FixtureResult<String> {
            timing::LAST_EXIT.set((Duration::MAX, GitWork::Lifetime));
            let reply = super::query_log(
                root,
                arguments,
                1,
                context,
                None,
                LogExtent::default(),
                Duration::ZERO,
            )?
            .success()?;
            Ok(String::from_utf8(reply.output.stdout)?)
        };
        let first = read()?;
        assert_ne!(timing::LAST_EXIT.get().0, Duration::MAX);
        assert_eq!(read()?, first);
        assert_eq!(timing::LAST_EXIT.get().0, Duration::MAX);
        Ok(first)
    }

    #[test]
    fn file_settings_still_select_the_log_name() -> FixtureResult {
        slow_log_fixture::with_slow_logs("file_settings_still_select_the_log_name", || {
            let fixture = PatchEquivalenceFixture::new()?;
            let root = fixture.root();
            let config = root.join(".git/config");
            let original = fs::read(&config)?;
            let args = ["log", "--format=%H", "refs/heads/main", "--"].map(str::to_owned);
            let name = || SavedLog::prepare(root, &args).ok_or("no log name");
            for (section, key, first, second) in [
                ("author", "name", "One", "Two"),
                ("core", "editor", "ed", "vi"),
                ("i18n", "logOutputEncoding", "UTF-8", "ISO-8859-1"),
                ("core", "useReplaceRefs", "true", "false"),
                ("core", "fileMode", "true", "false"),
            ] {
                let set = |value: &str| {
                    let mut bytes = original.clone();
                    writeln!(bytes, "\n[{section}]\n{key} = {value}")?;
                    fs::write(&config, bytes)
                };
                set(first)?;
                let before = name()?;
                set(second)?;
                assert!(before != name()?, "{section}.{key}");
            }
            Ok(())
        })
    }

    #[test]
    fn slow_log_records_lookup_and_save_outcomes() -> FixtureResult {
        slow_log_fixture::with_slow_logs("slow_log_records_lookup_and_save_outcomes", || {
            let fixture = PatchEquivalenceFixture::new()?;
            let root = fixture.root();
            let args =
                ["log", "--format=%H", "refs/heads/main", "--", PRIMARY_PATH].map(str::to_owned);
            let context = LogContext {
                kind:    LogKind::UnitWrites,
                reason:  LogReason::Requested,
                history: PathLogHistory::Simplified,
            };
            let range =
                PathLogRange::Complete(CompleteHistory::StartBesideHead(LogStarts::Known {
                    starts_in_head:     1,
                    starts_beside_head: 2,
                }));
            let query = || -> FixtureResult {
                super::query_log(
                    root,
                    &args,
                    1,
                    context,
                    None,
                    range.extent(),
                    Duration::ZERO,
                )?
                .success()?;
                Ok(())
            };
            query()?;
            query()?;
            let directory = root.join(".git").join(HISTORY_LOG_DIRECTORY);
            let file = fs::read_dir(&directory)?.next().ok_or("no reply")??.path();
            fs::write(&file, b"damaged")?;
            query()?;
            // The temporary write succeeds. The rename cannot replace a directory.
            fs::remove_file(&file)?;
            fs::create_dir(&file)?;
            query()?;
            fixture.write(".gitmodules", "")?;
            query()?;

            let record = serde_json::to_value(timing::FinishedGit::snapshot())?;
            assert_eq!(
                record["log_lookups"],
                serde_json::json!({
                    "Missing": 1, "Found": 1, "FailedRead": 2, "NotPossible": 1
                })
            );
            assert_eq!(
                record["log_saves"],
                serde_json::json!({
                    "Saved": 2, "FailedSave": 1, "NotPossible": 1
                })
            );
            let logs = record["git_logs"].as_array().ok_or("no slow logs")?;
            assert_eq!(logs.len(), 4);
            for log in logs {
                assert_eq!(log["complete_reason"], "StartBesideHead");
                assert_eq!(log["starts_in_head"], 1);
                assert_eq!(log["starts_beside_head"], 2);
                assert!(log["commits"].is_null());
            }
            for (lookup, save) in [
                ("Missing", "Saved"),
                ("FailedRead", "Saved"),
                ("FailedRead", "FailedSave"),
                ("NotPossible", "NotPossible"),
            ] {
                assert!(
                    logs.iter()
                        .any(|log| log["lookup"] == lookup && log["save"] == save)
                );
            }
            Ok(())
        })
    }

    #[test]
    fn merge_times_count_two_answers_and_skip_a_saved_reply() -> FixtureResult {
        slow_log_fixture::with_slow_logs(
            "merge_times_count_two_answers_and_skip_a_saved_reply",
            || {
                let checkout = tempfile::tempdir()?;
                let root = checkout.path();
                let ids = fixture::import_commits(
                    root,
                    &[
                        (&[], &[]),
                        (&[1], &[("a", "one")]),
                        (&[1], &[("b", "two")]),
                        (&[3], &[("c", "three")]),
                    ],
                )?;
                fs::create_dir_all(root.join(".git/cargo-berth"))?;
                let before = serde_json::to_value(timing::FinishedGit::snapshot())?;
                assert!(before.get("merge_tree_requests").is_none());
                assert!(before.get("merge_tree_ms").is_none());
                let repository = RepositorySnapshot::discover(root)?;
                for (head, processes) in [(&ids[2], 1), (&ids[3], 0)] {
                    assert_eq!(
                        repository.unmerged_branch_paths(root, &ids[1], head)?.1,
                        processes
                    );
                }
                drop(repository);
                let live = serde_json::to_value(timing::FinishedGit::snapshot())?;
                assert_eq!(live["merge_tree_requests"], 2);
                assert!(live["merge_tree_ms"].is_u64());
                let next = RepositorySnapshot::discover(root)?;
                assert_eq!(next.unmerged_branch_paths(root, &ids[1], &ids[2])?.1, 0);
                let saved = serde_json::to_value(timing::FinishedGit::snapshot())?;
                assert_eq!(saved["merge_tree_requests"], 2);
                assert_eq!(saved["merge_tree_ms"], live["merge_tree_ms"]);
                Ok(())
            },
        )
    }

    #[test]
    fn a_new_branch_tip_changes_the_saved_log() -> FixtureResult {
        slow_log_fixture::with_slow_logs("a_new_branch_tip_changes_the_saved_log", || {
            let fixture = PatchEquivalenceFixture::new()?;
            let args = [
                "log",
                "-1",
                "--format=%H",
                "refs/heads/main",
                "--",
                PRIMARY_PATH,
            ]
            .map(str::to_owned);
            let read = || run_then_reuse_log(fixture.root(), &args);
            assert_eq!(read()?, format!("{}\n", fixture.phase_start_head));
            fixture.write(PRIMARY_PATH, "change")?;
            let tip = fixture.commit("change")?;
            assert_eq!(read()?, format!("{tip}\n"));
            Ok(())
        })
    }

    #[test]
    fn a_new_excluded_tip_changes_the_saved_log() -> FixtureResult {
        slow_log_fixture::with_slow_logs("a_new_excluded_tip_changes_the_saved_log", || {
            let fixture = PatchEquivalenceFixture::new()?;
            fixture.git(&["branch", "excluded"])?;
            fixture.write(PRIMARY_PATH, "change")?;
            let tip = fixture.commit("change")?;
            let trailing = [
                "log",
                "--format=%H",
                "refs/heads/main",
                "^refs/heads/excluded",
                "--",
                PRIMARY_PATH,
            ]
            .map(str::to_owned);
            let mut leading = trailing.clone();
            leading.swap(2, 3);
            for args in [&trailing, &leading] {
                assert_eq!(
                    run_then_reuse_log(fixture.root(), args)?,
                    format!("{tip}\n")
                );
            }
            fixture.git(&["update-ref", "refs/heads/excluded", &tip.to_string()])?;
            for args in [&trailing, &leading] {
                assert_eq!(run_then_reuse_log(fixture.root(), args)?, "");
            }
            Ok(())
        })
    }

    #[test]
    fn a_new_abbreviation_length_changes_the_saved_log() -> FixtureResult {
        slow_log_fixture::with_slow_logs("a_new_abbreviation_length_changes_the_saved_log", || {
            let fixture = PatchEquivalenceFixture::new()?;
            let args =
                ["log", "--format=%h", "refs/heads/main", "--", PRIMARY_PATH].map(str::to_owned);
            let read = || run_then_reuse_log(fixture.root(), &args);
            let id = fixture.phase_start_head.to_string();
            fixture.git(&["config", "core.abbrev", "12"])?;
            assert_eq!(read()?, format!("{}\n", &id[..12]));
            fixture.git(&["config", "core.abbrev", "20"])?;
            assert_eq!(read()?, format!("{}\n", &id[..20]));
            Ok(())
        })
    }

    fn check_gitdir_saves(checkout: &str, condition: &str) -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        let ledger = root.join(".git/cargo-berth");
        fs::create_dir_all(&ledger)?;
        fixture.write(PRIMARY_PATH, "change")?;
        let head = fixture.commit("change")?;
        fixture.git(&["worktree", "add", "--detach", "side"])?;
        fs::write(root.join(".git/extra"), "[core]\nabbrev = 12\n")?;
        let mut config = OpenOptions::new()
            .append(true)
            .open(root.join(".git/config"))?;
        writeln!(
            config,
            "\n[includeIf \"{condition}**/worktrees/side\"]\npath = extra"
        )?;
        let directory = root.join(checkout);
        let args = ["log", "--format=%h", "HEAD", "--", PRIMARY_PATH].map(str::to_owned);
        let context = LogContext {
            kind:    LogKind::UnitWrites,
            reason:  LogReason::Requested,
            history: PathLogHistory::Simplified,
        };
        super::query_log(
            &directory,
            &args,
            1,
            context,
            None,
            LogExtent::default(),
            Duration::ZERO,
        )?
        .success()?;
        let (paths, starts) = RepositorySnapshot::discover(root)?.unmerged_branch_paths(
            &directory,
            &fixture.phase_start_head,
            &head,
        )?;
        assert_eq!(paths, vec![PRIMARY_PATH.parse::<ReservationScopePath>()?]);
        assert_eq!(starts, 1);
        let logs = root.join(".git").join(HISTORY_LOG_DIRECTORY);
        let merges = ledger.join(SAVED_MERGES_FILE);
        if checkout == "side" {
            assert!(!logs.try_exists()?);
            assert!(!merges.try_exists()?);
        } else {
            assert_eq!(fs::read_dir(logs)?.count(), 1);
            assert!(merges.try_exists()?);
        }
        Ok(())
    }

    #[test]
    fn linked_checkout_skips_both_saves_for_gitdir() -> FixtureResult {
        slow_log_fixture::with_slow_logs("linked_checkout_skips_both_saves_for_gitdir", || {
            check_gitdir_saves("side", "gitdir:")?;
            check_gitdir_saves("side", "gitdir/i:")
        })
    }

    #[test]
    fn main_checkout_saves_both_answers_for_gitdir() -> FixtureResult {
        slow_log_fixture::with_slow_logs("main_checkout_saves_both_answers_for_gitdir", || {
            check_gitdir_saves(".", "gitdir:")?;
            check_gitdir_saves(".", "gitdir/i:")
        })
    }

    #[test]
    fn fast_and_failed_logs_leave_no_file() -> FixtureResult {
        slow_log_fixture::with_slow_logs("fast_and_failed_logs_leave_no_file", || {
            let fixture = PatchEquivalenceFixture::new()?;
            let root = fixture.root();
            let target = &fixture.phase_start_head;
            let paths = [PRIMARY_PATH.parse()?];
            let context = LogContext {
                kind:    LogKind::UnitWrites,
                reason:  LogReason::Requested,
                history: PathLogHistory::Simplified,
            };
            let read = |arguments: &[String], limit| {
                super::query_log(
                    root,
                    arguments,
                    paths.len(),
                    context,
                    Some(target),
                    LogExtent {
                        commits: Some(1),
                        ..LogExtent::default()
                    },
                    limit,
                )
            };
            let mut arguments = super::path_log_arguments(target, &[], &paths, context.history);
            assert!(SavedLog::prepare(root, &arguments).is_some());
            let mut branches = arguments.clone();
            branches.insert(1, "--branches=topic*".to_owned());
            assert!(SavedLog::prepare(root, &branches).is_none());
            let removal = [
                super::GIT_LOG_COMMAND,
                super::GIT_NO_COMMIT_FORMAT_ARG,
                super::GIT_FULL_HISTORY_ARG,
                super::GIT_MERGE_DIFF_PER_PARENT_ARG,
                super::GIT_NAME_ONLY_ARG,
                super::GIT_NUL_TERMINATED_ARG,
                super::GIT_NO_RENAMES_ARG,
                super::GIT_IGNORE_NO_SUBMODULES_ARG,
                super::GIT_ROOT_ARG,
                super::GIT_NO_FOLLOW_ARG,
                super::GIT_NO_SHOW_SIGNATURE_ARG,
                &format!("{target}...refs/heads/main"),
                super::GIT_PATHSPEC_SEPARATOR,
                &format!("{}{PRIMARY_PATH}", super::GIT_LITERAL_TOP_PATHSPEC_PREFIX),
            ]
            .map(str::to_owned);
            assert!(SavedLog::prepare(root, &removal).is_some());
            let directory = root.join(".git").join(HISTORY_LOG_DIRECTORY);
            read(&arguments, Duration::MAX)?.success()?;
            assert!(!directory.try_exists()?);
            // Keep the commit and settings unchanged. Only Git rejects the option.
            arguments.insert(1, "--diff-merges=invalid".to_owned());
            assert!(SavedLog::prepare(root, &arguments).is_some());
            assert!(!read(&arguments, Duration::ZERO)?.output.status.success());
            let record = serde_json::to_value(timing::FinishedGit::snapshot())?;
            let failed = &record["git_logs"][0];
            assert_eq!(failed["complete_reason"], "GitFailed");
            assert_eq!(failed.get("commits"), Some(&serde_json::Value::Null));
            assert!(!directory.try_exists()?);
            Ok(())
        })
    }

    #[test]
    fn log_questions_distinguish_heads_boundaries_and_paths() -> FixtureResult {
        let head: GitObjectId = "1111111111111111111111111111111111111111".parse()?;
        let other: GitObjectId = "2222222222222222222222222222222222222222".parse()?;
        let mut args = [
            "log",
            "--format=%H",
            "--full-history",
            "^aaa",
            "^bbb",
            "--",
            "ab",
            "c",
        ]
        .map(str::to_owned);
        let original = super::question(Some(&head), &args);
        args.swap(3, 4);
        assert_eq!(original, super::question(Some(&head), &args));
        assert_ne!(original, super::question(Some(&other), &args));
        assert_ne!(original, super::question(None, &args));
        for (index, value) in [
            (1, "--format=%s"),
            (2, "--first-parent"),
            (3, "^ccc"),
            (7, "d"),
        ] {
            let mut changed = args.clone();
            changed[index] = value.to_owned();
            assert_ne!(original, super::question(Some(&head), &changed));
        }
        args[6] = "a".to_owned();
        args[7] = "bc".to_owned();
        assert_ne!(original, super::question(Some(&head), &args));
        Ok(())
    }

    #[test]
    fn nine_long_logs_keep_the_eight_longest() -> FixtureResult {
        let mut finished = timing::FinishedGit::EMPTY;
        for ms in [501, 503, 502, 506, 504, 505, 509, 507, 508] {
            let elapsed = Duration::from_millis(ms);
            finished.insert_log(elapsed, LogSave::Saved, || SlowLog {
                lookup: LogLookup::Missing,
                save: LogSave::Saved,
                context: LogContext {
                    kind:    LogKind::UnitWrites,
                    reason:  LogReason::Requested,
                    history: PathLogHistory::Simplified,
                },
                elapsed,
                paths: 1,
                extent: LogExtent::default(),
                checkout: String::new(),
                question: String::new(),
            });
        }
        let record = serde_json::to_value(finished)?;
        let logs = record["git_logs"].as_array().ok_or("missing logs")?;
        assert_eq!(
            logs.iter()
                .filter_map(|log| log["ms"].as_u64())
                .collect::<Vec<_>>(),
            [509, 508, 507, 506, 505, 504, 503, 502]
        );
        Ok(())
    }

    fn diagnostic<T>(result: Result<T, CheckpointRefusal>) -> FixtureResult<String> {
        let Err(CheckpointRefusal::UnavailableEvidence(evidence)) = result else {
            return Err("expected unavailable evidence".into());
        };
        Ok(evidence.to_string())
    }

    #[test]
    fn checkpoint_queries_identify_malformed_replies() -> FixtureResult {
        let root = Path::new("/repo");
        for (bytes, expected) in [
            (b"".as_slice(), "no version"),
            (b"git version bad".as_slice(), r#"an invalid version "bad""#),
        ] {
            let reply = git::command_fixture(root, "--version", 0, bytes, b"")?;
            assert_eq!(
                diagnostic(super::check_version(root, &reply))?,
                format!(
                    "Cannot read the Git version in /repo: git --version at /repo returned {expected}"
                )
            );
        }
        for (bytes, expected) in [
            (b"bad".as_slice(), "omitted the final path terminator"),
            (b"\0".as_slice(), "returned an empty path"),
        ] {
            let reply = git::command_fixture(root, "diff-tree", 0, bytes, b"")?;
            assert_eq!(
                diagnostic(super::tree_changes("A and B", &reply))?,
                format!(
                    "Cannot read the tree changes between A and B: git diff-tree at /repo {expected}"
                )
            );
        }
        let reply = git::command_fixture(root, "merge-base", 0, b"", b"")?;
        let step = CheckpointEvidenceStep::MergeBases {
            holder: ReservationId::new(),
        };
        assert_eq!(
            diagnostic(super::decode_bases(step, "A and B", reply))?,
            "Cannot read the merge bases of A and B: git merge-base at /repo returned no commit"
        );
        let reply = git::command_fixture(root, "merge-base", 0, b"\xff", b"")?;
        let cause = String::from_utf8(reply.output.stdout.clone())
            .err()
            .ok_or("expected invalid bytes")?;
        assert_eq!(
            diagnostic(super::decode_bases(step, "A and B", reply))?,
            format!(
                "Cannot read the merge bases of A and B: git merge-base at /repo returned {cause}"
            )
        );
        let reply = git::command_fixture(root, "rev-parse", 0, b"bad", b"")?;
        assert_eq!(
            diagnostic(super::read_object_id(
                CheckpointEvidenceStep::InheritedTree,
                "HEAD",
                Ok(reply)
            ))?,
            "Cannot read the inherited tree of HEAD: git rev-parse at /repo returned invalid lowercase full git object identifier: bad"
        );
        let mut proof = CheckpointPathProof {
            assess:           &|_, _| Ok(CheckpointPathOwnership::Owned),
            unreserved_paths: Vec::new(),
            unowned_paths:    Vec::new(),
        };
        let history = GitText {
            source: "git rev-list at /repo".into(),
            text:   "bad".into(),
        };
        assert_eq!(
            diagnostic(super::record_merge_history(root, &history, "A", &mut proof))?,
            r#"Cannot read the merge history of A: git rev-list at /repo returned an invalid record "bad""#
        );
        Ok(())
    }

    #[test]
    fn log_failures_name_the_record_and_directory() -> FixtureResult {
        let source = "git log at /repo";
        let id = "a".repeat(40);
        let bytes = u8::MAX.to_ne_bytes();
        let cause = std::str::from_utf8(&bytes)
            .err()
            .ok_or("expected invalid bytes")?;
        let prefix = b"cargo-berth-range-commit\0";
        let parent = format!("{id}\0");
        for (input, subject, expected) in [
            (b"bad".to_vec(), "A", "omitted the commit record marker".to_owned()),
            (b"cargo-berth-range-commit".to_vec(), "A", "omitted commit record field 0".to_owned()),
            (prefix.to_vec(), "A", "omitted commit record field 1".to_owned()),
            ([prefix.as_slice(), b"bad\0"].concat(), "A", "returned invalid lowercase full git object identifier: bad".to_owned()),
            ([prefix.as_slice(), b"\xff\0"].concat(), "A", format!("returned invalid commit text: {cause}")),
            ([prefix.as_slice(), parent.as_bytes(), b"\xff"].concat(), id.as_str(), format!("returned invalid parent text: {cause}")),
            ([prefix.as_slice(), parent.as_bytes(), b"bad"].concat(), id.as_str(), "returned an invalid first parent: invalid lowercase full git object identifier: bad".to_owned()),
        ] {
            assert_eq!(
                diagnostic(super::parse_commit_paths(&input, "A", source))?,
                format!("Cannot read the changed paths in {subject}: git log at /repo {expected}"));
        }
        Ok(())
    }

    #[test]
    fn merge_base_failure_identifies_only_a_missing_holder_commit() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let head = fixture.phase_start_head.to_string();
        let holder = ReservationId::new();
        let Err(CheckpointRefusal::UnavailableEvidence(missing_holder)) =
            merge_bases(fixture.root(), &head, UNAVAILABLE_OBJECT_ID, holder)
        else {
            return Err("expected Git to refuse the missing holder commit".into());
        };
        assert!(matches!(
            missing_holder.step,
            Some(CheckpointEvidenceStep::MissingHolderCommit { holder: id }) if id == holder
        ));

        let Err(CheckpointRefusal::UnavailableEvidence(missing_requester)) =
            merge_bases(fixture.root(), UNAVAILABLE_OBJECT_ID, &head, holder)
        else {
            return Err("expected Git to refuse the missing requester commit".into());
        };
        assert!(matches!(
            missing_requester.step,
            Some(CheckpointEvidenceStep::MergeBases { holder: id }) if id == holder
        ));
        Ok(())
    }

    #[test]
    fn ancestry_refusal_names_the_tip_and_ancestor() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "new tip\n")?;
        let descendant = fixture.commit("advance tip")?;
        let ancestor = &fixture.phase_start_head;
        let Err(CheckpointRefusal::UnavailableEvidence(evidence)) =
            require_checkpoint_ancestry(fixture.root(), &descendant, ancestor)
        else {
            return Err("expected an ancestry refusal".into());
        };
        assert_eq!(
            evidence.diagnostic,
            format!("{ancestor} does not descend from {descendant}")
        );
        Ok(())
    }

    #[test]
    fn failed_foreign_parent_walk_preserves_the_git_diagnostic() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "candidate edits\n")?;
        let candidate = fixture.commit("edit candidate")?;
        let missing = UNAVAILABLE_OBJECT_ID.parse()?;
        let Err(CheckpointRefusal::UnavailableEvidence(evidence)) =
            checkout_imported_linear_candidate(
                fixture.root(),
                &fixture.phase_start_head,
                &candidate,
                &missing,
                &[],
                &[],
            )
        else {
            return Err("expected Git to refuse the missing foreign tip".into());
        };
        assert_eq!(
            evidence.to_string(),
            format!(
                "Cannot read the merge history of {missing}: git rev-list at {} exited 128: fatal: bad object {missing}",
                fixture.root().display()
            )
        );
        Ok(())
    }

    #[test]
    fn unreadable_range_names_both_ends_and_the_git_failure() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let start = &fixture.phase_start_head;
        let missing = UNAVAILABLE_OBJECT_ID.parse()?;
        let Err(CheckpointRefusal::UnavailableEvidence(evidence)) =
            commit_range_touches_only(fixture.root(), start, &missing, |_| Ok(true))
        else {
            return Err("expected Git to refuse the missing range end".into());
        };
        let range = format!("{start}..{missing}");
        assert_eq!(
            evidence.to_string(),
            format!(
                "Cannot read the changed paths in {range}: git log at {} exited 128: fatal: Invalid revision range {range}",
                fixture.root().display()
            )
        );
        Ok(())
    }

    #[test]
    fn inherited_merge_conflict_names_the_path() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["switch", "--quiet", "-c", "lane"])?;
        fixture.write(PRIMARY_PATH, "inherited lane work\n")?;
        let start = fixture.commit("prepare lane")?;
        fixture.git(&[
            "checkout",
            &fixture.phase_start_head.to_string(),
            "--",
            PRIMARY_PATH,
        ])?;
        fixture.commit("restore the original path content")?;

        fixture.git(&["switch", "--quiet", "main"])?;
        fixture.write(PRIMARY_PATH, "independent trunk work\n")?;
        let trunk = fixture.commit("advance trunk")?;
        fixture.git(&["switch", "--quiet", "lane"])?;
        fixture.git(&["merge", "--quiet", "--no-ff", "--no-edit", "main"])?;
        let merge = refs::head_object_id(fixture.root())?;

        let path: ReservationScopePath = PRIMARY_PATH.parse()?;
        let assessment =
            unlanded_commit_paths_fit(fixture.root(), &start, &merge, &[&trunk], |_, _| {
                Ok(CheckpointPathOwnership::OutsideGroup {
                    path:             path.clone(),
                    protecting_claim: None,
                })
            });
        let Err(CheckpointRefusal::Ownership { unowned_paths, .. }) = assessment else {
            return Err("expected an ownership refusal for the inherited conflict".into());
        };
        assert!(unowned_paths.iter().any(|finding| {
            finding.commit == merge
                && finding.path == path
                && finding.check() == CheckpointOwnershipCheck::MergeConflict
        }));
        assert!(unowned_paths.iter().any(|finding| {
            finding.path == path && finding.check() == CheckpointOwnershipCheck::OrdinaryCommit
        }));
        Ok(())
    }

    /// Git writes the reply of the signature program into each log when `log.showSignature` is set.
    #[test]
    fn a_signed_commit_does_not_change_the_reads_of_a_log() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        fixture.write(PRIMARY_PATH, "protected change\n")?;
        let protected_tip = fixture.commit("protected change")?;
        let git_text = |arguments: &[&str]| -> FixtureResult<String> {
            let reply = git::command::query(root, arguments)?.success()?;
            Ok(String::from_utf8(reply.output.stdout)?.trim().to_owned())
        };
        let tree_id = git_text(&["rev-parse", "HEAD^{tree}"])?;
        let start = &fixture.phase_start_head;
        let identity = "Test User <test@example.com> 0 +0000";
        fixture.write(
            "signed-commit",
            &format!(
                "tree {tree_id}\nparent {start}\nauthor {identity}\ncommitter {identity}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n -----END PGP SIGNATURE-----\n\nsigned commit\n"
            ),
        )?;
        let signed: GitObjectId =
            git_text(&["hash-object", "-t", "commit", "-w", "signed-commit"])?.parse()?;
        fixture.git(&["config", "log.showSignature", "true"])?;
        // `cat` refuses the options of a signature program, so it writes an error text.
        fixture.git(&["config", "gpg.program", "cat"])?;

        let commits = first_parent_commit_paths(root, start, &signed, &[])
            .map_err(|refusal| format!("{refusal:?}"))?;
        assert_eq!(
            commits
                .iter()
                .map(|commit| (&commit.id, commit.paths.as_slice()))
                .collect::<Vec<_>>(),
            [(&signed, &[PRIMARY_PATH.as_bytes().to_vec()][..])]
        );
        let touches_only_primary = commit_range_touches_only(root, start, &signed, |path| {
            Ok(path == PRIMARY_PATH.as_bytes())
        });
        assert!(matches!(touches_only_primary, Ok(true)));
        assert_eq!(
            fixture.equivalence(
                &fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &signed
            )?,
            ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn unmatched_conflict_message_shows_the_escaped_kind() -> FixtureResult {
        let commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse()?;
        let reply = MergeTreeReply {
            tree:           "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".parse()?,
            status:         MergeTreeStatus::Conflicted,
            conflict_paths: vec![b"staged.rs".to_vec()],
            messages:       vec![MergeTreeMessage {
                paths: vec![b"unstaged.rs".to_vec()],
                kind:  b"CONFLICT (fixture \xff)".to_vec(),
            }],
        };
        let Err(CheckpointRefusal::UnavailableEvidence(evidence)) =
            merge_conflict_paths("git merge-tree at /repo", &commit, &reply)
        else {
            return Err("expected a refusal for the unmatched conflict message".into());
        };
        assert_eq!(
            evidence.diagnostic,
            "git merge-tree at /repo reported CONFLICT (fixture \\xff) without a matching conflict path"
        );
        let mut reply = reply;
        reply.messages.clear();
        let source = "git merge-tree at /repo";
        for (status, reason) in [
            (
                MergeTreeStatus::Clean,
                "reported conflict paths for a clean merge",
            ),
            (MergeTreeStatus::Conflicted, "omitted conflict messages"),
            (
                MergeTreeStatus::Conflicted,
                "reported a conflict without paths",
            ),
        ] {
            reply.status = status;
            assert_eq!(
                diagnostic(merge_conflict_paths(source, &commit, &reply))?,
                format!(
                    "Cannot verify merge conflict paths for {commit} and replay tree {}: {source} {reason}",
                    reply.tree
                )
            );
            if matches!(reply.status, MergeTreeStatus::Conflicted) {
                reply.conflict_paths.clear();
            }
        }
        Ok(())
    }
}
