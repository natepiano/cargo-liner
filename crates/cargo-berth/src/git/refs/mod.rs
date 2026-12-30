//! Git references: reading them, moving them, and the reservation retention refs.
//!
//! Every read of a reference — `HEAD`, a local branch, an arbitrary full ref — and every
//! write to one lives here, including the private `refs/` namespace that retains each
//! reservation's protected commit.

mod recorded_heads;
mod remote_branch_copy;

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Write;
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;

pub(crate) use recorded_heads::AppendedRecords;
pub(crate) use recorded_heads::HeldCommits;
pub(crate) use recorded_heads::RetireHeads;
pub(crate) use recorded_heads::capture_head_warnings;
pub(crate) use recorded_heads::held_commits;
pub(crate) use recorded_heads::keep_commits_of_earlier_ends;
pub(crate) use recorded_heads::protect_batch_heads;
pub(crate) use recorded_heads::protect_claim;
pub(crate) use recorded_heads::protect_unrecorded_commits;
pub(crate) use recorded_heads::remove_landed_kept_work;
pub(crate) use recorded_heads::remove_references;
pub(crate) use remote_branch_copy::RemoteBranchCopy;

use super::child::ChildProcess;
use super::command;
use super::command::GitHookExecutionPolicy;
use super::constants::GIT_FOR_EACH_REF_COMMAND;
use super::constants::GIT_FULL_REF_FORMAT_ARG;
use super::constants::GIT_HEAD_REVISION;
use super::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::constants::GIT_MAX_COUNT_ONE_ARG;
use super::constants::GIT_POINTS_AT_ARG_PREFIX;
use super::constants::GIT_REFLOG_COMMAND;
use super::constants::GIT_REFLOG_SHOW_ARG;
use super::constants::GIT_REFLOG_SUBJECT_FORMAT_ARG;
use super::constants::GIT_REV_PARSE_COMMAND;
use super::constants::GIT_STDIN_ARG;
use super::constants::GIT_TRACKING_REF_PREFIX;
use super::constants::GIT_UPDATE_REF_COMMAND;
use super::constants::KEPT_WORK_REF_PREFIX;
use super::constants::RESERVATION_RETENTION_REF_PREFIX;
use super::error;
use super::error::GitError;
use super::error::GitLockRefusal;
use super::error::GitOutputSource;
use super::error::GitText;
use super::object;
use super::object::BranchUpstream;
use super::object::CommitAvailability;
use super::object::OperationObjectReader;
use super::reachability;
use super::reachability::Reachability;
use super::reachability::ResolvedBatchCommitCandidates;
use super::read;
use super::read::RepositoryRead;
use super::read::RetentionRefReader;
use crate::constants::COMMIT_REF_REFUSED_SUMMARY;
use crate::constants::RETENTION_MAINTENANCE_DEFERRED_SUMMARY;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::FullRefName;
use crate::ledger::LedgerError;

const GIT_MISSING_REFERENCE_EXIT_CODE: i32 = 2;
pub(super) const GIT_SHOW_REF_COMMAND: &str = "show-ref";
const GIT_SHOW_REF_EXISTS_ARG: &str = "--exists";

/// The branch ref permitted to prove integration, selected from invocation-cached config.
pub(crate) enum IntegrationProofRef {
    /// A configured upstream must supply the proof, even when its ref is unavailable.
    Upstream(FullRefName),
    /// Without an upstream, integration remains a local repository operation.
    LocalOnly(FullRefName),
}

impl IntegrationProofRef {
    pub(crate) fn resolve(objects: &OperationObjectReader, branch: &str) -> Result<Self, GitError> {
        let reference = format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}");
        if let Some(upstream) = objects
            .upstream_references()?
            .get(&reference)
            .and_then(BranchUpstream::proof_reference)
        {
            return Ok(Self::Upstream(upstream.clone()));
        }
        reference
            .parse()
            .map(Self::LocalOnly)
            .map_err(|_| GitError::InvalidReferenceName {
                source: format!(
                    "Integration branch selection at {}",
                    objects.root().display()
                )
                .into(),
                reference,
            })
    }

    pub(crate) fn commit(&self, objects: &OperationObjectReader) -> Result<GitObjectId, GitError> {
        objects.commit(self.reference().as_str())
    }

    /// Whether a remote owns the proof, so the local copy of its ref can be old.
    pub(crate) fn is_remote(&self) -> bool {
        match self {
            Self::Upstream(reference) => {
                !reference.as_str().starts_with(GIT_LOCAL_BRANCH_REF_PREFIX)
            },
            Self::LocalOnly(_) => false,
        }
    }

    pub(crate) const fn reference(&self) -> &FullRefName {
        match self {
            Self::Upstream(reference) | Self::LocalOnly(reference) => reference,
        }
    }

    /// The name of the ref in the words of a user, such as `origin/main` or `main`.
    pub(crate) fn short_name(&self) -> &str {
        let reference = self.reference().as_str();
        reference
            .strip_prefix(GIT_TRACKING_REF_PREFIX)
            .or_else(|| reference.strip_prefix(GIT_LOCAL_BRANCH_REF_PREFIX))
            .unwrap_or(reference)
    }
}

/// The target's upstream commit, if its ref and object are available locally.
pub(crate) enum LocalTargetUpstream {
    Available(GitObjectId),
    Unavailable,
}

pub(crate) fn local_target_upstream(
    objects: &OperationObjectReader,
    branch: &str,
) -> Result<LocalTargetUpstream, GitError> {
    let branch = format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}");
    let Some(reference) = objects
        .upstream_references()?
        .get(&branch)
        .and_then(BranchUpstream::proof_reference)
    else {
        return Ok(LocalTargetUpstream::Unavailable);
    };
    match objects.commit(reference.as_str()) {
        Ok(commit) => Ok(LocalTargetUpstream::Available(commit)),
        Err(
            GitError::MissingCommitExpression { .. } | GitError::WrongCommitExpressionType { .. },
        ) => Ok(LocalTargetUpstream::Unavailable),
        Err(error) => Err(error),
    }
}

/// Read the checkout's current HEAD directly from Git.
pub(crate) fn head_object_id(repository_root: &Path) -> Result<GitObjectId, GitError> {
    object::object_id(repository_root, GIT_HEAD_REVISION)
}

/// Read the full object id currently named by a local branch.
pub(crate) fn branch_object_id(
    objects: &OperationObjectReader,
    branch: &str,
) -> Result<GitObjectId, GitError> {
    objects.commit(&format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}"))
}

/// Whether Git currently reports `HEAD` as attached to a branch or detached.
#[derive(Clone)]
pub(crate) enum HeadAttachment {
    /// `HEAD` names this full branch reference.
    Branch { full_ref: FullRefName },
    /// `HEAD` names a commit directly.
    Detached,
}

/// Whether a full git reference currently resolves to an object.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReferenceLookup {
    /// The reference resolves to this object id.
    Present(GitObjectId),
    /// Git reports no object under this reference name.
    Missing,
}

/// Resolve a full reference while preserving Git failures separately from a missing reference.
pub(crate) fn reference_lookup(
    repository_root: &Path,
    reference: &str,
) -> Result<ReferenceLookup, GitError> {
    reference
        .parse::<FullRefName>()
        .map_err(|_| GitError::InvalidReferenceName {
            source:    format!("Reference lookup at {}", repository_root.display()).into(),
            reference: reference.to_owned(),
        })?;
    read::reference(repository_root, reference)?.or_git(|| {
        let existence = command::query(
            repository_root,
            [GIT_SHOW_REF_COMMAND, GIT_SHOW_REF_EXISTS_ARG, reference],
        )?;
        let existence_output = &existence.output;
        if !existence_output.status.success() {
            if existence_output.status.code() == Some(GIT_MISSING_REFERENCE_EXIT_CODE) {
                return Ok(ReferenceLookup::Missing);
            }
            return Err(existence.failure());
        }

        let reply =
            command::query(repository_root, [GIT_REV_PARSE_COMMAND, reference])?.success()?;
        let output = reply.output;
        let source = GitOutputSource::Child(&reply.source);
        source
            .object_id(source.text(output.stdout)?.trim())
            .map(ReferenceLookup::Present)
    })
}

/// Atomically move one local branch from the expected old object to a proposed object.
pub(crate) fn update_local_branch(
    repository_root: &Path,
    branch: &str,
    proposed: &GitObjectId,
    expected_previous: &GitObjectId,
) -> Result<(), GitError> {
    match reachability::reachability(repository_root, expected_previous, proposed)? {
        Reachability::Ancestor => {},
        Reachability::NotAncestor => {
            return Err(GitError::NonFastForwardBranchUpdate {
                previous: expected_previous.clone(),
                proposed: proposed.clone(),
            });
        },
        Reachability::ObjectUnknown => {
            return Err(GitError::BranchUpdateObjectUnavailable {
                previous: expected_previous.clone(),
                proposed: proposed.clone(),
            });
        },
    }
    let reference = format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}");
    let proposed = proposed.to_string();
    let expected_previous = expected_previous.to_string();
    let output = command::query(
        repository_root,
        [
            GIT_UPDATE_REF_COMMAND,
            &reference,
            &proposed,
            &expected_previous,
        ],
    )?;
    error::ref_write_result(repository_root, &output)
}

/// Whether one rename target was proven for a deleted local branch's object tip.
pub(crate) enum LocalBranchRenameTargetResolution {
    /// No local branch at the object proves a rename from the deleted branch.
    NotProven,
    /// Exactly one local branch at the object proves the rename.
    Unique(FullRefName),
    /// Several local branches prove the rename, so no single target can be chosen.
    Ambiguous,
}

/// Whether a local branch's newest reflog entry proves it replaced a deleted branch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LocalBranchRenameProof {
    /// The newest reflog entry records the candidate's rename from the deleted branch.
    Recorded,
    /// The candidate has no matching newest reflog entry.
    NotRecorded,
}

/// Find whether exactly one local branch at `tip` has proof it replaced the deleted branch.
pub(crate) fn local_branch_rename_target_resolution(
    repository_root: &Path,
    tip: &GitObjectId,
    deleted_reference: &FullRefName,
) -> Result<LocalBranchRenameTargetResolution, GitError> {
    let listing = read::branches_at(repository_root, tip)?.or_git(|| {
        let reply = command::query(
            repository_root,
            [
                GIT_FOR_EACH_REF_COMMAND,
                GIT_FULL_REF_FORMAT_ARG,
                &format!("{GIT_POINTS_AT_ARG_PREFIX}{tip}"),
                GIT_LOCAL_BRANCH_REF_PREFIX,
            ],
        )?
        .success()?;
        GitText::decode(reply.source, reply.output.stdout)
    })?;
    let source = GitOutputSource::Child(&listing.source);
    let references = listing
        .text
        .lines()
        .map(|reference| source.reference(reference))
        .filter(|reference| {
            reference
                .as_ref()
                .map_or(true, |reference| reference != deleted_reference)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut proven_replacements = LocalBranchRenameTargetResolution::NotProven;
    for reference in references {
        match local_branch_rename_proof(repository_root, deleted_reference, &reference)? {
            LocalBranchRenameProof::Recorded => match proven_replacements {
                LocalBranchRenameTargetResolution::NotProven => {
                    proven_replacements = LocalBranchRenameTargetResolution::Unique(reference);
                },
                LocalBranchRenameTargetResolution::Unique(_)
                | LocalBranchRenameTargetResolution::Ambiguous => {
                    return Ok(LocalBranchRenameTargetResolution::Ambiguous);
                },
            },
            LocalBranchRenameProof::NotRecorded => {},
        }
    }
    Ok(proven_replacements)
}

/// Read whether `candidate_reference` records a rename from `deleted_reference`.
fn local_branch_rename_proof(
    repository_root: &Path,
    deleted_reference: &FullRefName,
    candidate_reference: &FullRefName,
) -> Result<LocalBranchRenameProof, GitError> {
    let candidate_reference = candidate_reference.to_string();
    let reply = command::query(
        repository_root,
        [
            GIT_REFLOG_COMMAND,
            GIT_REFLOG_SHOW_ARG,
            GIT_MAX_COUNT_ONE_ARG,
            GIT_REFLOG_SUBJECT_FORMAT_ARG,
            &candidate_reference,
        ],
    )?
    .success()?;
    let output = reply.output;
    let subject = GitOutputSource::Child(&reply.source).text(output.stdout)?;
    let expected_subject = format!("Branch: renamed {deleted_reference} to {candidate_reference}");
    Ok(match subject.lines().next() {
        Some(subject) if subject == expected_subject => LocalBranchRenameProof::Recorded,
        Some(_) | None => LocalBranchRenameProof::NotRecorded,
    })
}

/// One reservation ref that must retain its protected commit when that commit is readable.
pub(crate) struct ReservationRetentionRefRepair {
    reservation_id: ReservationId,
    protected_tip:  GitObjectId,
}

impl ReservationRetentionRefRepair {
    pub(crate) const fn new(reservation_id: ReservationId, protected_tip: GitObjectId) -> Self {
        Self {
            reservation_id,
            protected_tip,
        }
    }
}

/// The full private git ref that retains one reservation's protected tip.
struct ReservationRetentionRef(String);

impl ReservationRetentionRef {
    fn for_reservation(reservation_id: ReservationId) -> Self {
        Self(format!(
            "{RESERVATION_RETENTION_REF_PREFIX}{reservation_id}"
        ))
    }
}

impl Display for ReservationRetentionRef {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

/// The ref maintenance following one durable reconciliation append.
#[derive(Clone, Debug)]
pub(crate) enum RetentionMaintenance {
    Completed,
    Deferred(Box<DeferredMaintenance>),
}

/// Keep each refusal until the caller can inspect holders outside the ledger lock.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DeferredMaintenance {
    Retention(Box<GitLockRefusal>),
    HeadDeletion {
        references: Vec<String>,
        lock:       Box<GitLockRefusal>,
    },
    /// One message for each reservation that stays open because Git refused the ref of a commit.
    CommitRefs(Vec<String>),
    Both {
        first: Box<Self>,
        rest:  Box<Self>,
    },
}

impl DeferredMaintenance {
    fn deletion_references(&self) -> Vec<&String> {
        match self {
            Self::Retention(_) | Self::CommitRefs(_) => Vec::new(),
            Self::HeadDeletion { references, .. } => references.iter().collect(),
            Self::Both { first, rest } => {
                [first.deletion_references(), rest.deletion_references()].concat()
            },
        }
    }

    /// One sentence that names the most important refusal.
    pub(crate) fn summary(&self) -> &'static str {
        if self.keeps_a_reservation_open() {
            COMMIT_REF_REFUSED_SUMMARY
        } else {
            RETENTION_MAINTENANCE_DEFERRED_SUMMARY
        }
    }

    fn keeps_a_reservation_open(&self) -> bool {
        match self {
            Self::Retention(_) | Self::HeadDeletion { .. } => false,
            Self::CommitRefs(_) => true,
            Self::Both { first, rest } => {
                first.keeps_a_reservation_open() || rest.keeps_a_reservation_open()
            },
        }
    }

    /// Report each refused transaction once.
    pub(crate) fn maintenance_notice(&self) -> String {
        match self {
            Self::Retention(lock) => lock.maintenance_notice(),
            Self::HeadDeletion { references, lock } => format!(
                "Git refused deletion of the {}: {lock}. The next reconciliation will retry the deletion.",
                recorded_heads::described(references)
            ),
            Self::CommitRefs(messages) => messages.join("\n"),
            Self::Both { first, rest } => {
                format!(
                    "{}\n{}",
                    first.maintenance_notice(),
                    rest.maintenance_notice()
                )
            },
        }
    }
}

impl RetentionMaintenance {
    /// Keep a refused checkpoint transaction for the output boundary.
    pub(crate) fn defer_retention(lock: Box<GitLockRefusal>) -> Self {
        Self::Deferred(Box::new(DeferredMaintenance::Retention(lock)))
    }

    fn defer_deletion(references: Vec<String>, lock: Box<GitLockRefusal>) -> Self {
        Self::Deferred(Box::new(DeferredMaintenance::HeadDeletion {
            references,
            lock,
        }))
    }

    /// Report `first` before the maintenance that this value already has.
    fn after(self, first: Self) -> Self {
        match (first, self) {
            (Self::Completed, only) | (only, Self::Completed) => only,
            (Self::Deferred(first), Self::Deferred(rest)) => {
                Self::Deferred(Box::new(DeferredMaintenance::Both { first, rest }))
            },
        }
    }

    /// Add the refused ref of each reservation that thus stays open. This looks for the holders of
    /// the Git locks, so the caller must not have the ledger lock.
    pub(crate) fn with_refused_commit_refs(self, refused: &[(ReservationId, LedgerError)]) -> Self {
        if refused.is_empty() {
            return self;
        }
        let messages = refused
            .iter()
            .map(|(reservation_id, error)| {
                let error = error.to_string();
                format!(
                    "{}. Reservation {reservation_id} stays open. The next reconciliation tries again only if a HEAD or a pending rewrite still names the commit. Until then, keep a branch on the commit.",
                    error.trim_end_matches('.')
                )
            })
            .collect();
        self.after(Self::Deferred(Box::new(DeferredMaintenance::CommitRefs(
            messages,
        ))))
    }

    /// Skip a retry when the response already names the same references.
    pub(crate) fn report_new_deletion(&self, prior: &Self) {
        if let Self::Deferred(current) = self
            && let Self::Deferred(previous) = prior
            && current.deletion_references() == previous.deletion_references()
        {
            return;
        }
        self.report();
    }

    /// Report once at a boundary without an output envelope, after releasing the lock.
    pub(crate) fn report(&self) {
        if let Self::Deferred(lock) = self {
            eprintln!("{}", lock.maintenance_notice());
        }
    }
}

/// Return the full private ref used to retain one reservation's protected tip.
pub(crate) fn reservation_retention_ref_name(reservation_id: ReservationId) -> String {
    ReservationRetentionRef::for_reservation(reservation_id).to_string()
}

/// Return the private ref for one kept-work release.
pub(crate) fn kept_work_ref_name(reservation_id: ReservationId) -> String {
    format!("{KEPT_WORK_REF_PREFIX}{reservation_id}")
}

/// Retain the kept tip before its release enters the journal.
pub(crate) fn write_kept_work_ref(
    repository_root: &Path,
    reservation_id: ReservationId,
    tip: &GitObjectId,
) -> Result<(), GitError> {
    write_retention_ref(repository_root, kept_work_ref_name(reservation_id), tip)
}

/// Remove the ref written for a failed kept release. A branch that a symbolic ref names stays.
pub(crate) fn delete_kept_work_ref(
    repository_root: &Path,
    reservation_id: ReservationId,
    tip: &GitObjectId,
) -> Result<(), GitError> {
    let reference = kept_work_ref_name(reservation_id);
    apply_transaction(
        repository_root,
        &format!("option no-deref\ndelete {reference} {tip}\n"),
    )
}

/// Create or update a reservation's retention ref.
pub(crate) fn write_reservation_retention_ref(
    repository_root: &Path,
    reservation_id: ReservationId,
    protected_tip: &GitObjectId,
) -> Result<(), GitError> {
    write_retention_ref(
        repository_root,
        reservation_retention_ref_name(reservation_id),
        protected_tip,
    )
}

fn write_retention_ref(
    repository_root: &Path,
    retention_ref: String,
    tip: &GitObjectId,
) -> Result<(), GitError> {
    let protected_tip = tip.to_string();
    let arguments = [
        GIT_UPDATE_REF_COMMAND.to_owned(),
        retention_ref,
        protected_tip,
    ];
    let output = command::query_with_policy(
        repository_root,
        &arguments,
        GitHookExecutionPolicy::SuppressedForRetentionRef,
    )
    .map_err(GitError::Io)?;
    error::ref_write_result(repository_root, &output)
}

/// A ref transaction whose object availability was established before ledger acquisition.
pub(crate) struct PreparedRetentionRefTransaction {
    writer: RetentionRefWriter,
}

/// A protection or retirement that Git must apply unless its post-acquisition state satisfies it.
#[derive(Clone)]
pub(super) enum RetentionRefMutation {
    Protect {
        reference: String,
        tip:       GitObjectId,
    },
    Retire {
        reference: String,
    },
}

impl RetentionRefMutation {
    fn protect(repair: &ReservationRetentionRefRepair) -> Self {
        Self::Protect {
            reference: reservation_retention_ref_name(repair.reservation_id),
            tip:       repair.protected_tip.clone(),
        }
    }

    pub(super) fn reference(&self) -> &str {
        match self {
            Self::Protect { reference, .. } | Self::Retire { reference } => reference,
        }
    }

    pub(super) fn is_satisfied_by(&self, current: &ReferenceLookup) -> bool {
        match (self, current) {
            (Self::Protect { tip, .. }, ReferenceLookup::Present(current)) => tip == current,
            (Self::Retire { .. }, ReferenceLookup::Missing) => true,
            _ => false,
        }
    }

    fn encode(&self, input: &mut String) {
        match self {
            Self::Protect { reference, tip } => {
                let _ = writeln!(input, "update {reference} {tip}");
            },
            Self::Retire { reference } => {
                let _ = writeln!(input, "delete {reference}");
            },
        }
    }
}

/// No ref locks or changes exist until the started transaction receives its writes and commit.
enum RetentionRefWriter {
    NoWrites,
    Started {
        child:           ChildProcess,
        writes:          Vec<RetentionRefMutation>,
        reader:          Box<RetentionRefReader>,
        repository_root: PathBuf,
    },
}

impl PreparedRetentionRefTransaction {
    /// Reuse the target batch's availability, resolving only newly selected settlement tips.
    pub(crate) fn prepare_reconciliation(
        repository_root: &Path,
        objects: &OperationObjectReader,
        repairs: &[ReservationRetentionRefRepair],
        deletions: &[ReservationId],
        resolved_candidates: &ResolvedBatchCommitCandidates,
    ) -> Result<Self, GitError> {
        let mut writes = Vec::new();
        let mut unresolved = Vec::new();
        for repair in repairs {
            if resolved_candidates.contains(&repair.protected_tip) {
                writes.push(RetentionRefMutation::protect(repair));
            } else {
                unresolved.push(ReservationRetentionRefRepair::new(
                    repair.reservation_id,
                    repair.protected_tip.clone(),
                ));
            }
        }
        writes.extend(Self::writes(objects, &unresolved, deletions)?);
        Self::start(repository_root, writes)
    }

    /// Resolve repair tips through the operation's existing reader, before the append.
    #[cfg(test)]
    pub(crate) fn prepare(
        repository_root: &Path,
        objects: &OperationObjectReader,
        repairs: &[ReservationRetentionRefRepair],
        deletions: &[ReservationId],
    ) -> Result<Self, GitError> {
        Self::start(repository_root, Self::writes(objects, repairs, deletions)?)
    }

    fn writes(
        objects: &OperationObjectReader,
        repairs: &[ReservationRetentionRefRepair],
        deletions: &[ReservationId],
    ) -> Result<Vec<RetentionRefMutation>, GitError> {
        let protected_tips = repairs
            .iter()
            .map(|repair| repair.protected_tip.clone())
            .collect::<Vec<_>>();
        let availability = if protected_tips.is_empty() {
            Vec::new()
        } else {
            objects.commit_availability(&protected_tips)?
        };
        Ok(repairs
            .iter()
            .zip(availability)
            .filter(|&(_, availability)| matches!(availability, CommitAvailability::Available))
            .map(|(repair, _)| RetentionRefMutation::protect(repair))
            .chain(deletions.iter().map(|id| RetentionRefMutation::Retire {
                reference: reservation_retention_ref_name(*id),
            }))
            .collect())
    }

    /// A committed-hook audit narrows the plan's writes without starting another writer.
    pub(crate) fn for_committed_hook(
        mut self,
        repository_root: &Path,
        objects: &OperationObjectReader,
        repairs: &[ReservationRetentionRefRepair],
    ) -> Result<Self, GitError> {
        let writes = Self::writes(objects, repairs, &[])?;
        if writes.is_empty() {
            return Ok(Self::empty());
        }
        if let RetentionRefWriter::Started {
            writes: pending, ..
        } = &mut self.writer
        {
            *pending = writes;
            Ok(self)
        } else {
            Self::start(repository_root, writes)
        }
    }

    pub(crate) const fn empty() -> Self {
        Self {
            writer: RetentionRefWriter::NoWrites,
        }
    }

    fn check_start(command: &str, response: &str) -> Result<(), GitError> {
        if response != "start: ok\n" {
            return Err(GitError::CommandFailed {
                command: command.to_owned(),
                stderr:  format!("retention transaction did not acknowledge start: {response:?}"),
            });
        }
        Ok(())
    }

    fn start(repository_root: &Path, writes: Vec<RetentionRefMutation>) -> Result<Self, GitError> {
        if writes.is_empty() {
            return Ok(Self::empty());
        }
        let reader = Box::new(read::RetentionRefReader::new(repository_root)?);
        let child = command::spawn_with_piped_output(
            command::git_command_with_hook_execution_policy(
                repository_root,
                GitHookExecutionPolicy::DeferrableRetentionMaintenance,
            )
            .map_err(GitError::Io)?
            .args([GIT_UPDATE_REF_COMMAND, GIT_STDIN_ARG])
            .stdin(Stdio::piped()),
        )
        .map_err(GitError::Io)?;
        let mut transaction = Self {
            writer: RetentionRefWriter::Started {
                child,
                writes,
                reader,
                repository_root: repository_root.to_path_buf(),
            },
        };
        if let RetentionRefWriter::Started { child, .. } = &mut transaction.writer {
            child.start_requests();
            child.begin_request();
            let response = (|| {
                let stdin = child
                    .child_mut()
                    .stdin
                    .as_mut()
                    .ok_or_else(|| std::io::Error::other("retention input was not piped"))?;
                stdin.write_all(b"start\n")?;
                stdin.flush()?;
                child.read_startup_line()
            })()
            .map_err(|error| child.git_error(error))?;
            child.end_request();
            Self::check_start(child.command(), &response)?;
        }
        Ok(transaction)
    }

    /// Defer only a lock refusal after a reconciliation append has already committed.
    pub(crate) fn commit_maintenance(
        self,
        heads: &RetentionMaintenance,
    ) -> Result<RetentionMaintenance, GitError> {
        match self.commit() {
            Ok(()) => Ok(heads.clone()),
            Err(GitError::LockRefused(lock)) => Ok(heads
                .clone()
                .after(RetentionMaintenance::defer_retention(lock))),
            Err(error) => Err(error),
        }
    }

    /// Recheck ref state after acquisition, then apply only the still-required ordered writes.
    pub(crate) fn commit(mut self) -> Result<(), GitError> {
        let required = match &self.writer {
            RetentionRefWriter::NoWrites => return Ok(()),
            RetentionRefWriter::Started { reader, writes, .. } => reader.required_writes(writes)?,
        };
        let RetentionRefWriter::Started {
            child,
            writes,
            repository_root,
            ..
        } = std::mem::replace(&mut self.writer, RetentionRefWriter::NoWrites)
        else {
            return Ok(());
        };
        match required {
            RepositoryRead::InProcess(required) => {
                commit_retention_writes(child, &repository_root, &required)
            },
            RepositoryRead::GitRequired(requirement) => {
                requirement.execute(|| commit_retention_writes(child, &repository_root, &writes))
            },
        }
    }
}

impl Drop for PreparedRetentionRefTransaction {
    fn drop(&mut self) {
        if let RetentionRefWriter::Started { child, .. } = &mut self.writer {
            // Invalidation discards a started transaction with no queued ref commands.
            child.stop();
        }
    }
}

/// Finish the prestarted Git transaction; an empty set commits without touching any ref locks.
fn commit_retention_writes(
    mut child: ChildProcess,
    repository_root: &Path,
    writes: &[RetentionRefMutation],
) -> Result<(), GitError> {
    let mut input = String::new();
    for write in writes {
        write.encode(&mut input);
    }
    input.push_str("commit\n");
    child.begin_request();
    let output = command::child_reply(child, input.as_bytes()).map_err(GitError::Io)?;
    error::ref_write_result(repository_root, &output)
}

/// Retire private references without resolving any object.
pub(crate) fn delete_reservation_retention_refs(
    repository_root: &Path,
    deletions: &[ReservationId],
) -> Result<(), GitError> {
    let input = deletions.iter().fold(String::new(), |mut input, id| {
        let _ = writeln!(input, "delete {}", reservation_retention_ref_name(*id));
        input
    });
    if input.is_empty() {
        return Ok(());
    }
    apply_transaction(repository_root, &input)
}

/// Apply one transaction containing only retention-ref writes and deletions.
fn apply_transaction(repository_root: &Path, input: &str) -> Result<(), GitError> {
    apply_transaction_with_policy(
        repository_root,
        input,
        GitHookExecutionPolicy::SuppressedForRetentionRef,
    )
}

fn apply_transaction_with_policy(
    repository_root: &Path,
    input: &str,
    policy: GitHookExecutionPolicy,
) -> Result<(), GitError> {
    let arguments = [GIT_UPDATE_REF_COMMAND.to_owned(), GIT_STDIN_ARG.to_owned()];
    let output =
        command::query_with_policy_and_input(repository_root, &arguments, policy, input.as_bytes())
            .map_err(GitError::Io)?;
    error::ref_write_result(repository_root, &output)
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::fs;
    use std::thread;
    use std::time::Duration;
    use std::time::Instant;

    use super::PreparedRetentionRefTransaction;
    use super::ReservationRetentionRefRepair;
    use super::reservation_retention_ref_name;
    use crate::fixtures::FixtureCommand;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::OperationObjectReader;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::git::timing::GitWork;
    use crate::git::timing::LAST_EXIT;
    use crate::ids::ReservationId;

    #[test]
    fn retention_start_failure_names_the_command() -> FixtureResult {
        let error =
            super::PreparedRetentionRefTransaction::check_start("git update-ref at /repo", "bad\n")
                .err()
                .ok_or("expected a refused start")?;
        assert_eq!(
            error.to_string(),
            "git update-ref at /repo failed: retention transaction did not acknowledge start: \"bad\\n\""
        );
        Ok(())
    }

    #[test]
    fn retention_writer_starts_without_locking_refs_or_publishing_before_commit() -> FixtureResult {
        const CHILD: &str = "CARGO_BERTH_TEST_PREPARED_RETENTION_WRITER";
        const TEST: &str = "git::refs::tests::retention_writer_starts_without_locking_refs_or_publishing_before_commit";
        if std::env::var_os(CHILD).is_none() {
            let trace = tempfile::tempdir()?;
            let output = FixtureCommand::new(std::env::current_exe()?)
                .args(["--exact", TEST, "--nocapture"])
                .env(CHILD, "1")
                .env("GIT_TRACE2_EVENT", trace.path().join("git.json"))
                .bounded_output()?;
            assert!(output.status.success(), "{output:?}");
            return Ok(());
        }
        let fixture = PatchEquivalenceFixture::new()?;
        let id = ReservationId::new();
        let objects = OperationObjectReader::new(fixture.root());
        let prepare = || {
            PreparedRetentionRefTransaction::prepare(
                fixture.root(),
                &objects,
                &[ReservationRetentionRefRepair::new(
                    id,
                    fixture.phase_start_head.clone(),
                )],
                &[],
            )
        };
        let transaction = prepare()?;
        let trace = fs::read_to_string(std::env::var_os("GIT_TRACE2_EVENT").ok_or("trace path")?)?;
        assert!(
            trace.lines().any(|line| {
                let event: serde_json::Value = serde_json::from_str(line).expect("Git trace event");
                event["event"] == "start"
                    && event["argv"]
                        .as_array()
                        .is_some_and(|args| args.iter().any(|arg| arg == "update-ref"))
            }),
            "the retention command must have started during preparation: {trace}"
        );
        let reference = reservation_retention_ref_name(id);
        let path = fixture.root().join(".git").join(&reference);
        assert!(!path.exists(), "preparation must not publish the ref");
        // Another writer can change the same ref: preparation holds no ref lock.
        super::write_reservation_retention_ref(fixture.root(), id, &fixture.phase_start_head)?;
        drop(transaction);
        assert_eq!(
            fs::read_to_string(&path)?.trim(),
            fixture.phase_start_head.to_string()
        );
        fixture.git(&["update-ref", "-d", &reference])?;
        drop(prepare()?);
        assert!(
            !path.exists(),
            "discarding preparation must not publish the ref"
        );
        let transaction = prepare()?;
        let idle_start = Instant::now();
        thread::sleep(Duration::from_millis(2));
        let idle = idle_start.elapsed();
        transaction.commit()?;
        let (lifetime, work) = LAST_EXIT.get();
        let GitWork::InRequest { total, .. } = work else {
            return Err("the commit request must stay open until update-ref exits".into());
        };
        let elapsed = work.elapsed(lifetime);
        assert!(total > Duration::ZERO, "the start request must count");
        assert!(elapsed > total, "the commit request must count");
        assert!(lifetime - elapsed >= idle, "the idle time must not count");
        assert_eq!(
            fs::read_to_string(path)?.trim(),
            fixture.phase_start_head.to_string()
        );
        Ok(())
    }

    #[test]
    fn prepared_retention_writes_outlive_the_object_reader_and_omit_missing_tips() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        let available = ReservationId::new();
        let missing = ReservationId::new();
        let retired = ReservationId::new();
        super::write_reservation_retention_ref(fixture.root(), retired, &fixture.phase_start_head)?;
        let objects = OperationObjectReader::new(fixture.root());
        let transaction = PreparedRetentionRefTransaction::prepare(
            fixture.root(),
            &objects,
            &[
                ReservationRetentionRefRepair::new(available, fixture.phase_start_head.clone()),
                ReservationRetentionRefRepair::new(missing, UNAVAILABLE_OBJECT_ID.parse()?),
            ],
            &[retired],
        )?;
        drop(objects);
        transaction.commit()?;
        let path = |id| {
            fixture
                .root()
                .join(".git")
                .join(reservation_retention_ref_name(id))
        };
        assert_eq!(
            fs::read_to_string(path(available))?.trim(),
            &fixture.phase_start_head.to_string()
        );
        assert!(!path(missing).exists());
        assert!(!path(retired).exists());
        Ok(())
    }

    #[test]
    fn retention_commit_skips_satisfied_repairs_and_absent_deletions_without_their_locks()
    -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let protected = ReservationId::new();
        let retired = ReservationId::new();
        super::write_reservation_retention_ref(
            fixture.root(),
            protected,
            &fixture.phase_start_head,
        )?;
        let objects = OperationObjectReader::new(fixture.root());
        let transaction = PreparedRetentionRefTransaction::prepare(
            fixture.root(),
            &objects,
            &[ReservationRetentionRefRepair::new(
                protected,
                fixture.phase_start_head.clone(),
            )],
            &[retired],
        )?;
        let lock_path = |id| {
            fixture
                .root()
                .join(".git")
                .join(format!("{}.lock", reservation_retention_ref_name(id)))
        };
        fs::write(lock_path(protected), b"another writer\n")?;
        fs::write(lock_path(retired), b"another deletion\n")?;
        transaction.commit()?;
        assert_eq!(fs::read(lock_path(protected))?, b"another writer\n");
        assert_eq!(fs::read(lock_path(retired))?, b"another deletion\n");
        assert_eq!(
            fs::read_to_string(
                fixture
                    .root()
                    .join(".git")
                    .join(reservation_retention_ref_name(protected))
            )?
            .trim(),
            fixture.phase_start_head.to_string()
        );
        assert!(
            !fixture
                .root()
                .join(".git")
                .join(reservation_retention_ref_name(retired))
                .exists()
        );
        Ok(())
    }

    #[test]
    fn retention_commit_rechecks_refs_changed_after_preparation() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let protected = ReservationId::new();
        let retired = ReservationId::new();
        super::write_reservation_retention_ref(
            fixture.root(),
            protected,
            &fixture.phase_start_head,
        )?;
        fixture.git(&["pack-refs", "--all"])?;
        let objects = OperationObjectReader::new(fixture.root());
        let transaction = PreparedRetentionRefTransaction::prepare(
            fixture.root(),
            &objects,
            &[ReservationRetentionRefRepair::new(
                protected,
                fixture.phase_start_head.clone(),
            )],
            &[retired],
        )?;
        fixture.write("new.txt", "later contribution\n")?;
        let later = fixture.commit("later contribution")?;
        super::write_reservation_retention_ref(fixture.root(), protected, &later)?;
        super::write_reservation_retention_ref(fixture.root(), retired, &later)?;
        fixture.git(&["pack-refs", "--all"])?;
        transaction.commit()?;
        assert!(matches!(
            super::reference_lookup(fixture.root(), &reservation_retention_ref_name(protected))?,
            super::ReferenceLookup::Present(tip) if tip == fixture.phase_start_head
        ));
        assert!(matches!(
            super::reference_lookup(fixture.root(), &reservation_retention_ref_name(retired))?,
            super::ReferenceLookup::Missing
        ));
        Ok(())
    }

    #[test]
    fn retention_commit_repairs_packed_refs_replaced_without_an_mtime_change() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let protected = ReservationId::new();
        let reference = reservation_retention_ref_name(protected);
        super::write_reservation_retention_ref(
            fixture.root(),
            protected,
            &fixture.phase_start_head,
        )?;
        fixture.git(&["pack-refs", "--all"])?;
        let objects = OperationObjectReader::new(fixture.root());
        let transaction = PreparedRetentionRefTransaction::prepare(
            fixture.root(),
            &objects,
            &[ReservationRetentionRefRepair::new(
                protected,
                fixture.phase_start_head.clone(),
            )],
            &[],
        )?;
        let super::RetentionRefWriter::Started { reader, writes, .. } = &transaction.writer else {
            return Err("expected a prestarted retention writer".into());
        };
        assert!(
            matches!(reader.required_writes(writes)?, super::RepositoryRead::InProcess(required) if required.is_empty())
        );
        fixture.write("later.txt", "later contribution\n")?;
        let later = fixture.commit("later contribution")?;
        let packed = fixture.root().join(".git/packed-refs");
        let modified = fs::metadata(&packed)?.modified()?;
        let replacement = packed.with_extension("replacement");
        fs::write(
            &replacement,
            fs::read_to_string(&packed)?.replace(
                &format!("{} {reference}", fixture.phase_start_head),
                &format!("{later} {reference}"),
            ),
        )?;
        fs::File::options()
            .write(true)
            .open(&replacement)?
            .set_times(fs::FileTimes::new().set_modified(modified))?;
        fs::rename(replacement, &packed)?;
        assert_eq!(fs::metadata(&packed)?.modified()?, modified);
        assert_eq!(
            super::reference_lookup(fixture.root(), &reference)?,
            super::ReferenceLookup::Present(later)
        );
        transaction.commit()?;
        assert_eq!(
            super::reference_lookup(fixture.root(), &reference)?,
            super::ReferenceLookup::Present(fixture.phase_start_head)
        );
        Ok(())
    }

    #[test]
    fn the_removal_of_a_kept_ref_keeps_the_branch_that_the_ref_names() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let id = ReservationId::new();
        let reference = super::kept_work_ref_name(id);
        let branch = "refs/heads/kept";
        let tip = &fixture.phase_start_head;
        fixture.git(&["update-ref", branch, &tip.to_string()])?;
        fixture.git(&["symbolic-ref", &reference, branch])?;

        super::delete_kept_work_ref(fixture.root(), id, tip)?;

        let git_directory = fixture.root().join(".git");
        assert!(!git_directory.join(reference).exists());
        assert_eq!(
            fs::read_to_string(git_directory.join(branch))?.trim(),
            tip.to_string()
        );
        Ok(())
    }

    #[test]
    fn retention_commit_keeps_symbolic_ref_dereferencing_with_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let protected = ReservationId::new();
        let reference = reservation_retention_ref_name(protected);
        fixture.write("new.txt", "later contribution\n")?;
        let later = fixture.commit("later contribution")?;
        fixture.git(&["update-ref", "refs/heads/retained", &later.to_string()])?;
        fixture.git(&["symbolic-ref", &reference, "refs/heads/retained"])?;
        let objects = OperationObjectReader::new(fixture.root());
        PreparedRetentionRefTransaction::prepare(
            fixture.root(),
            &objects,
            &[ReservationRetentionRefRepair::new(
                protected,
                fixture.phase_start_head.clone(),
            )],
            &[],
        )?
        .commit()?;
        assert_eq!(
            fs::read_to_string(fixture.root().join(".git").join(reference))?,
            "ref: refs/heads/retained\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.root().join(".git/refs/heads/retained"))?.trim(),
            fixture.phase_start_head.to_string()
        );
        Ok(())
    }
}
