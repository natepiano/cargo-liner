//! Enrollment of existing work into the shared reservation journal.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::Display;
use std::path::Path;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::WorktreeRegistry;
use super::constants::ENROLLMENT_SEQUENCE_REASON;
use super::constants::MERGE_BASE_NO_COMMON_ANCESTOR_EXIT_CODE;
use super::liveness::WorktreeEnrollmentCandidate;
use crate::answer::AuthorizedOverlap;
use crate::answer::AuthorizedOverlapSet;
use crate::answer::ConflictAuthorization;
use crate::coordination_identity;
use crate::coordination_identity::CoordinationIdentityProvenance;
use crate::drift;
use crate::drift::WorkingTreeFingerprint;
use crate::git;
use crate::git::GitError;
use crate::git::GitReply;
use crate::git::HeadAttachment;
use crate::git::RepositorySnapshot;
use crate::git::UNUSED_ENTRY_REMOVAL_ADVICE;
use crate::git::WorktreeOperation;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimAppend;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::ClaimSource;
use crate::ledger::ClaimTarget;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::Ledger;
use crate::ledger::LedgerError;
use crate::ledger::LedgerTransactionError;
use crate::ledger::LedgerTransactionOutcome;
use crate::ledger::ReservationPurpose;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ScopeKind;
use crate::ledger::TargetSelectionRequest;
use crate::ledger::TransactionValidation;
use crate::ledger::WorktreeContext;
use crate::reservation::ActingHeadContainment;
use crate::reservation::ReservationFacts;
use crate::reservation::RetainedReservationSet;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::PathCase;

/// Reservations acquired and unresolved ordering decisions discovered by initialization.
#[derive(Clone, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct WorktreeEnrollmentReport {
    /// Worktrees that acquired their first reservation in this invocation.
    pub(crate) enrolled: Vec<EnrolledWorktree>,
    /// Enrollment deferrals still awaiting an explicit sequence decision.
    pub(crate) overlaps: Vec<EnrollmentOverlap>,
    /// Candidates whose enrollment could not be completed.
    pub(crate) failures: Vec<WorktreeEnrollmentFailure>,
}

impl WorktreeEnrollmentReport {
    /// Return true if the reservation limit blocked any worktree.
    pub(crate) fn reservation_limit_reached(&self) -> bool {
        self.failures.iter().any(|failure| {
            failure.reason == WorktreeEnrollmentFailureReason::ReservationLimitReached
        })
    }

    /// Return true if a failure already explains this worktree root.
    fn has_failure(&self, root: &Path) -> bool {
        self.failures
            .iter()
            .any(|failure| failure.worktree_root == root)
    }
}

/// A worktree's first reservation, protecting its complete current footprint.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct EnrolledWorktree {
    /// The newly acquired reservation.
    pub(crate) reservation_id: ReservationId,
    /// The checkout containing the work.
    pub(crate) worktree_root:  PathBuf,
    /// The branch name, or a description of the detached HEAD.
    pub(crate) branch:         String,
}

/// One unresolved pair created by enrollment, including either ordering command.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct EnrollmentOverlap {
    /// One endpoint of the pending pair.
    pub(crate) first_reservation_id:  ReservationId,
    /// The other endpoint of the pending pair.
    pub(crate) second_reservation_id: ReservationId,
    /// Paths for which an ordering decision is still required.
    pub(crate) shared_scopes:         ReservationScopeSet,
    /// Ready-to-run sequence commands, one for each order.
    pub(crate) sequence_commands:     [String; 2],
}

/// Why a registered checkout could not be enrolled.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorktreeEnrollmentFailureReason {
    /// A merge, rebase, cherry-pick, or revert is underway.
    OperationInProgress,
    /// HEAD and the selected integration target have no resolvable common ancestor.
    NoMergeBase,
    /// A repository observation or publication failed.
    GitFailure,
    /// Git retains a registration whose checkout cannot be used.
    Unavailable,
    /// The complete claim exceeds the journal's single-record limit.
    RecordTooLarge,
    /// The repository has reached its limit of live reservations.
    ReservationLimitReached,
}

impl WorktreeEnrollmentFailureReason {
    /// The stable failure label shared by text and structured reports.
    pub(crate) const fn as_str(&self) -> &'static str {
        match self {
            Self::OperationInProgress => "operation_in_progress",
            Self::NoMergeBase => "no_merge_base",
            Self::GitFailure => "git_failure",
            Self::Unavailable => "unavailable",
            Self::RecordTooLarge => "record_too_large",
            Self::ReservationLimitReached => "reservation_limit_reached",
        }
    }
}

/// A failure confined to one candidate; other worktrees continue enrollment.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct WorktreeEnrollmentFailure {
    /// The registered checkout that could not be enrolled.
    pub(crate) worktree_root: PathBuf,
    /// The semantic failure category.
    pub(crate) reason:        WorktreeEnrollmentFailureReason,
    /// Details explaining the failed observation or append.
    pub(crate) diagnostic:    String,
}

/// The complete work observed before any enrollment transaction takes its lock.
struct EnrollmentFootprint {
    context:       WorktreeContext,
    worktree_id:   WorktreeId,
    head:          GitObjectId,
    trunk:         GitObjectId,
    target:        ClaimTarget,
    merge_base:    GitObjectId,
    head_snapshot: ClaimHeadSnapshot,
    branch:        String,
    scopes:        ReservationScopeSet,
    working_tree:  WorkingTreeFingerprint,
}

impl EnrollmentFootprint {
    fn marker_failure(
        &self,
        error: &LedgerError,
        run: CoordinationRunId,
        reservation_id: ReservationId,
    ) -> WorktreeEnrollmentFailure {
        let (scope, _) = self.scopes.first_and_rest();
        let argument = coordination_identity::shell_quote(&format!("file:{}", scope.path.as_str()));
        let diagnostic = format!(
            "Cannot publish the run marker. {error}. The claim remains active. \
             In this checkout, run `CARGO_BERTH_RUN={run} cargo-berth check \
             --reservation {reservation_id} {argument} --json`. Then run `cargo-berth board --json`."
        );
        failure(
            self.context.repository_root(),
            WorktreeEnrollmentFailureReason::GitFailure,
            diagnostic,
        )
    }

    fn containment(
        &self,
        reservations: &ReservationFacts,
        repository_trunk: &IntegrationTarget,
    ) -> ActingHeadContainment {
        ActingHeadContainment::observe_at_head(
            reservations,
            &RepositorySnapshot::new(self.context.clone()),
            &self.context,
            self.worktree_id,
            &self.target.target,
            repository_trunk,
            &self.head,
        )
    }
}

/// Claim history permanently excludes a worktree from automatic acquisition.
#[derive(Clone, Copy)]
enum ReservationHistory {
    NeverReserved,
    AlreadyReserved,
}

/// A successful observation may establish that a checkout has nothing to protect.
enum FootprintObservation {
    Empty,
    Work(Box<EnrollmentFootprint>),
}

/// The selected integration branch and its commit for one footprint read.
struct FootprintTarget {
    selection: ClaimTarget,
    commit:    GitObjectId,
}

/// Reasons the locked transaction did not append a claim.
enum EnrollmentRejection {
    ReservationLimitReached(u32),
    AlreadyReserved,
    InvalidReplay(String),
}

impl EnrollmentRejection {
    fn into_outcome(self, root: &Path) -> Result<EnrollmentOutcome, WorktreeEnrollmentFailure> {
        match self {
            Self::AlreadyReserved => Ok(EnrollmentOutcome::AlreadyReserved),
            Self::InvalidReplay(error) => Err(failure(
                root,
                WorktreeEnrollmentFailureReason::GitFailure,
                error,
            )),
            Self::ReservationLimitReached(maximum) => Err(failure(
                root,
                WorktreeEnrollmentFailureReason::ReservationLimitReached,
                format!("The repository has reached its limit of {maximum} live reservations."),
            )),
        }
    }
}

/// Paths both worktrees would still contribute to one another's current HEAD.
struct MutualWorkRemainder<'paths> {
    candidate_paths: &'paths [ReservationScopePath],
    holder_paths:    &'paths [ReservationScopePath],
}

impl MutualWorkRemainder<'_> {
    fn contains(&self, scope: &ReservationScope, path_case: PathCase) -> bool {
        [self.candidate_paths, self.holder_paths]
            .iter()
            .all(|paths| {
                paths.iter().any(|path| {
                    scope.overlaps(
                        &ReservationScope {
                            path: path.clone(),
                            kind: ScopeKind::File,
                        },
                        path_case,
                    )
                })
            })
    }
}

/// A history race is an ordinary skip, distinct from a committed acquisition.
enum EnrollmentOutcome {
    AlreadyReserved,
    Enrolled(EnrolledWorktree),
}

/// Enroll never-reserved registered worktrees after configuration and hook installation.
pub(crate) fn enroll_worktrees(
    snapshot: &RepositorySnapshot,
    repository_trunk: &IntegrationTarget,
    maximum_reservations: u32,
) -> Result<WorktreeEnrollmentReport, LedgerError> {
    let context = snapshot.context();
    let ledger = Ledger::open_from_discovered_worktree(context)?;
    let events = ledger.read_validated_journal()?.into_coordination_events();
    let mut report = WorktreeEnrollmentReport::default();
    let registry = match WorktreeRegistry::read(snapshot) {
        Ok(registry) => registry,
        Err(error) => {
            report.failures.push(failure(
                context.repository_root(),
                WorktreeEnrollmentFailureReason::GitFailure,
                EnrollmentRead::Registry.diagnostic(&error),
            ));
            report.overlaps = unresolved_enrollment_overlaps(&events);
            return Ok(report);
        },
    };
    report.failures = refused_entry_failures(context.common_git_directory());
    let path_case = PathCase::read(context.common_git_directory()).map_err(LedgerError::Io)?;
    let mut footprints = Vec::new();
    for candidate in registry.enrollment_candidates() {
        match candidate {
            WorktreeEnrollmentCandidate::Unavailable { root } if report.has_failure(&root) => {},
            WorktreeEnrollmentCandidate::Unavailable { root } => {
                report.failures.push(failure(
                    &root,
                    WorktreeEnrollmentFailureReason::Unavailable,
                    "registered worktree is prunable or its checkout is unavailable".to_owned(),
                ));
            },
            WorktreeEnrollmentCandidate::Eligible(candidate_context) => {
                let identity = match ledger::worktree_identity(&candidate_context) {
                    Ok(identity) => identity,
                    Err(error) => {
                        report.failures.push(failure(
                            candidate_context.repository_root(),
                            WorktreeEnrollmentFailureReason::Unavailable,
                            error.to_string(),
                        ));
                        continue;
                    },
                };
                let history = reservation_history(&events, identity.id);
                match observe_footprint(candidate_context, identity.id, repository_trunk, path_case)
                {
                    Ok(FootprintObservation::Work(footprint)) => footprints.push(*footprint),
                    Err(error) if matches!(history, ReservationHistory::NeverReserved) => {
                        report.failures.push(error);
                    },
                    Ok(FootprintObservation::Empty) | Err(_) => {},
                }
            },
        }
    }
    let candidates = footprints
        .iter()
        .filter(|candidate| {
            matches!(
                reservation_history(&events, candidate.worktree_id),
                ReservationHistory::NeverReserved
            )
        })
        .collect::<Vec<_>>();
    let comparisons = EnrollmentComparisons::observe(&footprints, &candidates);
    for candidate in candidates {
        let remainders = match comparisons.mutual_remainders(candidate, &footprints) {
            Ok(remainders) => remainders,
            Err(error) => {
                report.failures.push(error);
                continue;
            },
        };
        match enroll_candidate(
            &ledger,
            candidate,
            &remainders,
            path_case,
            repository_trunk,
            maximum_reservations,
        ) {
            Ok(EnrollmentOutcome::Enrolled(enrolled)) => report.enrolled.push(enrolled),
            Ok(EnrollmentOutcome::AlreadyReserved) => {},
            Err(error) => report.failures.push(error),
        }
    }
    report.overlaps = unresolved_enrollment_overlaps(
        &ledger.read_validated_journal()?.into_coordination_events(),
    );
    Ok(report)
}

/// Report each folder from `RegistrationDirectories::refused_entries`. An entry with an unreadable
/// `gitdir` file has no worktree root to report.
fn refused_entry_failures(common: &Path) -> Vec<WorktreeEnrollmentFailure> {
    git::registration_directory(common, &mut Vec::new())
        .refused_entries()
        .map(|(root, directory)| {
            failure(
                root,
                WorktreeEnrollmentFailureReason::Unavailable,
                format!(
                    "The worktree entry {} has a name that is not valid in a Git reference. \
                     While this folder exists, each command that reads the worktree list starts \
                     at least one more Git command. {UNUSED_ENTRY_REMOVAL_ADVICE}",
                    directory.display()
                ),
            )
        })
        .collect()
}

fn reservation_history(events: &[JournalEvent], worktree_id: WorktreeId) -> ReservationHistory {
    if events.iter().any(|event| {
        event.actor.worktree == worktree_id
            && matches!(event.operation, JournalOperation::Claim { .. })
    }) {
        ReservationHistory::AlreadyReserved
    } else {
        ReservationHistory::NeverReserved
    }
}

fn observe_footprint(
    context: WorktreeContext,
    worktree_id: WorktreeId,
    repository_trunk: &IntegrationTarget,
    path_case: PathCase,
) -> Result<FootprintObservation, WorktreeEnrollmentFailure> {
    let snapshot = git::RepositorySnapshot::new(context.clone());
    let root = snapshot.repository_root();
    let head = snapshot
        .head_object_id()
        .cloned()
        .map_err(|error| resolution_failure(root, "HEAD", &error))?;
    let attachment = snapshot.head_attachment().cloned().map_err(|error| {
        failure(
            root,
            WorktreeEnrollmentFailureReason::GitFailure,
            EnrollmentRead::Attachment.diagnostic(&error),
        )
    })?;
    let (target, trunk) = read_enrollment_target(&snapshot, &attachment, repository_trunk)?;
    observe_target_footprint(
        &snapshot,
        context,
        worktree_id,
        head,
        attachment,
        FootprintTarget {
            selection: target,
            commit:    trunk,
        },
        path_case,
    )
}

/// Reject intermediate Git state before reading the candidate's footprint.
fn check_enrollment_operation(context: &WorktreeContext) -> Result<(), WorktreeEnrollmentFailure> {
    let label = match WorktreeOperation::observe(context.administrative_directory()) {
        WorktreeOperation::Idle => return Ok(()),
        WorktreeOperation::Rebase => "a rebase",
        WorktreeOperation::Merge => "a merge",
        WorktreeOperation::CherryPick => "a cherry-pick",
        WorktreeOperation::Revert => "a revert",
    };
    Err(failure(
        context.repository_root(),
        WorktreeEnrollmentFailureReason::OperationInProgress,
        format!("{label} is in progress"),
    ))
}

fn observe_target_footprint(
    repository: &RepositorySnapshot,
    context: WorktreeContext,
    worktree_id: WorktreeId,
    head: GitObjectId,
    attachment: HeadAttachment,
    footprint_target: FootprintTarget,
    path_case: PathCase,
) -> Result<FootprintObservation, WorktreeEnrollmentFailure> {
    let root = context.repository_root();
    let FootprintTarget {
        selection: target,
        commit: trunk,
    } = footprint_target;
    check_enrollment_operation(&context)?;
    let merge_base = observe_merge_base(root, &trunk, &head)?;
    let committed = if merge_base == head {
        Vec::new()
    } else {
        git::EnrollmentMerges::new(root)
            .paths(&trunk, &head)
            .map_err(|error| {
                failure(
                    root,
                    WorktreeEnrollmentFailureReason::GitFailure,
                    comparison_diagnostic(&trunk, &head, &error),
                )
            })?
    };
    let working_tree =
        drift::observe_merge_working_tree(repository, root, &trunk).map_err(|error| {
            failure(
                root,
                WorktreeEnrollmentFailureReason::GitFailure,
                EnrollmentRead::Status.diagnostic(&error),
            )
        })?;
    let paths = committed
        .into_iter()
        .chain(working_tree.uncommitted_paths().cloned())
        .collect();
    let Ok(scopes) = DeclaredReservationScopeSet::from_file_paths(paths) else {
        return Ok(FootprintObservation::Empty);
    };
    let scopes = scopes.into_exact_file_antichain(path_case);
    let (head_snapshot, branch) = match attachment {
        HeadAttachment::Branch { full_ref } => {
            let branch = full_ref.to_string();
            (
                ClaimHeadSnapshot::Branch {
                    full_ref,
                    head: head.clone().into(),
                },
                branch,
            )
        },
        HeadAttachment::Detached => (
            ClaimHeadSnapshot::Detached {
                head: head.clone().into(),
            },
            format!("detached at {head}"),
        ),
    };
    Ok(FootprintObservation::Work(Box::new(EnrollmentFootprint {
        context,
        worktree_id,
        head,
        trunk,
        target,
        merge_base,
        head_snapshot,
        branch,
        scopes,
        working_tree,
    })))
}

/// The result of observing the integration checkout for a cover.
pub(crate) enum CoverObservation {
    /// The checkout has no paths to cover at this commit.
    Empty(GitObjectId),
    /// The checkout has paths to protect with a cover reservation.
    Claim(Box<JournalOperation>),
}

/// Observe the integration checkout and prepare a cover for any work it contains.
pub(crate) fn cover_claim(
    context: WorktreeContext,
    worktree_id: WorktreeId,
    covered_branch: IntegrationTarget,
    target: ClaimTarget,
    target_commit: GitObjectId,
    path_case: PathCase,
) -> Result<CoverObservation, WorktreeEnrollmentFailure> {
    let snapshot = git::RepositorySnapshot::new(context.clone());
    let root = snapshot.repository_root().to_path_buf();
    let head = snapshot
        .head_object_id()
        .cloned()
        .map_err(|error| resolution_failure(&root, "HEAD", &error))?;
    let attachment = snapshot.head_attachment().cloned().map_err(|error| {
        failure(
            &root,
            WorktreeEnrollmentFailureReason::GitFailure,
            error.to_string(),
        )
    })?;
    if !matches!(&attachment, HeadAttachment::Branch { full_ref } if full_ref == covered_branch.reference())
    {
        return Err(failure(
            &root,
            WorktreeEnrollmentFailureReason::Unavailable,
            format!("checkout no longer holds {}", covered_branch.reference()),
        ));
    }
    let FootprintObservation::Work(footprint) = observe_target_footprint(
        &snapshot,
        context,
        worktree_id,
        head.clone(),
        attachment,
        FootprintTarget {
            selection: target,
            commit:    target_commit,
        },
        path_case,
    )?
    else {
        return Ok(CoverObservation::Empty(head));
    };
    let worktree_root: CanonicalWorktreeRoot = footprint
        .context
        .repository_root()
        .to_str()
        .ok_or_else(|| {
            failure(
                &root,
                WorktreeEnrollmentFailureReason::GitFailure,
                "worktree root is not UTF-8".to_owned(),
            )
        })?
        .parse()
        .map_err(|error| {
            failure(
                &root,
                WorktreeEnrollmentFailureReason::GitFailure,
                format!("worktree root: {error}"),
            )
        })?;
    let purpose = ReservationPurpose::Explained(
        format!("Cover integration branch {}", covered_branch.short_name())
            .parse()
            .map_err(|error| {
                failure(
                    &root,
                    WorktreeEnrollmentFailureReason::GitFailure,
                    format!("cover purpose: {error}"),
                )
            })?,
    );
    Ok(CoverObservation::Claim(Box::new(JournalOperation::Claim {
        reservation_id: ReservationId::new(),
        scopes: footprint.scopes.clone(),
        source: ClaimSource::Cover { covered_branch },
        purpose,
        trunk_at_claim: footprint.trunk.clone().into(),
        target: Some(Box::new(footprint.target.clone())),
        head_snapshot: footprint.head_snapshot.clone(),
        phase_start_head: footprint.merge_base.clone().into(),
        worktree_root,
        worktree_administrative_locator: footprint.context.administrative_locator().clone(),
        authorization: Box::new(ConflictAuthorization::NoConflict),
        coordination_identity_provenance: CoordinationIdentityProvenance::NotPresented,
    })))
}

fn read_enrollment_target(
    repository: &RepositorySnapshot,
    attachment: &HeadAttachment,
    repository_trunk: &IntegrationTarget,
) -> Result<(ClaimTarget, GitObjectId), WorktreeEnrollmentFailure> {
    let context = repository.context();
    let root = repository.repository_root();
    let objects = repository.object_reader();
    let claimant_branch = match attachment {
        HeadAttachment::Branch { full_ref } => Some(full_ref),
        HeadAttachment::Detached => None,
    };
    let git_failure = |diagnostic| {
        failure(
            root,
            WorktreeEnrollmentFailureReason::GitFailure,
            diagnostic,
        )
    };
    let target = ledger::resolve_claim_target(
        context.common_git_directory(),
        claimant_branch,
        TargetSelectionRequest::AutomaticAcquisition,
        repository_trunk,
        |target| git::branch_object_id(&objects, target.short_name()).is_ok(),
    )
    .map_err(|error| git_failure(error.message()))?;
    let commit = git::branch_object_id(&objects, target.target.short_name())
        .map_err(|error| resolution_failure(root, target.target.short_name(), &error))?;
    Ok((target, commit))
}

fn resolution_failure(root: &Path, reference: &str, error: &GitError) -> WorktreeEnrollmentFailure {
    let reason = match error {
        GitError::CommandFailed { .. } => WorktreeEnrollmentFailureReason::NoMergeBase,
        _ => WorktreeEnrollmentFailureReason::GitFailure,
    };
    failure(
        root,
        reason,
        format!("Cannot resolve {reference} for enrollment: {error}"),
    )
}

enum EnrollmentRead {
    Registry,
    Attachment,
    Status,
}

impl EnrollmentRead {
    fn diagnostic(self, error: &dyn Display) -> String {
        let subject = match self {
            Self::Registry => "the registered worktrees",
            Self::Attachment => "the HEAD attachment",
            Self::Status => "the working tree status",
        };
        format!("Cannot read {subject}: {error}")
    }
}

fn comparison_diagnostic(first: &GitObjectId, second: &GitObjectId, error: &dyn Display) -> String {
    format!("Cannot compare {first} and {second}: {error}")
}

fn merge_base_diagnostic(trunk: &GitObjectId, head: &GitObjectId, error: &dyn Display) -> String {
    format!("Cannot find the merge base of {trunk} and {head}: {error}")
}

fn observe_merge_base(
    root: &Path,
    trunk: &GitObjectId,
    head: &GitObjectId,
) -> Result<GitObjectId, WorktreeEnrollmentFailure> {
    // A commit is its own merge base.
    if trunk == head {
        return Ok(trunk.clone());
    }
    let reply = git::query(root, ["merge-base", &trunk.to_string(), &head.to_string()]).map_err(
        |error| {
            failure(
                root,
                WorktreeEnrollmentFailureReason::GitFailure,
                merge_base_diagnostic(trunk, head, &error),
            )
        },
    )?;
    enrollment_merge_base(root, trunk, head, reply)
}

fn enrollment_merge_base(
    root: &Path,
    trunk: &GitObjectId,
    head: &GitObjectId,
    reply: GitReply,
) -> Result<GitObjectId, WorktreeEnrollmentFailure> {
    let GitReply { source, output } = reply;
    if output.status.success() {
        return String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .map_err(|error| {
                failure(
                    root,
                    WorktreeEnrollmentFailureReason::GitFailure,
                    merge_base_diagnostic(trunk, head, &format_args!("{source}: {error}")),
                )
            });
    }
    let reason = if output.status.code() == Some(MERGE_BASE_NO_COMMON_ANCESTOR_EXIT_CODE) {
        WorktreeEnrollmentFailureReason::NoMergeBase
    } else {
        WorktreeEnrollmentFailureReason::GitFailure
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = match stderr.trim() {
        "" if reason == WorktreeEnrollmentFailureReason::NoMergeBase => {
            "no common ancestor".to_owned()
        },
        "" => format!("command failed with {}", output.status),
        message => git::bounded_git_stderr(message).into_owned(),
    };
    Err(failure(
        root,
        reason,
        merge_base_diagnostic(trunk, head, &format_args!("{source}: {detail}")),
    ))
}

fn failure(
    root: &Path,
    reason: WorktreeEnrollmentFailureReason,
    diagnostic: String,
) -> WorktreeEnrollmentFailure {
    WorktreeEnrollmentFailure {
        worktree_root: root.to_path_buf(),
        reason,
        diagnostic,
    }
}

type RemainingWork = Result<Vec<ReservationScopePath>, WorktreeEnrollmentFailure>;

/// Keep the paths for each direction. Release each checkout's Git child before opening the next.
struct EnrollmentComparisons {
    paths: HashMap<(WorktreeId, GitObjectId), RemainingWork>,
}

impl EnrollmentComparisons {
    fn observe(footprints: &[EnrollmentFootprint], candidates: &[&EnrollmentFootprint]) -> Self {
        let pending = candidates
            .iter()
            .map(|candidate| candidate.worktree_id)
            .collect::<HashSet<_>>();
        let mut paths = HashMap::new();
        if pending.is_empty() {
            return Self { paths };
        }
        for worktree in footprints {
            let root = worktree.context.repository_root();
            let mut merges = git::EnrollmentMerges::new(root);
            for other in footprints {
                if worktree.worktree_id == other.worktree_id
                    || !(pending.contains(&worktree.worktree_id)
                        || pending.contains(&other.worktree_id))
                {
                    continue;
                }
                paths
                    .entry((worktree.worktree_id, other.head.clone()))
                    .or_insert_with(|| {
                        let mut remaining =
                            merges.paths(&other.head, &worktree.head).map_err(|error| {
                                failure(
                                    root,
                                    WorktreeEnrollmentFailureReason::GitFailure,
                                    comparison_diagnostic(&other.head, &worktree.head, &error),
                                )
                            })?;
                        remaining.extend(worktree.working_tree.uncommitted_paths().cloned());
                        Ok(remaining)
                    });
            }
        }
        Self { paths }
    }

    fn mutual_remainders(
        &self,
        candidate: &EnrollmentFootprint,
        footprints: &[EnrollmentFootprint],
    ) -> Result<HashMap<WorktreeId, MutualWorkRemainder<'_>>, WorktreeEnrollmentFailure> {
        let mut remainders = HashMap::new();
        for holder in footprints {
            if holder.worktree_id == candidate.worktree_id {
                continue;
            }
            let candidate_paths = self.remaining_work(candidate, &holder.head)?;
            let holder_paths =
                self.remaining_work(holder, &candidate.head)
                    .map_err(|mut error| {
                        error.worktree_root = candidate.context.repository_root().to_path_buf();
                        error
                    })?;
            remainders.insert(
                holder.worktree_id,
                MutualWorkRemainder {
                    candidate_paths,
                    holder_paths,
                },
            );
        }
        Ok(remainders)
    }

    fn remaining_work(
        &self,
        worktree: &EnrollmentFootprint,
        other_head: &GitObjectId,
    ) -> Result<&[ReservationScopePath], WorktreeEnrollmentFailure> {
        self.paths
            .get(&(worktree.worktree_id, other_head.clone()))
            .ok_or_else(|| {
                failure(
                    worktree.context.repository_root(),
                    WorktreeEnrollmentFailureReason::GitFailure,
                    comparison_diagnostic(
                        other_head,
                        &worktree.head,
                        &"missing enrollment comparison",
                    ),
                )
            })?
            .as_deref()
            .map_err(Clone::clone)
    }
}

fn enroll_candidate(
    ledger: &Ledger,
    candidate: &EnrollmentFootprint,
    remainders: &HashMap<WorktreeId, MutualWorkRemainder<'_>>,
    path_case: PathCase,
    repository_trunk: &IntegrationTarget,
    maximum_reservations: u32,
) -> Result<EnrollmentOutcome, WorktreeEnrollmentFailure> {
    let root = candidate.context.repository_root();
    let git_failure = |diagnostic| {
        failure(
            root,
            WorktreeEnrollmentFailureReason::GitFailure,
            diagnostic,
        )
    };
    // The transaction reuses this replay. Release the candidate's history and merge
    // process before checking the other worktrees.
    let containment = ledger
        .with_validated_reservation_facts(|facts, _| {
            facts
                .map(|reservations| candidate.containment(reservations, repository_trunk))
                .map_err(|error| git_failure(error.to_string()))
        })
        .map_err(|error| git_failure(error.to_string()))??;
    let worktree_root: CanonicalWorktreeRoot = root
        .to_str()
        .ok_or_else(|| git_failure("worktree root is not UTF-8".to_owned()))?
        .parse::<CanonicalWorktreeRoot>()
        .map_err(|error| git_failure(error.to_string()))?;
    let purpose = ReservationPurpose::Explained(
        format!("Enroll existing work on {}", candidate.branch)
            .parse()
            .map_err(|error| git_failure(format!("enrollment purpose: {error}")))?,
    );
    let reservation_id = ReservationId::new();
    let run = CoordinationRunId::new();
    let outcome = ledger
        .transact_claim(&candidate.context, candidate.worktree_id, run, |state| {
            if matches!(
                reservation_history(state.coordination_events(), candidate.worktree_id),
                ReservationHistory::AlreadyReserved
            ) {
                return TransactionValidation::Reject(EnrollmentRejection::AlreadyReserved);
            }
            let reservations = match state.reservations() {
                Ok(reservations) => reservations,
                Err(error) => {
                    return TransactionValidation::Reject(EnrollmentRejection::InvalidReplay(
                        error.to_string(),
                    ));
                },
            };
            if reservations.reservation_limit_reached(maximum_reservations, 0) {
                return TransactionValidation::Reject(
                    EnrollmentRejection::ReservationLimitReached(maximum_reservations),
                );
            }
            let reservations = reservations
                .clone()
                .with_acting_head_containment(containment.clone());
            let authorization =
                enrollment_authorization(&reservations, candidate, remainders, path_case);
            TransactionValidation::Append(Box::new(JournalOperation::Claim {
                reservation_id,
                scopes: candidate.scopes.clone(),
                source: ClaimSource::Enrolled,
                purpose: purpose.clone(),
                trunk_at_claim: candidate.trunk.clone().into(),
                target: Some(Box::new(candidate.target.clone())),
                head_snapshot: candidate.head_snapshot.clone(),
                phase_start_head: candidate.merge_base.clone().into(),
                worktree_root: worktree_root.clone(),
                worktree_administrative_locator: candidate.context.administrative_locator().clone(),
                authorization: Box::new(authorization),
                coordination_identity_provenance: CoordinationIdentityProvenance::NotPresented,
            }))
        })
        .map_err(|error| {
            let reason = match &error {
                LedgerTransactionError::CorrectableInput(_) => {
                    WorktreeEnrollmentFailureReason::RecordTooLarge
                },
                _ => WorktreeEnrollmentFailureReason::GitFailure,
            };
            failure(root, reason, error.to_string())
        })?;
    match outcome {
        LedgerTransactionOutcome::Rejected(reason) => reason.into_outcome(root),
        LedgerTransactionOutcome::Appended {
            event: ClaimAppend::Answer { .. },
            ..
        } => Err(git_failure("Enrollment requires a claim.".to_owned())),
        LedgerTransactionOutcome::Appended {
            event: ClaimAppend::Claim { publication, .. },
            ..
        } => {
            publication.map_err(|error| candidate.marker_failure(&error, run, reservation_id))?;
            Ok(EnrollmentOutcome::Enrolled(EnrolledWorktree {
                reservation_id,
                worktree_root: root.to_path_buf(),
                branch: candidate.branch.clone(),
            }))
        },
    }
}

fn enrollment_authorization(
    reservations: &RetainedReservationSet,
    candidate: &EnrollmentFootprint,
    remainders: &HashMap<WorktreeId, MutualWorkRemainder<'_>>,
    path_case: PathCase,
) -> ConflictAuthorization {
    let overlaps = reservations
        .conflicts_for_claim(&candidate.scopes, candidate.worktree_id, path_case)
        .into_iter()
        .filter_map(|conflict| {
            let conflict = match remainders.get(&conflict.holder_worktree_id()) {
                Some(remainder) => {
                    conflict.retain_overlap(|scope| remainder.contains(scope, path_case))?
                },
                None => conflict,
            };
            Some(AuthorizedOverlap::from(&conflict))
        })
        .collect::<Vec<_>>();
    AuthorizedOverlapSet::try_from(overlaps).map_or(ConflictAuthorization::NoConflict, |overlaps| {
        ConflictAuthorization::Enrollment { overlaps }
    })
}

fn unresolved_enrollment_overlaps(events: &[JournalEvent]) -> Vec<EnrollmentOverlap> {
    let mut pending = Vec::new();
    for event in events {
        if let Some((first, ConflictAuthorization::Enrollment { overlaps })) =
            event.operation.acquisition_authorization()
        {
            for overlap in overlaps.as_slice() {
                let second = overlap.reservation_id;
                let Ok(shared_scopes) =
                    ReservationScopeSet::try_from(overlap.scopes.as_slice().to_vec())
                else {
                    continue;
                };
                pending.push(EnrollmentOverlap {
                    first_reservation_id: first,
                    second_reservation_id: second,
                    shared_scopes,
                    sequence_commands: [
                        format!(
                            "cargo berth sequence {first} {second} --why '{ENROLLMENT_SEQUENCE_REASON}'"
                        ),
                        format!(
                            "cargo berth sequence {second} {first} --why '{ENROLLMENT_SEQUENCE_REASON}'"
                        ),
                    ],
                });
            }
        } else if let JournalOperation::ResolveDefer {
            deferred_reservation_id,
            blocker_reservation_id,
            ..
        } = &event.operation
        {
            pending.retain(|pair| {
                !(pair.first_reservation_id == *deferred_reservation_id
                    && pair.second_reservation_id == *blocker_reservation_id)
            });
        }
    }
    pending
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::EnrollmentRead;
    use super::WorktreeEnrollmentFailureReason;
    use super::check_enrollment_operation;
    use crate::config::BerthConfig;
    use crate::fixtures;
    use crate::fixtures::GitDriver;
    use crate::fixtures::OptionalLocks;
    use crate::git;
    use crate::git::GitError;
    use crate::git::RepositorySnapshot;
    use crate::git::UNUSED_ENTRY_REMOVAL_ADVICE;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::Ledger;
    use crate::ledger::WorktreeContext;
    use crate::ledger::publication::sync_tests;
    use crate::ledger::publication::sync_tests::MarkerSync;

    /// The repositories of these tests have no hooks, so Git does not start `executable`.
    const GIT: GitDriver = GitDriver {
        executable:          "cargo-berth",
        optional_locks:      OptionalLocks::Taken,
        cleared_environment: &[],
    };

    #[test]
    fn enrollment_publishes_before_unlock() -> Result<(), Box<dyn std::error::Error>> {
        for outcome in [MarkerSync::Succeed, MarkerSync::Fail] {
            enrollment_marker_write(outcome)?;
        }
        Ok(())
    }

    fn enrollment_marker_write(outcome: MarkerSync) -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let parent = directory.path().canonicalize()?;
        let root = parent.join("main");
        let linked = parent.join("linked");
        fs::create_dir(&root)?;
        fixtures::build_scratch_repository(&root, GIT);
        GIT.add_worktree_without_hooks(&root, &linked, "linked", "main");
        fs::write(linked.join("README.md"), "linked work\n")?;
        GIT.run(&linked, ["commit", "--quiet", "-am", "linked work"]);
        Ledger::initialize(&root)?;
        let repository = RepositorySnapshot::discover(&root)?;
        let trunk = IntegrationTarget::from_branch_argument("main")?;
        let context = WorktreeContext::discover(&linked)?;
        let report = sync_tests::require_locked_marker(&context, outcome, || {
            super::enroll_worktrees(
                &repository,
                &trunk,
                BerthConfig::default().maximum_reservations,
            )
        })??;
        if outcome == MarkerSync::Succeed {
            assert_eq!(report.enrolled.len(), 1, "{report:?}");
            return Ok(());
        }
        let [failure] = report.failures.as_slice() else {
            return Err(format!("expected one failure: {report:?}").into());
        };
        let events = Ledger::for_command_check(&context).journal_events_for_test()?;
        let (run, id) = events
            .iter()
            .find_map(|event| match &event.operation {
                super::JournalOperation::Claim { reservation_id, .. } => {
                    Some((event.actor.run, *reservation_id))
                },
                _ => None,
            })
            .ok_or("missing enrollment claim")?;
        assert!(
            failure.diagnostic.contains(&format!(
                "CARGO_BERTH_RUN={run} cargo-berth check --reservation {id} "
            )),
            "{failure:?}"
        );
        assert!(failure.diagnostic.contains("file:README.md"), "{failure:?}");
        Ok(())
    }

    #[test]
    fn init_names_the_entry_that_an_unfinished_removal_left()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let parent = directory.path().canonicalize()?;
        let root = parent.join("main");
        let linked = parent.join("linked");
        fs::create_dir(&root)?;
        fixtures::build_scratch_repository(&root, GIT);
        GIT.add_worktree_without_hooks(&root, &linked, "linked", "main");
        let registrations = root.join(".git/worktrees");
        let left = registrations.join(".removing-1");
        fs::rename(registrations.join("linked"), &left)?;
        fs::remove_dir_all(&linked)?;
        Ledger::initialize(&root)?;

        let report = super::enroll_worktrees(
            &RepositorySnapshot::discover(&root)?,
            &IntegrationTarget::from_branch_argument("main")?,
            BerthConfig::default().maximum_reservations,
        )?;

        let [failure] = report.failures.as_slice() else {
            return Err(format!("expected one failure: {report:?}").into());
        };
        assert!(
            failure.diagnostic.contains(&left.display().to_string()),
            "{failure:?}"
        );
        assert_eq!(failure.worktree_root, linked);
        assert!(matches!(
            failure.reason,
            WorktreeEnrollmentFailureReason::Unavailable
        ));
        assert!(
            failure.diagnostic.ends_with(UNUSED_ENTRY_REMOVAL_ADVICE),
            "{failure:?}"
        );
        Ok(())
    }

    #[test]
    fn enrollment_reports_the_actual_reader() -> Result<(), Box<dyn std::error::Error>> {
        let root = Path::new("/repo");
        let error = GitError::CommandFailed {
            command: "git cat-file at /repo".into(),
            stderr:  "denied".into(),
        };
        assert_eq!(
            super::resolution_failure(root, "main", &error).diagnostic,
            "Cannot resolve main for enrollment: git cat-file at /repo failed: denied"
        );
        let trunk = "a".repeat(40).parse()?;
        let head = "b".repeat(40).parse()?;
        assert_eq!(
            EnrollmentRead::Registry.diagnostic(&error),
            "Cannot read the registered worktrees: git cat-file at /repo failed: denied"
        );
        assert_eq!(
            EnrollmentRead::Attachment.diagnostic(&error),
            "Cannot read the HEAD attachment: git cat-file at /repo failed: denied"
        );
        assert_eq!(
            EnrollmentRead::Status.diagnostic(&error),
            "Cannot read the working tree status: git cat-file at /repo failed: denied"
        );
        assert_eq!(
            super::comparison_diagnostic(&trunk, &head, &error),
            format!("Cannot compare {trunk} and {head}: git cat-file at /repo failed: denied")
        );
        assert_eq!(
            super::merge_base_diagnostic(&trunk, &head, &error),
            format!(
                "Cannot find the merge base of {trunk} and {head}: git cat-file at /repo failed: denied"
            )
        );
        let silent = git::command_fixture(root, "merge-base", 128, b"", b"")?;
        let status = silent.output.status;
        let failure = super::enrollment_merge_base(root, &trunk, &head, silent)
            .err()
            .ok_or("expected a silent failure")?;
        assert_eq!(
            failure.diagnostic,
            format!(
                "Cannot find the merge base of {trunk} and {head}: git merge-base at /repo: command failed with {status}"
            )
        );
        for (code, stderr, expected) in [
            (1, "denied", "denied"),
            (1, "  ", "no common ancestor"),
            (
                0,
                "denied",
                "invalid lowercase full git object identifier: bad",
            ),
        ] {
            let reply = git::command_fixture(root, "merge-base", code, b"bad", stderr.as_bytes())?;
            let failure = super::enrollment_merge_base(root, &trunk, &head, reply)
                .err()
                .ok_or("expected a merge failure")?;
            assert_eq!(
                failure.diagnostic,
                format!(
                    "Cannot find the merge base of {trunk} and {head}: git merge-base at /repo: {expected}"
                )
            );
        }
        Ok(())
    }

    #[test]
    fn enrollment_names_pending_operations_in_words() -> Result<(), Box<dyn std::error::Error>> {
        let repository = tempfile::tempdir()?;
        let administrative_directory = repository.path().join(".git");
        fs::create_dir(&administrative_directory)?;
        fs::write(
            administrative_directory.join("HEAD"),
            "ref: refs/heads/main\n",
        )?;
        fs::create_dir(administrative_directory.join("objects"))?;
        fs::create_dir(administrative_directory.join("refs"))?;
        let context = WorktreeContext::discover(repository.path())?;
        assert!(check_enrollment_operation(&context).is_ok());
        for (marker, diagnostic) in [
            ("rebase-merge", "a rebase is in progress"),
            ("rebase-apply", "a rebase is in progress"),
            ("MERGE_HEAD", "a merge is in progress"),
            ("CHERRY_PICK_HEAD", "a cherry-pick is in progress"),
            ("REVERT_HEAD", "a revert is in progress"),
        ] {
            let marker_path = administrative_directory.join(marker);
            fs::write(&marker_path, "pending")?;
            let failure = check_enrollment_operation(&context)
                .err()
                .ok_or("pending operation should defer enrollment")?;
            assert!(matches!(
                failure.reason,
                WorktreeEnrollmentFailureReason::OperationInProgress
            ));
            assert_eq!(failure.worktree_root, context.repository_root());
            assert_eq!(failure.diagnostic, diagnostic);
            fs::remove_file(marker_path)?;
        }
        assert!(check_enrollment_operation(&context).is_ok());
        Ok(())
    }
}
