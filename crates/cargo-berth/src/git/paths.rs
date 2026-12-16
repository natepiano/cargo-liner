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
use std::path::Path;
use std::process::Output;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::checkpoint_evidence::CheckpointEvidence;
use super::checkpoint_evidence::CheckpointEvidenceStep;
use super::command;
use super::command::GitCommandOutputAvailability;
use super::constants::GIT_DENSE_COMBINED_ARG;
use super::constants::GIT_DIFF_TREE_COMMAND;
use super::constants::GIT_EXCLUDE_REVISION_PREFIX;
use super::constants::GIT_FIRST_PARENT_ARG;
use super::constants::GIT_FIRST_PARENT_MERGE_DIFF_ARG;
use super::constants::GIT_LITERAL_TOP_PATHSPEC_PREFIX;
use super::constants::GIT_LOG_COMMAND;
use super::constants::GIT_MAX_COUNT_ARG_PREFIX;
use super::constants::GIT_MERGE_BASE_COMMAND;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NAME_STATUS_ARG;
use super::constants::GIT_NO_COMMIT_FORMAT_ARG;
use super::constants::GIT_NO_MERGE_BASE_EXIT_CODE;
use super::constants::GIT_NO_MERGES_ARG;
use super::constants::GIT_NO_RENAMES_ARG;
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
use super::object::CommitObjectResolution;
use super::object::OperationObjectReader;
use super::reachability;
use super::reachability::MergeTreeMessages;
use super::reachability::MergeTreeProcess;
use super::reachability::MergeTreeReply;
use super::reachability::MergeTreeStatus;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;

/// Check every changed path in the candidate range, including changes a later commit reverts.
pub(crate) fn commit_range_touches_only(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    owns_path: impl Fn(&[u8]) -> Result<bool, CheckpointRefusal>,
) -> Result<bool, CheckpointRefusal> {
    let range = format!("{start}..{end}");
    let step = CheckpointEvidenceStep::CommitPaths;
    let output = command::git_output(
        repository_root,
        [
            GIT_LOG_COMMAND,
            GIT_NO_COMMIT_FORMAT_ARG,
            GIT_NAME_ONLY_ARG,
            GIT_NUL_TERMINATED_ARG,
            GIT_NO_RENAMES_ARG,
            GIT_FIRST_PARENT_MERGE_DIFF_ARG,
            &range,
            GIT_PATHSPEC_SEPARATOR,
        ],
    );
    let output = step.git_output(&range, GIT_LOG_COMMAND, output)?;
    if output.stdout.is_empty() {
        return Ok(false);
    }
    let paths = output
        .stdout
        .strip_suffix(&[0])
        .ok_or_else(|| step.refusal(&range, "git log omitted the final path terminator"))?;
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
        unowned_paths: Vec<UnownedCheckpointPath>,
        foreign_work:  Vec<ForeignCheckpointWork>,
    },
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
    pub(crate) fn finding(
        self,
        commit: &GitObjectId,
        path: ReservationScopePath,
    ) -> UnownedCheckpointPath {
        UnownedCheckpointPath {
            commit: commit.clone(),
            path,
            check: self,
        }
    }
}

/// A path that prevents the ownership proof at a checked commit.
#[derive(Debug)]
pub(crate) struct UnownedCheckpointPath {
    pub(crate) commit: GitObjectId,
    pub(crate) path:   ReservationScopePath,
    pub(crate) check:  CheckpointOwnershipCheck,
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
    OutsideGroup(ReservationScopePath),
    ProtectedByOtherWork {
        path:           ReservationScopePath,
        reservation_id: ReservationId,
    },
}

impl CheckpointPathOwnership {
    /// Check each commit's paths, including merge changes against the first parent.
    pub(crate) fn prove_commit_diffs(
        repository_root: &Path,
        start: &GitObjectId,
        end: &GitObjectId,
        check: impl Fn(CheckpointOwnershipCheck) -> CheckpointOwnershipCheck,
        assess: impl Fn(&[u8]) -> Result<Self, CheckpointRefusal>,
    ) -> Result<(), CheckpointRefusal> {
        let range = format!("{start}..{end}");
        let commits = read_commit_paths(repository_root, &range, [range.as_str()])?;
        if commits.iter().all(|commit| commit.paths.is_empty()) {
            return Err(CheckpointEvidenceStep::CommitPaths
                .refusal(&range, "git log reported no changed paths"));
        }
        let mut proof = CheckpointPathProof {
            assess:        &assess,
            unowned_paths: Vec::new(),
        };
        for commit in commits {
            proof.record(&commit.id, check(commit.check), commit.paths)?;
        }
        proof.finish()
    }
}

struct CheckpointPathProof<'assessment> {
    assess:        &'assessment dyn Fn(&[u8]) -> Result<CheckpointPathOwnership, CheckpointRefusal>,
    unowned_paths: Vec<UnownedCheckpointPath>,
}

impl CheckpointPathProof<'_> {
    fn record(
        &mut self,
        commit: &GitObjectId,
        check: CheckpointOwnershipCheck,
        paths: impl IntoIterator<Item = impl AsRef<[u8]>>,
    ) -> Result<(), CheckpointRefusal> {
        for path in paths {
            match (self.assess)(path.as_ref())? {
                CheckpointPathOwnership::Owned => {},
                CheckpointPathOwnership::OutsideGroup(path) => {
                    self.unowned_paths.push(check.finding(commit, path));
                },
                CheckpointPathOwnership::ProtectedByOtherWork {
                    path,
                    reservation_id,
                } => {
                    self.unowned_paths.push(
                        CheckpointOwnershipCheck::ProtectedByOtherWork { reservation_id }
                            .finding(commit, path),
                    );
                },
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<(), CheckpointRefusal> {
        CheckpointRefusal::check_ownership(self.unowned_paths, Vec::new())
    }
}

/// Check every commit outside `start` and `landed`, including edits a later commit reverts.
pub(crate) fn unlanded_commit_paths_fit(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    landed: &[&GitObjectId],
    assess: impl Fn(&[u8]) -> Result<CheckpointPathOwnership, CheckpointRefusal>,
) -> Result<(), CheckpointRefusal> {
    let mut proof = CheckpointPathProof {
        assess:        &assess,
        unowned_paths: Vec::new(),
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
        "--no-commit-header",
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
}

fn record_merge_history(
    repository_root: &Path,
    history: &str,
    revisions: &str,
    proof: &mut CheckpointPathProof<'_>,
) -> Result<(), CheckpointRefusal> {
    let step = CheckpointEvidenceStep::MergeHistory;
    let mut inherited_trees = HashMap::new();
    let mut merge_process = None;
    for line in history.lines() {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        match fields.as_slice() {
            [commit, _, parent] => {
                let inherited = inherited_trees
                    .get(parent)
                    .cloned()
                    .unwrap_or(InheritedTree::AtCommit(parent));
                inherited_trees.insert(*commit, inherited);
            },
            [commit, tree, first, second] => {
                let commit_id = commit
                    .parse()
                    .map_err(|error| git_returned(step, commit, GIT_REV_LIST_COMMAND, error))?;
                let process = if let Some(process) = &mut merge_process {
                    process
                } else {
                    merge_process.insert(open_checkpoint_merge(repository_root, &commit_id)?)
                };
                let parents = [first, second].map(|parent| {
                    let inherited = inherited_trees
                        .get(parent)
                        .cloned()
                        .unwrap_or(InheritedTree::AtCommit(parent));
                    MergeParent {
                        commit: parent,
                        inherited,
                    }
                });
                let inherited =
                    record_merge_paths(repository_root, process, &commit_id, tree, parents, proof)?;
                if inherited.to_string() != *tree {
                    inherited_trees.insert(*commit, InheritedTree::FromMerge(inherited));
                }
            },
            [commit, _] => {
                return Err(step.refusal(commit, "the range contains a root commit"));
            },
            [commit, _, _, _, _, ..] => {
                return Err(step.refusal(commit, "the merge has more than two parents"));
            },
            _ => {
                return Err(step.refusal(
                    revisions,
                    format_args!("git rev-list returned an invalid record {line:?}"),
                ));
            },
        }
    }
    Ok(())
}

fn open_checkpoint_merge(
    repository_root: &Path,
    commit: &GitObjectId,
) -> Result<MergeTreeProcess, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::GitVersion;
    let root = repository_root.display();
    let output = step.git_output(
        &root,
        "--version",
        command::git_output(repository_root, ["--version"]),
    )?;
    let version = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|line| line.trim().strip_prefix("git version "))
        .ok_or_else(|| step.refusal(&root, "git --version returned no version"))?;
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
            format_args!("git --version returned an invalid version {version:?}"),
        ));
    };
    // Git 2.39 added merge-tree --stdin.
    if (major, minor) < (2, 39) {
        return Err(CheckpointRefusal::UnsupportedGit {
            version: version.to_owned(),
        });
    }
    MergeTreeProcess::open(repository_root, MergeTreeMessages::Include)
        .map_err(|error| CheckpointEvidenceStep::MergeReplay.refusal(commit, error))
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
        GIT_NO_MERGES_ARG,
        GIT_ROOT_ARG,
        "--no-show-signature",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(revisions.iter().cloned())
    .chain([GIT_PATHSPEC_SEPARATOR.to_owned()])
    .collect();
    let step = CheckpointEvidenceStep::CommitPaths;
    let subject = revisions.join(" ");
    let output = step.git_output(
        &subject,
        GIT_LOG_COMMAND,
        command::git_output_dynamic(repository_root, &arguments),
    )?;
    let records = marked_log_records::<1>(&output.stdout, GIT_RANGE_COMMIT_RECORD_MARKER)
        .map_err(|error| step.refusal(&subject, error))?;
    for record in records {
        let [commit] = record.fields;
        let commit = parse_log_object_id(commit, &subject)?;
        proof.record(
            &commit,
            CheckpointOwnershipCheck::OrdinaryCommit,
            record.paths,
        )?;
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
    let output = step.git_output(
        subject,
        GIT_DIFF_TREE_COMMAND,
        command::git_output(
            repository_root,
            [
                GIT_DIFF_TREE_COMMAND,
                "--no-commit-id",
                GIT_RECURSIVE_ARG,
                GIT_NAME_ONLY_ARG,
                GIT_NUL_TERMINATED_ARG,
                GIT_NO_RENAMES_ARG,
                before,
                after,
                GIT_PATHSPEC_SEPARATOR,
            ],
        ),
    )?;
    if output.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let paths = output
        .stdout
        .strip_suffix(&[0])
        .ok_or_else(|| step.refusal(subject, "git diff-tree omitted the final path terminator"))?;
    paths
        .split(|byte| *byte == 0)
        .map(|path| {
            if path.is_empty() {
                return Err(step.refusal(subject, "git diff-tree returned an empty path"));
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
    let real_conflicts = merge_conflict_paths(commit, &expected)?;
    proof.record(
        commit,
        CheckpointOwnershipCheck::MergeConflict,
        real_conflicts.iter().copied(),
    )?;
    proof.record(
        commit,
        CheckpointOwnershipCheck::MergeResolution,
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
        CheckpointOwnershipCheck::MergeAttribution,
        read_tree_changes(
            repository_root,
            &inherited.tree.to_string(),
            &expected.tree.to_string(),
        )?,
    )?;
    proof.record(
        commit,
        CheckpointOwnershipCheck::MergeConflict,
        merge_conflict_paths(commit, &inherited)?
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
            InheritedTree::AtCommit(commit) => {
                let expression = format!("{commit}^{{tree}}");
                read_object_id(
                    CheckpointEvidenceStep::InheritedTree,
                    &expression,
                    GIT_REV_PARSE_COMMAND,
                    command::git_output(
                        repository_root,
                        [GIT_REV_PARSE_COMMAND, "--verify", &expression],
                    ),
                )?
            },
            InheritedTree::FromMerge(tree) => tree.clone(),
        };
        let identity = "cargo-berth <cargo-berth@localhost> 0 +0000";
        let content = format!(
            "tree {tree}\nparent {parent}\nauthor {identity}\ncommitter {identity}\n\nCheckpoint parent without range edits\n"
        );
        let command = "hash-object";
        let arguments = [command, "-t", "commit", "-w", GIT_STDIN_ARG].map(str::to_owned);
        read_object_id(
            CheckpointEvidenceStep::InheritedCommit,
            format_args!("parent {parent} and tree {tree}"),
            command,
            command::git_output_dynamic_with_input(repository_root, &arguments, content.as_bytes()),
        )
    }
}

fn read_object_id(
    step: CheckpointEvidenceStep,
    subject: impl Display + Copy,
    command: &str,
    output: std::io::Result<Output>,
) -> Result<GitObjectId, CheckpointRefusal> {
    let output = step.git_output(subject, command, output)?;
    let text = std::str::from_utf8(&output.stdout)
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
    step.refusal(subject, format_args!("git {command} returned {error}"))
}

/// Require an owned file for each conflict message. A directory conflict can omit staged files.
fn merge_conflict_paths<'reply>(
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
                    "git merge-tree reported conflict paths for a clean merge",
                )
            });
    }
    if expected.conflict_paths.is_empty() {
        return Err(step.refusal(subject, "git merge-tree reported a conflict without paths"));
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
        return Err(step.refusal(subject, "git merge-tree omitted conflict messages"));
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
                    "git merge-tree reported {} without a matching conflict path",
                    message.kind.escape_ascii(),
                ),
            ));
        }
        paths.extend(message.paths.iter().map(Vec::as_slice));
    }
    Ok(paths)
}

/// One commit and the paths it changed against its first parent.
pub(crate) struct CommitPaths {
    pub(crate) id:           GitObjectId,
    pub(crate) check:        CheckpointOwnershipCheck,
    /// The parent that the range walk follows.
    pub(crate) first_parent: Option<GitObjectId>,
    /// The repository paths the commit changed.
    pub(crate) paths:        Vec<Vec<u8>>,
}

/// Read each first-parent commit after `start` through `end`, oldest first, with its paths.
///
/// A commit that `target` reaches is not listed: a fast-forward to the target brought it, so it
/// is not phase work.
pub(crate) fn first_parent_commit_paths(
    repository_root: &Path,
    start: &GitObjectId,
    end: &GitObjectId,
    target: &GitObjectId,
) -> Result<Vec<CommitPaths>, CheckpointRefusal> {
    let range = format!("{start}..{end}");
    let excluded_target = format!("{GIT_EXCLUDE_REVISION_PREFIX}{target}");
    let commits = read_commit_paths(
        repository_root,
        &format!("{range} {excluded_target}"),
        [GIT_FIRST_PARENT_ARG, &range, &excluded_target],
    )?;
    if let Some(root) = commits.iter().find(|commit| commit.first_parent.is_none()) {
        return Err(
            CheckpointEvidenceStep::CommitPaths.refusal(&root.id, "the commit has no first parent")
        );
    }
    Ok(commits)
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
        GIT_FIRST_PARENT_MERGE_DIFF_ARG,
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(range_arguments.into_iter().map(str::to_owned))
    .chain([GIT_PATHSPEC_SEPARATOR.to_owned()])
    .collect();
    let output = CheckpointEvidenceStep::CommitPaths.git_output(
        subject,
        GIT_LOG_COMMAND,
        command::git_output_dynamic(repository_root, &arguments),
    )?;
    parse_commit_paths(&output.stdout, subject)
}

/// Parse the range log into commits, each with its first parent.
fn parse_commit_paths(bytes: &[u8], subject: &str) -> Result<Vec<CommitPaths>, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::CommitPaths;
    marked_log_records::<2>(bytes, GIT_RANGE_COMMIT_RECORD_MARKER)
        .map_err(|error| step.refusal(subject, error))?
        .into_iter()
        .map(|record| {
            let [id, parents] = record.fields;
            let id = parse_log_object_id(id, subject)?;
            let mut parents = std::str::from_utf8(parents)
                .map_err(|error| {
                    step.refusal(
                        &id,
                        format_args!("git log returned invalid parent text: {error}"),
                    )
                })?
                .split_ascii_whitespace();
            let first_parent = parents
                .next()
                .map(str::parse)
                .transpose()
                .map_err(|error| {
                    step.refusal(
                        &id,
                        format_args!("git log returned an invalid first parent: {error}"),
                    )
                })?;
            let check = if parents.next().is_some() {
                CheckpointOwnershipCheck::MergeFirstParent
            } else {
                CheckpointOwnershipCheck::OrdinaryCommit
            };
            let paths = record.paths.into_iter().map(<[u8]>::to_vec).collect();
            Ok(CommitPaths {
                id,
                check,
                first_parent,
                paths,
            })
        })
        .collect()
}

fn parse_log_object_id(bytes: &[u8], subject: &str) -> Result<GitObjectId, CheckpointRefusal> {
    let step = CheckpointEvidenceStep::CommitPaths;
    let id = std::str::from_utf8(bytes).map_err(|error| {
        step.refusal(
            subject,
            format_args!("git log returned invalid commit text: {error}"),
        )
    })?;
    id.parse()
        .map_err(|error| git_returned(step, subject, GIT_LOG_COMMAND, error))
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
            Self::MissingMarker => formatter.write_str("git log omitted the commit record marker"),
            Self::MissingField { index } => {
                write!(formatter, "git log omitted commit record field {index}")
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

fn merge_bases(
    repository_root: &Path,
    left: &str,
    right: &str,
    holder: ReservationId,
) -> Result<String, CheckpointRefusal> {
    let subject = format_args!("{left} and {right}");
    let bases = command::git_output(
        repository_root,
        [GIT_MERGE_BASE_COMMAND, "--all", left, right],
    );
    if bases
        .as_ref()
        .is_ok_and(|output| output.status.code() == Some(GIT_NO_MERGE_BASE_EXIT_CODE))
    {
        return Ok(String::new());
    }
    let step = if bases.as_ref().is_ok_and(|output| !output.status.success())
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
    let bases = step.git_output(subject, GIT_MERGE_BASE_COMMAND, bases)?;
    if bases.stdout.is_empty() {
        return Err(step.refusal(subject, "git merge-base returned no commit"));
    }
    String::from_utf8(bases.stdout)
        .map_err(|error| git_returned(step, subject, GIT_MERGE_BASE_COMMAND, error))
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
    if let Ok(output) = &output
        && output.status.code() == Some(GIT_NOT_ANCESTOR_EXIT_CODE)
        && output.stderr.is_empty()
    {
        return Ok(false);
    }
    step.git_output(subject, "merge-base --is-ancestor", output)?;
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
    let output = command::git_output_dynamic(repository_root, &arguments);
    if output
        .as_ref()
        .is_ok_and(|output| output.status.success() && output.stdout.is_empty())
    {
        return Ok(CheckpointRangeIntersection::Disjoint);
    }
    read_object_id(
        CheckpointEvidenceStep::UnlandedCommit,
        &arguments[2..].join(" "),
        GIT_REV_LIST_COMMAND,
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
}

fn revision_lines(
    repository_root: &Path,
    arguments: &[String],
    step: CheckpointEvidenceStep,
    subject: impl Display + Copy,
) -> Result<String, CheckpointRefusal> {
    let output = step.git_output(
        subject,
        GIT_REV_LIST_COMMAND,
        command::git_output_dynamic(repository_root, arguments),
    )?;
    String::from_utf8(output.stdout)
        .map_err(|error| git_returned(step, subject, GIT_REV_LIST_COMMAND, error))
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
) -> GitCommandOutputAvailability {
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
    command::git_output_dynamic_with_input(repository_root, &arguments, input.as_bytes()).into()
}

/// Read every selected path's commits for later per-anchor membership filtering.
///
/// Each record carries the commit, its committer time in whole seconds, and its subject,
/// then the selected paths it touched.
pub(crate) fn incursion_path_log(
    repository_root: &Path,
    target: &GitObjectId,
    reservation_scope_paths: &[ReservationScopePath],
) -> IncursionPathLogInvocation {
    let record_format =
        format!("--format=%x00{INCURSION_ATTRIBUTION_RECORD_MARKER}%x00%H%x00%ct%x00%s");
    let mut arguments = Vec::with_capacity(reservation_scope_paths.len() + 8);
    arguments.extend([
        GIT_LOG_COMMAND.to_owned(),
        GIT_NUL_TERMINATED_ARG.to_owned(),
        GIT_NAME_ONLY_ARG.to_owned(),
        GIT_NO_RENAMES_ARG.to_owned(),
        GIT_DENSE_COMBINED_ARG.to_owned(),
        record_format,
        target.to_string(),
        GIT_PATHSPEC_SEPARATOR.to_owned(),
    ]);
    arguments.extend(
        reservation_scope_paths
            .iter()
            .map(|path| format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{path}")),
    );
    let git_command_output_availability =
        command::git_output_dynamic(repository_root, &arguments).into();
    IncursionPathLogInvocation {
        arguments,
        output_availability: git_command_output_availability,
    }
}

/// The record boundary emitted by the batched incursion-attribution log.
pub(crate) const INCURSION_ATTRIBUTION_RECORD_MARKER: &str = "cargo-berth-incursion-commit";

/// One incursion path-log invocation and the exact arguments supplied to git.
pub(crate) struct IncursionPathLogInvocation {
    /// The arguments supplied after the git binary.
    pub(crate) arguments:           Vec<String>,
    /// Whether that invocation left a process output available.
    pub(crate) output_availability: GitCommandOutputAvailability,
}

#[cfg(test)]
mod tests {
    use super::CheckpointEvidenceStep;
    use super::CheckpointOwnershipCheck;
    use super::CheckpointPathOwnership;
    use super::CheckpointRefusal;
    use super::checkout_imported_linear_candidate;
    use super::commit_range_touches_only;
    use super::merge_bases;
    use super::merge_conflict_paths;
    use super::require_checkpoint_ancestry;
    use super::unlanded_commit_paths_fit;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::git::reachability::MergeTreeMessage;
    use crate::git::reachability::MergeTreeReply;
    use crate::git::reachability::MergeTreeStatus;
    use crate::git::refs;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;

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
                "Cannot read the merge history of {missing}: git rev-list exited 128: fatal: bad object {missing}"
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
                "Cannot read the changed paths in {range}: git log exited 128: fatal: Invalid revision range {range}"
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
            unlanded_commit_paths_fit(fixture.root(), &start, &merge, &[&trunk], |_| {
                Ok(CheckpointPathOwnership::OutsideGroup(path.clone()))
            });
        let Err(CheckpointRefusal::Ownership { unowned_paths, .. }) = assessment else {
            return Err("expected an ownership refusal for the inherited conflict".into());
        };
        assert!(unowned_paths.iter().any(|finding| {
            finding.commit == merge
                && finding.path == path
                && finding.check == CheckpointOwnershipCheck::MergeConflict
        }));
        assert!(unowned_paths.iter().any(|finding| {
            finding.path == path && finding.check == CheckpointOwnershipCheck::OrdinaryCommit
        }));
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
            merge_conflict_paths(&commit, &reply)
        else {
            return Err("expected a refusal for the unmatched conflict message".into());
        };
        assert_eq!(
            evidence.diagnostic,
            "git merge-tree reported CONFLICT (fixture \\xff) without a matching conflict path"
        );
        Ok(())
    }
}
