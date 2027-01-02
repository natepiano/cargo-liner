//! Checkpoint, resnapshot, release, and evidence revalidation.

mod checkpoint_recovery;
mod kept_tip;
mod older_claim;
mod open_reason;
mod removed_holder;

use std::borrow::Cow;
#[cfg(debug_assertions)]
use std::env;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::fmt::Write as _;
#[cfg(debug_assertions)]
use std::io;
#[cfg(debug_assertions)]
use std::io::Read as _;
#[cfg(debug_assertions)]
use std::io::Write as _;
use std::ops::ControlFlow;
use std::path::Path;
use std::path::PathBuf;

use checkpoint_recovery::CheckpointRecovery;
use checkpoint_recovery::checkpoint_recovery;
use removed_holder::holder_worktree_is_removed;
use removed_holder::removed_holder_evidence;
use removed_holder::removed_holder_operation;

use crate::alert::Alert;
use crate::alert::CoverCause;
use crate::config::BerthConfig;
use crate::config::ConfigError;
use crate::config::Enrollment;
use crate::constants::KEEP_HEAD_STEP;
use crate::constants::KEEP_WORK_REASON;
#[cfg(debug_assertions)]
use crate::constants::RELEASE_PASSES_ENVIRONMENT;
use crate::coordination_identity;
use crate::coordination_identity::RecoveryCommandLine;
use crate::edge;
use crate::edge::EdgeReplayError;
use crate::edge::JudgedTargetTip;
use crate::edge::OrderingGraph;
use crate::edge::RepositoryReservationEvidence;
use crate::git;
use crate::git::BlockingCheckpointClaim;
use crate::git::CheckpointEvidenceStep;
use crate::git::CheckpointOwnershipCheck;
use crate::git::CheckpointRefusal;
use crate::git::GitError;
use crate::git::IntegrationProofRef;
use crate::git::MergePurpose;
use crate::git::OperationObjectReader;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::git::ReservationCheckpointCommits;
use crate::git::ScopedPatchComparisonError;
use crate::git::UNUSED_ENTRY_REMOVAL_ADVICE;
use crate::git::UnlandedAcceptedFiles;
use crate::git::UnownedCheckpointPath;
use crate::git::UnprovedEndedWork;
use crate::git::UnprovenPhasePart;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::kept_work;
use crate::ledger;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::CommittedActionValidation;
use crate::ledger::CoordinationRunMarkerRemoval;
use crate::ledger::FullRefName;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::JournalRelease;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerCommittedActionOutcome;
use crate::ledger::LedgerError;
use crate::ledger::LedgerTransactionError;
use crate::ledger::ReleaseSource;
use crate::ledger::ReplayedLedgerState;
use crate::ledger::ReservationJudgingBranch;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ReservationSnapshot;
use crate::ledger::WorktreeContext;
use crate::output::CheckpointDetail;
use crate::output::CheckpointForeignWorkFinding;
use crate::output::CheckpointOwnershipFinding;
use crate::output::CheckpointOwnershipPath;
use crate::output::CommandVerb;
use crate::output::CoordinationRunMarkerRetirement;
use crate::output::JudgedBranch;
use crate::output::LaterWorkSource;
use crate::output::OpenReservationReason;
use crate::output::OutputEnvelope;
use crate::output::PendingFiles;
use crate::output::PendingPathsUnavailableCause;
use crate::output::ProtectedPathAdvice;
use crate::output::ReleaseDiagnostic;
use crate::output::ReleaseNextStep;
use crate::output::ReleasePassNotices;
use crate::output::ReleaseReservationState;
use crate::pass_times::PassReason;
use crate::pass_times::PassTimes;
use crate::reconcile;
use crate::reconcile::ReconciliationReport;
use crate::reconcile::RecoveredBypassReporting;
use crate::reconcile::TargetCovers;
use crate::reconcile::WaitingRewrite;
use crate::reservation;
use crate::reservation::AbandonmentReason;
use crate::reservation::EditBlockingStatus;
use crate::reservation::HolderIntegration;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::IntegrationProof;
use crate::reservation::IntegrationWitness;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkReason;
use crate::reservation::KeptWorkRelease;
use crate::reservation::MergeExtent;
use crate::reservation::PriorIntegrationStatus;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::RecordedWorkHead;
use crate::reservation::ReleaseDisposition;
use crate::reservation::ReleaseRevalidationSubject;
use crate::reservation::Reservation;
use crate::reservation::ReservationEvidenceState;
use crate::reservation::ReservationIntegrationJudgment;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;
use crate::reservation::RewrittenIntegrationTrunkCommit;
use crate::reservation::phase_boundary::LaterCheckpoint;
use crate::reservation::phase_boundary::LaterCommits;
use crate::reservation::phase_boundary::ProtectedTipState;
use crate::reservation::phase_boundary::ProvedCheckpoint;
use crate::reservation::phase_boundary::UnreservedCheckpointFile;
use crate::scope::PathCase;
use crate::session::SessionIdentityMappingPublication;
use crate::target_upstreams::ReleaseRead;
use crate::target_upstreams::TargetUpstreams;
use crate::unconfirmed_merge;
use crate::worktree::WorktreeHead;
use crate::worktree::WorktreeLiveness;
use crate::worktree::WorktreeRegistry;
use crate::worktree::liveness::ReservationHolderPresence;

/// A parsed request to checkpoint or explicitly end one reservation.
pub(crate) struct ReleaseRequest {
    /// The reservation named at the command line.
    pub(crate) reservation_id: ReservationId,
    /// Whether the work landed, is kept for later, or is deliberately discarded.
    pub(crate) selection:      ReleaseSelection,
}

/// The mutually exclusive meanings of a release request.
pub(crate) enum ReleaseSelection {
    /// Checkpoint the work and release only with verified integration evidence.
    IntegrationCheckpoint,
    /// End coordination and keep the work for a later phase.
    KeepWork(KeptWorkReason),
    /// End coordination because the caller deliberately discarded the work.
    Abandon(AbandonmentReason),
}

#[derive(Clone, Copy)]
struct ReleaseTransactionContext<'context> {
    repository:           &'context RepositorySnapshot,
    repository_trunk:     &'context IntegrationTarget,
    coordination_events:  &'context [JournalEvent],
    reservation_id:       ReservationId,
    invoking_worktree_id: WorktreeId,
    lifecycle_admission:  ReleaseLifecycleAdmission,
    selection:            &'context ReleaseSelection,
    target_upstreams:     &'context TargetUpstreams,
    observation:          &'context ReleaseObservation<'context>,
}

struct ReleaseObservation<'pass> {
    covers:      &'pass TargetCovers,
    integration: ObservedIntegration<'pass>,
}

/// The journal omits the historical proof for a removed holder.
#[derive(Clone, Copy)]
enum ObservedIntegration<'pass> {
    NoHistoricalProof,
    Historical {
        protected_tip: &'pass ProtectedReservationTip,
        witness:       &'pass RewrittenIntegrationTrunkCommit,
    },
}

impl<'pass> ObservedIntegration<'pass> {
    const fn from_evidence(evidence: Option<&'pass RepositoryReservationEvidence>) -> Self {
        let Some(RepositoryReservationEvidence::Outstanding {
            protected_tip,
            integration_status:
                IntegrationEvidenceStatus::Integrated {
                    witness: IntegrationWitness::Historical(witness),
                    ..
                },
        }) = evidence
        else {
            return Self::NoHistoricalProof;
        };
        Self::Historical {
            protected_tip,
            witness,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ReleaseLifecycleAdmission {
    ActiveCheckpointOnly,
    AnyRetainedLifecycle,
}

/// Execute the release lifecycle operation and map every failure to the public envelope.
pub(crate) fn execute(release_request: &ReleaseRequest) -> OutputEnvelope {
    PassTimes::holder_groups(|groups| groups.select(vec![release_request.reservation_id]));
    let (first, first_notices) = release(release_request);
    #[cfg(debug_assertions)]
    signal_completed_pass();
    let (answer, second_notices) = if matches!(
        release_request.selection,
        ReleaseSelection::IntegrationCheckpoint
    ) && first.saved_checkpoint()
    {
        let id = release_request.reservation_id;
        let _reason = PassReason::ReleaseCheckpoint.enter();
        let (second, notices) = ledger::without_mutation_lock_wait(|| release(release_request));
        let second = if second.needs_release_state() {
            recover_release_state(second, id)
        } else {
            second
        };
        #[cfg(debug_assertions)]
        signal_completed_pass();
        (first.after_checkpoint(second, id, &notices), notices)
    } else {
        (
            first
                .with_release_reservation_state_or_unknown()
                .without_ended_waits(release_request.reservation_id),
            ReleasePassNotices::Incomplete,
        )
    };
    first_notices.publish(second_notices, answer)
}

/// A hook or an earlier transaction can end the reservation before a later transaction fails.
fn recover_release_state(output: OutputEnvelope, id: ReservationId) -> OutputEnvelope {
    let read = || {
        let directory = ledger::current_directory().ok()?;
        let worktree = WorktreeContext::discover(&directory).ok()?;
        let ledger = Ledger::open_from_discovered_worktree(&worktree).ok()?;
        let journal = ledger.read_validated_journal().ok()?;
        let reservations = journal.into_reservations().ok()?;
        Some(reservations.reservation(id).ok()?.lifecycle().clone())
    };
    match read() {
        Some(ReservationLifecycle::Released { disposition }) => {
            output.with_stored_release(id, disposition.presentation())
        },
        Some(ReservationLifecycle::Active | ReservationLifecycle::Outstanding { .. }) => {
            output.with_release_reservation_state(ReleaseReservationState::OPEN)
        },
        None => output.with_release_reservation_state(ReleaseReservationState::Unknown),
    }
}

/// Let the fixture change the repository after the pass drops its locks.
#[cfg(debug_assertions)]
fn signal_completed_pass() {
    if env::var_os(RELEASE_PASSES_ENVIRONMENT).is_some() {
        let _ = io::stderr().write_all(b"P");
        let _ = io::stdin().read_exact(&mut [0]);
    }
}

fn release(release_request: &ReleaseRequest) -> (OutputEnvelope, ReleasePassNotices) {
    let incomplete = |output| (output, ReleasePassNotices::Incomplete);
    let invocation_directory = match ledger::current_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return incomplete(OutputEnvelope::ledger_unreadable(
                CommandVerb::Release,
                &error,
            ));
        },
    };
    let reconciliation = if matches!(
        release_request.selection,
        ReleaseSelection::IntegrationCheckpoint
    ) {
        reconcile::reconcile_for_release(&invocation_directory, release_request.reservation_id)
    } else {
        // An explicit disposition does not claim a merge, so it needs no remote read.
        reconcile::reconcile(&invocation_directory, RecoveredBypassReporting::Defer)
    };
    let reconciliation_report = match reconciliation {
        Ok(Enrollment::Enrolled(reconciliation_report)) => reconciliation_report,
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => {
            return incomplete(OutputEnvelope::unconfigured(
                CommandVerb::Release,
                &expected_configuration_path,
            ));
        },
        Err(error) => return incomplete(error.into_output(CommandVerb::Release)),
    };
    let maintenance = reconciliation_report.retention_maintenance.clone();
    let mut target_upstreams = reconciliation_report.target_upstreams.clone();
    let observed = reconciliation_report.journal_snapshot.shared_reservations();
    let ended = reconciliation_report
        .ended()
        .chain([release_request.reservation_id])
        .collect::<Vec<_>>();
    let output = if let (ReleaseSelection::IntegrationCheckpoint, Some(unread)) = (
        &release_request.selection,
        target_upstreams.unread_for(release_request.reservation_id),
    ) {
        // Only the remote can confirm this merge, so the reservation must stay open.
        let id = release_request.reservation_id;
        let output = OutputEnvelope::release_target_unread(id, unread.clone());
        let objects = &reconciliation_report.object_reader;
        let snapshot = &reconciliation_report.repository_snapshot;
        let output = if observed.reservation(id).is_ok_and(|reservation| {
            unconfirmed_merge::remote_can_confirm_saved_work(
                objects,
                snapshot,
                reservation,
                |_, _| {},
            )
        }) && let Some(step) =
            unconfirmed_merge::local_only_merge(objects, id, unread.target.short_name())
        {
            output.with_unconfirmed_work(step)
        } else {
            output
        };
        output.with_alerts(reconciliation_report.alerts)
    } else {
        release_reconciled_request(
            &invocation_directory,
            release_request,
            reconciliation_report,
            &mut target_upstreams,
        )
    };
    let notices = ReleasePassNotices::Complete {
        unread_targets: output.unread_target_notices(&target_upstreams),
        local_only:     target_upstreams.local_notices().collect(),
        kept_work:      kept_work::review(&invocation_directory, &ended, &observed),
    };
    (output.with_retention_maintenance(&maintenance), notices)
}

/// Complete a release request using the settlements and evidence just revalidated.
fn release_reconciled_request(
    invocation_directory: &Path,
    release_request: &ReleaseRequest,
    reconciliation_report: ReconciliationReport,
    target_upstreams: &mut TargetUpstreams,
) -> OutputEnvelope {
    let id = release_request.reservation_id;
    for settlement in &reconciliation_report.settlements {
        if settlement.reservation_id == id {
            return OutputEnvelope::released(
                id,
                settlement.disposition.clone(),
                CoordinationRunMarkerRetirement::AlreadyAbsent,
                reconciliation_report.session_mapping_publication,
            )
            .with_alerts(reconciliation_report.alerts);
        }
    }
    if reconciliation_report.commit_ref_is_refused(id) {
        return OutputEnvelope::ledger_error(
            CommandVerb::Release,
            &LedgerError::CommitRefRefused(id),
        )
        .with_alerts(reconciliation_report.alerts);
    }
    if !matches!(
        release_request.selection,
        ReleaseSelection::IntegrationCheckpoint
    ) {
        let output = explicit_release_output(
            release_request,
            target_upstreams,
            &reconciliation_report.covers,
        );
        return output.with_alerts(reconciliation_report.alerts);
    }
    let evidence = match observed_evidence(
        &reconciliation_report.repository_snapshot,
        reconciliation_report.journal_snapshot.reservations(),
        id,
    ) {
        Ok(evidence) => evidence,
        Err(error) => return release_error_output(error).with_alerts(reconciliation_report.alerts),
    };
    let observation = ReleaseObservation {
        covers:      &reconciliation_report.covers,
        integration: ObservedIntegration::from_evidence(evidence),
    };
    let target = reconciliation_report
        .repository_snapshot
        .recorded_target(id);
    // An orphan's proof covers the checkpoint only. The transaction checks later and retained work
    // first.
    if matches!(
        evidence,
        Some(RepositoryReservationEvidence::Outstanding {
            integration_status: IntegrationEvidenceStatus::Integrated { .. },
            ..
        })
    ) && reconciliation_report
        .repository_snapshot
        .reservation(id)
        .is_ok_and(|row| row.worktree_liveness != WorktreeLiveness::Orphaned)
        && let Err(cause) = observation.covers.decision(target).check()
    {
        return OutputEnvelope::release_target_uncovered(
            id,
            target.clone(),
            cause.clone(),
            reconciliation_report.alerts,
        );
    }
    if let Some(output) = reconciled_release_output(&reconciliation_report, id, target) {
        return output.with_alerts(reconciliation_report.alerts);
    }
    let checkpoint_release = |target_upstreams: &TargetUpstreams| {
        execute_checkpoint_release(release_request, target_upstreams, &observation)
    };
    let release_result = match checkpoint_release(target_upstreams) {
        // Another reservation can share this read. Git runs without the journal lock.
        Err(ReleaseError::UnreadTargetUpstream(request)) => {
            match target_upstreams.read_target(invocation_directory, *request) {
                Ok(()) => checkpoint_release(target_upstreams),
                Err(unread) => {
                    return OutputEnvelope::release_target_unread(id, unread)
                        .with_alerts(reconciliation_report.alerts);
                },
            }
        },
        result => result,
    };
    checkpoint_release_output(release_result, id, reconciliation_report, target_upstreams)
}

/// Only a release that this transaction records changes the upstream accounting.
fn checkpoint_release_output(
    release_result: Result<Enrollment<OutputEnvelope>, ReleaseError>,
    reservation_id: ReservationId,
    reconciliation_report: ReconciliationReport,
    target_upstreams: &mut TargetUpstreams,
) -> OutputEnvelope {
    let mut alerts = reconciliation_report.alerts;
    let output_envelope = match release_result {
        Ok(Enrollment::Enrolled(release_output)) => {
            if release_output.records_release() {
                target_upstreams.record_release(
                    &reconciliation_report.object_reader,
                    &reconciliation_report.repository_snapshot,
                    reservation_id,
                );
            }
            release_output
        },
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => OutputEnvelope::unconfigured(CommandVerb::Release, &expected_configuration_path),
        Err(ReleaseError::Uncovered(detail)) => {
            let (target, cause) = *detail;
            return OutputEnvelope::release_target_uncovered(reservation_id, target, cause, alerts);
        },
        Err(error) => {
            if matches!(error, ReleaseError::ReplacementCheckout(_)) {
                alerts.retain(|alert| !matches!(
                    alert,
                    Alert::HolderWithoutCheckout { reservation_id: id, .. } if *id == reservation_id
                ));
            }
            release_error_output(error)
        },
    };
    output_envelope.with_alerts(alerts)
}

/// Borrow the observed evidence of a retained reservation.
///
/// An unknown reservation has no evidence, and the release transaction reports it. A retained
/// reservation without a row is an internal defect, so the release stops.
fn observed_evidence<'snapshot>(
    repository_snapshot: &'snapshot edge::RepositorySnapshot,
    reservations: &RetainedReservationSet,
    reservation_id: ReservationId,
) -> Result<Option<&'snapshot RepositoryReservationEvidence>, ReleaseError> {
    match repository_snapshot.reservation(reservation_id) {
        Ok(observed) => Ok(Some(&observed.evidence)),
        Err(_) if reservations.reservation(reservation_id).is_ok() => {
            Err(ReleaseError::NotObserved(reservation_id))
        },
        Err(_) => Ok(None),
    }
}

/// Record a checkpoint, or judge a reservation that already has one.
fn execute_checkpoint_release(
    release_request: &ReleaseRequest,
    target_upstreams: &TargetUpstreams,
    observation: &ReleaseObservation<'_>,
) -> Result<Enrollment<OutputEnvelope>, ReleaseError> {
    match execute_release(
        release_request,
        ReleaseLifecycleAdmission::ActiveCheckpointOnly,
        target_upstreams,
        observation,
    ) {
        Err(ReleaseError::RequiresReconcileFirst(_)) => execute_release(
            release_request,
            ReleaseLifecycleAdmission::AnyRetainedLifecycle,
            target_upstreams,
            observation,
        ),
        result => result,
    }
}

fn reconciled_release_output(
    reconciliation_report: &ReconciliationReport,
    reservation_id: ReservationId,
    target: &IntegrationTarget,
) -> Option<OutputEnvelope> {
    // Already settled reservations still report a changed proof without another lifecycle edit.
    if let Ok(snapshot) = reconciliation_report
        .repository_snapshot
        .reservation(reservation_id)
        && let RepositoryReservationEvidence::Released {
            protected_tip,
            disposition,
            ..
        } = &snapshot.evidence
        && let Some(evidence) = reconciliation_report
            .evidence
            .iter()
            .find(|evidence| evidence.reservation_id == reservation_id)
    {
        let diagnostic = if matches!(evidence.status, IntegrationEvidenceStatus::ObjectUnknown) {
            let commit = match disposition.revalidation_subject() {
                ReleaseRevalidationSubject::RewrittenIntegration(witness) => witness.as_ref(),
                ReleaseRevalidationSubject::ProtectedTip | ReleaseRevalidationSubject::None => {
                    protected_tip.as_ref()
                },
            };
            let objects = &reconciliation_report.object_reader;
            match reconciliation_report.target_for(reservation_id) {
                JudgedTargetTip::Resolved(trunk) => git_diagnostic(
                    objects,
                    &[commit, trunk],
                    format!(
                        "Git could not verify commit {commit} against {}",
                        target.reference()
                    ),
                ),
                JudgedTargetTip::ObjectUnknown => ReleaseDiagnostic::GitFailure(
                    reservation::current_trunk(objects, target.short_name()).map_or_else(
                        |error| error.to_string(),
                        |_| {
                            format!(
                                "Git could not resolve {} during reconciliation",
                                target.reference()
                            )
                        },
                    ),
                ),
            }
        } else {
            ReleaseDiagnostic::Conclusive
        };
        return Some(OutputEnvelope::release_reconciled_evidence(
            reservation_id,
            disposition,
            evidence.status.clone(),
            target,
            protected_tip,
            &diagnostic,
        ));
    }
    None
}

fn release_error_output(error: ReleaseError) -> OutputEnvelope {
    match error {
        ReleaseError::UnknownReservation(reservation_id) => OutputEnvelope::invalid_with_recovery(
            CommandVerb::Release,
            &format!(
                "reservation {reservation_id} does not exist. Run `cargo-berth board --json` to list reservations."
            ),
        )
        .with_release_reservation_state(ReleaseReservationState::NotFound),
        ReleaseError::AlreadyReleased(reservation_id) => OutputEnvelope::invalid_with_recovery(
            CommandVerb::Release,
            &format!(
                "reservation {reservation_id} already has a final disposition. Run `cargo-berth board --reservation {reservation_id} --json` to inspect it."
            ),
        )
        .with_release_reservation_state(ReleaseReservationState::AlreadyEnded),
        ReleaseError::ForeignActiveReservation(message)
        | ReleaseError::ReplacementCheckout(message) => {
            OutputEnvelope::invalid_with_recovery(CommandVerb::Release, &message)
                .with_release_reservation_state(ReleaseReservationState::OPEN)
        },
        ReleaseError::Checkpoint {
            recovery,
            reservation_id,
            target,
            refusal,
        } => {
            let mut message = std::fmt::from_fn(|formatter| {
                fmt_checkpoint_refusal(formatter, &reservation_id, &target, &refusal, &recovery)
            })
            .to_string();
            let action = match &refusal {
                CheckpointRefusal::UnavailableEvidence(evidence) => {
                    evidence_step_action(&mut message, reservation_id, evidence.step)
                },
                CheckpointRefusal::UnsupportedGit { .. } => {
                    Some("Install Git with merge replay support.")
                },
                CheckpointRefusal::Ownership { .. } => None,
            };
            if let Some(action) = action {
                let _ = write!(
                    message,
                    " {action} Run `cargo-berth release {reservation_id}`."
                );
            }
            let output = OutputEnvelope::invalid_with_recovery(CommandVerb::Release, &message)
                .with_release_reservation_state(ReleaseReservationState::OPEN);
            checkpoint_ownership_output(output, reservation_id, *target, refusal, &recovery)
        },
        ReleaseError::Transaction(error) => {
            OutputEnvelope::transaction_error(CommandVerb::Release, &error)
        },
        ReleaseError::Config(error) => {
            OutputEnvelope::ledger_error(CommandVerb::Release, &LedgerError::Config(error))
        },
        ReleaseError::Ledger(error) => OutputEnvelope::ledger_error(CommandVerb::Release, &error),
        ReleaseError::ReservationReplay(path, error) => {
            OutputEnvelope::replay_failure(CommandVerb::Release, &path, &error)
        },
        error => OutputEnvelope::ledger_unreadable(CommandVerb::Release, &error),
    }
}

/// The action that supplies the missing checkpoint evidence.
///
/// A step whose action needs the reservation id adds its text to `message` and gives no action.
/// A step that asks for a rewrite first adds `KEEP_HEAD_STEP` to `message`.
fn evidence_step_action(
    message: &mut String,
    reservation_id: ReservationId,
    step: Option<CheckpointEvidenceStep>,
) -> Option<&'static str> {
    match step {
        Some(
            CheckpointEvidenceStep::MissingHolderCommit { .. }
            | CheckpointEvidenceStep::LaterClaimBoundary,
        ) => None,
        Some(CheckpointEvidenceStep::UnknownHolderPaths) => {
            let _ = write!(
                message,
                " After that, run `cargo-berth release {reservation_id}`."
            );
            None
        },
        Some(CheckpointEvidenceStep::MissingTargetBranch) => {
            let _ = write!(
                message,
                " {} Run `cargo-berth release {reservation_id}`.",
                missing_target_step(reservation_id)
            );
            None
        },
        Some(CheckpointEvidenceStep::ClaimBoundary) => {
            Some("Verify the claim boundaries and separate the commits by owner.")
        },
        Some(CheckpointEvidenceStep::MergeWithoutFiles) => Some(
            "Land the merged branch on the integration target with a merge commit or a fast-forward. If it cannot land, first run `git branch <name> <commit>` for each merged commit, because a rewrite can remove its last ref. Then remove the merge from your branch, for example with `git rebase --onto`.",
        ),
        Some(CheckpointEvidenceStep::TargetBranch) => {
            Some("Restore the target branch and verify that it contains the claim branch.")
        },
        Some(CheckpointEvidenceStep::WorktreeRegistry) => {
            Some("Verify the holder path and its Git registration.")
        },
        Some(CheckpointEvidenceStep::PathEncoding) => {
            let _ = write!(message, " {KEEP_HEAD_STEP}");
            Some(
                "Then give the file a valid UTF-8 name in each of your commits that has it, for example with `git rebase`.",
            )
        },
        Some(CheckpointEvidenceStep::PathScope) => {
            let _ = write!(message, " {KEEP_HEAD_STEP}");
            Some(
                "Then rename the file in each of your commits that has it, for example with `git rebase`. The name must not contain a backslash or start with a drive prefix such as `C:`.",
            )
        },
        Some(CheckpointEvidenceStep::PhaseLine) => {
            let _ = write!(
                message,
                " {KEEP_HEAD_STEP} Then put your own commits directly on the start commit, for example with `git rebase --onto`. Run `cargo-berth release {reservation_id}`. {} If the owner dropped the work, run `cargo-berth release {reservation_id} --abandon --why <why>`.",
                kept_tip::keep_work_step(reservation_id)
            );
            None
        },
        _ => Some("Restore the checkpoint evidence."),
    }
}

fn checkpoint_ownership_output(
    output: OutputEnvelope,
    reservation_id: ReservationId,
    target: IntegrationTarget,
    refusal: CheckpointRefusal,
    recovery: &CheckpointRecovery,
) -> OutputEnvelope {
    let CheckpointRefusal::Ownership {
        unowned_paths,
        foreign_work,
        ..
    } = refusal
    else {
        return output;
    };
    let mut findings = Vec::with_capacity(unowned_paths.len() + foreign_work.len());
    for finding in unowned_paths {
        let check = finding.check();
        let Some(command) = checkpoint_recovery_command(
            reservation_id,
            check,
            &finding.path,
            &finding.commit,
            recovery,
        ) else {
            let refusal = CheckpointEvidenceStep::RecoveryCommand.refusal(
                &finding.path,
                format_args!(
                    "the path in commit {} cannot be rendered as a shell argument",
                    finding.commit
                ),
            );
            return release_error_output(ReleaseError::Checkpoint {
                recovery: CheckpointRecovery::Standard,
                reservation_id,
                target: Box::new(target),
                refusal,
            });
        };
        findings.push(CheckpointOwnershipFinding::Path(CheckpointOwnershipPath {
            path: finding.path,
            commit: finding.commit,
            check,
            command,
        }));
    }
    findings.extend(foreign_work.into_iter().map(|finding| {
        CheckpointOwnershipFinding::Foreign(CheckpointForeignWorkFinding::ForeignWork {
            commit:         finding.commit,
            reservation_id: finding.reservation_id,
        })
    }));
    let advice = match recovery {
        CheckpointRecovery::Standard => ProtectedPathAdvice::PerPath,
        CheckpointRecovery::OpenOwner => ProtectedPathAdvice::OpenOwner,
        CheckpointRecovery::Review | CheckpointRecovery::Replay(_) => ProtectedPathAdvice::Numbered,
        CheckpointRecovery::OlderClaims(_) => ProtectedPathAdvice::Stated,
    };
    output.with_checkpoint_ownership(
        findings,
        advice,
        &recovery.instructions(reservation_id, &target),
    )
}

fn keep_work_command(reservation_id: ReservationId) -> String {
    format!(
        "cargo-berth release {reservation_id} --keep-work --why {}",
        coordination_identity::shell_quote(KEEP_WORK_REASON)
    )
}

fn checkpoint_recovery_command(
    reservation_id: ReservationId,
    check: CheckpointOwnershipCheck,
    path: &ReservationScopePath,
    commit: &GitObjectId,
    recovery: &CheckpointRecovery,
) -> Option<String> {
    if matches!(recovery, CheckpointRecovery::OlderClaims(_)) {
        return Some(format!("cargo-berth release {reservation_id}"));
    }
    if let CheckpointOwnershipCheck::ProtectedByOtherWork { reservation_id } = check {
        if !matches!(recovery, CheckpointRecovery::Standard) {
            return Some(format!("git show --stat {commit}"));
        }
        return Some(keep_work_command(reservation_id));
    }
    RecoveryCommandLine::scope_command(
        std::iter::empty(),
        "check",
        vec!["--reservation".into(), reservation_id.to_string().into()],
        [&PathBuf::from(path.as_str())],
    )
    .render()
}

fn execute_release(
    release_request: &ReleaseRequest,
    lifecycle_admission: ReleaseLifecycleAdmission,
    target_upstreams: &TargetUpstreams,
    observation: &ReleaseObservation<'_>,
) -> Result<Enrollment<OutputEnvelope>, ReleaseError> {
    let invocation_directory = ledger::current_directory()?;
    let worktree_context = WorktreeContext::discover(&invocation_directory)?;
    let berth_config = match BerthConfig::read(&worktree_context.configuration_lookup())? {
        Enrollment::Enrolled(berth_config) => berth_config,
        Enrollment::Unconfigured {
            expected_configuration_path,
        } => {
            return Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            });
        },
    };
    let ledger = Ledger::open_from_discovered_worktree(&worktree_context)?;
    let repository_trunk = berth_config
        .repository_trunk()
        .map_err(ConfigError::InvalidTrunk)?;
    if lifecycle_admission == ReleaseLifecycleAdmission::ActiveCheckpointOnly {
        let worktree_identity = ledger::worktree_identity(&worktree_context)?;
        sweep_current_marker_against_active_reservations(
            &worktree_context,
            &ledger,
            worktree_identity.id,
            CoordinationRunId::new(),
        )?;
    }
    let journal_mutation_actor = ledger::resolve_identity(&worktree_context)?;
    let repository = git::RepositorySnapshot::new(worktree_context.clone());
    let outcome = ledger
        .transact_with_committed_action(
            journal_mutation_actor.worktree_id,
            journal_mutation_actor.coordination_run_id,
            |state| {
                validate_release_transaction(
                    &state,
                    ReleaseTransactionContext {
                        repository: &repository,
                        repository_trunk: &repository_trunk,
                        coordination_events: state.coordination_events(),
                        reservation_id: release_request.reservation_id,
                        invoking_worktree_id: journal_mutation_actor.worktree_id,
                        lifecycle_admission,
                        selection: &release_request.selection,
                        target_upstreams,
                        observation,
                    },
                )
            },
            |committed_action| {
                committed_action.commit(worktree_context.repository_root(), &worktree_context)
            },
        )
        .map_err(|error| match error {
            LedgerCommittedActionError::Transaction(error) => ReleaseError::Transaction(error),
            LedgerCommittedActionError::Action(error) => error,
        })?;
    match outcome {
        LedgerCommittedActionOutcome::Appended {
            output,
            session_mapping_publication,
        }
        | LedgerCommittedActionOutcome::AlreadySatisfied {
            output,
            session_mapping_publication,
        } => Ok(Enrollment::Enrolled(
            output.into_output(session_mapping_publication),
        )),
        LedgerCommittedActionOutcome::Rejected(rejection) => Err(release_rejection_error(
            rejection,
            release_request.reservation_id,
            ledger.journal_path(),
        )),
    }
}

/// Name the reservation or the journal that a rejected release concerns.
fn release_rejection_error(
    rejection: ReleaseRejection,
    reservation_id: ReservationId,
    journal_path: &Path,
) -> ReleaseError {
    match rejection {
        ReleaseRejection::Uncovered(detail) => ReleaseError::Uncovered(detail),
        ReleaseRejection::UnknownReservation => ReleaseError::UnknownReservation(reservation_id),
        ReleaseRejection::AlreadyReleased => ReleaseError::AlreadyReleased(reservation_id),
        ReleaseRejection::ForeignActiveReservation(message) => {
            ReleaseError::ForeignActiveReservation(message)
        },
        ReleaseRejection::ReplacementCheckout(message) => {
            ReleaseError::ReplacementCheckout(message)
        },
        ReleaseRejection::Checkpoint {
            recovery,
            target,
            refusal,
        } => ReleaseError::Checkpoint {
            recovery,
            reservation_id,
            target: Box::new(target),
            refusal,
        },
        ReleaseRejection::UnreadTargetUpstream(request) => {
            ReleaseError::UnreadTargetUpstream(Box::new(request))
        },
        ReleaseRejection::RequiresReconcileFirst => {
            ReleaseError::RequiresReconcileFirst(reservation_id)
        },
        ReleaseRejection::Replay(error) => {
            ReleaseError::ReservationReplay(journal_path.to_owned(), error)
        },
        ReleaseRejection::Git(error) => ReleaseError::Git(error),
        ReleaseRejection::EdgeReplay(error) => {
            ReleaseError::EdgeReplay(journal_path.to_owned(), error)
        },
    }
}

fn sweep_current_marker_against_active_reservations(
    worktree_context: &WorktreeContext,
    ledger: &Ledger,
    worktree_id: WorktreeId,
    coordination_run_id: CoordinationRunId,
) -> Result<(), ReleaseError> {
    let outcome = ledger
        .transact_with_committed_action(
            worktree_id,
            coordination_run_id,
            |state| match state.reservations() {
                Ok(reservations) => CommittedActionValidation::AlreadySatisfied(
                    reservations
                        .iter()
                        .filter(|reservation| {
                            reservation.is_active_for_coordination_run_and_worktree(
                                reservation.actor().run,
                                worktree_id,
                            )
                        })
                        .map(|reservation| reservation.actor().run)
                        .collect::<Vec<_>>(),
                ),
                Err(error) => CommittedActionValidation::Reject(ReleaseError::ReservationReplay(
                    ledger.journal_path().to_owned(),
                    error,
                )),
            },
            |active_runs| {
                worktree_context
                    .sweep_coordination_run_marker(worktree_id, |run| active_runs.contains(&run))
                    .map_err(ReleaseError::Ledger)
            },
        )
        .map_err(|error| match error {
            LedgerCommittedActionError::Transaction(error) => ReleaseError::Transaction(error),
            LedgerCommittedActionError::Action(error) => error,
        })?;
    match outcome {
        LedgerCommittedActionOutcome::AlreadySatisfied { output, .. }
        | LedgerCommittedActionOutcome::Appended { output, .. } => Ok(output),
        LedgerCommittedActionOutcome::Rejected(error) => Err(error),
    }
}

fn validate_release_transaction(
    state: &ReplayedLedgerState<'_>,
    context: ReleaseTransactionContext<'_>,
) -> CommittedActionValidation<ReleaseRejection, ReleaseCommittedAction> {
    let reservations = match state.reservations() {
        Ok(reservations) => reservations,
        Err(error) => return CommittedActionValidation::Reject(ReleaseRejection::Replay(error)),
    };
    let ordering_graph = match state.ordering_graph() {
        Ok(ordering_graph) => ordering_graph,
        Err(error) => {
            return CommittedActionValidation::Reject(ReleaseRejection::EdgeReplay(error));
        },
    };
    let reservation = match reservations.reservation(context.reservation_id) {
        Ok(reservation) => reservation,
        Err(ReservationReplayError::UnknownReservation(_)) => {
            return CommittedActionValidation::Reject(ReleaseRejection::UnknownReservation);
        },
        Err(error) => return CommittedActionValidation::Reject(ReleaseRejection::Replay(error)),
    };
    let marker_plan = marker_plan_for(
        reservations,
        reservation.actor().run,
        reservation.actor().worktree,
        context.invoking_worktree_id,
        context.reservation_id,
    );
    let release_append = match release_operation_for_request(reservations, reservation, context) {
        Ok(ReleasePlan::Append(append)) => *append,
        Ok(ReleasePlan::AlreadyEnded(payload_seed)) => {
            return CommittedActionValidation::AlreadySatisfied(ReleaseCommittedAction {
                payload_seed: *payload_seed,
                retention_plan: ReleaseRetentionPlan::Preserve,
                marker_plan,
                retention_deletions: Vec::new(),
            });
        },
        Err(error) => return CommittedActionValidation::Reject(error),
    };
    let retention_deletions = match release_retention_deletions(
        &release_append.operation,
        ordering_graph,
        context.reservation_id,
        reservations,
    ) {
        Ok(retention_deletions) => retention_deletions,
        Err(error) => return CommittedActionValidation::Reject(error),
    };
    CommittedActionValidation::AppendWithPrerequisites {
        prerequisites: release_append.prerequisites,
        operation:     Box::new(release_append.operation),
        action:        ReleaseCommittedAction {
            payload_seed: release_append.payload_seed,
            retention_plan: release_append.retention_plan,
            marker_plan,
            retention_deletions,
        },
    }
}

/// Explicit decisions end active or outstanding holds without asserting integration.
fn release_operation_for_request(
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    context: ReleaseTransactionContext<'_>,
) -> Result<ReleasePlan, ReleaseRejection> {
    match context.selection {
        ReleaseSelection::KeepWork(reason) => {
            let (work, notice) = kept_work(reservations, reservation, context);
            let mut append = explicit_release(
                reservation,
                ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
                    reason: reason.clone(),
                    work,
                }),
            )?;
            if let Some(notice) = notice {
                append = append.with_notice(notice);
            }
            Ok(ReleasePlan::from(append))
        },
        ReleaseSelection::Abandon(reason) => {
            explicit_release(reservation, ReleaseDisposition::Abandoned(reason.clone()))
                .map(ReleasePlan::from)
        },
        ReleaseSelection::IntegrationCheckpoint => {
            let target = reservations
                .target_of(context.reservation_id, context.repository_trunk)
                .map_err(|_| ReleaseRejection::UnknownReservation)?;
            let judging_branch = target
                .judging_branch(
                    context.repository.repository_root(),
                    context.repository_trunk,
                )
                .map_err(ReleaseRejection::Git)?;
            let evidence = reservation
                .evidence_state()
                .map_err(ReleaseRejection::Replay)?;
            if context.lifecycle_admission == ReleaseLifecycleAdmission::ActiveCheckpointOnly
                && !matches!(evidence, ReservationEvidenceState::Active { .. })
            {
                return Err(ReleaseRejection::RequiresReconcileFirst);
            }
            let plan =
                operation_for_state(context, judging_branch, reservations, reservation, evidence)?;
            // A release here states that the target contains the work.
            if let ReleasePlan::Append(append) = &plan
                && matches!(append.operation, JournalOperation::Release { .. })
            {
                let tip = append.integration_tip();
                if let ReservationJudgingBranch::ReservationTarget(branch) = judging_branch {
                    require_release_cover(context.observation.covers, branch, tip)?;
                }
                if let Some(request) = context.target_upstreams.release_read(
                    &context.repository.object_reader(),
                    judging_branch.target(),
                    tip,
                ) {
                    return Err(ReleaseRejection::UnreadTargetUpstream(request));
                }
            }
            Ok(plan)
        },
    }
}

/// Check the commit of the transaction, including a squash that the pass deferred.
fn require_release_cover(
    covers: &TargetCovers,
    target: &IntegrationTarget,
    tip: Option<&GitObjectId>,
) -> Result<(), ReleaseRejection> {
    tip.ok_or(CoverCause::TargetChanged)
        .and_then(|tip| covers.decision(target).at_tip(tip))
        .map_err(|cause| ReleaseRejection::Uncovered(Box::new((target.clone(), cause))))
}

/// End an open reservation with the decision of the user.
fn explicit_release(
    reservation: &Reservation,
    disposition: ReleaseDisposition<KeptWorkRelease>,
) -> Result<ReleaseAppend, ReleaseRejection> {
    if matches!(
        reservation.lifecycle(),
        ReservationLifecycle::Released { .. }
    ) {
        return Err(ReleaseRejection::AlreadyReleased);
    }
    Ok(ReleaseAppend {
        prerequisites:  Vec::new(),
        payload_seed:   ReleasePayloadSeed::Released {
            reservation_id: reservation.id(),
            disposition:    disposition.presentation(),
        },
        operation:      JournalOperation::Release {
            reservation_id: reservation.id(),
            release:        JournalRelease::new(disposition, Some(ReleaseSource::Command)),
        },
        retention_plan: ReleaseRetentionPlan::Preserve,
    })
}

/// The kept commit, and a notice if the claim branch can have work that this commit lacks.
///
/// The commit is the `HEAD` of the holder. It is the tip of the claim branch that the holder left
/// only if that tip or the target contains `HEAD`. One ref cannot name two tips, and the claim
/// branch still names its own tip.
fn kept_work(
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    context: ReleaseTransactionContext<'_>,
) -> (KeptWork, Option<ReleaseNotice>) {
    let Some(head) = holder_head(context, reservation) else {
        return (KeptWork::Unknown, None);
    };
    let repository_root = context.repository.repository_root();
    let target = judging_target_commit(reservations, context);
    let contains_head = |commit: &GitObjectId| {
        matches!(
            git::reachability(repository_root, &head, commit),
            Ok(Reachability::Ancestor)
        )
    };
    let left_tip = reservation
        .left_branch_tip(reservation.merge_extent(), repository_root)
        .ok()
        .flatten()
        .filter(|left_tip| contains_head(left_tip) || target.as_ref().is_some_and(contains_head));
    let kept_tip = left_tip.unwrap_or(head);
    let notice = claim_branch_work_notice(context, reservation, target.as_ref(), &kept_tip);
    (KeptWork::Known(kept_tip), notice)
}

/// Name the claim branch when it can have work of the reservation that `kept_tip` lacks.
///
/// A Git error is not a proof, so it also gives the notice. An absent branch gives none.
fn claim_branch_work_notice(
    context: ReleaseTransactionContext<'_>,
    reservation: &Reservation,
    target: Option<&GitObjectId>,
    kept_tip: &GitObjectId,
) -> Option<ReleaseNotice> {
    let ClaimHeadSnapshot::Branch { full_ref, .. } = reservation.head_snapshot() else {
        return None;
    };
    let can_have_other_work =
        match reservation.claim_branch_tip(context.repository.repository_root()) {
            Ok(None) => false,
            Ok(Some(branch_tip)) => {
                branch_tip != *kept_tip
                    && target.is_none_or(|target| {
                        !reservation
                            .paths_after_saved_commit(
                                context.repository,
                                kept_tip,
                                target,
                                &branch_tip,
                                MergePurpose::PreviousClaim,
                            )
                            .is_ok_and(|paths| paths.is_empty())
                    })
            },
            Err(_) => true,
        };
    can_have_other_work.then(|| ReleaseNotice::ClaimBranchWork {
        reservation_id: reservation.id(),
        kept_tip:       kept_tip.clone(),
        branch:         full_ref.clone(),
    })
}

/// The commit of the branch that judges the reservation, if Git can read it.
fn judging_target_commit(
    reservations: &RetainedReservationSet,
    context: ReleaseTransactionContext<'_>,
) -> Option<GitObjectId> {
    let target = reservations
        .target_of(context.reservation_id, context.repository_trunk)
        .ok()?;
    let judging_branch = target
        .judging_branch(
            context.repository.repository_root(),
            context.repository_trunk,
        )
        .ok()?;
    reservation::current_trunk(
        &context.repository.object_reader(),
        judging_branch.target().short_name(),
    )
    .ok()
}

fn holder_head(
    context: ReleaseTransactionContext<'_>,
    reservation: &Reservation,
) -> Option<GitObjectId> {
    if context.invoking_worktree_id == reservation.actor().worktree {
        return context.repository.object_reader().commit("HEAD").ok();
    }
    let registry = WorktreeRegistry::read(context.repository).ok()?;
    let holder = registry.classify(
        reservation.actor().repository,
        context.repository.context().common_git_directory(),
        reservation,
    );
    match (holder.liveness, holder.head) {
        (WorktreeLiveness::Live | WorktreeLiveness::Unavailable, WorktreeHead::Resolved(tip)) => {
            Some(tip)
        },
        _ => None,
    }
}

fn explicit_release_output(
    request: &ReleaseRequest,
    target_upstreams: &TargetUpstreams,
    covers: &TargetCovers,
) -> OutputEnvelope {
    match execute_release(
        request,
        ReleaseLifecycleAdmission::AnyRetainedLifecycle,
        target_upstreams,
        &ReleaseObservation {
            covers,
            integration: ObservedIntegration::NoHistoricalProof,
        },
    ) {
        Ok(Enrollment::Enrolled(output)) => output,
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => OutputEnvelope::unconfigured(CommandVerb::Release, &expected_configuration_path),
        Err(error) => release_error_output(error),
    }
}

fn release_retention_deletions(
    operation: &JournalOperation,
    ordering_graph: &OrderingGraph,
    terminal_successor: ReservationId,
    reservations: &RetainedReservationSet,
) -> Result<Vec<ReservationId>, ReleaseRejection> {
    if !matches!(operation, JournalOperation::Release { .. }) {
        return Ok(Vec::new());
    }
    ordering_graph
        .retention_refs_retired_by_terminal(terminal_successor, reservations)
        .map_err(ReleaseRejection::Replay)
}

fn operation_for_state(
    context: ReleaseTransactionContext<'_>,
    judging_branch: ReservationJudgingBranch<'_>,
    reservations: &RetainedReservationSet,
    reservation: &Reservation,
    evidence_state: ReservationEvidenceState,
) -> Result<ReleasePlan, ReleaseRejection> {
    let landing_scopes = reservation.landing_scopes();
    let release_repository_context = ReleaseRepositoryContext {
        repository: context.repository,
        repository_trunk: context.repository_trunk,
        coordination_events: context.coordination_events,
        reservations,
        judging_branch,
        holder_worktree: HolderWorktree::classify(
            context.invoking_worktree_id,
            reservation.actor().worktree,
        ),
        reservation,
        scopes: &landing_scopes,
        merge_extent: reservation.merge_extent(),
        observed_integration: context.observation.integration,
        target_upstreams: context.target_upstreams,
    };
    match evidence_state {
        ReservationEvidenceState::Active { .. } => {
            checkpoint_operation(&release_repository_context, reservation).map(ReleasePlan::from)
        },
        ReservationEvidenceState::Outstanding {
            protected_tip,
            trunk_snapshot,
            integration_status,
        } => {
            let append = outstanding_operation(
                &release_repository_context,
                reservation,
                &protected_tip,
                &trunk_snapshot,
                &integration_status,
            );
            let append = with_unconfirmed_work(&release_repository_context, reservation, append);
            let append =
                with_unlanded_accepted_files(&release_repository_context, reservation, append);
            Ok(ReleasePlan::from(with_unproven_part(
                &release_repository_context,
                append,
            )))
        },
        ReservationEvidenceState::Released {
            protected_tip,
            disposition,
            integration_status,
            ..
        } => Ok(released_evidence_plan(
            &release_repository_context,
            reservation,
            &protected_tip,
            disposition,
            &integration_status,
        )),
        ReservationEvidenceState::ReleasedWithoutCheckpoint { disposition } => Ok(
            ReleasePlan::ended_without_evidence(reservation.id(), disposition),
        ),
        ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
            integration,
            integration_status,
        } => Ok(verified_without_checkpoint_plan(
            context,
            reservation,
            integration,
            integration_status,
        )),
    }
}

/// Ask for a commit of uncommitted changes, name the branch with the work, or give the fetch
/// command. Skip this step when the outcome or a rewrite notice already gives the reason.
fn with_unconfirmed_work(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    append: ReleaseAppend,
) -> ReleaseAppend {
    let ReleaseRetentionPlan::RetainProtectedTip { protected_tip, .. } = &append.retention_plan
    else {
        return append;
    };
    let reason = match &append.payload_seed {
        ReleasePayloadSeed::WithNotice {
            notice: ReleaseNotice::NextReleaseMoves(_),
            ..
        } => None,
        ReleasePayloadSeed::EvidenceRevalidated {
            evidence: IntegrationEvidenceStatus::ObjectUnknown,
            ..
        } => open_reason::missing_copy(release_repository_context, reservation.id()),
        seed if matches!(seed.unlanded_file_report(), UnlandedFileReport::AllFiles) => {
            open_reason::next_step_without_proof(
                release_repository_context,
                reservation,
                protected_tip,
            )
        },
        _ => None,
    };
    let Some(reason) = reason else {
        return append;
    };
    append.with_notice(ReleaseNotice::UnconfirmedWork(reason))
}

/// Name the files that keep the reservation open.
fn with_unlanded_accepted_files(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    append: ReleaseAppend,
) -> ReleaseAppend {
    let ReleaseRetentionPlan::RetainProtectedTip { protected_tip, .. } = &append.retention_plan
    else {
        return append;
    };
    let scopes = match append.payload_seed.unlanded_file_report() {
        UnlandedFileReport::Nothing => None,
        UnlandedFileReport::AcceptedFiles => reservation.accepted_file_scopes().map(Cow::Owned),
        UnlandedFileReport::AllFiles => Some(reservation.landing_scopes()),
    };
    let Some(scopes) = scopes else {
        return append;
    };
    let files = release_repository_context.current_trunk().map_or_else(
        |_| UnlandedAcceptedFiles::unread(&scopes),
        |target| {
            UnlandedAcceptedFiles::read(
                release_repository_context.repository.repository_root(),
                reservation.phase_start_head().as_ref(),
                protected_tip.as_ref(),
                &target,
                &scopes,
            )
        },
    );
    append.with_notice(ReleaseNotice::UnlandedAcceptedFiles {
        reservation_id: reservation.id(),
        files,
    })
}

/// Name the first part that lacks proof, starting at the protected tip.
fn with_unproven_part(
    context: &ReleaseRepositoryContext<'_>,
    append: ReleaseAppend,
) -> ReleaseAppend {
    let ReleaseRetentionPlan::RetainProtectedTip {
        reservation_id,
        protected_tip,
    } = &append.retention_plan
    else {
        return append;
    };
    let mut outcome = &append.payload_seed;
    while let ReleasePayloadSeed::WithNotice { outcome: inner, .. } = outcome {
        outcome = inner;
    }
    if !matches!(
        outcome,
        ReleasePayloadSeed::Outstanding {
            committed_evidence: IntegrationEvidenceStatus::NotIntegrated,
            ..
        } | ReleasePayloadSeed::EvidenceRevalidated {
            evidence: IntegrationEvidenceStatus::NotIntegrated,
            ..
        }
    ) {
        return append;
    }
    let Ok(target) = context.current_trunk() else {
        return append;
    };
    let Some(part) = git::first_unproven_part(
        context.repository.repository_root(),
        context.reservation.phase_start_head().as_ref(),
        context.scopes,
        protected_tip.as_ref(),
        &target,
    ) else {
        return append;
    };
    let notice = ReleaseNotice::UnprovenPart {
        reservation_id: *reservation_id,
        part,
    };
    append.with_notice(notice)
}

/// Report the proof of an integration that has no checkpoint.
///
/// Reconciliation records a changed proof before this step, so the plan appends nothing.
fn verified_without_checkpoint_plan(
    context: ReleaseTransactionContext<'_>,
    reservation: &Reservation,
    integration: HolderIntegration,
    evidence: IntegrationEvidenceStatus,
) -> ReleasePlan {
    let target = reservation.target().or_trunk(context.repository_trunk);
    let diagnostic = if matches!(evidence, IntegrationEvidenceStatus::ObjectUnknown) {
        let witness = integration.target.as_ref();
        git_diagnostic(
            &context.repository.object_reader(),
            &[witness],
            format!(
                "Git could not verify commit {witness} against {}",
                target.reference()
            ),
        )
    } else {
        ReleaseDiagnostic::Conclusive
    };
    ReleasePlan::AlreadyEnded(Box::new(ReleasePayloadSeed::AlreadySettled(
        SettledRelease {
            diagnostic,
            target: target.clone(),
            work_commit: integration.work_head,
            reservation_id: reservation.id(),
            disposition: ReleaseDisposition::RewrittenIntegration(integration.target),
            evidence,
        },
    )))
}

fn checkpoint_operation(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
) -> Result<ReleaseAppend, ReleaseRejection> {
    if release_repository_context.holder_worktree == HolderWorktree::Different {
        return absent_holder_checkpoint(release_repository_context, reservation);
    }
    let checkpoint_commits: ReservationCheckpointCommits = git::reservation_checkpoint_commits(
        release_repository_context.repository,
        release_repository_context
            .judging_branch
            .target()
            .short_name(),
    )
    .map_err(ReleaseRejection::Git)?;
    let repository = release_repository_context.repository;
    let reservations = release_repository_context.reservations;
    let reject_checkpoint = |refusal| ReleaseRejection::Checkpoint {
        recovery: checkpoint_recovery(
            release_repository_context,
            reservation,
            &checkpoint_commits,
            &refusal,
        ),
        target: release_repository_context.judging_branch.target().clone(),
        refusal,
    };
    let head = reservation
        .left_branch_tip(
            release_repository_context.merge_extent,
            repository.repository_root(),
        )
        .map_err(ReleaseRejection::Git)?
        .unwrap_or_else(|| checkpoint_commits.protected_tip.clone());
    let first_checkpoint = reservation::phase_boundary::first_checkpoint(
        repository,
        reservations,
        reservation,
        &head,
        &checkpoint_commits.trunk,
        release_repository_context.repository_trunk,
        release_repository_context.coordination_events,
    )
    .map_err(reject_checkpoint)?;
    let accepted_files = first_checkpoint.accepted_files();
    let widen = first_checkpoint.widen_for_unheld_files(reservations, reservation);
    let tip = first_checkpoint.tip;
    require_target_of_split(release_repository_context, reservation, &tip, &head)
        .map_err(reject_checkpoint)?;
    let reservation_id = reservation.id();
    let protected_tip = ProtectedReservationTip::from(tip);
    let trunk_oid = checkpoint_commits.trunk;
    let payload_seed = ReleasePayloadSeed::Checkpointed {
        reservation_id,
        protected_tip: protected_tip.clone(),
        trunk_oid: trunk_oid.clone(),
        pending_paths: release_repository_context
            .pending_paths(reservation, &first_checkpoint.unreserved_files),
        unreserved_files: first_checkpoint.unreserved_files,
    };
    let mut append = ReleaseAppend::new(
        JournalOperation::Checkpoint {
            reservation_id,
            protected_tip: protected_tip.clone(),
            trunk_snapshot: trunk_oid,
            accepted_files,
        },
        payload_seed,
        reservation_id,
        protected_tip,
    );
    append.prerequisites.extend(widen);
    Ok(append)
}

/// Refuse a checkpoint before `head` when the target branch is missing.
///
/// The split of the commits needs the target, because a commit on the target is work of no claim.
fn require_target_of_split(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    tip: &GitObjectId,
    head: &GitObjectId,
) -> Result<(), CheckpointRefusal> {
    if tip != head
        && matches!(
            release_repository_context.judging_branch,
            ReservationJudgingBranch::MissingTargetFallback(_)
        )
    {
        let target = reservation
            .target()
            .or_trunk(release_repository_context.repository_trunk);
        return Err(CheckpointEvidenceStep::MissingTargetBranch.refusal(
            target.reference(),
            format_args!("the branch is missing and the checkpoint ends at {tip} before HEAD"),
        ));
    }
    Ok(())
}

/// The step that gives a reservation a target branch again.
fn missing_target_step(reservation_id: ReservationId) -> String {
    format!(
        "Restore the branch, or set a different target with `cargo-berth retarget {reservation_id} --target <branch>`."
    )
}

fn require_absent_holder(
    repository: &RepositorySnapshot,
    reservation: &Reservation,
) -> Result<WorktreeRegistry, ReleaseRejection> {
    let holder: &Path = reservation.worktree_root().as_ref();
    let id = reservation.id();
    let refuse = ReleaseRejection::ForeignActiveReservation;
    let registry = WorktreeRegistry::read(repository).map_err(|error| {
        refuse(format!("Cannot verify the holder of reservation {id} at {}. Cannot read the Git worktree registry. {error}. Restore registry access. Run `cargo-berth release {id}`.", holder.display()))
    })?;
    match registry
        .reservation_holder_presence(repository.context().common_git_directory(), reservation)
    {
        ReservationHolderPresence::Live => Err(refuse(format!(
            "reservation {id} is active in another worktree and must be checkpointed from its holder. In {}, run `cargo-berth release {id}`.",
            holder.display()
        ))),
        ReservationHolderPresence::Unverifiable(blockers) => {
            let path_state = match holder.try_exists() {
                Ok(false) => "was not found".to_owned(),
                Ok(true) => "still exists".to_owned(),
                Err(error) => format!("could not be checked ({error})"),
            };
            Err(refuse(format!(
                "The recorded holder path {} for reservation {id} {path_state}. \
                 Cannot confirm that the holder is absent. {blockers} \
                 {UNUSED_ENTRY_REMOVAL_ADVICE} \
                 Run `cargo-berth release {id}` again.",
                holder.display()
            )))
        },
        ReservationHolderPresence::Absent => Ok(registry),
    }
}

/// Checkpoint the recorded holder head only when the holder is absent and trunk contains its work.
fn absent_holder_checkpoint(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
) -> Result<ReleaseAppend, ReleaseRejection> {
    let repository = context.repository;
    let root = repository.repository_root();
    let holder: &Path = reservation.worktree_root().as_ref();
    let id = reservation.id();
    let refuse = ReleaseRejection::ForeignActiveReservation;
    let registry = require_absent_holder(repository, reservation)?;
    let RecordedWorkHead::Clean(head) = reservation.recorded_work_head() else {
        return Err(refuse(reservation.absent_holder_checkpoint_refusal()));
    };
    let ReservationJudgingBranch::RepositoryTrunk(trunk) = context.judging_branch else {
        return Err(refuse(format!(
            "Cannot checkpoint reservation {id} without its holder at {}. The checkpoint requires the repository trunk as the judging branch. Run `cargo-berth board --reservation {id} --json` to check the target.",
            holder.display()
        )));
    };
    let reject = |refusal| ReleaseRejection::Checkpoint {
        recovery: CheckpointRecovery::Standard,
        target: trunk.clone(),
        refusal,
    };
    if let Some((replacement, _)) = registry
        .replacement_at_holder_path(repository.context().common_git_directory(), reservation)
    {
        return Err(ReleaseRejection::ReplacementCheckout(format!(
            "A replacement checkout with identity {replacement} occupies {}. \
             Reservation {id} belongs to the previous holder {}. \
             The reservation remains active. \
             Run `git merge-base --is-ancestor {head} {}`. \
             If Git exits with code 0, move or remove the replacement checkout from `{0}`. \
             Once that path no longer exists, run `cargo-berth release {id}`.",
            holder.display(),
            reservation.actor().worktree,
            coordination_identity::shell_quote(trunk.short_name())
        )));
    }
    if !matches!(holder.try_exists(), Ok(false)) {
        return Err(reject(CheckpointEvidenceStep::WorktreeRegistry.refusal(
            holder.display(),
            "the old holder identity is absent but Git cannot confirm an unused path",
        )));
    }
    let trunk_oid = context
        .target_upstreams
        .current_trunk(&repository.object_reader(), trunk)
        .map_err(ReleaseRejection::Git)?;
    git::require_checkpoint_ancestry(root, head, &trunk_oid).map_err(reject)?;
    if !matches!(
        reservation
            .absent_holder_branch_at_target(root, &trunk_oid)
            .map_err(ReleaseRejection::Git)?,
        Reachability::Ancestor
    ) {
        return Err(reject(CheckpointEvidenceStep::TargetBranch.refusal(
            trunk.reference(),
            "the claim branch lacks proof of integration",
        )));
    }
    let reservation_id = reservation.id();
    let protected_tip = ProtectedReservationTip::from(head.clone());
    let witness = IntegrationWitness::EvaluatedTrunk;
    let mut append = integrated_release_operation(reservation_id, &protected_tip, &witness);
    append.prerequisites.push(JournalOperation::Checkpoint {
        reservation_id,
        protected_tip,
        trunk_snapshot: trunk_oid.clone(),
        accepted_files: Vec::new(),
    });
    append
        .prerequisites
        .push(JournalOperation::EvidenceRevalidated {
            reservation_id,
            status: IntegrationEvidenceStatus::Integrated {
                trunk_oid,
                proof: IntegrationProof::ProtectedTipAncestor,
                witness,
            },
            edit_blocking_status: EditBlockingStatus::Clear,
        });
    Ok(append)
}

fn git_diagnostic(
    objects: &OperationObjectReader,
    required: &[&GitObjectId],
    error: String,
) -> ReleaseDiagnostic {
    objects.first_missing_commit(required).map_or_else(
        || ReleaseDiagnostic::GitFailure(error),
        |commit| ReleaseDiagnostic::MissingObject(commit.clone()),
    )
}

type ReleaseEvidence = Result<IntegrationEvidenceStatus, ReleaseDiagnostic>;

fn release_evidence(result: ReleaseEvidence) -> (IntegrationEvidenceStatus, ReleaseDiagnostic) {
    match result {
        Ok(status) => (status, ReleaseDiagnostic::Conclusive),
        Err(diagnostic) => (IntegrationEvidenceStatus::ObjectUnknown, diagnostic),
    }
}

impl ReleaseRepositoryContext<'_> {
    fn current_trunk(&self) -> Result<GitObjectId, ReleaseDiagnostic> {
        self.target_upstreams
            .current_trunk(
                &self.repository.object_reader(),
                self.judging_branch.target(),
            )
            .map_err(|error| ReleaseDiagnostic::GitFailure(error.to_string()))
    }

    /// The short name of the ref that supplies the proof, such as `origin/main` or `main`.
    fn judged_reference(&self) -> String {
        let target = self.judging_branch.target();
        IntegrationProofRef::resolve(&self.repository.object_reader(), target.short_name())
            .map_or_else(
                |_| target.short_name().to_owned(),
                |proof| proof.short_name().to_owned(),
            )
    }

    /// Read the path case for `RepositoryTrunk` and `ReservationTarget`.
    /// Skip the read for `MissingTargetFallback`.
    fn judge_checkpoint(
        &self,
        reservation: &Reservation,
        protected_tip: &ProtectedReservationTip,
        evidence: &IntegrationEvidenceStatus,
    ) -> ReservationIntegrationJudgment {
        let observed_target_path_case = match self.judging_branch {
            ReservationJudgingBranch::MissingTargetFallback(_) => None,
            ReservationJudgingBranch::RepositoryTrunk(_)
            | ReservationJudgingBranch::ReservationTarget(_) => {
                PathCase::read(self.repository.context().common_git_directory()).ok()
            },
        };
        reservation::judge_checkpoint_integration(
            evidence,
            self.merge_extent,
            protected_tip,
            reservation.scopes(),
            observed_target_path_case,
        )
    }

    /// The branch that judges `reservation` at `commit`.
    fn judged_branch(&self, reservation: &Reservation, commit: &GitObjectId) -> JudgedBranch {
        match self.judging_branch {
            ReservationJudgingBranch::MissingTargetFallback(_) => JudgedBranch::TrunkInPlaceOf {
                missing: reservation.target().or_trunk(self.repository_trunk).clone(),
                commit:  commit.clone(),
            },
            ReservationJudgingBranch::RepositoryTrunk(_)
            | ReservationJudgingBranch::ReservationTarget(_) => JudgedBranch::RecordedTarget {
                target: self.judging_branch.target().clone(),
                commit: commit.clone(),
            },
        }
    }

    /// Divide the files that differ into files of the reservation and other files.
    ///
    /// `unreserved_files` are the files that a new checkpoint accepts, which the journal does not
    /// have yet.
    fn pending_files(
        &self,
        paths: Vec<ReservationScopePath>,
        unreserved_files: &[UnreservedCheckpointFile],
    ) -> PendingFiles {
        let path_case = PathCase::read(self.repository.context().common_git_directory())
            .unwrap_or(PathCase::Insensitive);
        PendingFiles::new(self.judged_reference(), paths, |path| {
            self.scopes
                .as_slice()
                .iter()
                .any(|scope| scope.contains_file_path(path.as_str().as_bytes(), path_case))
                || unreserved_files.iter().any(|file| file.path == *path)
        })
    }

    /// Read the pending work of `reservation` from its merge extent.
    fn pending_paths(
        &self,
        reservation: &Reservation,
        unreserved_files: &[UnreservedCheckpointFile],
    ) -> ReleasePendingPaths {
        ReleasePendingPaths::from_extent(self.merge_extent, reservation.worktree_root(), |paths| {
            self.pending_files(paths, unreserved_files)
        })
    }

    fn check_tip(
        &self,
        tip: &ProtectedReservationTip,
        previous: &GitObjectId,
        current: &GitObjectId,
        prior: PriorIntegrationStatus,
    ) -> ReleaseEvidence {
        let phase_start = self.reservation.phase_start_head();
        let result = reservation::outstanding_integration_status(
            self.repository.repository_root(),
            phase_start,
            self.scopes,
            tip,
            previous,
            current,
            prior,
        );
        let unavailable = |detail: &str| {
            Err(git_diagnostic(
                &self.repository.object_reader(),
                &[tip.as_ref(), current, phase_start.as_ref()],
                format!("Git could not compare the scoped patches for {tip} and {current}{detail}"),
            ))
        };
        match result {
            Ok(IntegrationEvidenceStatus::ObjectUnknown)
            | Err((ScopedPatchComparisonError::CoverageUnavailable, _)) => unavailable(""),
            Err((ScopedPatchComparisonError::ReplayFailed(command), _)) => {
                if matches!(
                    self.reservation.lifecycle(),
                    ReservationLifecycle::Released { .. }
                ) {
                    return unavailable(&format!(". `git {command}` failed"));
                }
                let keep_work = keep_work_command(self.reservation.id());
                unavailable(&format!(
                    ". `git {command}` failed. If it fails again after a retry, run `{keep_work}`. This ends the reservation and keeps the work"
                ))
            },
            Err((ScopedPatchComparisonError::Git(error), subject)) => Err(git_diagnostic(
                &self.repository.object_reader(),
                &[subject, current],
                error.to_string(),
            )),
            Ok(status) => Ok(status),
        }
    }

    fn witness_ancestry(
        &self,
        witness: &GitObjectId,
        current: &GitObjectId,
    ) -> Result<Reachability, ReleaseDiagnostic> {
        Reachability::for_release(self.repository.repository_root(), witness, current).map_err(
            |error| {
                git_diagnostic(
                    &self.repository.object_reader(),
                    &[witness, current],
                    error.to_string(),
                )
            },
        )
    }
}

fn outstanding_operation(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    trunk_snapshot: &GitObjectId,
    materialized_status: &IntegrationEvidenceStatus,
) -> ReleaseAppend {
    let reservation_id = reservation.id();
    let current_trunk = match release_repository_context.current_trunk() {
        Ok(trunk) => trunk,
        Err(diagnostic) => {
            let diagnostic = match diagnostic {
                ReleaseDiagnostic::GitFailure(error) => git_diagnostic(
                    &release_repository_context.repository.object_reader(),
                    &[protected_tip.as_ref()],
                    error,
                ),
                other => other,
            };
            return evidence_operation(
                release_repository_context,
                reservation,
                IntegrationEvidenceStatus::ObjectUnknown,
                protected_tip.clone(),
                diagnostic,
            );
        },
    };
    let (evidence, mut diagnostic) = outstanding_evidence(
        release_repository_context,
        protected_tip,
        trunk_snapshot,
        &current_trunk,
        materialized_status,
    );
    if holder_worktree_is_removed(release_repository_context, reservation) {
        let evidence = removed_holder_evidence(
            release_repository_context,
            protected_tip,
            &current_trunk,
            evidence,
        );
        return removed_holder_operation(
            release_repository_context,
            reservation,
            protected_tip,
            &current_trunk,
            evidence,
            diagnostic,
        );
    }
    let judgment =
        release_repository_context.judge_checkpoint(reservation, protected_tip, &evidence);
    if let ReservationIntegrationJudgment::Integrated { witness, .. } = &judgment {
        return proven_release_operation(
            reservation_id,
            protected_tip,
            witness,
            judgment.evidence_status(),
        );
    }
    let second_checkpoint = resnapshot_operation(
        release_repository_context,
        reservation,
        protected_tip,
        &current_trunk,
        &evidence,
        materialized_status,
    );
    let next_step = match second_checkpoint.into_next_step(&evidence) {
        ControlFlow::Break(append) => return *append,
        ControlFlow::Continue(step) => step,
    };
    if matches!(judgment, ReservationIntegrationJudgment::ObjectUnknown)
        && matches!(diagnostic, ReleaseDiagnostic::Conclusive)
    {
        diagnostic = release_repository_context
            .pending_paths(reservation, &[])
            .diagnostic();
    }
    judged_evidence_operation(
        release_repository_context,
        reservation,
        judgment,
        protected_tip,
        diagnostic,
        release_repository_context.judged_branch(reservation, &current_trunk),
        next_step,
    )
}

/// Read again whether the current target has the protected tip.
fn outstanding_evidence(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    protected_tip: &ProtectedReservationTip,
    trunk_snapshot: &GitObjectId,
    current_trunk: &GitObjectId,
    materialized_status: &IntegrationEvidenceStatus,
) -> (IntegrationEvidenceStatus, ReleaseDiagnostic) {
    release_evidence(
        if matches!(
            materialized_status,
            IntegrationEvidenceStatus::Integrated { .. }
        ) {
            revalidate_proven_integration(
                release_repository_context,
                protected_tip,
                current_trunk,
                materialized_status,
            )
        } else {
            release_repository_context.check_tip(
                protected_tip,
                trunk_snapshot,
                current_trunk,
                PriorIntegrationStatus::Unproven,
            )
        },
    )
}

/// Record the proof of the integration, and then end the reservation.
fn proven_release_operation(
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
    witness: &IntegrationWitness,
    status: IntegrationEvidenceStatus,
) -> ReleaseAppend {
    let mut append = integrated_release_operation(reservation_id, protected_tip, witness);
    append
        .prerequisites
        .push(JournalOperation::EvidenceRevalidated {
            reservation_id,
            status,
            edit_blocking_status: EditBlockingStatus::Clear,
        });
    append
}

/// Settle integrated checkpoint work while retaining the commit that witnesses integration.
fn integrated_release_operation(
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
    witness: &IntegrationWitness,
) -> ReleaseAppend {
    let (disposition, retention_plan) = match witness {
        IntegrationWitness::EvaluatedTrunk => (
            ReleaseDisposition::Integrated,
            ReleaseRetentionPlan::RetainProtectedTip {
                reservation_id,
                protected_tip: protected_tip.clone(),
            },
        ),
        IntegrationWitness::Historical(witness) => (
            ReleaseDisposition::RewrittenIntegration(witness.clone()),
            ReleaseRetentionPlan::RetainIntegrationWitness {
                reservation_id,
                witness: witness.clone(),
            },
        ),
    };
    let presentation = disposition.presentation();
    ReleaseAppend {
        prerequisites: Vec::new(),
        operation: JournalOperation::Release {
            reservation_id,
            release: JournalRelease::new(disposition, Some(ReleaseSource::Command)),
        },
        payload_seed: ReleasePayloadSeed::Released {
            reservation_id,
            disposition: presentation,
        },
        retention_plan,
    }
}

/// Revalidate prior integration using its historical witness before replaying current trunk.
fn revalidate_proven_integration(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    protected_tip: &ProtectedReservationTip,
    current_trunk: &GitObjectId,
    materialized_status: &IntegrationEvidenceStatus,
) -> ReleaseEvidence {
    revalidate_integrated_evidence(
        materialized_status,
        current_trunk,
        |witness| release_repository_context.witness_ancestry(witness, current_trunk),
        || {
            release_repository_context.check_tip(
                protected_tip,
                current_trunk,
                current_trunk,
                PriorIntegrationStatus::Proven,
            )
        },
    )
}

/// Preserve a certified historical witness while it remains reachable from current trunk.
fn revalidate_integrated_evidence(
    materialized_status: &IntegrationEvidenceStatus,
    current_trunk: &GitObjectId,
    witness_reachability: impl FnOnce(&GitObjectId) -> Result<Reachability, ReleaseDiagnostic>,
    evaluate_current_trunk: impl FnOnce() -> ReleaseEvidence,
) -> ReleaseEvidence {
    if let IntegrationEvidenceStatus::Integrated {
        witness: IntegrationWitness::Historical(witness),
        ..
    } = materialized_status
    {
        let ancestry = witness_reachability(witness.as_ref())?;
        let revalidated = witness.revalidate_ancestry(current_trunk, |_| ancestry);
        if !matches!(revalidated, IntegrationEvidenceStatus::TrunkRewritten) {
            return Ok(revalidated);
        }
    }
    evaluate_current_trunk()
}

/// What a second release does with the protected tip.
enum SecondCheckpoint {
    /// The new checkpoint protects the later commits.
    Moved(Box<ReleaseAppend>),
    /// The protected tip stays. Each notice names later work that has no protection, or the cause.
    Kept { notices: Vec<String> },
    /// The next release moves the protected tip to the rewritten commits. `notice` gives this step.
    NextReleaseMoves { notice: String },
}

/// How the release selects the next step for an open reservation.
enum NextStep<'evidence> {
    /// Use the evidence for committed work to determine whether the target has the protected tip.
    /// The judgment also includes pending paths, so it cannot answer that question.
    OpenReason {
        evidence: &'evidence IntegrationEvidenceStatus,
        notices:  Vec<String>,
    },
    /// The notice of [`SecondCheckpoint::NextReleaseMoves`].
    RewriteNotice {
        evidence: &'evidence IntegrationEvidenceStatus,
        notice:   String,
    },
}

impl SecondCheckpoint {
    /// The protected tip stays, and no notice is necessary.
    const UNCHANGED: Self = Self::Kept {
        notices: Vec::new(),
    };

    /// Return the completed release if the tip moved. Otherwise select the next step and notice.
    fn into_next_step(
        self,
        evidence: &IntegrationEvidenceStatus,
    ) -> ControlFlow<Box<ReleaseAppend>, NextStep<'_>> {
        match self {
            Self::Moved(append) => ControlFlow::Break(append),
            Self::Kept { notices } => {
                ControlFlow::Continue(NextStep::OpenReason { evidence, notices })
            },
            Self::NextReleaseMoves { notice } => {
                ControlFlow::Continue(NextStep::RewriteNotice { evidence, notice })
            },
        }
    }
}

/// Read from the evidence whether a second release can move `protected_tip`.
///
/// A protected tip at the start of the claim has no work, so its place on the target proves
/// nothing about the later commits. Such a tip is `ProtectedTipState::Movable`, unless
/// `materialized_status` is already `Integrated`. Return `None` when Git gives no answer, or when
/// `materialized_status` is `Integrated` and the evidence is not.
fn protected_tip_state(
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    evidence: &IntegrationEvidenceStatus,
    materialized_status: &IntegrationEvidenceStatus,
) -> Option<ProtectedTipState> {
    let recorded_as_landed = matches!(
        materialized_status,
        IntegrationEvidenceStatus::Integrated { .. }
    );
    match evidence {
        IntegrationEvidenceStatus::Integrated { .. }
            if recorded_as_landed || protected_tip.as_ref() != reservation.checkpoint_start() =>
        {
            Some(ProtectedTipState::Landed)
        },
        IntegrationEvidenceStatus::ObjectUnknown => None,
        IntegrationEvidenceStatus::Integrated { .. }
        | IntegrationEvidenceStatus::NotIntegrated
        | IntegrationEvidenceStatus::TrunkRewritten => {
            (!recorded_as_landed).then_some(ProtectedTipState::Movable)
        },
    }
}

fn resnapshot_operation(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    current_trunk: &GitObjectId,
    evidence: &IntegrationEvidenceStatus,
    materialized_status: &IntegrationEvidenceStatus,
) -> SecondCheckpoint {
    if release_repository_context.holder_worktree == HolderWorktree::Different {
        return SecondCheckpoint::UNCHANGED;
    }
    let Some(tip_state) =
        protected_tip_state(reservation, protected_tip, evidence, materialized_status)
    else {
        return SecondCheckpoint::UNCHANGED;
    };
    let repository = release_repository_context.repository;
    let Ok(head) = repository.head_object_id() else {
        return SecondCheckpoint::UNCHANGED;
    };
    let reservation_id = reservation.id();
    if head == protected_tip.as_ref() {
        return SecondCheckpoint::UNCHANGED;
    }
    match git::reachability(repository.repository_root(), protected_tip.as_ref(), head) {
        Ok(Reachability::Ancestor) => {},
        Ok(Reachability::NotAncestor) if tip_state == ProtectedTipState::Movable => {
            return separate_head_checkpoint(
                release_repository_context,
                reservation,
                protected_tip,
                head,
                current_trunk,
            );
        },
        Ok(Reachability::NotAncestor | Reachability::ObjectUnknown) | Err(_) => {
            return SecondCheckpoint::UNCHANGED;
        },
    }
    let reservations = release_repository_context.reservations;
    let later = reservation::phase_boundary::later_checkpoint(
        repository,
        reservations,
        reservation,
        LaterCommits {
            protected_tip: protected_tip.as_ref(),
            head,
            target: current_trunk,
            tip_state,
        },
        release_repository_context.repository_trunk,
    )
    .and_then(|later| {
        if let LaterCheckpoint::Moves(checkpoint) = &later {
            require_target_of_split(
                release_repository_context,
                reservation,
                &checkpoint.tip,
                head,
            )?;
        }
        Ok(later)
    });
    match later {
        Ok(LaterCheckpoint::Moves(checkpoint)) => {
            SecondCheckpoint::Moved(Box::new(moved_checkpoint_operation(
                release_repository_context,
                reservation,
                checkpoint,
                current_trunk,
            )))
        },
        Ok(LaterCheckpoint::Stays { unprotected_files }) => SecondCheckpoint::Kept {
            notices: kept_tip::unprotected_file_notices(
                &unprotected_files,
                reservation_id,
                protected_tip,
                tip_state,
            ),
        },
        Err(refusal) => SecondCheckpoint::Kept {
            notices: vec![kept_tip::refusal_notice(
                &refusal,
                reservation_id,
                protected_tip,
            )],
        },
    }
}

/// Record `checkpoint` as the new protected work of an outstanding reservation.
fn moved_checkpoint_operation(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    checkpoint: ProvedCheckpoint,
    current_trunk: &GitObjectId,
) -> ReleaseAppend {
    let reservation_id = reservation.id();
    let accepted_files = checkpoint.accepted_files();
    let widen =
        checkpoint.widen_for_unheld_files(release_repository_context.reservations, reservation);
    let replacement_tip = ProtectedReservationTip::from(checkpoint.tip);
    let mut append = ReleaseAppend::new(
        JournalOperation::Resnapshot {
            reservation_id,
            snapshot: ReservationSnapshot::Outstanding {
                phase_start_head: None,
                protected_tip: replacement_tip.clone(),
                trunk_oid: current_trunk.clone(),
                accepted_files,
            },
        },
        ReleasePayloadSeed::Resnapshotted {
            pending_paths: release_repository_context
                .pending_paths(reservation, &checkpoint.unreserved_files),
            reservation_id,
            protected_tip: replacement_tip.clone(),
            trunk_oid: current_trunk.clone(),
            unreserved_files: checkpoint.unreserved_files,
        },
        reservation_id,
        replacement_tip,
    );
    append.prerequisites.extend(widen);
    append
}

/// Keep the protected tip when `head` does not contain it. A notice names `head` when it has
/// commits that did not land and that the protected tip does not contain.
///
/// If a rewrite of the protected commits waits, a notice names the cause and the next command. A
/// rewrite that the next release can move is the full reason, so `head` then gets no notice. When
/// Git cannot read the history of the rewrite, only the notice for `head` stays.
fn separate_head_checkpoint(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    head: &GitObjectId,
    current_trunk: &GitObjectId,
) -> SecondCheckpoint {
    let ReleaseRepositoryContext {
        repository,
        repository_trunk,
        reservations,
        ..
    } = release_repository_context;
    let protected_tip_contains_head = matches!(
        git::reachability(repository.repository_root(), head, protected_tip.as_ref()),
        Ok(Reachability::Ancestor)
    );
    if protected_tip_contains_head {
        return SecondCheckpoint::UNCHANGED;
    }
    let reservation_id = reservation.id();
    let waiting_rewrite = reconcile::waiting_rewrite(
        repository,
        reservations,
        reservation,
        current_trunk,
        repository_trunk,
    );
    let mut notices = Vec::new();
    if let Some(waiting) = waiting_rewrite {
        let notice = kept_tip::waiting_rewrite_notice(
            repository.repository_root(),
            &waiting,
            reservation_id,
            protected_tip,
        );
        if matches!(waiting, WaitingRewrite::NextPass) {
            return SecondCheckpoint::NextReleaseMoves { notice };
        }
        notices.push(notice);
    }
    if reservation::phase_boundary::has_unlanded_commits(
        repository,
        head,
        current_trunk,
        repository_trunk,
    ) {
        notices.push(kept_tip::separate_head_notice(
            head,
            reservation_id,
            protected_tip,
        ));
    }
    SecondCheckpoint::Kept { notices }
}

fn released_evidence_plan(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    disposition: ReleaseDisposition,
    materialized_status: &IntegrationEvidenceStatus,
) -> ReleasePlan {
    let current_trunk = release_repository_context.current_trunk();
    let result = match disposition.revalidation_subject() {
        ReleaseRevalidationSubject::ProtectedTip => current_trunk.and_then(|current_trunk| {
            revalidate_proven_integration(
                release_repository_context,
                protected_tip,
                &current_trunk,
                materialized_status,
            )
        }),
        ReleaseRevalidationSubject::RewrittenIntegration(trunk_commit) => {
            current_trunk.and_then(|current_trunk| {
                let ancestry = release_repository_context
                    .witness_ancestry(trunk_commit.as_ref(), &current_trunk)?;
                Ok(trunk_commit.revalidate_ancestry(&current_trunk, |_| ancestry))
            })
        },
        ReleaseRevalidationSubject::None => {
            return ReleasePlan::ended_without_evidence(reservation.id(), disposition);
        },
    };
    let (evidence, diagnostic) = release_evidence(result);
    ReleasePlan::from(already_settled_operation(
        reservation,
        release_repository_context.repository_trunk,
        &disposition,
        evidence,
        protected_tip,
        diagnostic,
    ))
}

/// Revalidate a reservation that already carries its disposition.
///
/// The durable record is the same evidence revalidation a live reservation
/// appends; only the reported outcome differs. A settled reservation that
/// reported its evidence the way a live one does left the caller unable to tell
/// a release that acted from one that found the work already done.
fn already_settled_operation(
    reservation: &Reservation,
    repository_trunk: &IntegrationTarget,
    disposition: &ReleaseDisposition,
    evidence: IntegrationEvidenceStatus,
    protected_tip: &ProtectedReservationTip,
    diagnostic: ReleaseDiagnostic,
) -> ReleaseAppend {
    let reservation_id = reservation.id();
    let retention_plan = match (&evidence, disposition.revalidation_subject()) {
        (IntegrationEvidenceStatus::ObjectUnknown, _) => ReleaseRetentionPlan::Preserve,
        (_, ReleaseRevalidationSubject::RewrittenIntegration(witness)) => {
            ReleaseRetentionPlan::RetainIntegrationWitness {
                reservation_id,
                witness: witness.clone(),
            }
        },
        (
            IntegrationEvidenceStatus::Integrated {
                witness: IntegrationWitness::Historical(_),
                ..
            },
            ReleaseRevalidationSubject::ProtectedTip,
        ) => {
            // Historical ancestry does not establish that the original checkpoint still exists.
            // Ordinary reconciliation maintains retention for this unchanged disposition.
            ReleaseRetentionPlan::Preserve
        },
        (_, ReleaseRevalidationSubject::ProtectedTip | ReleaseRevalidationSubject::None) => {
            ReleaseRetentionPlan::RetainProtectedTip {
                reservation_id,
                protected_tip: protected_tip.clone(),
            }
        },
    };
    ReleaseAppend {
        prerequisites: Vec::new(),
        operation: JournalOperation::EvidenceRevalidated {
            reservation_id,
            status: evidence.clone(),
            edit_blocking_status: reservation.edit_blocking_status(),
        },
        payload_seed: ReleasePayloadSeed::AlreadySettled(SettledRelease {
            diagnostic,
            target: reservation.target().or_trunk(repository_trunk).clone(),
            work_commit: protected_tip.as_ref().clone(),
            reservation_id,
            disposition: disposition.clone(),
            evidence,
        }),
        retention_plan,
    }
}

struct ReleaseRepositoryContext<'repository> {
    repository:           &'repository RepositorySnapshot,
    repository_trunk:     &'repository IntegrationTarget,
    coordination_events:  &'repository [JournalEvent],
    reservations:         &'repository RetainedReservationSet,
    judging_branch:       ReservationJudgingBranch<'repository>,
    holder_worktree:      HolderWorktree,
    reservation:          &'repository Reservation,
    scopes:               &'repository ReservationScopeSet,
    /// The observed paths used when the target lacks the protected tip.
    merge_extent:         &'repository MergeExtent,
    observed_integration: ObservedIntegration<'repository>,
    target_upstreams:     &'repository TargetUpstreams,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum HolderWorktree {
    Invoking,
    Different,
}

impl HolderWorktree {
    fn classify(invoking_worktree_id: WorktreeId, holder_worktree_id: WorktreeId) -> Self {
        if invoking_worktree_id == holder_worktree_id {
            Self::Invoking
        } else {
            Self::Different
        }
    }
}

/// Keep known pending paths visible even when the committed-work proof is unavailable.
fn judged_evidence_operation(
    release_repository_context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    judgment: ReservationIntegrationJudgment,
    protected_tip: &ProtectedReservationTip,
    diagnostic: ReleaseDiagnostic,
    judged_branch: JudgedBranch,
    next_step: NextStep<'_>,
) -> ReleaseAppend {
    let mut append = evidence_operation(
        release_repository_context,
        reservation,
        judgment.evidence_status(),
        protected_tip.clone(),
        diagnostic,
    );
    if let ReservationIntegrationJudgment::Outstanding { pending_paths, .. } = judgment {
        let recovery = match &append.payload_seed {
            ReleasePayloadSeed::EvidenceRevalidated { diagnostic, .. }
                if !matches!(diagnostic, ReleaseDiagnostic::Conclusive) =>
            {
                Some(diagnostic.recovery(reservation.id()))
            },
            _ => None,
        };
        let pending_files = release_repository_context.pending_files(pending_paths, &[]);
        let (reason, committed_evidence) = match &next_step {
            NextStep::OpenReason { evidence, .. } => (
                OpenReservationReason::Inline(open_reason::open_reason(
                    release_repository_context,
                    reservation,
                    protected_tip,
                    evidence,
                    &pending_files,
                    recovery.as_deref(),
                )),
                *evidence,
            ),
            NextStep::RewriteNotice { evidence, .. } => {
                (OpenReservationReason::RewriteNotice, *evidence)
            },
        };
        append.payload_seed = ReleasePayloadSeed::Outstanding {
            reservation_id: reservation.id(),
            committed_evidence: committed_evidence.clone(),
            checkpoint_detail: recovery.map_or(CheckpointDetail::None, CheckpointDetail::Unjudged),
            pending_files,
            judged_branch,
            reason,
        };
    }
    match next_step {
        NextStep::OpenReason { notices, .. } if notices.is_empty() => append,
        NextStep::OpenReason { notices, .. } => append.with_notice(ReleaseNotice::KeptTip(notices)),
        NextStep::RewriteNotice { notice, .. } => {
            append.with_notice(ReleaseNotice::NextReleaseMoves(notice))
        },
    }
}

fn evidence_operation(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    evidence: IntegrationEvidenceStatus,
    protected_tip: ProtectedReservationTip,
    mut diagnostic: ReleaseDiagnostic,
) -> ReleaseAppend {
    let reservation_id = reservation.id();
    let preserve = match &diagnostic {
        ReleaseDiagnostic::MissingObject(commit) if commit == protected_tip.as_ref() => true,
        ReleaseDiagnostic::MissingObject(commit) => {
            match context
                .repository
                .object_reader()
                .commit(&protected_tip.as_ref().to_string())
            {
                Ok(_) => false,
                Err(GitError::MissingCommitExpression { .. }) => true,
                Err(error) => {
                    diagnostic = ReleaseDiagnostic::MissingWitnessWithUnreadTip {
                        witness: commit.clone(),
                        failure: format!(
                            "Cannot read the protected commit {}. {error}",
                            protected_tip.as_ref()
                        ),
                    };
                    true
                },
            }
        },
        _ => false,
    };
    let mut append = ReleaseAppend::new(
        JournalOperation::EvidenceRevalidated {
            reservation_id,
            status: evidence.clone(),
            edit_blocking_status: reservation.edit_blocking_status(),
        },
        ReleasePayloadSeed::EvidenceRevalidated {
            diagnostic,
            target: context.judging_branch.target().clone(),
            protected_tip: protected_tip.clone(),
            reservation_id,
            evidence,
        },
        reservation_id,
        protected_tip,
    );
    if preserve {
        append.retention_plan = ReleaseRetentionPlan::Preserve;
    }
    append
}

fn marker_plan_for(
    reservations: &RetainedReservationSet,
    holder_run_id: CoordinationRunId,
    holder_worktree_id: WorktreeId,
    invoking_worktree_id: WorktreeId,
    reservation_id: ReservationId,
) -> CoordinationRunMarkerPlan {
    if holder_worktree_id != invoking_worktree_id {
        CoordinationRunMarkerPlan::PreserveDifferentWorktree
    } else if reservations.has_other_active_reservation(holder_run_id, reservation_id) {
        CoordinationRunMarkerPlan::PreserveForActiveReservation
    } else {
        CoordinationRunMarkerPlan::Remove(holder_worktree_id, holder_run_id)
    }
}

/// What an admitted release does to the journal.
enum ReleasePlan {
    /// Record the result.
    Append(Box<ReleaseAppend>),
    /// The reservation ended before this release. The journal needs no record.
    AlreadyEnded(Box<ReleasePayloadSeed>),
}

impl ReleasePlan {
    /// Report an earlier disposition that Git cannot verify.
    fn ended_without_evidence(
        reservation_id: ReservationId,
        disposition: ReleaseDisposition,
    ) -> Self {
        Self::AlreadyEnded(Box::new(ReleasePayloadSeed::EndedWithoutEvidence {
            reservation_id,
            disposition,
        }))
    }
}

impl From<ReleaseAppend> for ReleasePlan {
    fn from(append: ReleaseAppend) -> Self { Self::Append(Box::new(append)) }
}

struct ReleaseAppend {
    prerequisites:  Vec<JournalOperation>,
    operation:      JournalOperation,
    payload_seed:   ReleasePayloadSeed,
    retention_plan: ReleaseRetentionPlan,
}

impl ReleaseAppend {
    const fn new(
        operation: JournalOperation,
        payload_seed: ReleasePayloadSeed,
        reservation_id: ReservationId,
        protected_tip: ProtectedReservationTip,
    ) -> Self {
        Self {
            prerequisites: Vec::new(),
            operation,
            payload_seed,
            retention_plan: ReleaseRetentionPlan::RetainProtectedTip {
                reservation_id,
                protected_tip,
            },
        }
    }

    /// The cover check and the remote read use the same transaction evidence.
    fn integration_tip(&self) -> Option<&GitObjectId> {
        self.prerequisites
            .iter()
            .find_map(|operation| match operation {
                JournalOperation::EvidenceRevalidated {
                    status: IntegrationEvidenceStatus::Integrated { trunk_oid, .. },
                    ..
                } => Some(trunk_oid),
                _ => None,
            })
    }

    /// Add `notice` to the response.
    fn with_notice(mut self, notice: ReleaseNotice) -> Self {
        self.payload_seed = ReleasePayloadSeed::WithNotice {
            outcome: Box::new(self.payload_seed),
            notice,
        };
        self
    }
}

/// The retention ref action admitted before appending release evidence.
enum ReleaseRetentionPlan {
    /// Keep the ref unchanged when its evidence subject could not be resolved.
    Preserve,
    /// Retain a known checkpoint after the append succeeds.
    RetainProtectedTip {
        /// The reservation whose ref retains the commit.
        reservation_id: ReservationId,
        /// The checkpoint to retain.
        protected_tip:  ProtectedReservationTip,
    },
    /// Retain the settled integration location after the append succeeds.
    RetainIntegrationWitness {
        /// The reservation whose ref retains the integration witness.
        reservation_id: ReservationId,
        /// The trunk commit that witnessed the complete integration.
        witness:        RewrittenIntegrationTrunkCommit,
    },
}

impl ReleaseRetentionPlan {
    fn commit(self, repository_root: &Path) -> Result<(), GitError> {
        match self {
            Self::Preserve => Ok(()),
            Self::RetainProtectedTip {
                reservation_id,
                protected_tip,
            } => reservation::retain_protected_tip(repository_root, reservation_id, &protected_tip),
            Self::RetainIntegrationWitness {
                reservation_id,
                witness,
            } => git::write_reservation_retention_ref(
                repository_root,
                reservation_id,
                witness.as_ref(),
            ),
        }
    }
}

struct ReleaseCommittedAction {
    payload_seed:        ReleasePayloadSeed,
    retention_plan:      ReleaseRetentionPlan,
    marker_plan:         CoordinationRunMarkerPlan,
    retention_deletions: Vec<ReservationId>,
}

impl ReleaseCommittedAction {
    fn commit(
        self,
        repository_root: &Path,
        worktree_context: &WorktreeContext,
    ) -> Result<ReleasePayloadPreparation, ReleaseError> {
        git::delete_reservation_retention_refs(repository_root, &self.retention_deletions)?;
        self.retention_plan.commit(repository_root)?;
        let marker = self.marker_plan.finish(worktree_context);
        Ok(ReleasePayloadPreparation {
            payload_seed: self.payload_seed,
            marker,
        })
    }
}

struct ReleasePayloadPreparation {
    payload_seed: ReleasePayloadSeed,
    marker:       CoordinationRunMarkerRetirement,
}

impl ReleasePayloadPreparation {
    fn into_output(
        self,
        session_mapping_publication: SessionIdentityMappingPublication,
    ) -> OutputEnvelope {
        self.payload_seed
            .into_output(self.marker, session_mapping_publication)
    }
}

/// Whether release has a current observation of the reservation's pending work.
enum ReleasePendingPaths {
    /// An observed empty extent has no pending paths; a protected extent names every path.
    Observed(PendingFiles),
    /// An acquisition declaration or retained observation cannot describe current pending work.
    Unavailable {
        worktree_root: CanonicalWorktreeRoot,
        cause:         PendingPathsUnavailableCause,
    },
}

impl ReleasePendingPaths {
    fn diagnostic(self) -> ReleaseDiagnostic {
        match self {
            Self::Observed(_) => ReleaseDiagnostic::Conclusive,
            Self::Unavailable {
                worktree_root,
                cause: PendingPathsUnavailableCause::MergeExtentObservationFailed { failure },
            } if failure == MergeExtent::holder_unavailable(&worktree_root) => {
                ReleaseDiagnostic::HolderUnavailable(worktree_root)
            },
            Self::Unavailable { cause, .. } => ReleaseDiagnostic::ExtentUnavailable(cause),
        }
    }

    fn into_checkpointed_output(
        self,
        reservation_id: ReservationId,
        protected_tip: ProtectedReservationTip,
        trunk_oid: GitObjectId,
        marker: CoordinationRunMarkerRetirement,
        session_mapping_publication: SessionIdentityMappingPublication,
    ) -> OutputEnvelope {
        match self {
            Self::Observed(pending_files) => OutputEnvelope::release_checkpointed(
                pending_files,
                reservation_id,
                protected_tip,
                trunk_oid,
                marker,
                session_mapping_publication,
            ),
            Self::Unavailable {
                worktree_root,
                cause,
            } => OutputEnvelope::checkpointed_without_pending_paths(
                reservation_id,
                protected_tip,
                trunk_oid,
                marker,
                session_mapping_publication,
                &worktree_root,
                &cause,
            ),
        }
    }

    fn into_resnapshotted_output(
        self,
        reservation_id: ReservationId,
        protected_tip: ProtectedReservationTip,
        trunk_oid: GitObjectId,
        marker: CoordinationRunMarkerRetirement,
    ) -> OutputEnvelope {
        match self {
            Self::Observed(pending_files) => OutputEnvelope::release_resnapshotted(
                pending_files,
                reservation_id,
                protected_tip,
                trunk_oid,
                marker,
            ),
            Self::Unavailable {
                worktree_root,
                cause,
            } => OutputEnvelope::resnapshotted_without_pending_paths(
                reservation_id,
                protected_tip,
                trunk_oid,
                marker,
                &worktree_root,
                &cause,
            ),
        }
    }

    /// Read the pending paths of `extent`. `divide` separates the files of the reservation from the
    /// other files.
    fn from_extent(
        extent: &MergeExtent,
        worktree_root: &CanonicalWorktreeRoot,
        divide: impl FnOnce(Vec<ReservationScopePath>) -> PendingFiles,
    ) -> Self {
        match extent {
            MergeExtent::Protected { scopes, .. } => Self::Observed(divide(
                scopes
                    .as_slice()
                    .iter()
                    .map(|scope| scope.path.clone())
                    .collect(),
            )),
            MergeExtent::Empty { .. } => Self::Observed(divide(Vec::new())),
            MergeExtent::NotDerived { .. } => Self::Unavailable {
                worktree_root: worktree_root.clone(),
                cause:         PendingPathsUnavailableCause::MergeExtentNotDerived,
            },
            MergeExtent::Unavailable { failure, .. } => Self::Unavailable {
                worktree_root: worktree_root.clone(),
                cause:         PendingPathsUnavailableCause::MergeExtentObservationFailed {
                    failure: failure.clone(),
                },
            },
        }
    }
}

/// A fact that a release adds to the message of its outcome.
enum ReleaseNotice {
    /// The last read of a removed worktree found files that no commit held.
    UncommittedPathsOfRemovedWorktree {
        worktree_root:     CanonicalWorktreeRoot,
        uncommitted_paths: Vec<ReservationScopePath>,
    },
    /// The target can lack files that the reservation protects.
    UnlandedAcceptedFiles {
        reservation_id: ReservationId,
        files:          UnlandedAcceptedFiles,
    },
    /// The target lacks proof for a range of commits or a merge.
    UnprovenPart {
        reservation_id: ReservationId,
        part:           UnprovenPhasePart,
    },
    /// The ref that supplies the proof does not prove the merge. The notice asks for a commit of
    /// uncommitted changes, names the branch with the work, or gives the fetch command for a
    /// missing ref.
    UnconfirmedWork(String),
    /// A second release kept the protected tip, and later work has no protection.
    KeptTip(Vec<String>),
    /// The next release moves the protected tip to the rewritten commits. This text gives the only
    /// next step.
    NextReleaseMoves(String),
    /// The claim branch `branch` can have work that the ref of `kept_tip` does not protect.
    ClaimBranchWork {
        reservation_id: ReservationId,
        kept_tip:       GitObjectId,
        branch:         FullRefName,
    },
}

impl ReleaseNotice {
    fn add_to(self, output: OutputEnvelope, next_step: ReleaseNextStep) -> OutputEnvelope {
        match self {
            Self::UncommittedPathsOfRemovedWorktree {
                worktree_root,
                uncommitted_paths,
            } => output
                .with_uncommitted_paths_of_removed_worktree(&worktree_root, &uncommitted_paths),
            Self::UnlandedAcceptedFiles {
                reservation_id,
                files,
            } => output.with_unlanded_accepted_files(reservation_id, &files, next_step),
            Self::UnprovenPart {
                reservation_id,
                part,
            } => output.with_unproven_part(reservation_id, &part),
            Self::UnconfirmedWork(reason) => output.with_unconfirmed_work(reason),
            Self::KeptTip(notices) => output.with_kept_tip_notices(notices),
            Self::NextReleaseMoves(notice) => output.with_kept_tip_notices(vec![notice]),
            Self::ClaimBranchWork {
                reservation_id,
                kept_tip,
                branch,
            } => output.with_claim_branch_work(reservation_id, &kept_tip, &branch),
        }
    }
}

/// Which files a release compares with the target.
enum UnlandedFileReport {
    /// The outcome names no such file.
    Nothing,
    /// The outcome already names the reserved files, or it cannot judge them.
    AcceptedFiles,
    /// The outcome is `not_integrated`, so it names the reserved and the accepted files.
    AllFiles,
}

/// A release of a reservation that ended before, with its evidence for the target.
struct SettledRelease {
    diagnostic:     ReleaseDiagnostic,
    target:         IntegrationTarget,
    /// The protected tip, or the holder's work head when no checkpoint exists.
    work_commit:    GitObjectId,
    reservation_id: ReservationId,
    disposition:    ReleaseDisposition,
    evidence:       IntegrationEvidenceStatus,
}

impl SettledRelease {
    fn into_output(self) -> OutputEnvelope {
        OutputEnvelope::release_already_settled(
            self.reservation_id,
            self.disposition,
            self.evidence,
            &self.target,
            &self.work_commit,
            &self.diagnostic,
        )
    }
}

enum ReleasePayloadSeed {
    Outstanding {
        reservation_id:     ReservationId,
        /// The evidence for the protected tip excludes pending files.
        committed_evidence: IntegrationEvidenceStatus,
        checkpoint_detail:  CheckpointDetail,
        pending_files:      PendingFiles,
        judged_branch:      JudgedBranch,
        reason:             OpenReservationReason,
    },
    /// The target has the work of the saved commit, but not the later work of the holder.
    LaterWork {
        reservation_id: ReservationId,
        source:         LaterWorkSource,
        pending_paths:  Vec<ReservationScopePath>,
        protected_tip:  ProtectedReservationTip,
        target:         IntegrationTarget,
    },
    /// The message of `outcome` also has `notice`.
    WithNotice {
        outcome: Box<Self>,
        notice:  ReleaseNotice,
    },
    Checkpointed {
        reservation_id:   ReservationId,
        protected_tip:    ProtectedReservationTip,
        trunk_oid:        GitObjectId,
        pending_paths:    ReleasePendingPaths,
        /// The files that the checkpoint accepted and the reservation does not hold.
        unreserved_files: Vec<UnreservedCheckpointFile>,
    },
    Resnapshotted {
        pending_paths:    ReleasePendingPaths,
        reservation_id:   ReservationId,
        protected_tip:    ProtectedReservationTip,
        trunk_oid:        GitObjectId,
        /// The files that the new checkpoint accepted and the reservation does not hold.
        unreserved_files: Vec<UnreservedCheckpointFile>,
    },
    EvidenceRevalidated {
        diagnostic:     ReleaseDiagnostic,
        target:         IntegrationTarget,
        protected_tip:  ProtectedReservationTip,
        reservation_id: ReservationId,
        evidence:       IntegrationEvidenceStatus,
    },
    AlreadySettled(SettledRelease),
    EndedWithoutEvidence {
        reservation_id: ReservationId,
        disposition:    ReleaseDisposition,
    },
    Released {
        reservation_id: ReservationId,
        disposition:    ReleaseDisposition,
    },
}

impl ReleasePayloadSeed {
    /// The files that the target can lack and that this outcome must name.
    fn unlanded_file_report(&self) -> UnlandedFileReport {
        match self {
            Self::Outstanding { .. } | Self::Resnapshotted { .. } => {
                UnlandedFileReport::AcceptedFiles
            },
            Self::EvidenceRevalidated { evidence, .. } => match evidence {
                IntegrationEvidenceStatus::NotIntegrated => UnlandedFileReport::AllFiles,
                IntegrationEvidenceStatus::TrunkRewritten
                | IntegrationEvidenceStatus::ObjectUnknown => UnlandedFileReport::AcceptedFiles,
                IntegrationEvidenceStatus::Integrated { .. } => UnlandedFileReport::Nothing,
            },
            Self::WithNotice { outcome, .. } => outcome.unlanded_file_report(),
            Self::LaterWork { .. }
            | Self::Checkpointed { .. }
            | Self::AlreadySettled(_)
            | Self::EndedWithoutEvidence { .. }
            | Self::Released { .. } => UnlandedFileReport::Nothing,
        }
    }

    fn into_output(
        self,
        marker: CoordinationRunMarkerRetirement,
        session_mapping_publication: SessionIdentityMappingPublication,
    ) -> OutputEnvelope {
        let next_step = self.next_step();
        self.render(marker, session_mapping_publication, next_step)
    }

    /// Keep the commands for other outcomes, including a missing copy with `object_unknown`.
    fn next_step(&self) -> ReleaseNextStep {
        let Self::WithNotice { outcome, notice } = self else {
            return ReleaseNextStep::Outcome;
        };
        match notice {
            ReleaseNotice::NextReleaseMoves(_)
                if matches!(outcome.as_ref(), Self::Outstanding { .. }) =>
            {
                ReleaseNextStep::Notice
            },
            ReleaseNotice::NextReleaseMoves(_) | ReleaseNotice::UnconfirmedWork(_)
                if matches!(outcome.unlanded_file_report(), UnlandedFileReport::AllFiles) =>
            {
                ReleaseNextStep::Notice
            },
            _ => outcome.next_step(),
        }
    }

    fn render(
        self,
        marker: CoordinationRunMarkerRetirement,
        session_mapping_publication: SessionIdentityMappingPublication,
        next_step: ReleaseNextStep,
    ) -> OutputEnvelope {
        match self {
            Self::Outstanding {
                reservation_id,
                pending_files,
                judged_branch,
                reason,
                checkpoint_detail,
                ..
            } => OutputEnvelope::release_outstanding(
                reservation_id,
                pending_files,
                marker,
                &judged_branch,
                reason,
            )
            .with_checkpoint_detail(checkpoint_detail),
            Self::LaterWork {
                reservation_id,
                source,
                pending_paths,
                protected_tip,
                target,
            } => OutputEnvelope::release_with_later_work(
                reservation_id,
                pending_paths,
                marker,
                &source,
                &protected_tip,
                &target,
            ),
            Self::WithNotice { outcome, notice } => {
                let output = outcome.render(marker, session_mapping_publication, next_step);
                notice.add_to(output, next_step)
            },
            Self::Checkpointed {
                reservation_id,
                protected_tip,
                trunk_oid,
                pending_paths,
                unreserved_files,
            } => pending_paths
                .into_checkpointed_output(
                    reservation_id,
                    protected_tip,
                    trunk_oid,
                    marker,
                    session_mapping_publication,
                )
                .with_unreserved_checkpoint_files(reservation_id, &unreserved_files),
            Self::Resnapshotted {
                pending_paths,
                reservation_id,
                protected_tip,
                trunk_oid,
                unreserved_files,
            } => pending_paths
                .into_resnapshotted_output(reservation_id, protected_tip, trunk_oid, marker)
                .with_unreserved_checkpoint_files(reservation_id, &unreserved_files),
            Self::EvidenceRevalidated {
                diagnostic,
                target,
                protected_tip,
                reservation_id,
                evidence,
            } => OutputEnvelope::release_evidence_revalidated(
                reservation_id,
                evidence,
                marker,
                &target,
                &protected_tip,
                &diagnostic,
                next_step,
            ),
            Self::AlreadySettled(settled) => settled.into_output(),
            Self::EndedWithoutEvidence {
                reservation_id,
                disposition,
            } => OutputEnvelope::release_ended_without_evidence(reservation_id, disposition),
            Self::Released {
                reservation_id,
                disposition,
            } => OutputEnvelope::released(
                reservation_id,
                disposition,
                marker,
                session_mapping_publication,
            ),
        }
    }
}

enum CoordinationRunMarkerPlan {
    Remove(WorktreeId, CoordinationRunId),
    PreserveForActiveReservation,
    PreserveDifferentWorktree,
}

impl CoordinationRunMarkerPlan {
    fn finish(&self, worktree_context: &WorktreeContext) -> CoordinationRunMarkerRetirement {
        match self {
            Self::PreserveForActiveReservation => {
                CoordinationRunMarkerRetirement::PreservedForActiveReservation
            },
            Self::PreserveDifferentWorktree => {
                CoordinationRunMarkerRetirement::PreservedDifferentWorktree
            },
            Self::Remove(worktree_id, coordination_run_id) => worktree_context
                .remove_coordination_run_marker(*worktree_id, *coordination_run_id)
                .map_or_else(
                    |error| CoordinationRunMarkerRetirement::Unavailable {
                        diagnostic: error.to_string(),
                    },
                    CoordinationRunMarkerRetirement::from,
                ),
        }
    }
}

impl From<CoordinationRunMarkerRemoval> for CoordinationRunMarkerRetirement {
    fn from(removal: CoordinationRunMarkerRemoval) -> Self {
        match removal {
            CoordinationRunMarkerRemoval::Removed => Self::Removed,
            CoordinationRunMarkerRemoval::AlreadyAbsent => Self::AlreadyAbsent,
            CoordinationRunMarkerRemoval::PreservedDifferentRun => Self::PreservedDifferentRun,
            CoordinationRunMarkerRemoval::PreservedMalformed => Self::PreservedMalformed,
        }
    }
}

enum ReleaseRejection {
    UnknownReservation,
    AlreadyReleased,
    ForeignActiveReservation(String),
    ReplacementCheckout(String),
    Checkpoint {
        recovery: CheckpointRecovery,
        target:   IntegrationTarget,
        refusal:  CheckpointRefusal,
    },
    Uncovered(Box<(IntegrationTarget, CoverCause)>),
    /// Only a read of the remote can confirm the merge that ends this reservation.
    UnreadTargetUpstream(ReleaseRead),
    RequiresReconcileFirst,
    Replay(ReservationReplayError),
    Git(GitError),
    EdgeReplay(EdgeReplayError),
}

#[derive(Debug)]
enum ReleaseError {
    Uncovered(Box<(IntegrationTarget, CoverCause)>),
    Config(ConfigError),
    Git(GitError),
    Ledger(LedgerError),
    Transaction(LedgerTransactionError),
    ReservationReplay(PathBuf, ReservationReplayError),
    UnknownReservation(ReservationId),
    NotObserved(ReservationId),
    AlreadyReleased(ReservationId),
    ForeignActiveReservation(String),
    ReplacementCheckout(String),
    Checkpoint {
        recovery:       CheckpointRecovery,
        reservation_id: ReservationId,
        target:         Box<IntegrationTarget>,
        refusal:        CheckpointRefusal,
    },
    UnreadTargetUpstream(Box<ReleaseRead>),
    RequiresReconcileFirst(ReservationId),
    EdgeReplay(PathBuf, EdgeReplayError),
}

impl Display for ReleaseError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => error.fmt(formatter),
            Self::Git(error) => error.fmt(formatter),
            Self::Ledger(error) => error.fmt(formatter),
            Self::Transaction(error) => error.fmt(formatter),
            Self::ReservationReplay(path, error) => {
                write!(
                    formatter,
                    "reservation replay failed for {}: {error}",
                    path.display()
                )
            },
            Self::UnknownReservation(reservation_id) => {
                write!(formatter, "reservation {reservation_id} does not exist")
            },
            Self::NotObserved(reservation_id) => write!(
                formatter,
                "The repository observation has no row for reservation {reservation_id}. The reservation was not released"
            ),
            Self::AlreadyReleased(reservation_id) => {
                write!(
                    formatter,
                    "reservation {reservation_id} is already released"
                )
            },
            Self::ForeignActiveReservation(message) | Self::ReplacementCheckout(message) => {
                formatter.write_str(message)
            },
            Self::Checkpoint {
                recovery,
                reservation_id,
                target,
                refusal,
            } => fmt_checkpoint_refusal(formatter, reservation_id, target, refusal, recovery),
            Self::Uncovered(detail) => formatter.write_str(&detail.1.step()),
            Self::UnreadTargetUpstream(request) => write!(
                formatter,
                "only the remote can confirm a merge into {}",
                request.target.short_name()
            ),
            Self::RequiresReconcileFirst(id) => {
                write!(formatter, "reservation {id} requires reconciliation")
            },
            Self::EdgeReplay(path, error) => write!(
                formatter,
                "ordering replay failed for {}: {error}",
                path.display()
            ),
        }
    }
}

fn fmt_checkpoint_refusal(
    formatter: &mut Formatter<'_>,
    reservation_id: &ReservationId,
    target: &IntegrationTarget,
    refusal: &CheckpointRefusal,
    recovery: &CheckpointRecovery,
) -> fmt::Result {
    match refusal {
        CheckpointRefusal::Ownership {
            unowned_paths,
            foreign_work,
            blocking_claims,
        } => {
            write!(
                formatter,
                "Cannot prove a separate checkpoint for reservation {reservation_id}. The reservation remains active."
            )?;
            if let CheckpointRecovery::OlderClaims(older) = recovery {
                return older.fmt_refusal(formatter, *reservation_id, target);
            }
            fmt_unowned_paths(formatter, unowned_paths)?;
            fmt_blocking_claims(formatter, *reservation_id, target, blocking_claims)?;
            let mut has_open_owner = false;
            for finding in foreign_work {
                let Some(owner) = &finding.open_owner else {
                    write!(
                        formatter,
                        " The checkpoint range shares unlanded commit {} with reservation {}.",
                        finding.commit, finding.reservation_id,
                    )?;
                    continue;
                };
                has_open_owner = true;
                write!(
                    formatter,
                    " The checkpoint range shares unlanded commit {} with open reservation {} (",
                    finding.commit, finding.reservation_id,
                )?;
                if let Some(unit) = &owner.unit {
                    write!(formatter, "unit {unit}, ")?;
                }
                write!(formatter, "tip {}).", owner.tip)?;
            }
            if has_open_owner {
                write!(
                    formatter,
                    " Create a new branch from `{}` with only your own commits. Abandon the old claims. For this claim, run `cargo-berth release {reservation_id} --abandon --why 'Rebuilt on a new branch'`.",
                    target.short_name(),
                )?;
            }
            Ok(())
        },
        CheckpointRefusal::UnavailableEvidence(evidence) => fmt_unavailable_evidence(
            formatter,
            reservation_id,
            evidence.step,
            &evidence.opening,
            &evidence.diagnostic,
        ),
        CheckpointRefusal::UnsupportedGit { version } => write!(
            formatter,
            "Git {version} cannot replay merges for the checkpoint of reservation {reservation_id}. The reservation remains active."
        ),
    }
}

/// Name each path one time in each commit, then each reservation that protects it.
fn fmt_unowned_paths(
    formatter: &mut Formatter<'_>,
    unowned_paths: &[UnownedCheckpointPath],
) -> fmt::Result {
    let protecting_reservation =
        |finding: &UnownedCheckpointPath| finding.check().protecting_reservation();
    let same_protected_path = |first: &UnownedCheckpointPath, second: &UnownedCheckpointPath| {
        first.commit == second.commit
            && first.path == second.path
            && protecting_reservation(first).is_some()
            && protecting_reservation(second).is_some()
    };
    for findings in unowned_paths.chunk_by(same_protected_path) {
        if let Some(finding) = findings.first() {
            write!(
                formatter,
                " Cannot prove ownership of path {:?} in commit {}.",
                finding.path.as_str(),
                finding.commit,
            )?;
        }
        for reservation_id in findings.iter().filter_map(protecting_reservation) {
            write!(
                formatter,
                " Reservation {reservation_id} protects this path."
            )?;
        }
    }
    Ok(())
}

/// Name each claim that can own the refused work, why it blocks, and the next command.
fn fmt_blocking_claims(
    formatter: &mut Formatter<'_>,
    reservation_id: ReservationId,
    target: &IntegrationTarget,
    blocking_claims: &[BlockingCheckpointClaim],
) -> fmt::Result {
    let target = target.short_name();
    for claim in blocking_claims {
        let (id, unproved) = match claim {
            BlockingCheckpointClaim::Open(id) => {
                write!(
                    formatter,
                    " Reservation {id} of another unit is open in this worktree and can own this work."
                )?;
                continue;
            },
            BlockingCheckpointClaim::Ended(id, unproved) => (id, unproved),
        };
        write!(formatter, " Reservation {id} of another unit ended, but ")?;
        match unproved {
            UnprovedEndedWork::NotOnTarget => write!(
                formatter,
                "its work is not on `{target}`. It can own this work. When that work is on `{target}`, run `cargo-berth release {reservation_id}`."
            )?,
            UnprovedEndedWork::NoRecordedCommit => {
                formatter.write_str("berth recorded no commit of it. It can own this work.")?;
            },
            UnprovedEndedWork::MissingCommit(commit) => write!(
                formatter,
                "Git does not have its commit {commit}. It can own this work. To get the commit from a remote, run `git fetch --all`. Then run `cargo-berth release {reservation_id}`."
            )?,
            UnprovedEndedWork::GitFailed(diagnostic) => write!(
                formatter,
                "Git could not compare its work with `{target}`: {diagnostic}. It can own this work. Repair this error, then run `cargo-berth release {reservation_id}`."
            )?,
        }
    }
    if blocking_claims
        .iter()
        .any(|claim| matches!(claim, BlockingCheckpointClaim::Ended(..)))
    {
        write!(
            formatter,
            " If your unit made this work, run the `cargo-berth check` command of each path. Then run `cargo-berth release {reservation_id}`."
        )?;
    }
    Ok(())
}

fn fmt_unavailable_evidence(
    formatter: &mut Formatter<'_>,
    reservation_id: &ReservationId,
    step: Option<CheckpointEvidenceStep>,
    opening: &str,
    diagnostic: &str,
) -> fmt::Result {
    formatter.write_str(opening)?;
    if let Some(
        CheckpointEvidenceStep::MergeBases { holder }
        | CheckpointEvidenceStep::MissingHolderCommit { holder },
    ) = step
    {
        write!(
            formatter,
            " (holder reservation {holder}) for requesting reservation {reservation_id}"
        )?;
    } else {
        write!(formatter, " for reservation {reservation_id}")?;
    }
    write!(formatter, ": {diagnostic}. The reservation remains active.")?;
    if let Some(CheckpointEvidenceStep::MissingHolderCommit { holder }) = step {
        write!(
            formatter,
            " If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {holder} --retire-orphan --why <why>`."
        )?;
    }
    Ok(())
}

impl std::error::Error for ReleaseError {}

impl From<ConfigError> for ReleaseError {
    fn from(error: ConfigError) -> Self { Self::Config(error) }
}

impl From<GitError> for ReleaseError {
    fn from(error: GitError) -> Self { Self::Git(error) }
}

impl From<LedgerError> for ReleaseError {
    fn from(error: LedgerError) -> Self { Self::Ledger(error) }
}

impl From<LedgerTransactionError> for ReleaseError {
    fn from(error: LedgerTransactionError) -> Self { Self::Transaction(error) }
}

#[cfg(test)]
mod checkpoint_ownership_tests;

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::collections::HashMap;
    use std::error::Error;
    use std::path::Path;

    use serde_json::Value;
    use serde_json::json;

    use super::ObservedIntegration;
    use super::OutputEnvelope;
    use super::PendingFiles;
    use super::ReleaseError;
    use super::ReleasePayloadSeed;
    use super::ReleasePendingPaths;
    use super::ReleaseRepositoryContext;
    use super::ReleaseRetentionPlan;
    use super::Reservation;
    use super::TargetUpstreams;
    use super::evidence_operation;
    use super::integrated_release_operation;
    use super::release_error_output;
    use super::revalidate_integrated_evidence;
    use crate::alert::Alert;
    use crate::alert::CoverCause;
    use crate::edge::CrossTargetPredecessorEvidence;
    use crate::exit::BerthExit;
    use crate::fixtures;
    use crate::git::BlockingCheckpointClaim;
    use crate::git::CheckpointEvidenceStep;
    use crate::git::CheckpointRefusal;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::Reachability;
    use crate::git::UNUSED_ENTRY_REMOVAL_ADVICE;
    use crate::git::UnprovedEndedWork;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::JournalOperation;
    use crate::ledger::ReleaseSource;
    use crate::output;
    use crate::output::CoordinationRunMarkerRetirement;
    use crate::output::ReleaseDiagnostic;
    use crate::reservation::IntegrationEvidenceStatus;
    use crate::reservation::IntegrationProof;
    use crate::reservation::IntegrationWitness;
    use crate::reservation::MergeExtent;
    use crate::reservation::ProtectedReservationTip;
    use crate::reservation::ReleaseDisposition;
    use crate::reservation::RewrittenIntegrationTrunkCommit;
    use crate::scope::PathCase;
    use crate::session::SessionIdentityMappingPublication;

    #[derive(Clone, Copy)]
    enum EvidenceCase {
        MissingHolder,
        MissingTip,
        TreeAsTip,
    }

    /// Whether the reservation ended before the release under test.
    #[derive(Clone, Copy)]
    enum ReservationProgress {
        Open,
        Settled,
    }

    fn checkpoint_events(
        id: ReservationId,
        head: &GitObjectId,
        tip: &str,
        worktree_root: &str,
    ) -> Result<[super::JournalEvent; 2], serde_json::Error> {
        let event = |generation: u64,
                     mut fields: Value|
         -> Result<super::JournalEvent, serde_json::Error> {
            fields["schema_version"] = json!(2);
            fields["event_id"] = json!(ReservationId::new());
            fields["actor"] = json!({"repository": id, "worktree": id, "run": id});
            fields["at"] = json!("2026-12-14T12:13:08.000Z");
            fields["projection_generation"] = json!(generation);
            fields["reservation_id"] = json!(id);
            serde_json::from_value(fields)
        };
        let scopes = json!([{"kind":"file","path":"pending.rs"}]);
        Ok([
            event(
                1,
                json!({
                    "op":"claim", "scopes":scopes, "source":{"kind":"explicit"},
                    "purpose":{"kind":"not_provided_by_caller"}, "trunk_at_claim":head,
                    "head_snapshot":{"kind":"branch","full_ref":"refs/heads/holder","head":head},
                    "phase_start_head":head, "worktree_root":worktree_root,
                    "worktree_administrative_locator":".", "authorization":{"kind":"no_conflict"},
                    "coordination_identity_provenance":"presented",
                }),
            )?,
            event(
                2,
                json!({"op":"checkpoint","protected_tip":tip,"trunk_snapshot":head}),
            )?,
        ])
    }

    /// Only a [`ReservationProgress::Open`] reservation has `payload.cause` and the `exit_code` of
    /// [`BerthExit::ReservationUnjudged`]. Each response has `payload.reservation_state`.
    #[track_caller]
    fn assert_unjudged_evidence_answer(
        output_envelope: &OutputEnvelope,
        evidence_case: EvidenceCase,
        reservation_progress: ReservationProgress,
    ) -> Result<(), serde_json::Error> {
        match reservation_progress {
            ReservationProgress::Settled => {
                output::assert_release_answer(output_envelope, BerthExit::Clear, "already_ended")
            },
            ReservationProgress::Open => {
                output::assert_release_answer(
                    output_envelope,
                    BerthExit::ReservationUnjudged,
                    "open",
                )?;
                let kind = match evidence_case {
                    EvidenceCase::MissingHolder => "holder_unavailable",
                    EvidenceCase::MissingTip => "object_missing",
                    EvidenceCase::TreeAsTip => "git_inconclusive",
                };
                let envelope = serde_json::to_value(output_envelope)?;
                assert_eq!(envelope["payload"]["cause"]["kind"], kind, "{envelope}");
                Ok(())
            },
        }
    }

    /// Build the record of a release that checks the evidence again, for one
    /// [`ReservationProgress`].
    fn evidence_append(
        release_repository_context: &super::ReleaseRepositoryContext<'_>,
        reservation: &super::Reservation,
        tip: &ProtectedReservationTip,
        head: &GitObjectId,
        reservation_progress: ReservationProgress,
    ) -> Result<super::ReleaseAppend, Box<dyn Error>> {
        let prior = IntegrationEvidenceStatus::NotIntegrated;
        match reservation_progress {
            ReservationProgress::Settled => {
                let super::ReleasePlan::Append(release_append) = super::released_evidence_plan(
                    release_repository_context,
                    reservation,
                    tip,
                    ReleaseDisposition::Integrated,
                    &prior,
                ) else {
                    return Err("an integrated disposition must revalidate its evidence".into());
                };
                Ok(*release_append)
            },
            ReservationProgress::Open => {
                let release_append = super::outstanding_operation(
                    release_repository_context,
                    reservation,
                    tip,
                    head,
                    &prior,
                );
                assert!(matches!(
                    release_append.operation,
                    JournalOperation::EvidenceRevalidated {
                        edit_blocking_status: super::EditBlockingStatus::Blocking,
                        ..
                    }
                ));
                Ok(release_append)
            },
        }
    }

    fn git(checkout: &Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = fixtures::fixture_git_command()
            .current_dir(checkout)
            .args(args)
            .bounded_output()?;
        fixtures::assert_success(&output);
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    /// Make a repository with one commit, and return the path of a holder worktree without a
    /// folder. Git still lists this worktree, so its absent folder can hold edits.
    fn repository_with_absent_holder(checkout: &Path) -> Result<String, Box<dyn Error>> {
        git(checkout, &["init", "-q", "-b", "main"])?;
        git(
            checkout,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        )?;
        let absent = checkout.canonicalize()?.join("absent");
        let absent = absent.to_str().ok_or("the test folder is not UTF-8")?;
        git(
            checkout,
            &["worktree", "add", "--quiet", "--detach", absent],
        )?;
        std::fs::remove_dir_all(absent)?;
        Ok(absent.to_owned())
    }

    fn assert_missing_tip_after_missing_witness(
        context: &ReleaseRepositoryContext<'_>,
        reservation: &Reservation,
        tip: &ProtectedReservationTip,
    ) -> Result<(), Box<dyn Error>> {
        let missing_both = evidence_operation(
            context,
            reservation,
            IntegrationEvidenceStatus::ObjectUnknown,
            tip.clone(),
            ReleaseDiagnostic::MissingObject("b".repeat(40).parse()?),
        );
        assert!(matches!(
            missing_both.retention_plan,
            ReleaseRetentionPlan::Preserve
        ));
        let output = missing_both.payload_seed.into_output(
            CoordinationRunMarkerRetirement::AlreadyAbsent,
            SessionIdentityMappingPublication::Published,
        );
        assert_unjudged_evidence_answer(
            &output,
            EvidenceCase::MissingTip,
            ReservationProgress::Open,
        )?;
        Ok(())
    }

    fn assert_unread_tip_after_missing_witness(
        context: &ReleaseRepositoryContext<'_>,
        tip: &ProtectedReservationTip,
    ) -> Result<(), Box<dyn Error>> {
        let witness = "b".repeat(40).parse::<GitObjectId>()?;
        let append = evidence_operation(
            context,
            context.reservation,
            IntegrationEvidenceStatus::ObjectUnknown,
            tip.clone(),
            ReleaseDiagnostic::MissingObject(witness.clone()),
        );
        assert!(matches!(
            append.retention_plan,
            ReleaseRetentionPlan::Preserve
        ));
        assert!(
            matches!(&append.payload_seed, ReleasePayloadSeed::EvidenceRevalidated {
            diagnostic: ReleaseDiagnostic::MissingWitnessWithUnreadTip { witness: missing, failure }, ..
        } if *missing == witness && !failure.is_empty())
        );
        let output = append.payload_seed.into_output(
            CoordinationRunMarkerRetirement::AlreadyAbsent,
            SessionIdentityMappingPublication::Published,
        );
        assert_unjudged_evidence_answer(
            &output,
            EvidenceCase::MissingTip,
            ReservationProgress::Open,
        )?;
        let text = output.render_text();
        assert!(
            text.contains(&format!("Git object {witness} is missing")),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "Cannot read the protected commit {}",
                tip.as_ref()
            )),
            "{text}"
        );
        assert!(text.contains("resolves to a tree object"), "{text}");
        Ok(())
    }

    fn release_diagnostic(
        evidence_case: EvidenceCase,
        reservation_progress: ReservationProgress,
    ) -> Result<String, Box<dyn Error>> {
        let checkout = tempfile::tempdir()?;
        let absent = repository_with_absent_holder(checkout.path())?;
        let repository = super::RepositorySnapshot::discover(checkout.path())?;
        let head = repository.head_object_id()?.clone();
        let tip = match evidence_case {
            EvidenceCase::MissingHolder => head.to_string(),
            EvidenceCase::MissingTip => "a".repeat(40),
            EvidenceCase::TreeAsTip => git(checkout.path(), &["rev-parse", "HEAD^{tree}"])?,
        };
        let id = ReservationId::new();
        let events = checkpoint_events(id, &head, &tip, &absent)?;
        let scopes = json!([{"kind":"file","path":"pending.rs"}]);
        let reservations = super::RetainedReservationSet::replay(&events)?;
        let reservation = reservations.reservation(id)?;
        let key = json!({"trunk":head,"head":head,"working_tree":{"tracked_paths":[],"untracked_paths":[]}});
        let extent: MergeExtent = if matches!(evidence_case, EvidenceCase::MissingHolder) {
            let observed: MergeExtent =
                serde_json::from_value(json!({"status":"protected","key":key,"scopes":scopes}))?;
            observed.unavailable(MergeExtent::holder_unavailable(reservation.worktree_root()))
        } else {
            serde_json::from_value(json!({"status":"empty","key":key}))?
        };
        let target = IntegrationTarget::from_branch_argument("main")?;
        let release_repository_context = super::ReleaseRepositoryContext {
            repository: &repository,
            repository_trunk: &target,
            coordination_events: &events,
            reservations: &reservations,
            judging_branch: super::ReservationJudgingBranch::RepositoryTrunk(&target),
            holder_worktree: super::HolderWorktree::Different,
            reservation,
            scopes: reservation.scopes(),
            merge_extent: &extent,
            observed_integration: ObservedIntegration::NoHistoricalProof,
            target_upstreams: &TargetUpstreams::default(),
        };
        let tip = tip.parse()?;
        let release_append = evidence_append(
            &release_repository_context,
            reservation,
            &tip,
            &head,
            reservation_progress,
        )?;
        if matches!(reservation_progress, ReservationProgress::Open) {
            match evidence_case {
                EvidenceCase::MissingTip => {
                    assert!(matches!(
                        release_append.retention_plan,
                        ReleaseRetentionPlan::Preserve
                    ));
                    assert_missing_tip_after_missing_witness(
                        &release_repository_context,
                        reservation,
                        &tip,
                    )?;
                    let other = evidence_operation(
                        &release_repository_context,
                        reservation,
                        IntegrationEvidenceStatus::ObjectUnknown,
                        ProtectedReservationTip::from(head),
                        ReleaseDiagnostic::MissingObject(tip.as_ref().clone()),
                    );
                    assert!(matches!(
                        other.retention_plan,
                        ReleaseRetentionPlan::RetainProtectedTip { .. }
                    ));
                },
                EvidenceCase::MissingHolder | EvidenceCase::TreeAsTip => {
                    assert!(matches!(
                        release_append.retention_plan,
                        ReleaseRetentionPlan::RetainProtectedTip { .. }
                    ));
                    if matches!(evidence_case, EvidenceCase::TreeAsTip) {
                        assert_unread_tip_after_missing_witness(&release_repository_context, &tip)?;
                    }
                },
            }
        }
        let output = release_append.payload_seed.into_output(
            CoordinationRunMarkerRetirement::AlreadyAbsent,
            SessionIdentityMappingPublication::Published,
        );
        assert_unjudged_evidence_answer(&output, evidence_case, reservation_progress)?;
        let envelope = serde_json::to_value(output)?;
        assert_eq!(envelope["status"], "object_unknown");
        Ok(envelope["message"]
            .as_str()
            .ok_or("no message")?
            .replace(&id.to_string(), "<id>")
            .replace(&absent, "/repo/absent"))
    }

    #[test]
    fn refusal_for_an_unverified_holder_gives_the_safe_entry_removal() -> Result<(), Box<dyn Error>>
    {
        let checkout = tempfile::tempdir()?;
        let absent = repository_with_absent_holder(checkout.path())?;
        let repository = super::RepositorySnapshot::discover(checkout.path())?;
        let head = repository.head_object_id()?.clone();
        let id = ReservationId::new();
        let events = checkpoint_events(id, &head, &head.to_string(), &absent)?;
        let reservations = super::RetainedReservationSet::replay(&events)?;

        let Err(super::ReleaseRejection::ForeignActiveReservation(message)) =
            super::require_absent_holder(&repository, reservations.reservation(id)?)
        else {
            return Err("a listed holder without a folder must refuse the release".into());
        };

        assert!(
            message.ends_with(&format!(
                "{UNUSED_ENTRY_REMOVAL_ADVICE} Run `cargo-berth release {id}` again."
            )),
            "{message}"
        );
        Ok(())
    }

    #[test]
    fn release_diagnostic_missing_holder() -> Result<(), Box<dyn Error>> {
        let message = release_diagnostic(EvidenceCase::MissingHolder, ReservationProgress::Open)?;
        assert_eq!(
            message,
            "Reservation <id> remains outstanding. Berth cannot derive the merge extent because the holder worktree /repo/absent is unavailable. Berth cannot verify its remaining edits. Restore access to the holder worktree. Run `cargo-berth release <id>` again."
        );
        Ok(())
    }

    #[test]
    fn release_diagnostic_missing_object() -> Result<(), Box<dyn Error>> {
        let message = release_diagnostic(EvidenceCase::MissingTip, ReservationProgress::Open)?;
        assert!(
            message.contains(&format!(
                "Git object {} is missing. Restore the missing Git objects.",
                "a".repeat(40)
            )),
            "{message}"
        );
        Ok(())
    }

    #[test]
    fn release_diagnostic_inconclusive() -> Result<(), Box<dyn Error>> {
        let message = release_diagnostic(EvidenceCase::TreeAsTip, ReservationProgress::Open)?;
        assert!(
            message.contains("No Git object is known to be missing."),
            "{message}"
        );
        assert!(message.contains("merge-base"), "{message}");
        assert!(!message.contains("missing Git objects"));
        Ok(())
    }

    #[test]
    fn release_diagnostic_settled() -> Result<(), Box<dyn Error>> {
        let message = release_diagnostic(EvidenceCase::TreeAsTip, ReservationProgress::Settled)?;
        assert!(message.contains("was already released"));
        assert!(!message.contains("missing Git objects"), "{message}");
        assert!(message.contains("merge-base"), "{message}");
        let missing = release_diagnostic(EvidenceCase::MissingTip, ReservationProgress::Settled)?;
        assert!(missing.contains(&format!(
            "Git object {} is missing. Restore the missing Git objects.",
            "a".repeat(40)
        )));
        Ok(())
    }

    #[test]
    fn refusal_recovery_checkpoint_evidence() -> Result<(), Box<dyn Error>> {
        let id = ReservationId::new();
        let failure = ReleaseError::Checkpoint {
            recovery:       super::CheckpointRecovery::Standard,
            reservation_id: id,
            target:         Box::new(IntegrationTarget::from_branch_argument("main")?),
            refusal:        CheckpointRefusal::unresolved_holder_head("/repo"),
        };
        let output = super::release_error_output(failure);
        output::assert_release_answer(&output, BerthExit::UsageError, "open")?;
        assert_eq!(
            output.render_text(),
            format!(
                "Cannot read the holder HEAD at /repo for reservation {id}: the worktree registry has no resolved HEAD. The reservation remains active. Restore the checkpoint evidence. Run `cargo-berth release {id}`."
            )
        );
        Ok(())
    }

    #[test]
    fn a_blocking_claim_names_the_git_failure() -> Result<(), Box<dyn Error>> {
        let id = ReservationId::new();
        let ended = ReservationId::new();
        let failure = ReleaseError::Checkpoint {
            recovery:       super::CheckpointRecovery::Standard,
            reservation_id: id,
            target:         Box::new(IntegrationTarget::from_branch_argument("main")?),
            refusal:        CheckpointRefusal::Ownership {
                unowned_paths:   Vec::new(),
                foreign_work:    Vec::new(),
                blocking_claims: vec![BlockingCheckpointClaim::Ended(
                    ended,
                    UnprovedEndedWork::GitFailed("bad object".to_owned()),
                )],
            },
        };
        assert_eq!(
            failure.to_string(),
            format!(
                "Cannot prove a separate checkpoint for reservation {id}. The reservation remains active. Reservation {ended} of another unit ended, but Git could not compare its work with `main`: bad object. It can own this work. Repair this error, then run `cargo-berth release {id}`. If your unit made this work, run the `cargo-berth check` command of each path. Then run `cargo-berth release {id}`."
            )
        );
        Ok(())
    }

    #[test]
    fn refusal_recovery_release_id() -> Result<(), Box<dyn Error>> {
        let id = ReservationId::new();
        let output = super::release_error_output(ReleaseError::UnknownReservation(id));
        output::assert_release_answer(&output, BerthExit::UsageError, "not_found")?;
        assert_eq!(
            output.render_text(),
            format!(
                "reservation {id} does not exist. Run `cargo-berth board --json` to list reservations."
            )
        );
        Ok(())
    }

    #[test]
    fn a_second_disposition_is_refused_for_a_reservation_that_ended() -> Result<(), Box<dyn Error>>
    {
        let id = ReservationId::new();
        let other = ReservationId::new();
        let alerts = vec![Alert::TargetUncovered {
            target:               IntegrationTarget::from_branch_argument("integration")?,
            waiting_reservations: vec![id, other],
            cause:                CoverCause::NoCheckout,
        }];
        let plain = OutputEnvelope::release_ended_without_evidence(
            id,
            ReleaseDisposition::Abandoned("discarded work".parse()?),
        );
        let explicit = release_error_output(ReleaseError::AlreadyReleased(id));
        for (output, exit) in [(plain, BerthExit::Clear), (explicit, BerthExit::UsageError)] {
            let answer = output.with_alerts(alerts.clone()).without_ended_waits(id);
            output::assert_release_answer(&answer, exit, "already_ended")?;
            let payload = serde_json::to_value(answer)?;
            assert_eq!(
                payload["payload"]["alerts"][0]["data"]["waiting_reservations"],
                json!([other])
            );
        }
        Ok(())
    }

    #[test]
    fn release_refuses_a_retained_reservation_without_an_observation() -> Result<(), Box<dyn Error>>
    {
        let retained = ReservationId::new();
        let head = "1".repeat(40);
        let events = checkpoint_events(retained, &head.parse()?, &head, "/repo/absent")?;
        let reservations = super::RetainedReservationSet::replay(&events)?;
        let snapshot = super::edge::RepositorySnapshot::new(
            IntegrationTarget::from_branch_argument("main")?,
            BTreeMap::new(),
            HashMap::new(),
            Vec::new(),
            Vec::new(),
            CrossTargetPredecessorEvidence::default(),
        );

        let error = super::observed_evidence(&snapshot, &reservations, retained)
            .err()
            .ok_or("a retained reservation without a row must stop the release")?;
        let output = super::release_error_output(error);
        assert_eq!(output.exit_code, BerthExit::LedgerUnreadable);
        assert_eq!(
            output.render_text(),
            format!(
                "cargo-berth release failed. The repository observation has no row for reservation {retained}. The reservation was not released. Check the repository and ledger with `cargo-berth board --json`."
            )
        );
        assert!(matches!(
            super::observed_evidence(&snapshot, &reservations, ReservationId::new()),
            Ok(None)
        ));
        Ok(())
    }

    #[test]
    fn release_errors_name_the_journal_or_reservation() {
        let id = crate::ids::ReservationId::new();
        let event = crate::ids::EventId::new();
        let error = super::ReservationReplayError::UnknownReservation(id);
        assert_eq!(
            super::ReleaseError::ReservationReplay("/ledger/journal.ndjson".into(), error)
                .to_string(),
            format!(
                "reservation replay failed for /ledger/journal.ndjson: journal operation names unknown reservation {id}"
            )
        );
        assert_eq!(
            super::ReleaseError::EdgeReplay(
                "/ledger/journal.ndjson".into(),
                super::EdgeReplayError::MissingDeclaration(event)
            )
            .to_string(),
            format!(
                "ordering replay failed for /ledger/journal.ndjson: ordering edge declaration {event} is absent from the journal"
            )
        );
        assert_eq!(
            super::ReleaseError::RequiresReconcileFirst(id).to_string(),
            format!("reservation {id} requires reconciliation")
        );
    }

    macro_rules! checkpoint_evidence_message {
        ($test:ident, $step:ident, $subject:literal, $diagnostic:literal, $opening:literal) => {
            #[test]
            fn $test() -> Result<(), Box<dyn Error>> {
                let reservation_id = ReservationId::new();
                let failure = ReleaseError::Checkpoint {
                    recovery: super::CheckpointRecovery::Standard,
                    reservation_id,
                    target: Box::new(IntegrationTarget::from_branch_argument("main")?),
                    refusal: CheckpointEvidenceStep::$step.refusal($subject, $diagnostic),
                };
                assert_eq!(
                    failure.to_string(),
                    format!(
                        "{} for reservation {reservation_id}: {}. The reservation remains active.",
                        $opening, $diagnostic,
                    ),
                );
                Ok(())
            }
        };
    }

    checkpoint_evidence_message!(
        checkpoint_ancestry_message,
        Ancestry,
        "tip from base",
        "git merge-base --is-ancestor exited 128",
        "Cannot verify the ancestry of tip from base"
    );
    checkpoint_evidence_message!(
        checkpoint_claim_boundary_message,
        ClaimBoundary,
        "base",
        "reservations A and B also start at this commit",
        "Cannot select a claim boundary from base"
    );
    checkpoint_evidence_message!(
        checkpoint_commit_paths_message,
        CommitPaths,
        "base..tip",
        "git log exited 128",
        "Cannot read the changed paths in base..tip"
    );
    checkpoint_evidence_message!(
        checkpoint_git_version_message,
        GitVersion,
        "/repo",
        "git --version returned no version",
        "Cannot read the Git version in /repo"
    );
    checkpoint_evidence_message!(
        checkpoint_holder_head_message,
        HolderHead,
        "/repo/holder",
        "the worktree registry has no resolved HEAD",
        "Cannot read the holder HEAD at /repo/holder"
    );
    checkpoint_evidence_message!(
        checkpoint_inherited_commit_message,
        InheritedCommit,
        "parent A and tree B",
        "git hash-object exited 128",
        "Cannot write an inherited commit for parent A and tree B"
    );
    checkpoint_evidence_message!(
        checkpoint_inherited_tree_message,
        InheritedTree,
        "base^{tree}",
        "git rev-parse exited 128",
        "Cannot read the inherited tree of base^{tree}"
    );
    checkpoint_evidence_message!(
        checkpoint_kept_commit_message,
        KeptCommit,
        "tip",
        "git commit expression \"tip\" does not resolve",
        "Cannot read the kept commit tip"
    );

    #[test]
    fn other_merge_base_failures_omit_the_retirement_command() -> Result<(), Box<dyn Error>> {
        let requester = ReservationId::new();
        let holder = ReservationId::new();
        let failure = ReleaseError::Checkpoint {
            recovery:       super::CheckpointRecovery::Standard,
            reservation_id: requester,
            target:         Box::new(IntegrationTarget::from_branch_argument("main")?),
            refusal:        CheckpointEvidenceStep::MergeBases { holder }.refusal(
                "A and B",
                "git merge-base exited 128: fatal: Not a valid commit name A",
            ),
        };
        assert_eq!(
            failure.to_string(),
            format!(
                "Cannot read the merge bases of A and B (holder reservation {holder}) for requesting reservation {requester}: git merge-base exited 128: fatal: Not a valid commit name A. The reservation remains active."
            ),
        );
        Ok(())
    }

    #[test]
    fn missing_holder_commit_names_both_reservations_and_the_owner_command()
    -> Result<(), Box<dyn Error>> {
        let requester = ReservationId::new();
        let holder = ReservationId::new();
        let missing = "08e87b0bfb87f95bb0dca375ea28c0323b9ed8d5";
        let failure = ReleaseError::Checkpoint {
            recovery:       super::CheckpointRecovery::Standard,
            reservation_id: requester,
            target:         Box::new(IntegrationTarget::from_branch_argument("main")?),
            refusal:        CheckpointEvidenceStep::MissingHolderCommit { holder }.refusal(
                format_args!("A and {missing}"),
                format_args!("git merge-base exited 128: fatal: Not a valid commit name {missing}"),
            ),
        };
        assert_eq!(
            failure.to_string(),
            format!(
                "Cannot read the merge bases of A and {missing} (holder reservation {holder}) for requesting reservation {requester}: git merge-base exited 128: fatal: Not a valid commit name {missing}. The reservation remains active. If the holder's worktree and branch are both gone, the holder's owner can run `cargo-berth resolve {holder} --retire-orphan --why <why>`."
            ),
        );
        Ok(())
    }

    checkpoint_evidence_message!(
        checkpoint_merge_conflicts_message,
        MergeConflicts,
        "merge and replay tree A",
        "git merge-tree omitted conflict messages",
        "Cannot verify merge conflict paths for merge and replay tree A"
    );
    checkpoint_evidence_message!(
        checkpoint_merge_history_message,
        MergeHistory,
        "tip ^base",
        "git rev-list exited 128",
        "Cannot read the merge history of tip ^base"
    );
    checkpoint_evidence_message!(
        checkpoint_merge_replay_message,
        MergeReplay,
        "tip with parents A and B",
        "git merge-tree failed: missing object",
        "Cannot replay merge tip with parents A and B"
    );

    #[test]
    fn checkpoint_path_case_message() -> Result<(), Box<dyn Error>> {
        let common = tempfile::tempdir()?;
        let path = common.path().join("config");
        std::fs::write(&path, "[core]\nignoreCase = unknown\n")?;
        let error = PathCase::read(common.path())
            .err()
            .ok_or("expected a parse failure")?;
        let reservation_id = ReservationId::new();
        let failure = ReleaseError::Checkpoint {
            recovery: super::CheckpointRecovery::Standard,
            reservation_id,
            target: Box::new(IntegrationTarget::from_branch_argument("main")?),
            refusal: CheckpointRefusal::path_case(&error),
        };
        assert_eq!(
            failure.to_string(),
            format!(
                "Cannot parse the Git path-case policy at {} for reservation {reservation_id}: invalid core.ignoreCase Boolean value: unknown. The reservation remains active.",
                path.display()
            )
        );
        Ok(())
    }

    checkpoint_evidence_message!(
        checkpoint_path_encoding_message,
        PathEncoding,
        "\"bad\\xff.rs\"",
        "invalid utf-8 sequence of 1 bytes from index 3",
        "Cannot read the reservation scope for path \"bad\\xff.rs\""
    );
    checkpoint_evidence_message!(
        checkpoint_recovery_command_message,
        RecoveryCommand,
        "file.rs",
        "the path in commit tip cannot be rendered as a shell argument",
        "Cannot render the recovery command for path file.rs"
    );
    checkpoint_evidence_message!(
        checkpoint_missing_target_branch_message,
        MissingTargetBranch,
        "refs/heads/integration",
        "the branch is missing and the checkpoint ends at tip before HEAD",
        "Cannot verify the checkpoint against target branch refs/heads/integration"
    );
    checkpoint_evidence_message!(
        checkpoint_tree_changes_message,
        TreeChanges,
        "A and B",
        "git diff-tree exited 128",
        "Cannot read the tree changes between A and B"
    );
    checkpoint_evidence_message!(
        checkpoint_unlanded_commit_message,
        UnlandedCommit,
        "tip ^base",
        "git rev-list exited 128",
        "Cannot read a shared unlanded commit in tip ^base"
    );
    checkpoint_evidence_message!(
        checkpoint_worktree_registry_message,
        WorktreeRegistry,
        "/repo",
        "git worktree failed: missing worktree",
        "Cannot read the worktree registry in /repo"
    );

    #[test]
    fn checkpoint_paths_distinguish_fresh_observations_from_unavailable_extents()
    -> Result<(), Box<dyn Error>> {
        let key = serde_json::json!({
            "trunk": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "head": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "working_tree": {"tracked_paths": [], "untracked_paths": []},
        });
        let declaration = serde_json::json!({
            "status": "not_derived",
            "protection": [{"kind": "file", "path": "pending.rs"}],
        });
        let protected = serde_json::json!({
            "status": "protected", "key": key,
            "scopes": [{"kind": "file", "path": "pending.rs"}],
        });
        let empty = serde_json::json!({"status": "empty", "key": key});
        let unavailable = |retained| {
            serde_json::json!({
                "status": "unavailable", "retained_evidence": retained, "failure": "git unavailable",
            })
        };
        for (extent, expected_paths, expected_cause) in [
            (
                declaration.clone(),
                Value::Null,
                "the ledger has no merge extent observation",
            ),
            (
                unavailable(declaration),
                Value::Null,
                "the merge extent observation failed: git unavailable",
            ),
            (
                unavailable(protected.clone()),
                Value::Null,
                "the merge extent observation failed: git unavailable",
            ),
            (
                unavailable(empty.clone()),
                Value::Null,
                "the merge extent observation failed: git unavailable",
            ),
            (empty, serde_json::json!([]), ""),
            (protected, serde_json::json!(["pending.rs"]), ""),
        ] {
            let extent: MergeExtent = serde_json::from_value(extent)?;
            let reservation_id = ReservationId::new();
            let output = ReleasePayloadSeed::Checkpointed {
                reservation_id,
                protected_tip: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".parse()?,
                trunk_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse()?,
                pending_paths: ReleasePendingPaths::from_extent(
                    &extent,
                    &"/repo/phase".parse()?,
                    |paths| PendingFiles::new("main".to_owned(), paths, |_| true),
                ),
                unreserved_files: Vec::new(),
            }
            .into_output(
                CoordinationRunMarkerRetirement::AlreadyAbsent,
                SessionIdentityMappingPublication::Published,
            );
            assert!(output.saved_checkpoint());
            output::assert_release_answer(&output, BerthExit::ReservationOpen, "open")?;
            let envelope = serde_json::to_value(output)?;
            let data = &envelope["payload"]["data"];
            assert_eq!(envelope["status"], "outstanding");
            assert_eq!(data["pending_paths"], expected_paths);
            if expected_paths.is_null() {
                assert_eq!(data["status"], "checkpointed_pending_paths_unavailable");
                assert!(data.get("pending_paths").is_none());
                assert_eq!(
                    envelope["message"],
                    format!(
                        "Reservation {reservation_id} is outstanding at protected tip bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb. The checkpoint is saved. Cannot list pending paths for worktree /repo/phase because {expected_cause}. Restore access to the worktree. Run `cargo-berth release {reservation_id}`."
                    )
                );
            } else {
                assert_eq!(data["status"], "checkpointed");
                let suffix = if expected_paths == serde_json::json!([]) {
                    "."
                } else {
                    ". Files that differ from main (aaaaaaaa): pending.rs."
                };
                assert_eq!(
                    envelope["message"],
                    format!(
                        "Reservation {reservation_id} is outstanding at protected tip bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb{suffix} The checkpoint is saved."
                    )
                );
            }
        }
        Ok(())
    }

    #[test]
    fn resnapshot_message_names_why_pending_paths_are_unavailable() -> Result<(), Box<dyn Error>> {
        let declaration = serde_json::json!({
            "status": "not_derived",
            "protection": [{"kind": "file", "path": "pending.rs"}],
        });
        let unavailable = serde_json::json!({
            "status": "unavailable",
            "retained_evidence": declaration,
            "failure": "Git could not compare /repo/phase with the integration target",
        });
        for (extent, expected_cause) in [
            (declaration, "the ledger has no merge extent observation"),
            (
                unavailable,
                "the merge extent observation failed: Git could not compare /repo/phase with the integration target",
            ),
        ] {
            let extent: MergeExtent = serde_json::from_value(extent)?;
            let reservation_id = ReservationId::new();
            let output = ReleasePayloadSeed::Resnapshotted {
                reservation_id,
                protected_tip: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".parse()?,
                trunk_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse()?,
                pending_paths: ReleasePendingPaths::from_extent(
                    &extent,
                    &"/repo/phase".parse()?,
                    |paths| PendingFiles::new("main".to_owned(), paths, |_| true),
                ),
                unreserved_files: Vec::new(),
            }
            .into_output(
                CoordinationRunMarkerRetirement::AlreadyAbsent,
                SessionIdentityMappingPublication::Published,
            );
            assert!(output.saved_checkpoint());
            output::assert_release_answer(&output, BerthExit::ReservationOpen, "open")?;
            let envelope = serde_json::to_value(output)?;
            assert_eq!(envelope["status"], "outstanding");
            let data = &envelope["payload"]["data"];
            assert_eq!(data["status"], "resnapshotted_pending_paths_unavailable");
            assert!(data.get("pending_paths").is_none());
            assert_eq!(
                envelope["message"],
                format!(
                    "Reservation {reservation_id} now retains protected tip bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb. The checkpoint is saved. Cannot list pending paths for worktree /repo/phase because {expected_cause}. Restore access to the worktree. Run `cargo-berth release {reservation_id}`."
                )
            );
        }
        Ok(())
    }

    #[test]
    fn empty_extent_release_retains_the_historical_witness_in_its_disposition_and_action()
    -> Result<(), Box<dyn Error>> {
        let reservation_id = ReservationId::new();
        let protected_tip: ProtectedReservationTip =
            "1111111111111111111111111111111111111111".parse()?;
        let historical: RewrittenIntegrationTrunkCommit =
            "2222222222222222222222222222222222222222".parse()?;
        for (witness, expected_disposition, expected_retained_commit) in [
            (
                IntegrationWitness::EvaluatedTrunk,
                ReleaseDisposition::Integrated,
                protected_tip.as_ref(),
            ),
            (
                IntegrationWitness::Historical(historical.clone()),
                ReleaseDisposition::RewrittenIntegration(historical.clone()),
                historical.as_ref(),
            ),
        ] {
            let release = integrated_release_operation(reservation_id, &protected_tip, &witness);
            assert!(matches!(
                release.operation,
                JournalOperation::Release { reservation_id: id, release }
                    if id == reservation_id
                        && release.disposition() == expected_disposition
                        && release.source() == Some(ReleaseSource::Command)
            ));
            assert!(matches!(
                release.payload_seed,
                ReleasePayloadSeed::Released { reservation_id: id, disposition }
                    if id == reservation_id && disposition == expected_disposition
            ));
            let (retained_id, retained_commit) = match release.retention_plan {
                ReleaseRetentionPlan::RetainProtectedTip {
                    reservation_id,
                    protected_tip,
                } => (reservation_id, protected_tip.as_ref().clone()),
                ReleaseRetentionPlan::RetainIntegrationWitness {
                    reservation_id,
                    witness,
                } => (reservation_id, witness.as_ref().clone()),
                ReleaseRetentionPlan::Preserve => {
                    return Err("a release must retain its integration evidence".into());
                },
            };
            assert_eq!(retained_id, reservation_id);
            assert_eq!(&retained_commit, expected_retained_commit);
        }
        Ok(())
    }

    #[test]
    fn release_preserves_reachable_historical_evidence_without_current_trunk_replay()
    -> Result<(), Box<dyn Error>> {
        let historical: GitObjectId = "1111111111111111111111111111111111111111".parse()?;
        let current_trunk = "2222222222222222222222222222222222222222".parse()?;
        for proof in [
            IntegrationProof::ScopedPatchEquivalent,
            IntegrationProof::RewrittenWitnessAncestor,
        ] {
            let witness = IntegrationWitness::Historical(historical.clone().into());
            let materialized = IntegrationEvidenceStatus::Integrated {
                trunk_oid: historical.clone(),
                proof,
                witness: witness.clone(),
            };
            let replayed = Cell::new(false);
            let evidence = revalidate_integrated_evidence(
                &materialized,
                &current_trunk,
                |commit| {
                    assert_eq!(commit, &historical);
                    Ok(Reachability::Ancestor)
                },
                || {
                    replayed.set(true);
                    Ok(IntegrationEvidenceStatus::TrunkRewritten)
                },
            )
            .map_err(|_| "unexpected Git error")?;
            assert_eq!(
                evidence,
                IntegrationEvidenceStatus::Integrated {
                    trunk_oid: current_trunk.clone(),
                    proof: IntegrationProof::RewrittenWitnessAncestor,
                    witness,
                }
            );
            assert!(!replayed.get());
        }
        Ok(())
    }

    #[test]
    fn release_replays_current_trunk_only_for_evaluated_trunk_or_unreachable_witness()
    -> Result<(), Box<dyn Error>> {
        let historical: GitObjectId = "1111111111111111111111111111111111111111".parse()?;
        let current_trunk: GitObjectId = "2222222222222222222222222222222222222222".parse()?;
        let historical_witness = IntegrationWitness::Historical(historical.clone().into());
        let fallback = IntegrationEvidenceStatus::Integrated {
            trunk_oid: current_trunk.clone(),
            proof:     IntegrationProof::ProtectedTipAncestor,
            witness:   IntegrationWitness::EvaluatedTrunk,
        };
        for (witness, reachability, expected, should_replay, should_check_witness) in [
            (
                historical_witness.clone(),
                Reachability::NotAncestor,
                fallback.clone(),
                true,
                true,
            ),
            (
                historical_witness,
                Reachability::ObjectUnknown,
                IntegrationEvidenceStatus::ObjectUnknown,
                false,
                true,
            ),
            (
                IntegrationWitness::EvaluatedTrunk,
                Reachability::Ancestor,
                fallback.clone(),
                true,
                false,
            ),
        ] {
            let materialized = IntegrationEvidenceStatus::Integrated {
                trunk_oid: historical.clone(),
                proof: IntegrationProof::ScopedPatchEquivalent,
                witness,
            };
            let replayed = Cell::new(false);
            let checked_witness = Cell::new(false);
            let evidence = revalidate_integrated_evidence(
                &materialized,
                &current_trunk,
                |_| {
                    checked_witness.set(true);
                    Ok(reachability)
                },
                || {
                    replayed.set(true);
                    Ok(fallback.clone())
                },
            )
            .map_err(|_| "unexpected Git error")?;
            assert_eq!(evidence, expected);
            assert_eq!(replayed.get(), should_replay);
            assert_eq!(checked_witness.get(), should_check_witness);
        }
        Ok(())
    }
}
