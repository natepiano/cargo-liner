//! Atomic ordinary, named and first-touch reservation acquisition.

use std::convert::Infallible;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::ClaimAnswerPolicy;
use super::authorization;
use super::authorization::AnswerKind;
use super::authorization::AnsweringWorktree;
use super::authorization::OrderingContext;
use super::authorization::OrderingRequester;
use super::failure::ClaimError;
use super::failure::ClaimRejection;
use super::incomplete_answer::IncompleteClaimAnswerRejection;
use super::phase_candidate::PhaseReservationCandidate;
use super::post_write_protection::FreePathDecision;
use super::post_write_protection::PostWriteProtection;
use super::recovery_command::ClaimRecoveryCommand;
use super::repository_facts;
use super::repository_facts::ClaimRepositoryFacts;
use super::request::ClaimCoordinationRunSelection;
use super::request::ClaimRequest;
use super::request::ClaimReservationSelection;
use super::request::ClaimRunValidation;
use super::request::ClaimRunValidationError;
use super::request::ClaimValidationContext;
use crate::answer::AuthorizedOverlap;
use crate::answer::AuthorizedOverlapSet;
use crate::answer::ClaimSequenceBinding;
use crate::answer::ConflictAuthorization;
use crate::answer::ContradictedOrdering;
use crate::answer::OrderingReplacement;
use crate::answer::OverlapApprover;
use crate::answer::OverlapAuthorizationRequest;
use crate::answer::PermissiveOverlapAuthorizationRequest;
use crate::answer::RecordedOrderings;
use crate::config::BerthConfig;
use crate::config::DefaultAnswer;
use crate::config::Enrollment;
use crate::coordination_identity::CoordinationIdentityProvenance;
use crate::coordination_identity::CoordinationIdentityRejection;
use crate::coordination_identity::RecoveryCommandLine;
use crate::edge::CycleFreeOrderingOperation;
use crate::edge::OrderingCycle;
use crate::edge::OrderingDeclarationError;
use crate::git;
use crate::git::RepositorySnapshot;
use crate::ids::CoordinationRunId;
use crate::ids::ReservationId;
use crate::ids::WireOrderedReservationIds;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::AnswerSubject;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::CheckIdentity;
use crate::ledger::ClaimAppend;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::ClaimSource;
use crate::ledger::ClaimTarget;
use crate::ledger::CommittedActionValidation;
use crate::ledger::EditAuthorization;
use crate::ledger::ExplicitWidenReason;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalOperation;
use crate::ledger::JournalRelease;
use crate::ledger::Ledger;
use crate::ledger::LedgerCommittedActionError;
use crate::ledger::LedgerCommittedActionOutcome;
use crate::ledger::LedgerError;
use crate::ledger::LedgerTransactionOutcome;
use crate::ledger::MarkerObservation;
use crate::ledger::MarkerRestore;
use crate::ledger::ProtectedPhaseStartHead;
use crate::ledger::RefusedVerb;
use crate::ledger::ReleaseSource;
use crate::ledger::ReplayedLedgerState;
use crate::ledger::ReservationPurpose;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeAdditionSet;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ResolvedEditAuthorization;
use crate::ledger::ResolvedJournalMutationActor;
use crate::ledger::ScopeKind;
use crate::ledger::TargetSelectionRequest;
use crate::ledger::TransactionValidation;
use crate::ledger::TrunkObservationAtClaim;
use crate::ledger::WidenCause;
use crate::ledger::WorktreeAdministrativeLocator;
use crate::ledger::WorktreeContext;
use crate::output::CommandVerb;
use crate::output::CoordinationRunMarkerPublication;
use crate::output::EngineAnswerOccasion;
use crate::output::OutputEnvelope;
use crate::output::TargetView;
use crate::pass_times::DecisionTime;
use crate::pass_times::PassReason;
use crate::reconcile;
use crate::reconcile::DisjointEditProof;
use crate::reconcile::ReconciliationReport;
use crate::reservation::ActingHeadContainment;
use crate::reservation::KeptWork;
use crate::reservation::KeptWorkReason;
use crate::reservation::KeptWorkRelease;
use crate::reservation::LiveReservationFacts;
use crate::reservation::RecordedTarget;
use crate::reservation::ReleaseDisposition;
use crate::reservation::Reservation;
use crate::reservation::ReservationConflict;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;
use crate::reservation::ReservationRunStatus;
use crate::reservation::RetainedReservationSet;
use crate::reservation::WidenScopeBinding;
use crate::scope::DeclaredReservationScopeSet;
use crate::scope::PathCase;
use crate::session;
use crate::session::FirstTouchSessionReservationMapping;
use crate::session::HarnessSessionIdentity;
use crate::session::PreparedSessionMappingPublication;
use crate::session::PreparedSessionSelection;
use crate::session::SessionIdentityMappingPublication;
use crate::session::SessionIdentityStoreError;
use crate::session::SessionReservationIdentity;
use crate::uncovered_work;
use crate::unread_holder;
use crate::unread_holder::CallerAlerts;
use crate::verb::refusal;

/// Maintenance committed while a claim retries a full ledger, reported by this invocation.
#[derive(Default)]
pub(crate) struct ClaimCapacityRecovery {
    reports: Vec<ReconciliationReport>,
}

impl ClaimCapacityRecovery {
    pub(crate) const fn latest_or<'a>(
        &'a mut self,
        initial: &'a mut ReconciliationReport,
    ) -> &'a mut ReconciliationReport {
        match self.reports.as_mut_slice() {
            [.., latest] => latest,
            [] => initial,
        }
    }

    fn recover(
        &mut self,
        repository: &RepositorySnapshot,
        ledger: &Ledger,
        config: &BerthConfig,
    ) -> Result<(), ClaimError> {
        let _reason = PassReason::ClaimCapacity.enter();
        let report = reconcile::reconcile_for_claim_capacity(repository, ledger, config)
            .map_err(|error| ClaimError::CapacityRecovery(Box::new(error)))?;
        self.reports.push(report);
        Ok(())
    }

    pub(crate) fn into_output(self, output: OutputEnvelope) -> OutputEnvelope {
        self.reports.into_iter().fold(output, |output, mut report| {
            let routing = report.alert_routing(EngineAnswerOccasion::current());
            report.alerts = routing.route(report.alerts);
            report.into_output(output)
        })
    }
}

#[derive(Clone)]
struct PreparedClaim {
    reservation_id:                   ReservationId,
    scopes:                           ReservationScopeSet,
    source:                           ClaimSource,
    purpose:                          ReservationPurpose,
    trunk_at_claim:                   TrunkObservationAtClaim,
    target:                           ClaimTarget,
    head_snapshot:                    ClaimHeadSnapshot,
    phase_start_head:                 ProtectedPhaseStartHead,
    worktree_root:                    CanonicalWorktreeRoot,
    worktree_administrative_locator:  WorktreeAdministrativeLocator,
    coordination_identity_provenance: CoordinationIdentityProvenance,
}

/// Acquire a reservation or return a typed conflict without appending.
pub(crate) fn execute(
    claim_request: ClaimRequest,
    recovery_command_line: &RecoveryCommandLine,
) -> OutputEnvelope {
    let invocation_directory = match session::command_directory() {
        Ok(invocation_directory) => invocation_directory,
        Err(error) => {
            return OutputEnvelope::ledger_unreadable(CommandVerb::Claim, &error);
        },
    };
    let mut reconciliation_report =
        match reconcile::reconcile_with_upstream_reads(&invocation_directory) {
            Ok(Enrollment::Enrolled(reconciliation_report)) => reconciliation_report,
            Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            }) => {
                return OutputEnvelope::unconfigured(
                    CommandVerb::Claim,
                    &expected_configuration_path,
                );
            },
            Err(error) => return error.into_output(CommandVerb::Claim),
        };
    let answer_recovery = claim_request.answer_recovery.clone();
    let reservation_selection = claim_request.reservation_selection;
    let target_upstreams = reconciliation_report.target_upstreams.clone();
    let mut observations = ClaimObservations {
        report:            &mut reconciliation_report,
        capacity_recovery: ClaimCapacityRecovery::default(),
        caller_alerts:     None,
    };
    let outcome = acquire(claim_request, recovery_command_line, &mut observations);
    let reservations = observations.report.journal_snapshot.shared_reservations();
    let recovery = observations.report.blocked_recovery(|id| match &outcome {
        Ok(Enrollment::Enrolled(ClaimExecution::Blocked { conflicts, .. })) => {
            conflicts.iter().any(|c| c.reservation_id == id)
        },
        Ok(Enrollment::Enrolled(ClaimExecution::IncompleteAnswer { rejection, .. })) => {
            rejection.conflicts.iter().any(|c| c.reservation_id == id)
        },
        Err(ClaimError::CoordinationIdentity(reason)) => reason.displaced_run().map_or_else(
            || reason.reservation_ids().contains(&id),
            |run| {
                reservations
                    .reservation(id)
                    .is_ok_and(|r| r.is_active_for_coordination_run(run))
            },
        ),
        Err(ClaimError::HolderUnread(refusal)) => refusal.reservations.contains(&id),
        _ => false,
    });
    let answer = claim_acquisition_output(
        outcome,
        reservation_selection,
        &answer_recovery,
        recovery_command_line,
        &invocation_directory,
    );
    let ClaimObservations {
        capacity_recovery,
        caller_alerts,
        ..
    } = observations;
    let answer = match caller_alerts {
        Some(alerts) => alerts.show_on(answer),
        None => answer,
    }
    .with_caller_alerts(recovery)
    .with_blocking_holder_notices(&reconciliation_report);
    let output = reconciliation_report.into_output(answer);
    capacity_recovery
        .into_output(output)
        .with_target_upstreams(&target_upstreams)
}

/// What one explicit claim reads beside its own transaction.
struct ClaimObservations<'report> {
    report:            &'report mut ReconciliationReport,
    capacity_recovery: ClaimCapacityRecovery,
    caller_alerts:     Option<CallerAlerts>,
}

impl ClaimObservations<'_> {
    fn judge_saved_work(&mut self, context: &ClaimValidationContext, scopes: &ReservationScopeSet) {
        let report = self.capacity_recovery.latest_or(self.report);
        let warnings =
            uncovered_work::judge(report, &context.repository, |_| scopes.as_slice().into());
        if !warnings.is_empty() {
            self.caller_alerts
                .get_or_insert_with(|| CallerAlerts::new(report, &context.repository, Vec::new()))
                .alerts
                .extend(warnings);
        }
    }

    /// Judge the requested files in each holder worktree that the reconciliation did not read.
    fn judge_unread_holders(
        &mut self,
        context: &ClaimValidationContext,
        target: &IntegrationTarget,
        scopes: &ReservationScopeSet,
    ) -> Result<(), ClaimError> {
        if self.report.unread_holders.is_empty() {
            return Ok(());
        }
        let reservations = self.report.journal_snapshot.reservations().checkpoint();
        let containment = ActingHeadContainment::observe_for_claim(
            reservations,
            &context.repository,
            context.worktree_id,
            target,
            &context.repository_trunk,
            scopes,
            context.path_case,
        );
        let alerts = unread_holder::judge(
            self.report,
            &context.repository,
            &reservations
                .clone()
                .with_acting_head_containment(containment),
            scopes,
        )
        .map_err(ClaimError::HolderUnread)?;
        self.caller_alerts = Some(alerts);
        Ok(())
    }
}

/// Render one acquisition result while preserving its blocked envelope contract.
fn claim_acquisition_output(
    outcome: Result<Enrollment<ClaimExecution>, ClaimError>,
    reservation_selection: ClaimReservationSelection,
    answer_recovery: &ClaimRecoveryCommand,
    recovery_command_line: &RecoveryCommandLine,
    directory: &Path,
) -> OutputEnvelope {
    match outcome {
        Ok(Enrollment::Enrolled(ClaimExecution::Selected {
            acquisition,
            scopes,
        })) => OutputEnvelope::selected_claim(acquisition, scopes),
        Ok(Enrollment::Enrolled(ClaimExecution::Claimed {
            reservation_id,
            target,
            coordination_run_id,
            scopes,
            marker_publication,
            session_mapping_publication,
        })) => OutputEnvelope::claimed(
            reservation_id,
            target,
            coordination_run_id,
            scopes,
            marker_publication,
            session_mapping_publication,
        ),
        Ok(Enrollment::Enrolled(ClaimExecution::Answered {
            reservation_id,
            blockers,
            recorded_orderings,
            scopes,
            answer_policy,
        })) => OutputEnvelope::answered(
            reservation_id,
            blockers,
            &recorded_orderings,
            scopes,
            answer_policy,
        ),
        Ok(Enrollment::Enrolled(ClaimExecution::NoScopeAdded(id))) => {
            OutputEnvelope::claim_scopes_already_held(id)
        },
        Ok(Enrollment::Enrolled(ClaimExecution::Blocked {
            conflicts,
            approver,
        })) => OutputEnvelope::blocked_claim(conflicts, approver),
        Ok(Enrollment::Enrolled(ClaimExecution::IncompleteAnswer {
            rejection,
            approver,
        })) => {
            let message = rejection.message(answer_recovery);
            OutputEnvelope::blocked_claim_with_answer_recovery(
                rejection.conflicts,
                approver,
                message,
            )
        },
        Ok(Enrollment::Enrolled(ClaimExecution::AnsweredWithoutOverlap(blockers))) => {
            OutputEnvelope::invalid_with_recovery(
                CommandVerb::Claim,
                &format!(
                    "No foreign reservation overlaps the requested paths, so the overlap answer naming {} has nothing to authorize. Run `{}` without the overlap answer.",
                    named_reservations(&blockers),
                    answer_recovery.leading_arguments().join(" ")
                ),
            )
        },
        Ok(Enrollment::Enrolled(ClaimExecution::ContradictsLiveOrdering(contradicted))) => {
            OutputEnvelope::claim_contradicts_live_ordering(
                contradicted,
                &recovery_command_line.claim_with_replacement(OrderingReplacement::Replace),
            )
        },
        Ok(Enrollment::Enrolled(ClaimExecution::OrderingCycle(cycle))) => {
            OutputEnvelope::ordering_cycle_refused(CommandVerb::Claim, &cycle)
        },
        Ok(Enrollment::Enrolled(ClaimExecution::NothingToReplace(blockers))) => {
            OutputEnvelope::invalid_with_recovery(
                CommandVerb::Claim,
                &format!(
                    "--replace found no live ordering edge between {} and {} that points the other way, so it has nothing to replace. Run `{}` without --replace.",
                    named_reservations(&blockers),
                    match reservation_selection {
                        ClaimReservationSelection::NewReservation =>
                            "an earlier reservation of this run in this worktree".to_owned(),
                        ClaimReservationSelection::Existing(id) =>
                            format!("selected reservation {id}"),
                    },
                    recovery_command_line.claim_with_replacement(OrderingReplacement::Keep)
                ),
            )
        },
        Ok(Enrollment::Enrolled(ClaimExecution::ReservationLimitReached(maximum))) => {
            OutputEnvelope::reservation_limit_reached(maximum, directory)
        },
        Ok(Enrollment::Enrolled(ClaimExecution::OrderingEdgeLimitReached(maximum))) => {
            OutputEnvelope::claim_ordering_edge_limit_reached(maximum, directory)
        },
        Ok(Enrollment::Unconfigured {
            expected_configuration_path,
        }) => OutputEnvelope::unconfigured(CommandVerb::Claim, &expected_configuration_path),
        Err(error) => error.into_output(CommandVerb::Claim),
    }
}

/// Name one reservation as `reservation <id>`, or several as `reservations <id>, <id>`.
fn named_reservations(reservation_ids: &[ReservationId]) -> String {
    match reservation_ids {
        [reservation_id] => format!("reservation {reservation_id}"),
        _ => format!(
            "reservations {}",
            reservation_ids
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

enum ClaimExecution {
    Selected {
        acquisition: ReservationAcquisition,
        scopes:      ReservationScopeSet,
    },
    Claimed {
        reservation_id:              ReservationId,
        target:                      TargetView,
        coordination_run_id:         CoordinationRunId,
        scopes:                      ReservationScopeSet,
        marker_publication:          CoordinationRunMarkerPublication,
        session_mapping_publication: SessionIdentityMappingPublication,
    },
    /// A `--defer` claim, or an unanswered one under the repository's default answer, recorded
    /// its answers without acquiring a reservation.
    Answered {
        reservation_id:     Option<ReservationId>,
        blockers:           WireOrderedReservationIds,
        /// The orders that earlier answers of the worktree record for `blockers`.
        recorded_orderings: RecordedOrderings,
        scopes:             ReservationScopeSet,
        /// Whether the repository default or the caller's explicit `--defer` recorded answers.
        answer_policy:      ClaimAnswerPolicy,
    },
    Blocked {
        conflicts: Vec<ReservationConflict>,
        approver:  Option<OverlapApprover>,
    },
    IncompleteAnswer {
        rejection: Box<IncompleteClaimAnswerRejection>,
        approver:  Option<OverlapApprover>,
    },
    AnsweredWithoutOverlap(Vec<ReservationId>),
    NoScopeAdded(ReservationId),
    ContradictsLiveOrdering(Vec<ContradictedOrdering>),
    OrderingCycle(OrderingCycle),
    NothingToReplace(Vec<ReservationId>),
    ReservationLimitReached(u32),
    OrderingEdgeLimitReached(u32),
}

/// How one successful transaction established coverage or recorded a named answer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(inline)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReservationAcquisitionKind {
    /// The transaction appended a new first-touch reservation.
    Appended,
    /// The transaction enlarged the acting run's existing first-touch reservation.
    Widened,
    /// The acting run's reservations in this worktree already covered every claimable path.
    AlreadyHeld,
    /// An explicit claim recorded an answer without acquiring paths.
    Answered,
}

/// The durable identity and publication result of reservation acquisition or a named answer.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "FirstTouchReservationAcquisition", transform = crate::output::closed_value_serializes_as_object)]
pub(crate) struct ReservationAcquisition {
    /// How the transaction established coverage.
    pub(crate) kind:                        ReservationAcquisitionKind,
    /// The reservation selected by the transaction.
    pub(crate) reservation_id:              ReservationId,
    /// The target retained by the acquired reservation.
    target:                                 Box<TargetView>,
    /// The coordination run that owns the reservation.
    pub(crate) coordination_run_id:         CoordinationRunId,
    /// The original phase-start commit retained by the reservation.
    #[schemars(with = "String", length(min = 1))]
    phase_start_head:                       ProtectedPhaseStartHead,
    /// Whether the worktree marker records the coordination run.
    marker_publication:                     CoordinationRunMarkerPublication,
    /// Whether the harness session mapping records the reservation.
    pub(crate) session_mapping_publication: SessionIdentityMappingPublication,
    /// Remove waits for plan holds that this transaction ended.
    #[serde(skip)]
    pub(crate) transferred_holds:           Box<[ReservationId]>,
    /// Other exact paths protected by the same transaction.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) additional_acquisitions:     Vec<ExactPathAcquisition>,
    /// Requested paths that active siblings already protect instead of this reservation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) already_held:                Vec<SiblingHeldScopes>,
}

/// The outcome for one other path in a first-touch transaction.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct ExactPathAcquisition {
    /// How the transaction protected the path.
    pub(crate) kind:           ReservationAcquisitionKind,
    /// The reservation that protects this path.
    pub(crate) reservation_id: ReservationId,
    /// The exact scope of the path.
    pub(crate) scope:          ReservationScope,
}

/// The requested paths already protected by one active sibling in this run and worktree.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct SiblingHeldScopes {
    /// The sibling that already holds these paths.
    pub(crate) reservation_id: ReservationId,
    /// Exact requested scopes covered by the sibling.
    pub(crate) scopes:         ReservationScopeSet,
}

/// Whether a first-touch transaction may protect the nonconflicting part of a post-write request.
#[derive(Clone)]
pub(crate) enum FirstTouchConflictHandling {
    /// Refuse the complete request when any path has a foreign holder.
    RefuseRequest,
    /// Protect every free path and return the foreign-held subset for reporting.
    ProtectFreePaths(Arc<PostWriteProtection>),
}

/// How a `check` invocation selects an active reservation during locked first-touch validation.
#[derive(Clone, Copy)]
pub(crate) enum CheckReservationSelection {
    /// Continue this worktree's phase or reserve its plan during a checkpoint closeout.
    EditHook,
    /// Protect a post-write change using a session mapping or the acting run's only active
    /// reservation.
    SessionMappingOrSingleActive,
    /// Use a valid mapping, open new work for an unmapped session, or join sole active work
    /// when no usable harness session id is available.
    SessionMappingOrNew,
    /// Continue the named active reservation held by the acting run and worktree.
    Explicit(ReservationId),
}

/// Whether the caller named the paths of a first touch, as a claim does.
#[derive(Clone, Copy, Eq, PartialEq)]
enum PathNaming {
    /// `check` got the paths as its arguments. They stay in the reservation without a change.
    Caller,
    /// The edit hook or a drift check saw the paths. A later drift check can remove them.
    Observation,
}

impl PathNaming {
    fn widen_cause(self) -> WidenCause {
        match self {
            Self::Caller => WidenCause::Explicit {
                reason: ExplicitWidenReason::named_check(),
            },
            Self::Observation => WidenCause::Drift,
        }
    }
}

/// Whether a lock-free check can reuse the reservation its caller selected.
pub(in crate::verb) enum CheckAcquisitionDecision {
    /// The selected active reservation's run already protects the complete edit.
    HeldBySelectedReservation(HeldCheckAcquisition),
    /// Selection or coverage requires the ordinary locked first-touch decision.
    NeedsLockedDecision,
}

impl CheckAcquisitionDecision {
    /// A drift file counts here. A tree or a sibling's file does not.
    pub(in crate::verb) fn accept_declared(
        reservations: &ReservationFacts,
        repository_trunk: &IntegrationTarget,
        scopes: &ReservationScopeSet,
        selection: CheckReservationSelection,
        identity: CheckIdentity,
        path_case: PathCase,
        context: &WorktreeContext,
    ) -> Option<HeldCheckAcquisition> {
        let reservation = selected_active_reservation(
            reservations,
            selection,
            identity.caller,
            scopes,
            path_case,
        )?;
        if reservation.run_status() != ReservationRunStatus::Editing
            || !scopes.as_slice().iter().all(|asked| {
                asked.kind == ScopeKind::File
                    && reservation
                        .declared_race_scopes()
                        .as_slice()
                        .iter()
                        .any(|held| held.kind == ScopeKind::File && held.contains(asked, path_case))
            })
        {
            return None;
        }
        let run = reservation.actor().run;
        if !identity.marker.names(run)
            || !session::saved_mapping_names(
                &context.ledger_directory(),
                SessionReservationIdentity::new(run, reservation.id()),
            )
        {
            return None;
        }
        Some(HeldCheckAcquisition::new(
            reservation,
            repository_trunk,
            scopes.clone(),
            selection,
            identity.marker,
        ))
    }
}

/// The reservation selected by the lock-free check before any publication.
pub(in crate::verb) struct HeldCheckAcquisition {
    observed:            MarkerObservation,
    committed:           Box<CommittedReservationAcquisition>,
    worktree_id:         WorktreeId,
    coordination_run_id: CoordinationRunId,
    selection:           CheckReservationSelection,
}

impl HeldCheckAcquisition {
    fn new(
        reservation: &Reservation,
        repository_trunk: &IntegrationTarget,
        scopes: ReservationScopeSet,
        selection: CheckReservationSelection,
        observed: MarkerObservation,
    ) -> Self {
        let committed = already_held_acquisition(
            reservation,
            repository_trunk,
            scopes,
            FirstTouchConflictOutcome::None,
        );
        Self {
            observed,
            committed: Box::new(committed),
            worktree_id: reservation.actor().worktree,
            coordination_run_id: reservation.actor().run,
            selection,
        }
    }

    pub(in crate::verb) fn already_published(
        self,
    ) -> (ReservationAcquisition, ReservationScopeSet) {
        let (acquisition, scopes, _) = first_touch_acquisition(
            *self.committed,
            self.coordination_run_id,
            CoordinationRunMarkerPublication::Published,
            SessionIdentityMappingPublication::Published,
        );
        (acquisition, scopes)
    }

    /// Publish the selected identity before returning the held-path answer.
    pub(in crate::verb) fn publish(
        self,
        worktree_context: &WorktreeContext,
    ) -> (ReservationAcquisition, ReservationScopeSet) {
        let (session_mapping_publication, publication) =
            match session::current_process_harness_session() {
                HarnessSessionIdentity::Available {
                    harness_session_id, ..
                } => {
                    let mapping = session::republish_current_selection(
                        &worktree_context.ledger_directory(),
                        &harness_session_id,
                        SessionReservationIdentity::new(
                            self.coordination_run_id,
                            self.committed.reservation_id,
                        ),
                    );
                    let marker = if matches!(
                        mapping,
                        Err(SessionIdentityStoreError::SelectionChanged { .. })
                    ) {
                        CoordinationRunMarkerPublication::Unavailable {
                            diagnostic: "The session selection changed during the check."
                                .to_owned(),
                        }
                    } else {
                        self.publish_if_current(worktree_context)
                    };
                    (SessionIdentityMappingPublication::from(mapping), marker)
                },
                HarnessSessionIdentity::Unavailable => (
                    SessionIdentityMappingPublication::LeftUnmapped,
                    self.publish_if_current(worktree_context),
                ),
            };
        let (acquisition, scopes, _) = first_touch_acquisition(
            *self.committed,
            self.coordination_run_id,
            publication,
            self.selection
                .reported_session_mapping_publication(session_mapping_publication),
        );
        (acquisition, scopes)
    }

    fn publish_if_current(&self, context: &WorktreeContext) -> CoordinationRunMarkerPublication {
        let reason = match context.restore_marker_if_current(
            self.worktree_id,
            self.coordination_run_id,
            self.observed,
        ) {
            Ok(MarkerRestore::Published) => return CoordinationRunMarkerPublication::Published,
            Ok(MarkerRestore::Changed) => "The run marker changed during the check.",
            Ok(MarkerRestore::Unreadable) => "The check could not read the run marker.",
            Ok(MarkerRestore::OtherGitRun) => "The Git marker names another run.",
            Ok(MarkerRestore::DamagedGit) => "The Git marker contains an invalid run ID.",
            Err(error) => return Err(error).into(),
        };
        CoordinationRunMarkerPublication::Unavailable {
            diagnostic: reason.to_owned(),
        }
    }
}

fn selected_active_reservation<'facts>(
    reservations: &'facts ReservationFacts,
    selection: CheckReservationSelection,
    identity: ResolvedEditAuthorization,
    scopes: &ReservationScopeSet,
    path_case: PathCase,
) -> Option<&'facts Reservation> {
    // A phase check must transfer local holds under the lock, even if it has a session mapping.
    if local_plan_holds(reservations, identity.worktree_id).any(|hold| {
        scopes
            .as_slice()
            .iter()
            .any(|scope| hold_covers(hold, scope, path_case))
    }) {
        return None;
    }
    // An explicit switch must publish the session's new selection under the lock.
    let reservation_id = match (selection, identity.edit_authorization()) {
        (
            CheckReservationSelection::Explicit(id),
            EditAuthorization::Session { reservation_id, .. },
        ) if id == reservation_id => id,
        (CheckReservationSelection::Explicit(id), _)
            if matches!(
                session::current_process_harness_session(),
                HarnessSessionIdentity::Unavailable
            ) =>
        {
            id
        },
        (
            CheckReservationSelection::EditHook
            | CheckReservationSelection::SessionMappingOrSingleActive
            | CheckReservationSelection::SessionMappingOrNew,
            EditAuthorization::Session { reservation_id, .. },
        ) => reservation_id,
        _ => return None,
    };
    let FirstTouchReservationSelection::ExplicitReservation(reservation) =
        FirstTouchReservationSelection::from_explicit_selection(
            reservations,
            reservation_id,
            identity.coordination_run_id,
            identity.worktree_id,
        )
    else {
        return None;
    };
    Some(reservation)
}

/// Reuse the locked path's coverage rules without publishing state.
pub(in crate::verb) fn selected_reservation_check_acquisition(
    reservations: &ReservationFacts,
    repository_trunk: &IntegrationTarget,
    scopes: ReservationScopeSet,
    selection: CheckReservationSelection,
    identity: CheckIdentity,
    path_case: PathCase,
) -> CheckAcquisitionDecision {
    let Some(reservation) =
        selected_active_reservation(reservations, selection, identity.caller, &scopes, path_case)
    else {
        return CheckAcquisitionDecision::NeedsLockedDecision;
    };
    let reservation_id = reservation.id();
    let path_naming = selection.path_naming();
    let held = match selection {
        CheckReservationSelection::Explicit(_) | CheckReservationSelection::EditHook => scopes
            .as_slice()
            .iter()
            .all(|scope| undeclared_scope(reservation, scope, path_naming, path_case).is_none()),
        CheckReservationSelection::SessionMappingOrNew
        | CheckReservationSelection::SessionMappingOrSingleActive => matches!(
            partition_first_touch_protected_scopes(
                reservations,
                &scopes,
                reservation,
                path_naming,
                path_case,
            ),
            FirstTouchProtectedScopeOwnership::AlreadyHeld(_)
        ),
    };
    // A `Widen` record for a drift-added file of a sibling reservation needs the ledger lock.
    let names_sibling_drift_file =
        matches!(selection, CheckReservationSelection::SessionMappingOrNew) && {
            let siblings = active_run_reservations(
                reservations,
                identity.caller.coordination_run_id,
                identity.caller.worktree_id,
            );
            scopes.as_slice().iter().any(|scope| {
                sibling_drift_file(&siblings, Some(reservation_id), scope, path_case).is_some()
            })
        };
    if !held || names_sibling_drift_file {
        return CheckAcquisitionDecision::NeedsLockedDecision;
    }
    CheckAcquisitionDecision::HeldBySelectedReservation(HeldCheckAcquisition::new(
        reservation,
        repository_trunk,
        scopes,
        selection,
        identity.marker,
    ))
}

/// A first-touch request whose fixed source and authorization rule exclude permissive answers.
pub(crate) struct FirstTouchClaimRequest {
    /// Lexically valid paths before exact-file antichain reduction.
    pub(crate) declared_scopes:   DeclaredReservationScopeSet,
    /// How a post-write request handles a mixture of free and foreign-held paths.
    pub(crate) conflict_handling: FirstTouchConflictHandling,
}

/// The foreign-held portion of a successful partial post-write acquisition.
pub(crate) enum FirstTouchConflictOutcome {
    /// Every requested path is protected by the acting run's reservation.
    None,
    /// The write already entered paths that a foreign reservation protects.
    PostWriteIncursion {
        /// The exact requested file scopes covered by foreign holders.
        scopes:    ReservationScopeSet,
        /// Only the foreign holders covering those scopes.
        conflicts: Vec<ReservationConflict>,
    },
    /// The repository's default answer authorized the edit against these foreign holders before
    /// every requested path was protected.
    AnsweredByDefault {
        /// Every holder the recorded answer named.
        answered: WireOrderedReservationIds,
    },
}

/// The states a first-touch request can produce without permissive authorization.
pub(crate) enum FirstTouchClaimExecution {
    /// Every free file vanished before the post-write claim.
    NotNeeded,
    /// The acting run holds a first-touch reservation over every returned scope.
    Acquired {
        /// The durable reservation identity, baseline, and publication results.
        acquisition: ReservationAcquisition,
        /// The exact requested file scopes now protected by the reservation.
        scopes:      ReservationScopeSet,
        /// Any foreign-held paths excluded from a post-write acquisition.
        conflicts:   FirstTouchConflictOutcome,
    },
    /// A pre-write request was refused, or every post-write path had a foreign holder.
    Blocked {
        /// The exact requested file scopes refused by foreign holders.
        scopes:    ReservationScopeSet,
        /// Every holder covering at least one refused scope.
        conflicts: Vec<ReservationConflict>,
    },
    /// A fresh reservation could not be appended under repository policy.
    ReservationLimitReached(u32),
}

/// The reservation identity chosen for one locked first-touch validation.
enum FirstTouchReservationSelection<'reservation> {
    /// The `check --reservation` selector names this eligible active reservation.
    ExplicitReservation(&'reservation Reservation),
    /// The `check --reservation` selector does not name eligible active work.
    IneligibleExplicitReservation(ReservationId),
    /// The current harness-session mapping names this active reservation.
    SessionMappedReservation(&'reservation Reservation),
    /// No usable mapping exists, and this is the run's only active reservation.
    SingleActiveRunReservation(&'reservation Reservation),
    /// No usable mapping exists, and the run has no active reservation.
    NoActiveRunReservation,
    /// No usable mapping exists, and several active reservations are eligible.
    AmbiguousActiveRunReservations {
        /// Every eligible reservation id in deterministic order.
        candidates: Vec<PhaseReservationCandidate>,
    },
}

impl<'reservation> FirstTouchReservationSelection<'reservation> {
    /// Resolve an explicit id only within the acting coordination run and worktree.
    fn from_explicit_selection(
        reservations: &'reservation ReservationFacts,
        reservation_id: ReservationId,
        coordination_run_id: CoordinationRunId,
        worktree_id: WorktreeId,
    ) -> Self {
        reservations
            .iter()
            .find(|reservation| {
                reservation.id() == reservation_id
                    && !reservation.is_plan_shrink()
                    && reservation.is_active_for_coordination_run_and_worktree(
                        coordination_run_id,
                        worktree_id,
                    )
            })
            .map_or(
                Self::IneligibleExplicitReservation(reservation_id),
                Self::ExplicitReservation,
            )
    }

    /// Choose the reservation named by the prepared harness-session mapping.
    ///
    /// The transaction checks the mapping publication identity under the lock and prepares again
    /// if it moved. The acting coordination run is the invoking process's own identity,
    /// resolved before the lock. A mapping naming a different run is therefore treated as no
    /// usable mapping and falls through to the unmapped selection, which admits only reservations
    /// belonging to the acting run — so a mapping written by another run can never redirect this
    /// widen onto that run's reservation.
    fn from_locked_session_mapping(
        reservations: &'reservation ReservationFacts,
        session_reservation_identity: SessionReservationIdentity,
        ledger_directory: &Path,
        coordination_run_id: CoordinationRunId,
        worktree_id: WorktreeId,
    ) -> Self {
        if session_reservation_identity.coordination_run_id() == coordination_run_id
            && let Some(reservation) = reservations.iter().find(|reservation| {
                reservation.id() == session_reservation_identity.reservation_id()
                    && reservation.is_active_for_coordination_run_and_worktree(
                        coordination_run_id,
                        worktree_id,
                    )
            })
        {
            return Self::SessionMappedReservation(reservation);
        }
        Self::from_unmapped_active_run_reservations(
            reservations,
            ledger_directory,
            coordination_run_id,
            worktree_id,
        )
    }

    fn from_unmapped_active_run_reservations(
        reservations: &'reservation ReservationFacts,
        ledger_directory: &Path,
        coordination_run_id: CoordinationRunId,
        worktree_id: WorktreeId,
    ) -> Self {
        let active_run_reservations = reservations
            .iter()
            .filter(|reservation| !reservation.is_plan_shrink())
            .filter(|reservation| {
                reservation
                    .is_active_for_coordination_run_and_worktree(coordination_run_id, worktree_id)
            })
            .collect::<Vec<_>>();
        match active_run_reservations.as_slice() {
            [] => Self::NoActiveRunReservation,
            [reservation] => Self::SingleActiveRunReservation(reservation),
            [_, _, ..] => {
                let mappings =
                    session::phase_reservation_sessions(ledger_directory, coordination_run_id);
                let ids = WireOrderedReservationIds::sorted(
                    active_run_reservations
                        .iter()
                        .map(|reservation| reservation.id())
                        .collect(),
                );
                let candidates = ids
                    .as_slice()
                    .iter()
                    .map(|id| {
                        mappings.as_ref().map_or_else(
                            |_| PhaseReservationCandidate::without_session_label(*id),
                            |mappings| {
                                PhaseReservationCandidate::from_sessions(
                                    *id,
                                    mappings.get(id).cloned().unwrap_or_default(),
                                )
                            },
                        )
                    })
                    .collect();
                Self::AmbiguousActiveRunReservations { candidates }
            },
        }
    }
}

struct CommittedReservationAcquisition {
    transferred_holds:       Vec<ReservationId>,
    kind:                    ReservationAcquisitionKind,
    reservation_id:          ReservationId,
    target:                  Box<TargetView>,
    phase_start_head:        ProtectedPhaseStartHead,
    scopes:                  ReservationScopeSet,
    conflicts:               FirstTouchConflictOutcome,
    already_held:            Vec<SiblingHeldScopes>,
    additional_acquisitions: Vec<ExactPathAcquisition>,
}

/// Choose the observation that can authorize this first-touch validation.
#[derive(Clone, Copy)]
pub(in crate::verb) enum FirstTouchObservation {
    Retained,
    EditedPath,
}

struct FirstTouchValidationContext {
    repository:            Arc<RepositorySnapshot>,
    run_validation:        ClaimRunValidation,
    edit_identity:         FirstTouchEditIdentity,
    worktree_context:      WorktreeContext,
    recovery_command_line: RecoveryCommandLine,
    coordination_run_id:   CoordinationRunId,
    worktree_id:           WorktreeId,
    path_case:             PathCase,
    /// Refuse every part of the declared edit before acquiring exact-file race scope.
    edit_scopes:           ReservationScopeSet,
    conflict_handling:     FirstTouchConflictHandling,
    reservation_selection: CheckReservationSelection,
    maximum_reservations:  u32,
    repository_trunk:      IntegrationTarget,
    scoped_proof:          Option<DisjointEditProof>,
}

#[derive(Clone, Copy)]
struct FirstTouchReservationReuseContext<'ledger> {
    ledger_directory:                        &'ledger Path,
    first_touch_session_reservation_mapping: FirstTouchSessionReservationMapping,
    check_reservation_selection:             CheckReservationSelection,
    path_naming:                             PathNaming,
    coordination_run_id:                     CoordinationRunId,
    worktree_id:                             WorktreeId,
    path_case:                               PathCase,
}

enum FirstTouchClaimRejection {
    NoRemainingWork,
    FullReconciliationRequired,
    Blocked {
        scopes:    ReservationScopeSet,
        conflicts: Vec<ReservationConflict>,
    },
    AlreadyHeld {
        acquisition:     Box<CommittedReservationAcquisition>,
        session_mapping: AlreadyHeldSessionMapping,
    },
    Replay(ReservationReplayError),
    CoordinationIdentity(CoordinationIdentityRejection),
    InvalidCanonicalWorktreeRoot(PathBuf),
    ReservationLimitReached(u32),
    IneligibleExplicitReservation(ReservationId),
    AmbiguousActiveRunReservations {
        candidates: Vec<PhaseReservationCandidate>,
    },
}

/// Whether covered paths select a reservation for the current harness session.
enum AlreadyHeldSessionMapping {
    /// Keep a fresh phase session unmapped when siblings cover its entire request.
    PreserveUnmappedSession,
    /// Persist the reservation the invocation selected.
    PublishSelectedReservation,
}

fn acquire(
    claim_request: ClaimRequest,
    recovery_command_line: &RecoveryCommandLine,
    observations: &mut ClaimObservations<'_>,
) -> Result<Enrollment<ClaimExecution>, ClaimError> {
    let ClaimRequest {
        reservation_selection,
        target: _,
        declared_scopes: _,
        source: _,
        purpose: _,
        coordination_run_selection: _,
        phase_start: _,
        overlap_authorization: _,
        answer_recovery: _,
    } = &claim_request;
    match *reservation_selection {
        ClaimReservationSelection::Existing(reservation_id) => acquire_named(
            claim_request,
            reservation_id,
            recovery_command_line,
            observations,
        ),
        ClaimReservationSelection::NewReservation => acquire_new(
            &session::command_directory()?,
            claim_request,
            recovery_command_line,
            observations,
        ),
    }
}

impl ClaimCoordinationRunSelection {
    fn caller(&self, context: &WorktreeContext) -> Result<ResolvedEditAuthorization, LedgerError> {
        match self {
            Self::ContinueOrStart => CheckIdentity::claim_caller(context),
            Self::Specified(_) => ledger::resolve_identity(context),
        }
    }
}

fn acquire_new(
    invocation_directory: &Path,
    claim_request: ClaimRequest,
    recovery_command_line: &RecoveryCommandLine,
    observations: &mut ClaimObservations<'_>,
) -> Result<Enrollment<ClaimExecution>, ClaimError> {
    let ClaimRequest {
        reservation_selection: _,
        target,
        declared_scopes,
        source,
        purpose,
        coordination_run_selection,
        phase_start,
        overlap_authorization,
        answer_recovery: _,
    } = claim_request;
    let worktree_context = WorktreeContext::discover(invocation_directory)?;
    let resolved_edit_authorization = coordination_run_selection.caller(&worktree_context)?;
    let claim_run_validation = coordination_run_selection.resolve(resolved_edit_authorization);
    let actor_run_id = claim_run_validation.actor_run_id();
    let journal_mutation_actor =
        resolved_edit_authorization.journal_mutation_actor_for(actor_run_id);
    let path_case = PathCase::read(worktree_context.common_git_directory())?;
    let scopes = normalized_claim_scopes(declared_scopes, &source, path_case);
    let claim_repository_facts =
        ClaimRepositoryFacts::read(&worktree_context, claim_run_validation)?;
    let phase_start_head = phase_start.protected_head(&claim_repository_facts.current_head);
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
    let (target, trunk_at_claim) = repository_facts::selected_target_and_tip(
        &worktree_context,
        &claim_repository_facts.head_snapshot,
        target.as_deref().map_or(
            TargetSelectionRequest::ExplicitClaimFromBranch,
            TargetSelectionRequest::ExplicitClaimWithArgument,
        ),
        &berth_config,
    )?;
    let ledger = Ledger::open_from_discovered_worktree(&worktree_context)?;
    let prepared_claim = PreparedClaim {
        reservation_id: ReservationId::new(),
        scopes: scopes.clone(),
        source,
        purpose,
        trunk_at_claim,
        target,
        head_snapshot: claim_repository_facts.head_snapshot,
        phase_start_head,
        worktree_root: claim_repository_facts.worktree_root,
        worktree_administrative_locator: worktree_context.administrative_locator().clone(),
        coordination_identity_provenance: claim_run_validation.coordination_identity_provenance(),
    };
    let approver = berth_config.overlap_approver(worktree_context.repository_root());
    let answer_policy =
        ClaimAnswerPolicy::resolve(overlap_authorization, berth_config.default_answer);
    let publication = NewClaimPublication::new(&prepared_claim, scopes, answer_policy.source());
    let repository_trunk = berth_config
        .repository_trunk()
        .map_err(ClaimError::InvalidRepositoryTrunk)?;
    let mut validation_context = ClaimValidationContext {
        repository: claim_repository_facts.repository,
        run_validation: claim_run_validation,
        worktree_context: worktree_context.clone(),
        recovery_command_line: recovery_command_line.clone(),
        worktree_id: journal_mutation_actor.worktree_id,
        path_case,
        answer_policy,
        maximum_reservations: berth_config.maximum_reservations,
        maximum_ordering_edges: berth_config.maximum_ordering_edges,
        repository_trunk,
    };
    let claim_target = &prepared_claim.target.target;
    observations.judge_unread_holders(&validation_context, claim_target, &publication.scopes)?;
    let claim_transaction = prepared_claim.transact_with_capacity_recovery(
        &ledger,
        journal_mutation_actor,
        &mut validation_context,
        &berth_config,
        &mut observations.capacity_recovery,
    )?;
    let result = finish_new_claim(
        claim_transaction,
        &worktree_context,
        journal_mutation_actor,
        approver,
        publication,
    )?;
    if let Enrollment::Enrolled(ClaimExecution::Claimed { scopes, .. }) = &result {
        observations.judge_saved_work(&validation_context, scopes);
    }
    Ok(result)
}

/// Facts to publish after the acquisition transaction appends successfully.
struct NewClaimPublication {
    reservation_id: ReservationId,
    target:         TargetView,
    scopes:         ReservationScopeSet,
    answer_policy:  ClaimAnswerPolicy,
}

impl NewClaimPublication {
    fn new(
        claim: &PreparedClaim,
        scopes: ReservationScopeSet,
        answer_policy: ClaimAnswerPolicy,
    ) -> Self {
        Self {
            reservation_id: claim.reservation_id,
            target: TargetView::from_claim(&claim.target, &claim.trunk_at_claim),
            scopes,
            answer_policy,
        }
    }
}

/// The result of one new claim and the orders in the journal state that it appends to.
struct ClaimTransaction {
    outcome:            LedgerTransactionOutcome<ClaimRejection, ClaimAppend>,
    /// Empty unless the transaction appended a [`JournalOperation::Answer`].
    recorded_orderings: RecordedOrderings,
}

fn finish_new_claim(
    claim_transaction: ClaimTransaction,
    worktree_context: &WorktreeContext,
    requester: ResolvedJournalMutationActor,
    approver: Option<OverlapApprover>,
    publication: NewClaimPublication,
) -> Result<Enrollment<ClaimExecution>, ClaimError> {
    let ClaimTransaction {
        outcome,
        recorded_orderings,
    } = claim_transaction;
    let execution = match outcome {
        LedgerTransactionOutcome::Rejected(rejection) => audited_claim_rejection_execution(
            rejection,
            approver,
            worktree_context,
            requester,
            &publication.scopes,
        )?,
        LedgerTransactionOutcome::Appended {
            event,
            session_mapping_publication,
        } => claim_execution_from_outcome(
            event,
            session_mapping_publication,
            publication,
            recorded_orderings,
        ),
    };
    Ok(Enrollment::Enrolled(execution))
}

/// Convert a rejected claim and audit any overlap refusal after releasing its lock.
fn audited_claim_rejection_execution(
    rejection: ClaimRejection,
    approver: Option<OverlapApprover>,
    worktree_context: &WorktreeContext,
    requester: ResolvedJournalMutationActor,
    scopes: &ReservationScopeSet,
) -> Result<ClaimExecution, ClaimError> {
    let execution = claim_rejection_execution(rejection, worktree_context, approver)?;
    record_refusal(&execution, worktree_context, requester, scopes);
    Ok(execution)
}

/// Record only the overlap refusals the caller will receive, after releasing the claim lock.
fn record_refusal(
    execution: &ClaimExecution,
    worktree_context: &WorktreeContext,
    requester: ResolvedJournalMutationActor,
    scopes: &ReservationScopeSet,
) {
    let conflicts = match execution {
        ClaimExecution::Blocked { conflicts, .. } => conflicts,
        ClaimExecution::IncompleteAnswer { rejection, .. } => &rejection.conflicts,
        ClaimExecution::Selected { .. }
        | ClaimExecution::Claimed { .. }
        | ClaimExecution::Answered { .. }
        | ClaimExecution::NoScopeAdded(_)
        | ClaimExecution::AnsweredWithoutOverlap(_)
        | ClaimExecution::OrderingCycle(_)
        | ClaimExecution::ContradictsLiveOrdering(_)
        | ClaimExecution::NothingToReplace(_)
        | ClaimExecution::ReservationLimitReached(_)
        | ClaimExecution::OrderingEdgeLimitReached(_) => return,
    };
    if let Ok(ledger) = Ledger::open_from_discovered_worktree(worktree_context) {
        refusal::record(&ledger, requester, RefusedVerb::Claim, scopes, conflicts);
    }
}

fn normalized_claim_scopes(
    scopes: DeclaredReservationScopeSet,
    source: &ClaimSource,
    path_case: PathCase,
) -> ReservationScopeSet {
    match source {
        ClaimSource::FirstTouch
        | ClaimSource::PlanShrink
        | ClaimSource::Enrolled
        | ClaimSource::Cover { .. } => scopes.into_exact_file_antichain(path_case),
        ClaimSource::WorkPlan { .. } | ClaimSource::Explicit => {
            scopes.into_minimal_antichain(path_case)
        },
    }
}

/// Whether first touch starts an operation or continues check's immutable object evidence.
enum FirstTouchRepositoryObservation<'check> {
    NewOperation,
    WithinCheck {
        repository:  &'check RepositorySnapshot,
        ledger:      &'check Ledger,
        observation: FirstTouchObservation,
    },
}

impl FirstTouchRepositoryObservation<'_> {
    fn prove_edit_path(
        &self,
        repository_trunk: &IntegrationTarget,
        edit_scopes: &ReservationScopeSet,
        path_case: PathCase,
        maximum_reservations: u32,
    ) -> Result<Option<DisjointEditProof>, ClaimError> {
        let Self::WithinCheck {
            repository,
            ledger,
            observation: FirstTouchObservation::EditedPath,
        } = self
        else {
            return Ok(None);
        };
        let required =
            || ClaimError::FullReconciliationRequired(repository.repository_root().to_owned());
        let [scope] = edit_scopes.as_slice() else {
            return Err(required());
        };
        if scope.kind != ScopeKind::File {
            return Err(required());
        }
        let acting_worktree = ledger::resolve_identity(repository.context())?.worktree_id;
        let proof = ledger.with_validated_reservation_facts(|reservations, position| {
            let reservations = reservations.ok()?;
            // Full reconciliation can give an ended holder a new extent.
            if reservations.unreleased_limit_reached(maximum_reservations) {
                return None;
            }
            reconcile::observe_edit_path(
                repository,
                reservations,
                acting_worktree,
                repository_trunk,
                scope,
                path_case,
                position,
            )?
            .prove(repository)
        })?;
        proof.map(Some).ok_or_else(required)
    }

    fn read_facts(
        &self,
        worktree_context: &WorktreeContext,
        run_validation: ClaimRunValidation,
    ) -> Result<ClaimRepositoryFacts, ClaimError> {
        match self {
            Self::NewOperation => ClaimRepositoryFacts::read(worktree_context, run_validation),
            Self::WithinCheck { repository, .. } => ClaimRepositoryFacts::read_from_repository(
                repository.fresh_observation(),
                run_validation,
            ),
        }
    }
}

/// Acquire, widen, or reuse the acting run's one first-touch reservation.
pub(crate) fn acquire_first_touch(
    request: FirstTouchClaimRequest,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<Enrollment<FirstTouchClaimExecution>, ClaimError> {
    acquire_first_touch_with_reservation_selection(
        request,
        CheckReservationSelection::SessionMappingOrSingleActive,
        &FirstTouchRepositoryObservation::NewOperation,
        recovery_command_line,
        capacity_recovery,
    )
}

/// Acquire first-touch protection using the reservation selection parsed by `check`.
pub(in crate::verb) fn acquire_first_touch_for_check(
    request: FirstTouchClaimRequest,
    reservation_selection: CheckReservationSelection,
    repository: &RepositorySnapshot,
    ledger: &Ledger,
    observation: FirstTouchObservation,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<Enrollment<FirstTouchClaimExecution>, ClaimError> {
    acquire_first_touch_with_reservation_selection(
        request,
        reservation_selection,
        &FirstTouchRepositoryObservation::WithinCheck {
            repository,
            ledger,
            observation,
        },
        recovery_command_line,
        capacity_recovery,
    )
}

fn acquire_first_touch_with_reservation_selection(
    request: FirstTouchClaimRequest,
    reservation_selection: CheckReservationSelection,
    repository_observation: &FirstTouchRepositoryObservation<'_>,
    recovery_command_line: &RecoveryCommandLine,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<Enrollment<FirstTouchClaimExecution>, ClaimError> {
    let FirstTouchClaimRequest {
        declared_scopes,
        conflict_handling,
    } = request;
    let (worktree_context, check_ledger) = match repository_observation {
        FirstTouchRepositoryObservation::NewOperation => (
            WorktreeContext::discover(&session::command_directory()?)?,
            None,
        ),
        FirstTouchRepositoryObservation::WithinCheck {
            repository, ledger, ..
        } => (repository.context().clone(), Some(*ledger)),
    };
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
    let opened_ledger;
    let ledger = if let Some(ledger) = check_ledger {
        ledger
    } else {
        opened_ledger = Ledger::open_without_compaction(&worktree_context)?;
        &opened_ledger
    };
    let path_case = PathCase::read(worktree_context.common_git_directory())?;
    let edit_scopes = declared_scopes.clone().into_minimal_antichain(path_case);
    let scopes = declared_scopes.into_exact_file_antichain(path_case);
    let repository_trunk = berth_config
        .repository_trunk()
        .map_err(ClaimError::InvalidRepositoryTrunk)?;
    let scoped_proof = repository_observation.prove_edit_path(
        &repository_trunk,
        &edit_scopes,
        path_case,
        berth_config.maximum_reservations,
    )?;
    let edit_identity = first_touch_edit_identity(
        ledger,
        &worktree_context,
        reservation_selection,
        &scopes,
        path_case,
    )?;
    let run_validation =
        ClaimCoordinationRunSelection::ContinueOrStart.resolve(edit_identity.selected);
    let repository_facts = repository_observation.read_facts(&worktree_context, run_validation)?;
    let phase_start_head = ProtectedPhaseStartHead::from(repository_facts.current_head.clone());
    let (target, trunk_at_claim) = repository_facts::selected_target_and_tip(
        &worktree_context,
        &repository_facts.head_snapshot,
        TargetSelectionRequest::AutomaticAcquisition,
        &berth_config,
    )?;
    let prepared_claim = PreparedClaim {
        reservation_id: ReservationId::new(),
        scopes,
        source: ClaimSource::FirstTouch,
        purpose: ReservationPurpose::NotProvidedByCaller,
        trunk_at_claim,
        target,
        head_snapshot: repository_facts.head_snapshot,
        phase_start_head,
        worktree_root: repository_facts.worktree_root,
        worktree_administrative_locator: worktree_context.administrative_locator().clone(),
        coordination_identity_provenance: run_validation.coordination_identity_provenance(),
    };
    let mut validation_context = FirstTouchValidationContext {
        repository: repository_facts.repository,
        run_validation,
        edit_identity,
        worktree_context,
        recovery_command_line: recovery_command_line.clone(),
        coordination_run_id: run_validation.actor_run_id(),
        worktree_id: edit_identity.caller.worktree_id,
        path_case,
        edit_scopes,
        conflict_handling,
        reservation_selection,
        maximum_reservations: berth_config.maximum_reservations,
        repository_trunk,
        scoped_proof,
    };
    execute_prepared_first_touch(
        ledger,
        &prepared_claim,
        &mut validation_context,
        &berth_config,
        capacity_recovery,
    )
    .map(Enrollment::Enrolled)
}

fn execute_prepared_first_touch(
    ledger: &Ledger,
    prepared_claim: &PreparedClaim,
    validation_context: &mut FirstTouchValidationContext,
    berth_config: &BerthConfig,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<FirstTouchClaimExecution, ClaimError> {
    let execution = transact_first_touch_with_capacity_recovery(
        ledger,
        prepared_claim,
        validation_context,
        berth_config,
        capacity_recovery,
    )?;
    // Record the default answer only when the conflict blocks the whole request.
    let (
        FirstTouchClaimExecution::Blocked { .. },
        FirstTouchConflictHandling::RefuseRequest,
        Some(default_answer),
    ) = (
        &execution,
        &validation_context.conflict_handling,
        berth_config.default_answer,
    )
    else {
        return Ok(execution);
    };
    let answered = record_first_touch_default_answer(
        ledger,
        default_answer,
        &prepared_claim.target.target,
        validation_context,
    )?;
    let execution = transact_first_touch_with_capacity_recovery(
        ledger,
        prepared_claim,
        validation_context,
        berth_config,
        capacity_recovery,
    )?;
    Ok(execution.answered_by_default(answered))
}

/// Keep the caller's identity and the selected owner's identity for lock-time validation.
#[derive(Clone, Copy)]
struct FirstTouchEditIdentity {
    caller:   ResolvedEditAuthorization,
    selected: ResolvedEditAuthorization,
}

fn first_touch_edit_identity(
    ledger: &Ledger,
    worktree: &WorktreeContext,
    selection: CheckReservationSelection,
    scopes: &ReservationScopeSet,
    path_case: PathCase,
) -> Result<FirstTouchEditIdentity, ClaimError> {
    let caller = ledger::resolve_identity(worktree)?;
    let selected = if matches!(selection, CheckReservationSelection::EditHook) {
        ledger.with_validated_reservation_facts(|reservations, _| {
            let reservations = reservations.map_err(|error| {
                ClaimError::ReservationReplay(worktree.journal_path(), error.clone())
            })?;
            edit_hook_authorization(
                reservations,
                caller,
                scopes,
                path_case,
                &worktree.ledger_directory(),
            )
            .map_err(|candidates| ClaimError::AmbiguousActiveRunReservations {
                repository_root: worktree.repository_root().to_path_buf(),
                candidates,
            })
        })??
    } else {
        caller
    };
    Ok(FirstTouchEditIdentity { caller, selected })
}

/// Retry a full-ledger decision once after committing stale-scope maintenance.
fn transact_first_touch_with_capacity_recovery(
    ledger: &Ledger,
    prepared_claim: &PreparedClaim,
    validation_context: &mut FirstTouchValidationContext,
    config: &BerthConfig,
    capacity_recovery: &mut ClaimCapacityRecovery,
) -> Result<FirstTouchClaimExecution, ClaimError> {
    let execution = transact_first_touch(ledger, prepared_claim, validation_context)?;
    if matches!(
        execution,
        FirstTouchClaimExecution::ReservationLimitReached(_)
    ) {
        capacity_recovery.recover(&validation_context.repository, ledger, config)?;
        validation_context.repository = Arc::new(validation_context.repository.fresh_observation());
        transact_first_touch(ledger, prepared_claim, validation_context)
    } else {
        Ok(execution)
    }
}

/// Prepare a first-touch decision, validate its generation, and publish its committed result.
fn transact_first_touch(
    ledger: &Ledger,
    prepared_claim: &PreparedClaim,
    validation_context: &FirstTouchValidationContext,
) -> Result<FirstTouchClaimExecution, ClaimError> {
    let coordination_run_id = validation_context.coordination_run_id;
    let reservation_selection = validation_context.reservation_selection;
    let worktree_context = validation_context.worktree_context.clone();
    if let Some(proof) = validation_context.scoped_proof
        && let Some(output) = ledger
            .try_append_scoped_claim(
                validation_context.worktree_id,
                coordination_run_id,
                |reservations, position| {
                    if !proof.matches_replay(position) {
                        return None;
                    }
                    match validate_first_touch_reservations(
                        FirstTouchReplay::Live(reservations),
                        prepared_claim.clone(),
                        validation_context,
                    ) {
                        CommittedActionValidation::Append { operation, action } => {
                            Some((*operation, action))
                        },
                        _ => None,
                    }
                },
                |output, session_mapping_publication| {
                    first_touch_execution_from_outcome(
                        LedgerCommittedActionOutcome::Appended {
                            output,
                            session_mapping_publication,
                        },
                        validation_context.worktree_id,
                        coordination_run_id,
                        reservation_selection,
                        &worktree_context,
                    )
                },
            )
            .map_err(ClaimError::Transaction)?
    {
        return output;
    }
    let execution = ledger.transact_with_rechecked_action(
        validation_context.worktree_id,
        coordination_run_id,
        |state| {
            let _time = DecisionTime::file_retry();
            if let FirstTouchConflictHandling::ProtectFreePaths(protection) =
                &validation_context.conflict_handling
            {
                protection.begin_preparation();
            }
            let validation = validate_first_touch_transaction(
                &state,
                prepared_claim.clone(),
                validation_context,
            );
            match validation {
                CommittedActionValidation::Reject(FirstTouchClaimRejection::AlreadyHeld {
                    acquisition,
                    session_mapping: AlreadyHeldSessionMapping::PublishSelectedReservation,
                }) => CommittedActionValidation::SelectSession {
                    reservation_id: acquisition.reservation_id,
                    action:         *acquisition,
                },
                validation => validation,
            }
        },
        || match &validation_context.conflict_handling {
            FirstTouchConflictHandling::RefuseRequest => true,
            FirstTouchConflictHandling::ProtectFreePaths(protection) => {
                protection.decisions_still_current()
            },
        },
        Ok::<_, Infallible>,
        |outcome| {
            first_touch_execution_from_outcome(
                outcome,
                validation_context.worktree_id,
                coordination_run_id,
                reservation_selection,
                &worktree_context,
            )
        },
    );
    match execution {
        Ok(execution) => execution,
        Err(LedgerCommittedActionError::Transaction(error)) => Err(ClaimError::Transaction(error)),
        Err(LedgerCommittedActionError::Action(error)) => match error {},
    }
}

/// Record the repository's default answer to every foreign holder of a refused first touch.
///
/// Conflicts are prepared before acquisition and checked against intervening events. A refusal
/// answers no holder; the first touch retried after it reports whatever still stops the edit.
fn record_first_touch_default_answer(
    ledger: &Ledger,
    default_answer: DefaultAnswer,
    target: &IntegrationTarget,
    validation_context: &FirstTouchValidationContext,
) -> Result<WireOrderedReservationIds, ClaimError> {
    let outcome = ledger.transact(
        validation_context.worktree_id,
        validation_context.coordination_run_id,
        |state| {
            let reservations = match locked_claim_reservations(
                &state,
                validation_context.run_validation,
                &validation_context.repository,
                validation_context.worktree_id,
                &validation_context.recovery_command_line,
                ClaimContainmentRequest {
                    target,
                    repository_trunk: &validation_context.repository_trunk,
                    scopes: &validation_context.edit_scopes,
                    path_case: validation_context.path_case,
                },
            ) {
                Ok(reservations) => reservations,
                Err(rejection) => return TransactionValidation::Reject(rejection),
            };
            let conflicts = reservations.conflicts_for_first_touch(
                &validation_context.edit_scopes,
                validation_context.coordination_run_id,
                validation_context.worktree_id,
                validation_context.path_case,
            );
            authorization::validate_answer(
                AnswerKind::Override,
                authorization::default_answer_request(default_answer, &conflicts),
                conflicts,
                &reservations,
                AnsweringWorktree {
                    coordination_run_id: validation_context.coordination_run_id,
                    worktree_id:         validation_context.worktree_id,
                },
                validation_context.edit_scopes.clone(),
            )
        },
    )?;
    Ok(match outcome {
        LedgerTransactionOutcome::Appended { event, .. } => match &event.operation {
            JournalOperation::Answer { authorizations, .. } => {
                authorization::answered_blockers(authorizations)
            },
            _ => WireOrderedReservationIds::sorted_and_deduplicated(Vec::new()),
        },
        LedgerTransactionOutcome::Rejected(_) => {
            WireOrderedReservationIds::sorted_and_deduplicated(Vec::new())
        },
    })
}

/// The ledger lock protects the explicit choice until the check publishes it.
fn publish_explicit_check(
    worktree: &WorktreeContext,
    run: CoordinationRunId,
    id: ReservationId,
) -> SessionIdentityMappingPublication {
    let directory = worktree.ledger_directory();
    match session::PreparedSessionSelection::prepare(&directory, run, id) {
        PreparedSessionSelection::Current(PreparedSessionMappingPublication::Ready { .. }) => {
            publish_selected_reservation(worktree, run, id)
        },
        PreparedSessionSelection::Current(publication)
        | PreparedSessionSelection::Change { publication, .. } => publication.publish(&directory),
    }
}

fn first_touch_execution_from_outcome(
    outcome: LedgerCommittedActionOutcome<
        FirstTouchClaimRejection,
        CommittedReservationAcquisition,
    >,
    worktree_id: WorktreeId,
    coordination_run_id: CoordinationRunId,
    reservation_selection: CheckReservationSelection,
    worktree_context: &WorktreeContext,
) -> Result<FirstTouchClaimExecution, ClaimError> {
    match outcome {
        LedgerCommittedActionOutcome::Appended {
            output,
            session_mapping_publication,
        }
        | LedgerCommittedActionOutcome::AlreadySatisfied {
            output,
            session_mapping_publication,
        } => {
            let session_mapping_publication = if output.kind
                == ReservationAcquisitionKind::AlreadyHeld
                && matches!(
                    session::resolve_first_touch_mapping(&worktree_context.ledger_directory()),
                    FirstTouchSessionReservationMapping::AvailableSessionWithoutMapping
                ) {
                // A sibling recorded the named file, and the session has no reservation.
                session_mapping_publication.merge(SessionIdentityMappingPublication::LeftUnmapped)
            } else {
                session_mapping_publication
            };
            let publication = if let CheckReservationSelection::Explicit(id) = reservation_selection
            {
                session_mapping_publication.merge(publish_explicit_check(
                    worktree_context,
                    coordination_run_id,
                    id,
                ))
            } else {
                session_mapping_publication
            };
            Ok(first_touch_acquired_execution(
                output,
                coordination_run_id,
                publish_coordination_run_marker(worktree_context, worktree_id, coordination_run_id),
                reservation_selection.reported_session_mapping_publication(publication),
            ))
        },
        LedgerCommittedActionOutcome::Rejected(FirstTouchClaimRejection::AlreadyHeld {
            acquisition: output,
            session_mapping,
        }) => {
            let publication = match session_mapping {
                AlreadyHeldSessionMapping::PreserveUnmappedSession => {
                    SessionIdentityMappingPublication::LeftUnmapped
                },
                AlreadyHeldSessionMapping::PublishSelectedReservation => {
                    publish_selected_reservation(
                        worktree_context,
                        coordination_run_id,
                        output.reservation_id,
                    )
                },
            };
            let session_mapping_publication =
                reservation_selection.reported_session_mapping_publication(publication);
            Ok(first_touch_acquired_execution(
                *output,
                coordination_run_id,
                publish_coordination_run_marker(worktree_context, worktree_id, coordination_run_id),
                session_mapping_publication,
            ))
        },
        LedgerCommittedActionOutcome::Rejected(FirstTouchClaimRejection::NoRemainingWork) => {
            Ok(FirstTouchClaimExecution::NotNeeded)
        },
        LedgerCommittedActionOutcome::Rejected(FirstTouchClaimRejection::Blocked {
            scopes,
            conflicts,
        }) => Ok(FirstTouchClaimExecution::Blocked { scopes, conflicts }),
        LedgerCommittedActionOutcome::Rejected(
            FirstTouchClaimRejection::IneligibleExplicitReservation(reservation_id),
        ) => Err(ClaimError::IneligibleExplicitReservation(reservation_id)),
        LedgerCommittedActionOutcome::Rejected(
            FirstTouchClaimRejection::AmbiguousActiveRunReservations { candidates },
        ) => Err(ClaimError::AmbiguousActiveRunReservations {
            repository_root: worktree_context.repository_root().to_path_buf(),
            candidates,
        }),
        LedgerCommittedActionOutcome::Rejected(
            FirstTouchClaimRejection::FullReconciliationRequired,
        ) => Err(ClaimError::FullReconciliationRequired(
            worktree_context.repository_root().to_owned(),
        )),
        LedgerCommittedActionOutcome::Rejected(FirstTouchClaimRejection::Replay(error)) => Err(
            ClaimError::ReservationReplay(worktree_context.journal_path(), error),
        ),
        LedgerCommittedActionOutcome::Rejected(FirstTouchClaimRejection::CoordinationIdentity(
            rejection,
        )) => Err(ClaimError::CoordinationIdentity(rejection)),
        LedgerCommittedActionOutcome::Rejected(
            FirstTouchClaimRejection::InvalidCanonicalWorktreeRoot(path),
        ) => Err(ClaimError::InvalidCanonicalWorktreeRoot(path)),
        LedgerCommittedActionOutcome::Rejected(
            FirstTouchClaimRejection::ReservationLimitReached(maximum),
        ) => Ok(FirstTouchClaimExecution::ReservationLimitReached(maximum)),
    }
}

impl FirstTouchClaimExecution {
    /// Report the holders the repository's default answer named on a first touch that protected
    /// every requested path after it.
    fn answered_by_default(self, answered: WireOrderedReservationIds) -> Self {
        match self {
            Self::Acquired {
                acquisition,
                scopes,
                conflicts: FirstTouchConflictOutcome::None,
            } if !answered.is_empty() => Self::Acquired {
                acquisition,
                scopes,
                conflicts: FirstTouchConflictOutcome::AnsweredByDefault { answered },
            },
            execution => execution,
        }
    }
}

impl CheckReservationSelection {
    /// The command line of `check` gives `SessionMappingOrNew` or `Explicit`, and it names the
    /// paths.
    const fn path_naming(self) -> PathNaming {
        match self {
            Self::EditHook | Self::SessionMappingOrSingleActive => PathNaming::Observation,
            Self::SessionMappingOrNew | Self::Explicit(_) => PathNaming::Caller,
        }
    }

    fn reported_session_mapping_publication(
        self,
        publication: SessionIdentityMappingPublication,
    ) -> SessionIdentityMappingPublication {
        match self {
            Self::EditHook | Self::SessionMappingOrSingleActive | Self::SessionMappingOrNew => {
                publication
            },
            Self::Explicit(_) => publication.for_explicit_reservation_selection(),
        }
    }
}

fn first_touch_acquired_execution(
    committed: CommittedReservationAcquisition,
    coordination_run_id: CoordinationRunId,
    marker_publication: CoordinationRunMarkerPublication,
    session_mapping_publication: SessionIdentityMappingPublication,
) -> FirstTouchClaimExecution {
    let (acquisition, scopes, conflicts) = first_touch_acquisition(
        committed,
        coordination_run_id,
        marker_publication,
        session_mapping_publication,
    );
    FirstTouchClaimExecution::Acquired {
        acquisition,
        scopes,
        conflicts,
    }
}

/// Build the wire acquisition once for locked and already-protected checks.
fn first_touch_acquisition(
    committed: CommittedReservationAcquisition,
    coordination_run_id: CoordinationRunId,
    marker_publication: CoordinationRunMarkerPublication,
    session_mapping_publication: SessionIdentityMappingPublication,
) -> (
    ReservationAcquisition,
    ReservationScopeSet,
    FirstTouchConflictOutcome,
) {
    let CommittedReservationAcquisition {
        transferred_holds,
        kind,
        reservation_id,
        target,
        phase_start_head,
        scopes,
        conflicts,
        already_held,
        additional_acquisitions,
    } = committed;
    (
        ReservationAcquisition {
            kind,
            reservation_id,
            target,
            coordination_run_id,
            phase_start_head,
            marker_publication,
            session_mapping_publication,
            transferred_holds: transferred_holds.into_boxed_slice(),
            additional_acquisitions,
            already_held,
        },
        scopes,
        conflicts,
    )
}

fn publish_coordination_run_marker(
    worktree_context: &WorktreeContext,
    worktree_id: WorktreeId,
    coordination_run_id: CoordinationRunId,
) -> CoordinationRunMarkerPublication {
    worktree_context
        .publish_coordination_run_marker(worktree_id, coordination_run_id)
        .into()
}

impl From<Result<(), LedgerError>> for CoordinationRunMarkerPublication {
    fn from(result: Result<(), LedgerError>) -> Self {
        result.map_or_else(
            |error| Self::Unavailable {
                diagnostic: error.to_string(),
            },
            |()| Self::Published,
        )
    }
}

fn claim_execution_from_outcome(
    event: ClaimAppend,
    session_mapping_publication: SessionIdentityMappingPublication,
    publication: NewClaimPublication,
    recorded_orderings: RecordedOrderings,
) -> ClaimExecution {
    let NewClaimPublication {
        reservation_id,
        target,
        scopes,
        answer_policy,
    } = publication;
    match event {
        ClaimAppend::Answer {
            subject,
            scopes,
            authorizations,
        } => ClaimExecution::Answered {
            reservation_id: subject.reservation_id(),
            blockers: authorization::answered_blockers(&authorizations),
            recorded_orderings,
            scopes,
            answer_policy,
        },
        ClaimAppend::Claim { run, publication } => ClaimExecution::Claimed {
            reservation_id,
            target,
            coordination_run_id: run,
            scopes,
            marker_publication: publication.into(),
            session_mapping_publication,
        },
    }
}

fn claim_rejection_execution(
    rejection: ClaimRejection,
    worktree_context: &WorktreeContext,
    approver: Option<OverlapApprover>,
) -> Result<ClaimExecution, ClaimError> {
    match rejection {
        ClaimRejection::IneligibleExplicitReservation(id) => {
            Err(ClaimError::IneligibleExplicitReservation(id))
        },
        ClaimRejection::Conflict(conflicts) => Ok(ClaimExecution::Blocked {
            conflicts,
            approver,
        }),
        ClaimRejection::IncompleteAnswer(rejection) => Ok(ClaimExecution::IncompleteAnswer {
            rejection,
            approver,
        }),
        ClaimRejection::AnsweredWithoutOverlap(blockers) => {
            Ok(ClaimExecution::AnsweredWithoutOverlap(blockers))
        },
        ClaimRejection::ContradictsLiveOrdering(contradicted) => {
            Ok(ClaimExecution::ContradictsLiveOrdering(contradicted))
        },
        ClaimRejection::OrderingCycle(cycle) => Ok(ClaimExecution::OrderingCycle(cycle)),
        ClaimRejection::NothingToReplace(blockers) => {
            Ok(ClaimExecution::NothingToReplace(blockers))
        },
        ClaimRejection::Replay(error) => Err(ClaimError::ReservationReplay(
            worktree_context.journal_path(),
            error,
        )),
        ClaimRejection::EdgeReplay(error) => Err(ClaimError::Ledger(LedgerError::OrderingReplay(
            worktree_context.journal_path(),
            error,
        ))),
        ClaimRejection::CoordinationIdentity(rejection) => {
            Err(ClaimError::CoordinationIdentity(rejection))
        },
        ClaimRejection::InvalidCanonicalWorktreeRoot(path) => {
            Err(ClaimError::InvalidCanonicalWorktreeRoot(path))
        },
        ClaimRejection::ReservationLimitReached(maximum) => {
            Ok(ClaimExecution::ReservationLimitReached(maximum))
        },
        ClaimRejection::OrderingEdgeLimitReached(maximum) => {
            Ok(ClaimExecution::OrderingEdgeLimitReached(maximum))
        },
    }
}

fn validate_claim_transaction(
    state: &ReplayedLedgerState<'_>,
    prepared_claim: PreparedClaim,
    context: ClaimValidationContext,
) -> TransactionValidation<ClaimRejection> {
    let ClaimValidationContext {
        repository,
        run_validation,
        worktree_context: _,
        recovery_command_line,
        worktree_id,
        path_case,
        answer_policy,
        maximum_reservations,
        maximum_ordering_edges,
        repository_trunk,
    } = context;
    let reservations = match locked_claim_reservations(
        state,
        run_validation,
        &repository,
        worktree_id,
        &recovery_command_line,
        ClaimContainmentRequest {
            target: &prepared_claim.target.target,
            repository_trunk: &repository_trunk,
            scopes: &prepared_claim.scopes,
            path_case,
        },
    ) {
        Ok(reservations) => reservations,
        Err(rejection) => return TransactionValidation::Reject(rejection),
    };
    let conflicts =
        reservations.conflicts_for_claim(&prepared_claim.scopes, worktree_id, path_case);
    let answering_worktree = AnsweringWorktree {
        coordination_run_id: run_validation.actor_run_id(),
        worktree_id,
    };
    // An answer reserves nothing, so the reservation limit does not apply to it.
    let permissive_request = match answer_policy {
        ClaimAnswerPolicy::CallerRequest(OverlapAuthorizationRequest::Defer(request)) => {
            return authorization::validate_answer(
                AnswerKind::Defer,
                *request,
                conflicts,
                &reservations,
                answering_worktree,
                prepared_claim.scopes,
            );
        },
        ClaimAnswerPolicy::RepositoryDefault(default_answer) if !conflicts.is_empty() => {
            return authorization::validate_answer(
                AnswerKind::Override,
                authorization::default_answer_request(default_answer, &conflicts),
                conflicts,
                &reservations,
                answering_worktree,
                prepared_claim.scopes,
            );
        },
        ClaimAnswerPolicy::CallerRequest(OverlapAuthorizationRequest::Absent)
        | ClaimAnswerPolicy::RepositoryDefault(_) => None,
        ClaimAnswerPolicy::CallerRequest(OverlapAuthorizationRequest::Permissive(request)) => {
            Some(*request)
        },
    };
    if reservations.reservation_limit_reached(maximum_reservations, 0) {
        return TransactionValidation::Reject(ClaimRejection::ReservationLimitReached(
            maximum_reservations,
        ));
    }
    let ordering_graph = match state.ordering_graph() {
        Ok(ordering_graph) => ordering_graph,
        Err(error) => {
            return TransactionValidation::Reject(ClaimRejection::EdgeReplay(error));
        },
    };
    match permissive_request {
        None => {
            match plain_claim_authorization(&reservations, conflicts, answering_worktree, path_case)
            {
                Ok(authorization) => TransactionValidation::Append(Box::new(
                    prepared_claim.into_operation(authorization),
                )),
                Err(rejection) => TransactionValidation::Reject(rejection),
            }
        },
        Some(request) => {
            let ordering_context = OrderingContext {
                ordering_graph,
                reservations: &reservations,
                answering_worktree,
                requester: OrderingRequester::New(prepared_claim.reservation_id),
            };
            validate_authorization(
                request,
                conflicts,
                prepared_claim,
                &ordering_context,
                maximum_ordering_edges,
            )
        },
    }
}

/// Authorize a claim that gives no answer.
///
/// The refusal names each holder, also one that a recorded answer covers, because an answer to the
/// refusal must name exactly the holders of the overlaps.
fn plain_claim_authorization(
    reservations: &RetainedReservationSet,
    conflicts: Vec<ReservationConflict>,
    answering_worktree: AnsweringWorktree,
    path_case: PathCase,
) -> Result<ConflictAuthorization, ClaimRejection> {
    reservations
        .authorization_from_recorded_answers(
            conflicts,
            answering_worktree.coordination_run_id,
            answering_worktree.worktree_id,
            path_case,
        )
        .map_err(ClaimRejection::Conflict)
}

/// Complete scope inspected by one locked claim decision, before containment narrows it.
#[derive(Clone, Copy)]
struct ClaimContainmentRequest<'a> {
    target:           &'a IntegrationTarget,
    repository_trunk: &'a IntegrationTarget,
    scopes:           &'a ReservationScopeSet,
    path_case:        PathCase,
}

/// Read the prepared reservations, observe the acting head, and validate the acting run.
fn locked_claim_reservations(
    state: &ReplayedLedgerState<'_>,
    run_validation: ClaimRunValidation,
    repository: &RepositorySnapshot,
    worktree_id: WorktreeId,
    recovery_command_line: &RecoveryCommandLine,
    request: ClaimContainmentRequest<'_>,
) -> Result<RetainedReservationSet, ClaimRejection> {
    let worktree_context = repository.context();
    let reservations = state
        .reservations()
        .map_err(ClaimRejection::Replay)?
        .clone();
    let acting_head_containment = ActingHeadContainment::observe_for_claim(
        &reservations,
        repository,
        worktree_id,
        request.target,
        request.repository_trunk,
        request.scopes,
        request.path_case,
    );
    let reservations = reservations.with_acting_head_containment(acting_head_containment);
    run_validation
        .validate(
            &reservations,
            worktree_context,
            worktree_id,
            recovery_command_line,
        )
        .map_err(ClaimRejection::from)?;
    Ok(reservations)
}

fn validate_first_touch_transaction(
    state: &ReplayedLedgerState<'_>,
    prepared_claim: PreparedClaim,
    context: &FirstTouchValidationContext,
) -> CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition> {
    let reservations = match state.reservations() {
        Ok(reservations) => reservations,
        Err(error) => {
            return CommittedActionValidation::Reject(FirstTouchClaimRejection::Replay(error));
        },
    };
    if let Some(proof) = context.scoped_proof
        && (!proof.matches_replay(state.replay_position()) || state.ordering_graph().is_err())
    {
        return CommittedActionValidation::Reject(
            FirstTouchClaimRejection::FullReconciliationRequired,
        );
    }
    validate_first_touch_reservations(
        FirstTouchReplay::Complete(reservations),
        prepared_claim,
        context,
    )
}

#[derive(Clone, Copy)]
enum FirstTouchReplay<'a> {
    Complete(&'a RetainedReservationSet),
    Live(&'a LiveReservationFacts),
}

impl<'a> FirstTouchReplay<'a> {
    const fn edit_facts(self) -> &'a ReservationFacts {
        match self {
            Self::Complete(reservations) => reservations.checkpoint(),
            Self::Live(reservations) => reservations.edit_facts(),
        }
    }
}

struct FirstTouchObservations<'a> {
    reservations: ReservationFacts,
    replay:       FirstTouchReplay<'a>,
}

fn validate_first_touch_reservations(
    replay: FirstTouchReplay<'_>,
    prepared_claim: PreparedClaim,
    context: &FirstTouchValidationContext,
) -> CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition> {
    let FirstTouchValidationContext {
        ref repository,
        run_validation,
        ref worktree_context,
        ref recovery_command_line,
        coordination_run_id,
        worktree_id,
        path_case,
        ref edit_scopes,
        ref conflict_handling,
        maximum_reservations,
        ref repository_trunk,
        ..
    } = *context;
    let reservations = replay.edit_facts().clone();
    let acting_head_containment = ActingHeadContainment::observe_for_claim(
        &reservations,
        repository,
        worktree_id,
        &prepared_claim.target.target,
        repository_trunk,
        edit_scopes,
        path_case,
    );
    let reservations = reservations.with_acting_head_containment(acting_head_containment);
    if let Err(rejection) = validate_first_touch_run(
        run_validation,
        &reservations,
        worktree_context,
        worktree_id,
        recovery_command_line,
    ) {
        return CommittedActionValidation::Reject(rejection);
    }
    let requested_scopes = prepared_claim.scopes.clone();
    let reservation_selection =
        match locked_first_touch_selection(&reservations, context, &requested_scopes) {
            Ok(selection) => selection,
            Err(rejection) => return CommittedActionValidation::Reject(rejection),
        };
    let first_touch_session_mapping =
        session::resolve_first_touch_mapping(&worktree_context.ledger_directory());
    let conflicts = reservations.conflicts_for_first_touch(
        edit_scopes,
        coordination_run_id,
        worktree_id,
        path_case,
    );
    let (protected_scopes, conflict_outcome) = match split_first_touch_scopes(
        &requested_scopes,
        conflicts,
        conflict_handling.clone(),
        path_case,
    ) {
        FirstTouchScopeDecision::NotNeeded => {
            return CommittedActionValidation::Reject(FirstTouchClaimRejection::NoRemainingWork);
        },
        FirstTouchScopeDecision::Protect { scopes, conflicts } => (scopes, conflicts),
        FirstTouchScopeDecision::Block { scopes, conflicts } => {
            return CommittedActionValidation::Reject(FirstTouchClaimRejection::Blocked {
                scopes,
                conflicts,
            });
        },
    };
    append_or_reuse_first_touch(
        FirstTouchObservations {
            reservations,
            replay,
        },
        repository_trunk,
        prepared_claim,
        protected_scopes,
        conflict_outcome,
        FirstTouchReservationReuseContext {
            ledger_directory: &worktree_context.ledger_directory(),
            first_touch_session_reservation_mapping: first_touch_session_mapping,
            check_reservation_selection: reservation_selection,
            path_naming: context.reservation_selection.path_naming(),
            coordination_run_id,
            worktree_id,
            path_case,
        },
        maximum_reservations,
    )
}

/// Reuse an eligible reservation or append a claim after all overlap checks pass.
fn append_or_reuse_first_touch(
    observations: FirstTouchObservations<'_>,
    repository_trunk: &IntegrationTarget,
    prepared_claim: PreparedClaim,
    protected_scopes: ReservationScopeSet,
    conflict_outcome: FirstTouchConflictOutcome,
    context: FirstTouchReservationReuseContext<'_>,
    maximum_reservations: u32,
) -> CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition> {
    let FirstTouchObservations {
        reservations,
        replay,
    } = observations;
    let edit = matches!(
        context.check_reservation_selection,
        CheckReservationSelection::EditHook
            | CheckReservationSelection::SessionMappingOrSingleActive
    );
    if edit && is_checkpoint_gap(&reservations, context.worktree_id) {
        return acquire_checkpoint_gap_holds(
            &reservations,
            repository_trunk,
            prepared_claim,
            protected_scopes,
            conflict_outcome,
            context,
            maximum_reservations,
        );
    }
    if edit
        && reservations
            .active_phases(context.worktree_id)
            .next()
            .is_none()
        && let [scope] = protected_scopes.as_slice()
        && let Some(hold) = local_plan_holds(&reservations, context.worktree_id)
            .find(|hold| hold_covers(hold, scope, context.path_case))
    {
        return CommittedActionValidation::Reject(FirstTouchClaimRejection::AlreadyHeld {
            acquisition:     Box::new(already_held_acquisition(
                hold,
                repository_trunk,
                protected_scopes,
                conflict_outcome,
            )),
            session_mapping: AlreadyHeldSessionMapping::PreserveUnmappedSession,
        });
    }

    let declarations = match sibling_file_declarations(&reservations, &protected_scopes, context) {
        Ok(declarations) => declarations,
        Err(conflicts) => {
            return CommittedActionValidation::Reject(FirstTouchClaimRejection::Blocked {
                scopes: protected_scopes,
                conflicts,
            });
        },
    };
    let releases = plan_hold_transfers(&reservations, &protected_scopes, context);
    let Some((last_release, other_releases)) = releases.split_last() else {
        let validation = acquire_first_touch_phase(
            &reservations,
            repository_trunk,
            prepared_claim,
            protected_scopes,
            conflict_outcome,
            context,
            maximum_reservations,
        );
        return declare_sibling_files(validation, declarations, context);
    };
    let FirstTouchReplay::Complete(complete) = replay else {
        return CommittedActionValidation::Reject(
            FirstTouchClaimRejection::FullReconciliationRequired,
        );
    };
    let projected = match complete.with_pending_settlement_facts(&releases, reservations) {
        Ok(projected) => projected,
        Err(error) => {
            return CommittedActionValidation::Reject(FirstTouchClaimRejection::Replay(error));
        },
    };
    let validation = acquire_first_touch_phase(
        &projected,
        repository_trunk,
        prepared_claim,
        protected_scopes,
        conflict_outcome,
        context,
        maximum_reservations,
    );
    let validation = release_transferred_holds(
        validation,
        last_release.clone(),
        other_releases,
        context.first_touch_session_reservation_mapping,
    );
    declare_sibling_files(validation, declarations, context)
}

/// The records of the files that the caller names and that a sibling holds only by a drift check.
///
/// The selected reservation records its own files, so no record here names one of them.
fn sibling_file_declarations(
    reservations: &ReservationFacts,
    protected_scopes: &ReservationScopeSet,
    context: FirstTouchReservationReuseContext<'_>,
) -> Result<Vec<JournalOperation>, Vec<ReservationConflict>> {
    let selected = match (
        context.check_reservation_selection,
        context.first_touch_session_reservation_mapping,
    ) {
        (
            CheckReservationSelection::SessionMappingOrNew,
            FirstTouchSessionReservationMapping::Mapped(identity),
        ) => Some(identity.reservation_id()),
        (
            CheckReservationSelection::SessionMappingOrNew,
            FirstTouchSessionReservationMapping::AvailableSessionWithoutMapping,
        ) => None,
        _ => return Ok(Vec::new()),
    };
    let siblings = active_run_reservations(
        reservations,
        context.coordination_run_id,
        context.worktree_id,
    );
    let mut declarations = Vec::new();
    for sibling in &siblings {
        let files = protected_scopes
            .as_slice()
            .iter()
            .filter_map(|scope| {
                let (holder, file) =
                    sibling_drift_file(&siblings, selected, scope, context.path_case)?;
                (holder.id() == sibling.id()).then(|| file.clone())
            })
            .collect::<Vec<_>>();
        let Ok(added_scopes) = ReservationScopeAdditionSet::try_from(files) else {
            continue;
        };
        match reservations.bind_widened_scopes(sibling, &added_scopes, context.path_case) {
            WidenScopeBinding::Authorized(authorization) => {
                declarations.push(JournalOperation::Widen {
                    reservation_id: sibling.id(),
                    added_scopes,
                    cause: context.path_naming.widen_cause(),
                    authorization,
                    edit_blocking_status: sibling.edit_blocking_status(),
                });
            },
            WidenScopeBinding::Blocked(conflicts) => return Err(conflicts),
        }
    }
    Ok(declarations)
}

/// The active reservations of one run in one worktree.
fn active_run_reservations(
    reservations: &ReservationFacts,
    coordination_run_id: CoordinationRunId,
    worktree_id: WorktreeId,
) -> Vec<&Reservation> {
    reservations
        .iter()
        .filter(|reservation| {
            reservation
                .is_active_for_coordination_run_and_worktree(coordination_run_id, worktree_id)
        })
        .collect()
}

/// The reservation and its file for `scope`, when only drift checks added the file to `siblings`.
///
/// One reservation that declared the file, or the `selected` one, is sufficient to keep it.
fn sibling_drift_file<'reservation>(
    siblings: &[&'reservation Reservation],
    selected: Option<ReservationId>,
    scope: &ReservationScope,
    path_case: PathCase,
) -> Option<(&'reservation Reservation, &'reservation ReservationScope)> {
    let mut first = None;
    for holder in siblings
        .iter()
        .copied()
        .filter(|sibling| declares_scope(sibling, scope, path_case))
    {
        let file = drift_held_file(holder, scope, path_case)?;
        if Some(holder.id()) == selected {
            return None;
        }
        first.get_or_insert((holder, file));
    }
    first
}

/// Write `declarations` before the operations of an accepted first touch.
///
/// A widen of a direct command selects its reservation for the session. So one more record gives
/// the session the selection that it had before.
fn declare_sibling_files(
    validation: CommittedActionValidation<
        FirstTouchClaimRejection,
        CommittedReservationAcquisition,
    >,
    declarations: Vec<JournalOperation>,
    context: FirstTouchReservationReuseContext<'_>,
) -> CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition> {
    if declarations.is_empty() {
        return validation;
    }
    let (accepted, action) = match validation {
        CommittedActionValidation::Append { operation, action } => (vec![*operation], action),
        CommittedActionValidation::AppendWithPrerequisites {
            mut prerequisites,
            operation,
            action,
        } => {
            prerequisites.push(*operation);
            (prerequisites, action)
        },
        CommittedActionValidation::Reject(FirstTouchClaimRejection::AlreadyHeld {
            acquisition,
            ..
        }) => (Vec::new(), *acquisition),
        refused => return refused,
    };
    let mut operations = declarations;
    if let HarnessSessionIdentity::Available {
        harness_session_id: session_id,
        ..
    } = session::current_process_harness_session()
    {
        operations.push(
            if let FirstTouchSessionReservationMapping::Mapped(identity) =
                context.first_touch_session_reservation_mapping
            {
                JournalOperation::SelectSessionReservation {
                    session_id,
                    reservation_id: identity.reservation_id(),
                }
            } else {
                JournalOperation::ClearSessionSelection { session_id }
            },
        );
    }
    operations.extend(accepted);
    let Some(operation) = operations.pop() else {
        return CommittedActionValidation::AlreadySatisfied(action);
    };
    CommittedActionValidation::AppendWithPrerequisites {
        prerequisites: operations,
        operation: Box::new(operation),
        action,
    }
}

fn acquire_first_touch_phase(
    reservations: &ReservationFacts,
    repository_trunk: &IntegrationTarget,
    prepared_claim: PreparedClaim,
    protected_scopes: ReservationScopeSet,
    conflict_outcome: FirstTouchConflictOutcome,
    context: FirstTouchReservationReuseContext<'_>,
    maximum_reservations: u32,
) -> CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition> {
    match select_first_touch_reservation_reuse(
        reservations,
        repository_trunk,
        prepared_claim.scopes.clone(),
        protected_scopes,
        conflict_outcome,
        context,
    ) {
        FirstTouchReservationReuse::Complete(validation) => validation,
        FirstTouchReservationReuse::AppendRequired {
            scopes,
            conflicts,
            already_held,
        } => {
            if reservations.reservation_limit_reached(maximum_reservations, 0) {
                CommittedActionValidation::Reject(
                    FirstTouchClaimRejection::ReservationLimitReached(maximum_reservations),
                )
            } else {
                append_first_touch_claim(prepared_claim, scopes, conflicts, already_held)
            }
        },
    }
}

/// Resolve a hook's declared path before an overlap check can use the wrong run.
pub(in crate::verb) fn edit_hook_authorization(
    reservations: &ReservationFacts,
    caller: ResolvedEditAuthorization,
    scopes: &ReservationScopeSet,
    path_case: PathCase,
    ledger_directory: &Path,
) -> Result<ResolvedEditAuthorization, Vec<PhaseReservationCandidate>> {
    let mut owners = reservations
        .active_phases(caller.worktree_id)
        .filter(|reservation| {
            !matches!(
                caller.edit_authorization(),
                EditAuthorization::Environment { .. }
            ) || reservation.actor().run == caller.coordination_run_id
        })
        .filter(|reservation| declares_scopes(reservation, scopes, path_case))
        .collect::<Vec<_>>();
    if let EditAuthorization::Session { reservation_id, .. } = caller.edit_authorization()
        && owners.iter().any(|owner| owner.id() == reservation_id)
    {
        return Ok(caller);
    }
    match owners.as_slice() {
        [] => Ok(unclaimed_edit_hook_authorization(reservations, caller)),
        [owner] => Ok(ResolvedEditAuthorization::for_edit_authorization(
            caller.worktree_id,
            EditAuthorization::Session {
                coordination_run_id: owner.actor().run,
                reservation_id:      owner.id(),
                worktree_id:         caller.worktree_id,
            },
        )),
        [_, _, ..] => {
            owners.sort_by_key(|owner| owner.id());
            Err(owners
                .into_iter()
                .map(|owner| {
                    session::phase_reservation_sessions(ledger_directory, owner.actor().run)
                        .map_or_else(
                            |_| PhaseReservationCandidate::without_session_label(owner.id()),
                            |mut mappings| {
                                PhaseReservationCandidate::from_sessions(
                                    owner.id(),
                                    mappings.remove(&owner.id()).unwrap_or_default(),
                                )
                            },
                        )
                })
                .collect())
        },
    }
}

fn unclaimed_edit_hook_authorization(
    reservations: &ReservationFacts,
    identity: ResolvedEditAuthorization,
) -> ResolvedEditAuthorization {
    if !matches!(
        identity.edit_authorization(),
        EditAuthorization::Unidentified
    ) {
        return identity;
    }
    let Some(reservation) = reservations.sole_active_phase(identity.worktree_id) else {
        return identity;
    };
    ResolvedEditAuthorization::for_edit_authorization(
        identity.worktree_id,
        EditAuthorization::SoleActivePhase {
            coordination_run_id: reservation.actor().run,
            reservation_id:      reservation.id(),
            worktree_id:         identity.worktree_id,
        },
    )
}

fn locked_first_touch_selection(
    reservations: &ReservationFacts,
    context: &FirstTouchValidationContext,
    scopes: &ReservationScopeSet,
) -> Result<CheckReservationSelection, FirstTouchClaimRejection> {
    let selection = context.reservation_selection;
    let FirstTouchEditIdentity { caller, selected } = context.edit_identity;
    let worktree_context = &context.worktree_context;
    if !matches!(selection, CheckReservationSelection::EditHook) {
        return Ok(selection);
    }
    if caller != selected {
        validate_first_touch_run(
            ClaimCoordinationRunSelection::ContinueOrStart.resolve(caller),
            reservations,
            worktree_context,
            caller.worktree_id,
            &context.recovery_command_line,
        )?;
    }
    let current = edit_hook_authorization(
        reservations,
        caller,
        scopes,
        context.path_case,
        &worktree_context.ledger_directory(),
    )
    .map_err(
        |candidates| FirstTouchClaimRejection::AmbiguousActiveRunReservations { candidates },
    )?;
    match (current.edit_authorization(), selected.edit_authorization()) {
        (
            EditAuthorization::Session { reservation_id, .. }
            | EditAuthorization::SoleActivePhase { reservation_id, .. },
            _,
        ) if current.coordination_run_id == selected.coordination_run_id => {
            Ok(CheckReservationSelection::Explicit(reservation_id))
        },
        (
            EditAuthorization::Session { reservation_id, .. }
            | EditAuthorization::SoleActivePhase { reservation_id, .. },
            _,
        )
        | (
            _,
            EditAuthorization::Session { reservation_id, .. }
            | EditAuthorization::SoleActivePhase { reservation_id, .. },
        ) => Err(FirstTouchClaimRejection::IneligibleExplicitReservation(
            reservation_id,
        )),
        _ => Ok(selection),
    }
}

fn is_checkpoint_gap(reservations: &ReservationFacts, worktree_id: WorktreeId) -> bool {
    reservations.active_phases(worktree_id).next().is_none()
        && reservations.iter().any(|reservation| {
            reservation.actor().worktree == worktree_id
                && matches!(
                    reservation.lifecycle(),
                    ReservationLifecycle::Outstanding { .. }
                )
        })
}

fn local_plan_holds(
    reservations: &ReservationFacts,
    worktree_id: WorktreeId,
) -> impl Iterator<Item = &Reservation> {
    reservations.iter().filter(move |reservation| {
        reservation.actor().worktree == worktree_id
            && reservation.is_plan_shrink()
            && matches!(reservation.lifecycle(), ReservationLifecycle::Active)
    })
}

fn hold_covers(hold: &Reservation, scope: &ReservationScope, path_case: PathCase) -> bool {
    hold.scopes()
        .as_slice()
        .iter()
        .any(|held| held.contains(scope, path_case))
}

/// Protect each free path in the checkpoint gap with a separate claim in the same append.
fn acquire_checkpoint_gap_holds(
    reservations: &ReservationFacts,
    repository_trunk: &IntegrationTarget,
    mut prepared_claim: PreparedClaim,
    scopes: ReservationScopeSet,
    conflicts: FirstTouchConflictOutcome,
    context: FirstTouchReservationReuseContext<'_>,
    maximum_reservations: u32,
) -> CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition> {
    let holds = local_plan_holds(reservations, context.worktree_id).collect::<Vec<_>>();
    prepared_claim.source = ClaimSource::PlanShrink;
    prepared_claim.coordination_identity_provenance = CoordinationIdentityProvenance::NotPresented;
    let (primary, remaining) = scopes.first_and_rest();
    let mut operations = Vec::new();
    let mut acquisition = if let Some(hold) = holds
        .iter()
        .find(|hold| hold_covers(hold, primary, context.path_case))
    {
        already_held_acquisition(
            hold,
            repository_trunk,
            ReservationScopeSet::from(primary.clone()),
            conflicts,
        )
    } else {
        let claim = checkpoint_gap_claim(&prepared_claim, primary);
        let (operation, acquisition) = first_touch_claim_operation(claim, conflicts, Vec::new());
        operations.push(*operation);
        acquisition
    };
    for scope in remaining {
        let (kind, reservation_id) = holds
            .iter()
            .find(|hold| hold_covers(hold, scope, context.path_case))
            .map_or_else(
                || {
                    let claim = checkpoint_gap_claim(&prepared_claim, scope);
                    let id = claim.reservation_id;
                    operations.push(claim.into_operation(ConflictAuthorization::NoConflict));
                    (ReservationAcquisitionKind::Appended, id)
                },
                |hold| (ReservationAcquisitionKind::AlreadyHeld, hold.id()),
            );
        acquisition
            .additional_acquisitions
            .push(ExactPathAcquisition {
                kind,
                reservation_id,
                scope: scope.clone(),
            });
    }
    acquisition.scopes = scopes;
    let Some(operation) = operations.pop() else {
        return CommittedActionValidation::Reject(FirstTouchClaimRejection::AlreadyHeld {
            acquisition:     Box::new(acquisition),
            session_mapping: AlreadyHeldSessionMapping::PreserveUnmappedSession,
        });
    };
    if reservations.reservation_limit_reached(maximum_reservations, operations.len()) {
        return CommittedActionValidation::Reject(
            FirstTouchClaimRejection::ReservationLimitReached(maximum_reservations),
        );
    }
    CommittedActionValidation::AppendWithPrerequisites {
        prerequisites: operations,
        operation:     Box::new(operation),
        action:        acquisition,
    }
}

fn checkpoint_gap_claim(prepared: &PreparedClaim, scope: &ReservationScope) -> PreparedClaim {
    PreparedClaim {
        reservation_id: ReservationId::new(),
        scopes: ReservationScopeSet::from(scope.clone()),
        ..prepared.clone()
    }
}

/// Release a local hold only for a phase check that acquires its exact scope.
fn plan_hold_transfers(
    reservations: &ReservationFacts,
    scopes: &ReservationScopeSet,
    context: FirstTouchReservationReuseContext<'_>,
) -> Vec<JournalOperation> {
    if !matches!(
        context.check_reservation_selection,
        CheckReservationSelection::SessionMappingOrNew
    ) && reservations
        .active_phases(context.worktree_id)
        .next()
        .is_none()
    {
        return Vec::new();
    }
    let Ok(reason) = "The phase acquired this path.".parse::<KeptWorkReason>() else {
        return Vec::new();
    };
    local_plan_holds(reservations, context.worktree_id)
        .filter(|hold| {
            hold.scopes().as_slice().iter().all(|held| {
                scopes
                    .as_slice()
                    .iter()
                    .any(|scope| scope.contains(held, context.path_case))
            })
        })
        .map(|hold| JournalOperation::Release {
            reservation_id: hold.id(),
            release:        JournalRelease::new(
                ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
                    reason: reason.clone(),
                    work:   KeptWork::HoldTransfer,
                }),
                Some(ReleaseSource::Reconciliation),
            ),
        })
        .collect()
}

fn release_transferred_holds(
    validation: CommittedActionValidation<
        FirstTouchClaimRejection,
        CommittedReservationAcquisition,
    >,
    last_release: JournalOperation,
    other_releases: &[JournalOperation],
    mapping: FirstTouchSessionReservationMapping,
) -> CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition> {
    let (mut prerequisites, mut action) = match validation {
        CommittedActionValidation::Append { operation, action } => (vec![*operation], action),
        // A retry can find that the selected phase already acquired the path.
        CommittedActionValidation::Reject(FirstTouchClaimRejection::AlreadyHeld {
            acquisition,
            session_mapping: AlreadyHeldSessionMapping::PublishSelectedReservation,
        }) if matches!(mapping, FirstTouchSessionReservationMapping::Mapped(_)) => {
            (Vec::new(), *acquisition)
        },
        validation => return validation,
    };
    for release in other_releases.iter().chain([&last_release]) {
        if let JournalOperation::Release { reservation_id, .. } = release {
            action.transferred_holds.push(*reservation_id);
        }
    }
    prerequisites.extend_from_slice(other_releases);
    CommittedActionValidation::AppendWithPrerequisites {
        prerequisites,
        operation: Box::new(last_release),
        action,
    }
}

/// Construct the claim and its acquisition report from the locked coverage decision.
fn append_first_touch_claim(
    mut prepared_claim: PreparedClaim,
    protected_scopes: ReservationScopeSet,
    conflicts: FirstTouchConflictOutcome,
    already_held: Vec<SiblingHeldScopes>,
) -> CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition> {
    prepared_claim.scopes = protected_scopes;
    let (operation, action) = first_touch_claim_operation(prepared_claim, conflicts, already_held);
    CommittedActionValidation::Append { operation, action }
}

fn first_touch_claim_operation(
    prepared_claim: PreparedClaim,
    conflicts: FirstTouchConflictOutcome,
    already_held: Vec<SiblingHeldScopes>,
) -> (Box<JournalOperation>, CommittedReservationAcquisition) {
    let acquisition = CommittedReservationAcquisition {
        kind: ReservationAcquisitionKind::Appended,
        reservation_id: prepared_claim.reservation_id,
        target: Box::new(TargetView::from_claim(
            &prepared_claim.target,
            &prepared_claim.trunk_at_claim,
        )),
        phase_start_head: prepared_claim.phase_start_head.clone(),
        scopes: prepared_claim.scopes.clone(),
        conflicts,
        transferred_holds: Vec::new(),
        additional_acquisitions: Vec::new(),
        already_held,
    };
    (
        Box::new(prepared_claim.into_operation(ConflictAuthorization::NoConflict)),
        acquisition,
    )
}

fn select_first_touch_reservation_reuse(
    reservations: &ReservationFacts,
    repository_trunk: &IntegrationTarget,
    requested_scopes: ReservationScopeSet,
    protected_scopes: ReservationScopeSet,
    conflicts: FirstTouchConflictOutcome,
    context: FirstTouchReservationReuseContext<'_>,
) -> FirstTouchReservationReuse {
    let FirstTouchReservationReuseContext {
        ledger_directory,
        first_touch_session_reservation_mapping,
        check_reservation_selection,
        coordination_run_id,
        worktree_id,
        ..
    } = context;
    if let CheckReservationSelection::Explicit(reservation_id) = check_reservation_selection {
        return reuse_first_touch_reservation(
            reservations,
            repository_trunk,
            requested_scopes,
            protected_scopes,
            conflicts,
            FirstTouchReservationSelection::from_explicit_selection(
                reservations,
                reservation_id,
                coordination_run_id,
                worktree_id,
            ),
            context,
        );
    }
    match first_touch_session_reservation_mapping {
        FirstTouchSessionReservationMapping::Mapped(session_reservation_identity) => {
            reuse_first_touch_reservation(
                reservations,
                repository_trunk,
                requested_scopes,
                protected_scopes,
                conflicts,
                FirstTouchReservationSelection::from_locked_session_mapping(
                    reservations,
                    session_reservation_identity,
                    ledger_directory,
                    coordination_run_id,
                    worktree_id,
                ),
                context,
            )
        },
        FirstTouchSessionReservationMapping::AvailableSessionWithoutMapping
            if matches!(
                check_reservation_selection,
                CheckReservationSelection::SessionMappingOrNew
            ) =>
        {
            append_unheld_first_touch_scopes(
                reservations,
                repository_trunk,
                protected_scopes,
                conflicts,
                context,
            )
        },
        FirstTouchSessionReservationMapping::AvailableSessionWithoutMapping
        | FirstTouchSessionReservationMapping::HarnessSessionUnavailable => {
            reuse_first_touch_reservation(
                reservations,
                repository_trunk,
                requested_scopes,
                protected_scopes,
                conflicts,
                FirstTouchReservationSelection::from_unmapped_active_run_reservations(
                    reservations,
                    ledger_directory,
                    coordination_run_id,
                    worktree_id,
                ),
                context,
            )
        },
    }
}

enum FirstTouchReservationReuse {
    AppendRequired {
        scopes:       ReservationScopeSet,
        conflicts:    FirstTouchConflictOutcome,
        already_held: Vec<SiblingHeldScopes>,
    },
    Complete(CommittedActionValidation<FirstTouchClaimRejection, CommittedReservationAcquisition>),
}

enum FirstTouchProtectedScopeOwnership<'reservation> {
    AlreadyHeld(&'reservation Reservation),
    Residual(ReservationScopeSet),
}

/// Open a phase only for paths its active siblings do not already hold.
fn append_unheld_first_touch_scopes(
    reservations: &ReservationFacts,
    repository_trunk: &IntegrationTarget,
    protected_scopes: ReservationScopeSet,
    conflicts: FirstTouchConflictOutcome,
    context: FirstTouchReservationReuseContext<'_>,
) -> FirstTouchReservationReuse {
    let already_held = sibling_held_scopes(
        reservations,
        &protected_scopes,
        context.coordination_run_id,
        context.worktree_id,
        context.path_case,
    );
    // Anchor the shared partition rule on the first requested path's holder when all
    // paths are covered. No reservation is selected for the new phase itself yet.
    let first_holder = protected_scopes.as_slice().iter().find_map(|candidate| {
        reservations.iter().find(|sibling| {
            sibling.is_active_for_coordination_run_and_worktree(
                context.coordination_run_id,
                context.worktree_id,
            ) && sibling
                .scopes()
                .as_slice()
                .iter()
                .any(|held| held.contains(candidate, context.path_case))
        })
    });
    let scopes = match first_holder {
        Some(sibling) => match partition_first_touch_protected_scopes(
            reservations,
            &protected_scopes,
            sibling,
            PathNaming::Observation,
            context.path_case,
        ) {
            FirstTouchProtectedScopeOwnership::AlreadyHeld(holder) => {
                return already_held_first_touch(
                    holder,
                    repository_trunk,
                    protected_scopes,
                    conflicts,
                    AlreadyHeldSessionMapping::PreserveUnmappedSession,
                );
            },
            FirstTouchProtectedScopeOwnership::Residual(scopes) => scopes,
        },
        None => protected_scopes,
    };
    FirstTouchReservationReuse::AppendRequired {
        scopes,
        conflicts,
        already_held,
    }
}

/// Report the exact requested paths each active sibling already protects.
fn sibling_held_scopes(
    reservations: &ReservationFacts,
    protected_scopes: &ReservationScopeSet,
    coordination_run_id: CoordinationRunId,
    worktree_id: WorktreeId,
    path_case: PathCase,
) -> Vec<SiblingHeldScopes> {
    reservations
        .iter()
        .filter(|sibling| {
            sibling.is_active_for_coordination_run_and_worktree(coordination_run_id, worktree_id)
        })
        .filter_map(|sibling| {
            let held = protected_scopes
                .as_slice()
                .iter()
                .filter(|candidate| {
                    sibling
                        .scopes()
                        .as_slice()
                        .iter()
                        .any(|scope| scope.contains(candidate, path_case))
                })
                .cloned()
                .collect::<Vec<_>>();
            ReservationScopeSet::try_from(held)
                .ok()
                .map(|scopes| SiblingHeldScopes {
                    reservation_id: sibling.id(),
                    scopes,
                })
        })
        .collect()
}

fn reuse_first_touch_reservation(
    reservations: &ReservationFacts,
    repository_trunk: &IntegrationTarget,
    requested_scopes: ReservationScopeSet,
    protected_scopes: ReservationScopeSet,
    conflicts: FirstTouchConflictOutcome,
    first_touch_reservation_selection: FirstTouchReservationSelection<'_>,
    context: FirstTouchReservationReuseContext<'_>,
) -> FirstTouchReservationReuse {
    let reservation = match first_touch_reservation_selection {
        FirstTouchReservationSelection::ExplicitReservation(reservation) => {
            return widen_first_touch_reservation(
                reservations,
                repository_trunk,
                requested_scopes,
                protected_scopes,
                conflicts,
                reservation,
                context,
            );
        },
        FirstTouchReservationSelection::SessionMappedReservation(reservation)
        | FirstTouchReservationSelection::SingleActiveRunReservation(reservation) => reservation,
        FirstTouchReservationSelection::IneligibleExplicitReservation(reservation_id) => {
            return FirstTouchReservationReuse::Complete(CommittedActionValidation::Reject(
                FirstTouchClaimRejection::IneligibleExplicitReservation(reservation_id),
            ));
        },
        FirstTouchReservationSelection::NoActiveRunReservation => {
            return FirstTouchReservationReuse::AppendRequired {
                scopes: protected_scopes,
                conflicts,
                already_held: Vec::new(),
            };
        },
        FirstTouchReservationSelection::AmbiguousActiveRunReservations { candidates } => {
            return FirstTouchReservationReuse::Complete(CommittedActionValidation::Reject(
                FirstTouchClaimRejection::AmbiguousActiveRunReservations { candidates },
            ));
        },
    };
    let protected_scopes = match partition_first_touch_protected_scopes(
        reservations,
        &protected_scopes,
        reservation,
        context.path_naming,
        context.path_case,
    ) {
        FirstTouchProtectedScopeOwnership::AlreadyHeld(reservation) => {
            return already_held_first_touch(
                reservation,
                repository_trunk,
                protected_scopes,
                conflicts,
                AlreadyHeldSessionMapping::PublishSelectedReservation,
            );
        },
        FirstTouchProtectedScopeOwnership::Residual(residual) => residual,
    };
    widen_first_touch_reservation(
        reservations,
        repository_trunk,
        requested_scopes,
        protected_scopes,
        conflicts,
        reservation,
        context,
    )
}

fn widen_first_touch_reservation(
    reservations: &ReservationFacts,
    repository_trunk: &IntegrationTarget,
    requested_scopes: ReservationScopeSet,
    protected_scopes: ReservationScopeSet,
    conflicts: FirstTouchConflictOutcome,
    reservation: &Reservation,
    context: FirstTouchReservationReuseContext<'_>,
) -> FirstTouchReservationReuse {
    let FirstTouchReservationReuseContext {
        path_naming,
        path_case,
        ..
    } = context;
    let added = protected_scopes
        .as_slice()
        .iter()
        .filter_map(|candidate| undeclared_scope(reservation, candidate, path_naming, path_case))
        .collect::<Vec<_>>();
    let Ok(added_scopes) = ReservationScopeAdditionSet::try_from(added) else {
        return already_held_first_touch(
            reservation,
            repository_trunk,
            protected_scopes,
            conflicts,
            AlreadyHeldSessionMapping::PublishSelectedReservation,
        );
    };
    let validation = match reservations.bind_widened_scopes(reservation, &added_scopes, path_case) {
        WidenScopeBinding::Authorized(authorization) => CommittedActionValidation::Append {
            operation: Box::new(JournalOperation::Widen {
                reservation_id: reservation.id(),
                added_scopes,
                cause: path_naming.widen_cause(),
                authorization,
                edit_blocking_status: reservation.edit_blocking_status(),
            }),
            action:    CommittedReservationAcquisition {
                kind: ReservationAcquisitionKind::Widened,
                reservation_id: reservation.id(),
                target: Box::new(TargetView::from_recorded(
                    reservation.target(),
                    repository_trunk,
                    reservation.comparison_snapshot(),
                )),
                phase_start_head: reservation.phase_start_head().clone(),
                scopes: protected_scopes,
                conflicts,
                transferred_holds: Vec::new(),
                additional_acquisitions: Vec::new(),
                already_held: Vec::new(),
            },
        },
        WidenScopeBinding::Blocked(conflicts) => {
            CommittedActionValidation::Reject(FirstTouchClaimRejection::Blocked {
                scopes: requested_scopes,
                conflicts,
            })
        },
    };
    FirstTouchReservationReuse::Complete(validation)
}

/// Whether `reservation` declares every scope of `scopes`.
fn declares_scopes(
    reservation: &Reservation,
    scopes: &ReservationScopeSet,
    path_case: PathCase,
) -> bool {
    scopes
        .as_slice()
        .iter()
        .all(|scope| declares_scope(reservation, scope, path_case))
}

fn declares_scope(
    reservation: &Reservation,
    scope: &ReservationScope,
    path_case: PathCase,
) -> bool {
    reservation
        .declared_race_scopes()
        .as_slice()
        .iter()
        .any(|held| held.contains(scope, path_case))
}

/// The file that `reservation` holds for `scope` only because a drift check added it.
fn drift_held_file<'reservation>(
    reservation: &'reservation Reservation,
    scope: &ReservationScope,
    path_case: PathCase,
) -> Option<&'reservation ReservationScope> {
    reservation
        .removable_drift_files()
        .iter()
        .find(|file| file.contains(scope, path_case))
}

/// The scope that a widen of `reservation` must record for `scope`, if it does not declare it.
///
/// A drift-added file that the caller names now gets a record with the name that the reservation
/// holds. The file then stays without a change.
fn undeclared_scope(
    reservation: &Reservation,
    scope: &ReservationScope,
    path_naming: PathNaming,
    path_case: PathCase,
) -> Option<ReservationScope> {
    if path_naming == PathNaming::Caller
        && let Some(file) = drift_held_file(reservation, scope, path_case)
    {
        return Some(file.clone());
    }
    (!declares_scope(reservation, scope, path_case)).then(|| scope.clone())
}

/// Split the protected scopes into those the acting run already declares and the rest.
///
/// Every active reservation of the selected reservation's run in its worktree counts, not
/// only the selected one. Drift already treats those siblings as one party, so an edit
/// inside any of their scopes is covered; checking the selected reservation alone widened
/// it onto a path a sibling declared, and two siblings then declared the same path.
fn partition_first_touch_protected_scopes<'reservation>(
    reservations: &ReservationFacts,
    protected_scopes: &ReservationScopeSet,
    reservation: &'reservation Reservation,
    path_naming: PathNaming,
    path_case: PathCase,
) -> FirstTouchProtectedScopeOwnership<'reservation> {
    let (worktree_id, coordination_run_id) =
        (reservation.actor().worktree, reservation.actor().run);
    let residual = protected_scopes
        .as_slice()
        .iter()
        .filter(|candidate| {
            let named_now = path_naming == PathNaming::Caller
                && drift_held_file(reservation, candidate, path_case).is_some();
            named_now
                || !reservations
                    .iter()
                    .filter(|sibling| {
                        sibling.is_active_for_coordination_run_and_worktree(
                            coordination_run_id,
                            worktree_id,
                        )
                    })
                    .any(|sibling| declares_scope(sibling, candidate, path_case))
        })
        .cloned()
        .collect::<Vec<_>>();
    ReservationScopeSet::try_from(residual).map_or(
        FirstTouchProtectedScopeOwnership::AlreadyHeld(reservation),
        FirstTouchProtectedScopeOwnership::Residual,
    )
}

fn already_held_first_touch(
    reservation: &Reservation,
    repository_trunk: &IntegrationTarget,
    scopes: ReservationScopeSet,
    conflicts: FirstTouchConflictOutcome,
    session_mapping: AlreadyHeldSessionMapping,
) -> FirstTouchReservationReuse {
    FirstTouchReservationReuse::Complete(CommittedActionValidation::Reject(
        FirstTouchClaimRejection::AlreadyHeld {
            acquisition: Box::new(already_held_acquisition(
                reservation,
                repository_trunk,
                scopes,
                conflicts,
            )),
            session_mapping,
        },
    ))
}

/// Retain the selected reservation's identity and baseline for every already-held answer.
fn already_held_acquisition(
    reservation: &Reservation,
    repository_trunk: &IntegrationTarget,
    scopes: ReservationScopeSet,
    conflicts: FirstTouchConflictOutcome,
) -> CommittedReservationAcquisition {
    CommittedReservationAcquisition {
        kind: ReservationAcquisitionKind::AlreadyHeld,
        reservation_id: reservation.id(),
        target: Box::new(TargetView::from_recorded(
            reservation.target(),
            repository_trunk,
            reservation.comparison_snapshot(),
        )),
        phase_start_head: reservation.phase_start_head().clone(),
        scopes,
        conflicts,
        transferred_holds: Vec::new(),
        additional_acquisitions: Vec::new(),
        already_held: Vec::new(),
    }
}

enum FirstTouchScopeDecision {
    NotNeeded,
    Protect {
        scopes:    ReservationScopeSet,
        conflicts: FirstTouchConflictOutcome,
    },
    Block {
        scopes:    ReservationScopeSet,
        conflicts: Vec<ReservationConflict>,
    },
}

fn split_first_touch_scopes(
    requested_scopes: &ReservationScopeSet,
    conflicts: Vec<ReservationConflict>,
    conflict_handling: FirstTouchConflictHandling,
    path_case: PathCase,
) -> FirstTouchScopeDecision {
    let FirstTouchConflictHandling::ProtectFreePaths(protection) = conflict_handling else {
        if conflicts.is_empty() {
            return FirstTouchScopeDecision::Protect {
                scopes:    requested_scopes.clone(),
                conflicts: FirstTouchConflictOutcome::None,
            };
        }
        return FirstTouchScopeDecision::Block {
            scopes: requested_scopes.clone(),
            conflicts,
        };
    };
    let (blocked, mut free): (Vec<_>, Vec<_>) = requested_scopes
        .as_slice()
        .iter()
        .cloned()
        .partition(|candidate| {
            conflicts.iter().any(|conflict| {
                conflict
                    .overlapping_scopes
                    .as_slice()
                    .iter()
                    .any(|held| held.overlaps(candidate, path_case))
            })
        });
    free.retain(|scope| protection.decide(&scope.path) == FreePathDecision::Protect);
    let remaining = ReservationScopeSet::try_from(free);
    if conflicts.is_empty() {
        return remaining.map_or(FirstTouchScopeDecision::NotNeeded, |scopes| {
            FirstTouchScopeDecision::Protect {
                scopes,
                conflicts: FirstTouchConflictOutcome::None,
            }
        });
    }
    let Ok(blocked_scopes) = ReservationScopeSet::try_from(blocked) else {
        return FirstTouchScopeDecision::Block {
            scopes: requested_scopes.clone(),
            conflicts,
        };
    };
    let Ok(scopes) = remaining else {
        return FirstTouchScopeDecision::Block {
            scopes: blocked_scopes,
            conflicts,
        };
    };
    FirstTouchScopeDecision::Protect {
        scopes,
        conflicts: FirstTouchConflictOutcome::PostWriteIncursion {
            scopes: blocked_scopes,
            conflicts,
        },
    }
}

fn validate_first_touch_run(
    run_validation: ClaimRunValidation,
    reservations: &ReservationFacts,
    worktree_context: &WorktreeContext,
    worktree_id: WorktreeId,
    recovery_command_line: &RecoveryCommandLine,
) -> Result<(), FirstTouchClaimRejection> {
    if let ClaimRunValidation::ResolvedIdentityRequired(identity) = run_validation
        && let EditAuthorization::SoleActivePhase { reservation_id, .. } =
            identity.edit_authorization()
        && !reservations
            .sole_active_phase(worktree_id)
            .is_some_and(|phase| {
                phase.id() == reservation_id && phase.actor().run == identity.coordination_run_id
            })
    {
        return Err(FirstTouchClaimRejection::IneligibleExplicitReservation(
            reservation_id,
        ));
    }
    match run_validation.validate(
        reservations,
        worktree_context,
        worktree_id,
        recovery_command_line,
    ) {
        Ok(()) => Ok(()),
        Err(ClaimRunValidationError::CoordinationIdentity(rejection)) => {
            Err(FirstTouchClaimRejection::CoordinationIdentity(rejection))
        },
        Err(ClaimRunValidationError::InvalidCanonicalWorktreeRoot(path)) => {
            Err(FirstTouchClaimRejection::InvalidCanonicalWorktreeRoot(path))
        },
    }
}

/// Admit a complete claim declaration before converting it to the journal representation.
fn checked_claim_operation(
    state: &ReplayedLedgerState<'_>,
    operation: JournalOperation,
) -> Result<CycleFreeOrderingOperation, ClaimRejection> {
    CycleFreeOrderingOperation::check(state, operation).map_err(|error| match error {
        OrderingDeclarationError::Cycle { cycle, .. } => ClaimRejection::OrderingCycle(cycle),
        OrderingDeclarationError::Replay(error) => ClaimRejection::EdgeReplay(error),
    })
}

/// Record one overlap answer when its named holders are exactly the conflicts, or say why not.
///
/// The answer records in the invocation that carries it. Naming the holders' reservation ids is
/// what keeps the decision from applying to changed facts: the conflicts are recomputed here,
/// under the ledger lock, and a holder the answer leaves unnamed, or a named reservation that no
/// longer conflicts, refuses the claim exactly as an unanswered claim is refused. `--before` and
/// `--after` repeat once per holder, mix in one claim, and record one ordering edge against each
/// holder in the direction its own flag chose, as `--defer` repeats in
/// [`authorization::validate_answer`]; `--override` names one holder, so set equality admits it
/// only while one holder conflicts.
///
/// An answer reaches here because the caller supplied `--before`, `--after`, or `--override`,
/// which the pre-edit refusal asks for by name. By the time the caller runs the answered claim,
/// `conflicts_for_claim` can return nothing at all: the holder may have released, or a refreshed
/// [`crate::reservation::MergeExtent`] may no longer cover the requested scopes.
/// `ClaimRejection::AnsweredWithoutOverlap` reports that as its own outcome, because handing the
/// empty conflict list to [`crate::output::OutputEnvelope::blocked_claim`] would derive
/// `blocked_by` from it and refuse an overlap it could not name.
///
/// A sequence answer that points opposite to a live edge between a named holder and one of the
/// claimant's own reservations is refused as `ClaimRejection::ContradictsLiveOrdering` unless it
/// carries `--replace`, which records those edges as retired; see
/// [`authorization::bind_claim_authorization`].
fn validate_authorization(
    request: PermissiveOverlapAuthorizationRequest,
    conflicts: Vec<ReservationConflict>,
    prepared_claim: PreparedClaim,
    ordering_context: &OrderingContext<'_>,
    maximum_ordering_edges: u32,
) -> TransactionValidation<ClaimRejection> {
    match authorization::bind_claim_authorization(
        request,
        conflicts,
        ordering_context,
        maximum_ordering_edges,
    ) {
        Ok(authorization) => {
            TransactionValidation::Append(Box::new(prepared_claim.into_operation(authorization)))
        },
        Err(rejection) => TransactionValidation::Reject(rejection),
    }
}

impl PreparedClaim {
    /// Retry a full ledger once after maintenance, validating capacity again under the lock.
    fn transact_with_capacity_recovery(
        self,
        ledger: &Ledger,
        requester: ResolvedJournalMutationActor,
        context: &mut ClaimValidationContext,
        config: &BerthConfig,
        capacity_recovery: &mut ClaimCapacityRecovery,
    ) -> Result<ClaimTransaction, ClaimError> {
        let claim_transaction = self.clone().transact(ledger, requester, context)?;
        if matches!(
            claim_transaction.outcome,
            LedgerTransactionOutcome::Rejected(ClaimRejection::ReservationLimitReached(_))
        ) {
            capacity_recovery.recover(&context.repository, ledger, config)?;
            context.repository = Arc::new(context.repository.fresh_observation());
            self.transact(ledger, requester, context)
        } else {
            Ok(claim_transaction)
        }
    }

    /// Validate the claim before acquisition, then publish it after checking its generation.
    fn transact(
        self,
        ledger: &Ledger,
        requester: ResolvedJournalMutationActor,
        context: &ClaimValidationContext,
    ) -> Result<ClaimTransaction, ClaimError> {
        let answering_worktree = AnsweringWorktree {
            coordination_run_id: requester.coordination_run_id,
            worktree_id:         requester.worktree_id,
        };
        let mut recorded_orderings = RecordedOrderings::default();
        let outcome = ledger.transact_claim(
            &context.worktree_context,
            requester.worktree_id,
            requester.coordination_run_id,
            |state| match validate_claim_transaction(&state, self.clone(), context.clone()) {
                TransactionValidation::Append(operation) => {
                    let checked = authorization::answered_orderings(
                        &state,
                        &operation,
                        OrderingRequester::New(self.reservation_id),
                        answering_worktree,
                    )
                    .and_then(|answered_orderings| {
                        recorded_orderings = answered_orderings;
                        checked_claim_operation(&state, *operation)
                    });
                    match checked {
                        Ok(checked) => TransactionValidation::AppendChecked(Box::new(checked)),
                        Err(rejection) => TransactionValidation::Reject(rejection),
                    }
                },
                TransactionValidation::AppendChecked(operation) => {
                    TransactionValidation::AppendChecked(operation)
                },
                TransactionValidation::Reject(rejection) => {
                    TransactionValidation::Reject(rejection)
                },
            },
        )?;
        Ok(ClaimTransaction {
            outcome,
            recorded_orderings,
        })
    }

    fn into_operation(self, authorization: ConflictAuthorization) -> JournalOperation {
        JournalOperation::Claim {
            reservation_id:                   self.reservation_id,
            scopes:                           self.scopes,
            source:                           self.source,
            purpose:                          self.purpose,
            trunk_at_claim:                   self.trunk_at_claim,
            target:                           Some(Box::new(self.target)),
            head_snapshot:                    self.head_snapshot,
            phase_start_head:                 self.phase_start_head,
            worktree_root:                    self.worktree_root,
            worktree_administrative_locator:  self.worktree_administrative_locator,
            authorization:                    Box::new(authorization),
            coordination_identity_provenance: self.coordination_identity_provenance,
        }
    }
}

/// Resolve identity once, then bind the answer and scope change under the ledger lock.
fn acquire_named(
    request: ClaimRequest,
    reservation_id: ReservationId,
    recovery: &RecoveryCommandLine,
    observations: &mut ClaimObservations<'_>,
) -> Result<Enrollment<ClaimExecution>, ClaimError> {
    let ClaimRequest {
        reservation_selection: _,
        target: _,
        declared_scopes,
        source,
        purpose: _,
        coordination_run_selection,
        phase_start: _,
        overlap_authorization,
        answer_recovery: _,
    } = request;
    let worktree = WorktreeContext::discover(&session::command_directory()?)?;
    let identity = ledger::resolve_identity(&worktree)?;
    let run_validation = coordination_run_selection.resolve(identity);
    let actor = identity.journal_mutation_actor_for(run_validation.actor_run_id());
    let path_case = PathCase::read(worktree.common_git_directory())?;
    let config = match BerthConfig::read(&worktree.configuration_lookup())? {
        Enrollment::Enrolled(config) => config,
        Enrollment::Unconfigured {
            expected_configuration_path,
        } => {
            return Ok(Enrollment::Unconfigured {
                expected_configuration_path,
            });
        },
    };
    let repository_trunk = config
        .repository_trunk()
        .map_err(ClaimError::InvalidRepositoryTrunk)?;
    let scopes = normalized_claim_scopes(declared_scopes, &source, path_case);
    let ledger = Ledger::open_from_discovered_worktree(&worktree)?;
    let context = ClaimValidationContext {
        repository: Arc::new(git::RepositorySnapshot::new(worktree.clone())),
        run_validation,
        worktree_context: worktree,
        recovery_command_line: recovery.clone(),
        worktree_id: actor.worktree_id,
        path_case,
        answer_policy: ClaimAnswerPolicy::resolve(overlap_authorization, config.default_answer),
        maximum_reservations: config.maximum_reservations,
        maximum_ordering_edges: config.maximum_ordering_edges,
        repository_trunk,
    };
    let target = observations
        .report
        .journal_snapshot
        .reservations()
        .reservation(reservation_id)
        .map_or(&context.repository_trunk, |reservation| {
            reservation.target().or_trunk(&context.repository_trunk)
        })
        .clone();
    observations.judge_unread_holders(&context, &target, &scopes)?;
    let intent = NamedClaimIntent::from_policy(&context.answer_policy);
    let result = ledger.transact_with_committed_action_and_consume_locked_outcome(
        actor.worktree_id,
        actor.coordination_run_id,
        |state| match validate_named(&state, reservation_id, scopes.clone(), &context, intent) {
            Ok(validation) => validation,
            Err(rejection) => CommittedActionValidation::Reject(rejection),
        },
        Ok::<_, Infallible>,
        |outcome| consume_named(outcome, &context, &config, intent),
    );
    match result {
        Ok(execution) => {
            let execution = execution?;
            if let ClaimExecution::Selected { acquisition, .. } = &execution
                && matches!(
                    acquisition.kind,
                    ReservationAcquisitionKind::Widened | ReservationAcquisitionKind::Appended
                )
            {
                observations.judge_saved_work(&context, &scopes);
            }
            record_refusal(&execution, &context.worktree_context, actor, &scopes);
            Ok(Enrollment::Enrolled(execution))
        },
        Err(LedgerCommittedActionError::Transaction(error)) => Err(ClaimError::Transaction(error)),
        Err(LedgerCommittedActionError::Action(error)) => match error {},
    }
}

/// Report the result and publish the marker before releasing the mutation lock.
fn consume_named(
    outcome: LedgerCommittedActionOutcome<ClaimRejection, CommittedReservationAcquisition>,
    context: &ClaimValidationContext,
    config: &BerthConfig,
    intent: NamedClaimIntent,
) -> Result<ClaimExecution, ClaimError> {
    match (intent, outcome) {
        (
            NamedClaimIntent::AcquireScopes,
            LedgerCommittedActionOutcome::AlreadySatisfied { output, .. },
        ) => Ok(ClaimExecution::NoScopeAdded(output.reservation_id)),
        (
            _,
            LedgerCommittedActionOutcome::Appended {
                output: committed,
                session_mapping_publication,
            }
            | LedgerCommittedActionOutcome::AlreadySatisfied {
                output: committed,
                session_mapping_publication,
            },
        ) => {
            let publication = session_mapping_publication.for_explicit_reservation_selection();
            let CommittedReservationAcquisition {
                transferred_holds,
                kind,
                reservation_id,
                target,
                phase_start_head,
                scopes,
                already_held,
                ..
            } = committed;
            Ok(ClaimExecution::Selected {
                acquisition: ReservationAcquisition {
                    kind,
                    reservation_id,
                    coordination_run_id: context.run_validation.actor_run_id(),
                    target,
                    phase_start_head,
                    marker_publication: publish_coordination_run_marker(
                        &context.worktree_context,
                        context.worktree_id,
                        context.run_validation.actor_run_id(),
                    ),
                    session_mapping_publication: publication,
                    already_held,
                    transferred_holds: transferred_holds.into_boxed_slice(),
                    additional_acquisitions: Vec::new(),
                },
                scopes,
            })
        },
        (_, LedgerCommittedActionOutcome::Rejected(rejection)) => claim_rejection_execution(
            rejection,
            &context.worktree_context,
            config.overlap_approver(context.worktree_context.repository_root()),
        ),
    }
}

/// Select using check's eligibility rule before examining overlap answers.
fn validate_named(
    state: &ReplayedLedgerState<'_>,
    id: ReservationId,
    scopes: ReservationScopeSet,
    context: &ClaimValidationContext,
    intent: NamedClaimIntent,
) -> Result<
    CommittedActionValidation<ClaimRejection, CommittedReservationAcquisition>,
    ClaimRejection,
> {
    let reservations = locked_reservations(state, id, &scopes, context)?;
    let FirstTouchReservationSelection::ExplicitReservation(selected) =
        FirstTouchReservationSelection::from_explicit_selection(
            &reservations,
            id,
            context.run_validation.actor_run_id(),
            context.worktree_id,
        )
    else {
        return Err(ClaimRejection::IneligibleExplicitReservation(id));
    };
    let conflicts =
        reservations.conflicts_for_claim(&scopes, context.worktree_id, context.path_case);
    let default_overlaps = if matches!(
        context.answer_policy,
        ClaimAnswerPolicy::RepositoryDefault(_)
    ) {
        AuthorizedOverlapSet::try_from(
            conflicts
                .iter()
                .map(AuthorizedOverlap::from)
                .collect::<Vec<_>>(),
        )
        .ok()
    } else {
        None
    };
    let authorization = authorization(state, &reservations, conflicts, context, id)?;
    let NamedClaimCoverage {
        additions,
        already_held,
    } = coverage(&reservations, selected, &scopes, context, intent);
    let acquisition = |kind, scopes| CommittedReservationAcquisition {
        kind,
        reservation_id: id,
        target: Box::new(TargetView::from_recorded(
            selected.target(),
            &context.repository_trunk,
            selected.comparison_snapshot(),
        )),
        phase_start_head: selected.phase_start_head().clone(),
        scopes,
        conflicts: FirstTouchConflictOutcome::None,
        transferred_holds: Vec::new(),
        additional_acquisitions: Vec::new(),
        already_held,
    };
    if let (Some(overlaps), NamedAuthorization::Answer(authorizations), Ok(added_scopes)) = (
        default_overlaps,
        &authorization,
        ReservationScopeAdditionSet::try_from(additions.clone()),
    ) {
        let (operation, acquired) = named_widen(
            selected,
            added_scopes,
            ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps },
        );
        return Ok(CommittedActionValidation::AppendWithPrerequisites {
            prerequisites: vec![JournalOperation::Answer {
                subject: Some(id).into(),
                scopes,
                authorizations: authorizations.clone(),
            }],
            operation:     Box::new(operation),
            action:        acquisition(ReservationAcquisitionKind::Widened, acquired),
        });
    }
    if additions.is_empty()
        && (matches!(
            authorization,
            NamedAuthorization::Acquire(
                ConflictAuthorization::NoConflict
                    | ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. }
            )
        ) || ordering_is_already_satisfied(&authorization, state, id, context.path_case))
    {
        let action = acquisition(ReservationAcquisitionKind::AlreadyHeld, scopes);
        return Ok(if matches!(intent, NamedClaimIntent::ExplicitAnswer) {
            CommittedActionValidation::SelectSession {
                reservation_id: id,
                action,
            }
        } else {
            CommittedActionValidation::AlreadySatisfied(action)
        });
    }
    let (operation, kind, acquired_scopes) =
        mutation(selected, scopes, additions, authorization, intent);
    Ok(CommittedActionValidation::AppendChecked {
        operation: Box::new(checked_claim_operation(state, operation)?),
        action:    acquisition(kind, acquired_scopes),
    })
}

fn publish_selected_reservation(
    worktree_context: &WorktreeContext,
    run: CoordinationRunId,
    reservation: ReservationId,
) -> SessionIdentityMappingPublication {
    match session::current_process_harness_session() {
        HarnessSessionIdentity::Available {
            harness_session_id, ..
        } => session::republish_current_selection(
            &worktree_context.ledger_directory(),
            &harness_session_id,
            SessionReservationIdentity::new(run, reservation),
        )
        .into(),
        HarnessSessionIdentity::Unavailable => SessionIdentityMappingPublication::Published,
    }
}

/// Match each scope against answers recorded for this exact reservation and edge.
fn ordering_is_already_satisfied(
    authorization: &NamedAuthorization,
    state: &ReplayedLedgerState<'_>,
    id: ReservationId,
    path_case: PathCase,
) -> bool {
    let NamedAuthorization::Acquire(ConflictAuthorization::SequenceWithExistingEdges {
        overlaps,
        holders,
        ..
    }) = authorization
    else {
        return false;
    };
    holders.iter().all(|binding| {
        let ClaimSequenceBinding::ExistingEdge { holder, .. } = binding else {
            return false;
        };
        overlaps
            .as_slice()
            .iter()
            .filter(|overlap| overlap.reservation_id == holder.blocker)
            .all(|overlap| {
                overlap.scopes.as_slice().iter().all(|scope| {
                    state
                        .coordination_events()
                        .iter()
                        .any(|event| match &event.operation {
                            JournalOperation::Claim {
                                reservation_id,
                                authorization,
                                ..
                            } if *reservation_id == id => authorization.covers_ordering_edge(
                                holder.edge_id,
                                overlap,
                                scope,
                                path_case,
                            ),
                            JournalOperation::Widen {
                                reservation_id,
                                authorization,
                                ..
                            } if *reservation_id == id => authorization.covers_ordering_edge(
                                holder.edge_id,
                                overlap,
                                scope,
                                path_case,
                            ),
                            JournalOperation::Answer {
                                subject: AnswerSubject::Bound { reservation_id, .. },
                                authorizations,
                                ..
                            } if *reservation_id == id => {
                                authorizations.iter().any(|authorization| {
                                    authorization.covers_ordering_edge(
                                        holder.edge_id,
                                        overlap,
                                        scope,
                                        path_case,
                                    )
                                })
                            },
                            _ => false,
                        })
                })
            })
    })
}

struct NamedClaimCoverage {
    additions:    Vec<ReservationScope>,
    already_held: Vec<super::SiblingHeldScopes>,
}

/// Continue a named claim while preserving the sibling coverage of an explicit answer.
fn coverage(
    reservations: &RetainedReservationSet,
    selected: &Reservation,
    scopes: &ReservationScopeSet,
    context: &ClaimValidationContext,
    intent: NamedClaimIntent,
) -> NamedClaimCoverage {
    let id = selected.id();
    let already_held = match intent {
        NamedClaimIntent::AcquireScopes => Vec::new(),
        NamedClaimIntent::ExplicitAnswer => sibling_held_scopes(
            reservations,
            scopes,
            context.run_validation.actor_run_id(),
            context.worktree_id,
            context.path_case,
        )
        .into_iter()
        .filter(|held| held.reservation_id != id)
        .collect::<Vec<_>>(),
    };
    let additions = scopes
        .as_slice()
        .iter()
        .filter(|candidate| {
            !already_held
                .iter()
                .any(|held| held.scopes.as_slice().contains(candidate))
        })
        .filter_map(|candidate| {
            undeclared_scope(selected, candidate, PathNaming::Caller, context.path_case)
        })
        .collect::<Vec<_>>();
    NamedClaimCoverage {
        additions,
        already_held,
    }
}

#[derive(Clone, Copy)]
enum NamedClaimIntent {
    AcquireScopes,
    ExplicitAnswer,
}

impl NamedClaimIntent {
    const fn selects_session(self, kind: ReservationAcquisitionKind) -> bool {
        matches!(
            (self, kind),
            (_, ReservationAcquisitionKind::Answered)
                | (
                    Self::ExplicitAnswer,
                    ReservationAcquisitionKind::AlreadyHeld
                )
        )
    }

    const fn from_policy(policy: &ClaimAnswerPolicy<OverlapAuthorizationRequest>) -> Self {
        match policy {
            ClaimAnswerPolicy::CallerRequest(OverlapAuthorizationRequest::Absent)
            | ClaimAnswerPolicy::RepositoryDefault(_) => Self::AcquireScopes,
            ClaimAnswerPolicy::CallerRequest(
                OverlapAuthorizationRequest::Permissive(_) | OverlapAuthorizationRequest::Defer(_),
            ) => Self::ExplicitAnswer,
        }
    }
}

/// Validate the selected reservation and the invocation's run against locked evidence.
fn locked_reservations(
    state: &ReplayedLedgerState<'_>,
    id: ReservationId,
    requested: &ReservationScopeSet,
    context: &ClaimValidationContext,
) -> Result<RetainedReservationSet, ClaimRejection> {
    let recorded = state.reservations().map_err(ClaimRejection::Replay)?;
    let FirstTouchReservationSelection::ExplicitReservation(selected) =
        FirstTouchReservationSelection::from_explicit_selection(
            recorded,
            id,
            context.run_validation.actor_run_id(),
            context.worktree_id,
        )
    else {
        // Report a mapped session refusal before rejecting the named reservation.
        if let ClaimRunValidation::ResolvedIdentityRequired(identity) = context.run_validation
            && matches!(
                identity.edit_authorization(),
                EditAuthorization::Session { .. }
            )
        {
            context
                .run_validation
                .validate(
                    recorded,
                    context.repository.context(),
                    context.worktree_id,
                    &context.recovery_command_line,
                )
                .map_err(ClaimRejection::from)?;
        }
        return Err(ClaimRejection::IneligibleExplicitReservation(id));
    };
    let target = match selected.target() {
        RecordedTarget::Recorded { target, .. } => target,
        RecordedTarget::Unrecorded => &context.repository_trunk,
    };
    let scopes = ReservationScopeSet::try_from(
        selected
            .declared_race_scopes()
            .as_slice()
            .iter()
            .chain(requested.as_slice())
            .cloned()
            .collect::<Vec<_>>(),
    )
    .map_err(|_| ClaimRejection::IneligibleExplicitReservation(id))?;
    locked_claim_reservations(
        state,
        context.run_validation,
        &context.repository,
        context.worktree_id,
        &context.recovery_command_line,
        ClaimContainmentRequest {
            target,
            repository_trunk: &context.repository_trunk,
            scopes: &scopes,
            path_case: context.path_case,
        },
    )
}

/// Choose one nonempty widening or an answer-only event without altering creation metadata.
fn mutation(
    selected: &Reservation,
    scopes: ReservationScopeSet,
    additions: Vec<ReservationScope>,
    authorization: NamedAuthorization,
    intent: NamedClaimIntent,
) -> (
    JournalOperation,
    ReservationAcquisitionKind,
    ReservationScopeSet,
) {
    match (
        authorization,
        ReservationScopeAdditionSet::try_from(additions),
    ) {
        (NamedAuthorization::Acquire(authorization), Ok(added_scopes)) => {
            let (operation, acquired) = named_widen(selected, added_scopes, authorization);
            (operation, ReservationAcquisitionKind::Widened, acquired)
        },
        (authorization, _) => {
            let (authorizations, kind) = match authorization {
                NamedAuthorization::Acquire(authorization) => {
                    (vec![authorization], ReservationAcquisitionKind::AlreadyHeld)
                },
                NamedAuthorization::Answer(authorizations) => {
                    (authorizations, ReservationAcquisitionKind::Answered)
                },
            };
            (
                JournalOperation::Answer {
                    subject: AnswerSubject::Bound {
                        reservation_id:   selected.id(),
                        selected_session: match session::current_process_harness_session() {
                            HarnessSessionIdentity::Available {
                                harness_session_id, ..
                            } if intent.selects_session(kind) => Some(harness_session_id),
                            _ => None,
                        },
                    },
                    scopes: scopes.clone(),
                    authorizations,
                },
                kind,
                scopes,
            )
        },
    }
}

fn named_widen(
    selected: &Reservation,
    added_scopes: ReservationScopeAdditionSet,
    authorization: ConflictAuthorization,
) -> (JournalOperation, ReservationScopeSet) {
    let acquired = ReservationScopeSet::from(&added_scopes);
    (
        JournalOperation::Widen {
            reservation_id: selected.id(),
            added_scopes,
            cause: WidenCause::Explicit {
                reason: ExplicitWidenReason::named_claim(),
            },
            authorization,
            edit_blocking_status: selected.edit_blocking_status(),
        },
        acquired,
    )
}

enum NamedAuthorization {
    Acquire(ConflictAuthorization),
    Answer(Vec<ConflictAuthorization>),
}

/// Bind explicit answers using the same holder and ordering checks as ordinary claims.
fn authorization(
    state: &ReplayedLedgerState<'_>,
    reservations: &RetainedReservationSet,
    conflicts: Vec<ReservationConflict>,
    context: &ClaimValidationContext,
    id: ReservationId,
) -> Result<NamedAuthorization, ClaimRejection> {
    let answering_worktree = AnsweringWorktree {
        coordination_run_id: context.run_validation.actor_run_id(),
        worktree_id:         context.worktree_id,
    };
    match &context.answer_policy {
        ClaimAnswerPolicy::CallerRequest(OverlapAuthorizationRequest::Permissive(request)) => {
            let graph = state.ordering_graph().map_err(ClaimRejection::EdgeReplay)?;
            authorization::bind_claim_authorization(
                (**request).clone(),
                conflicts,
                &OrderingContext {
                    ordering_graph: graph,
                    reservations,
                    answering_worktree,
                    requester: OrderingRequester::Existing(id),
                },
                context.maximum_ordering_edges,
            )
            .map(NamedAuthorization::Acquire)
        },
        ClaimAnswerPolicy::CallerRequest(OverlapAuthorizationRequest::Defer(request)) => {
            authorization::bind_answer_authorizations(
                AnswerKind::Defer,
                (**request).clone(),
                conflicts,
            )
            .map(NamedAuthorization::Answer)
        },
        ClaimAnswerPolicy::RepositoryDefault(default_answer) if !conflicts.is_empty() => {
            authorization::bind_answer_authorizations(
                AnswerKind::Override,
                authorization::default_answer_request(*default_answer, &conflicts),
                conflicts,
            )
            .map(NamedAuthorization::Answer)
        },
        ClaimAnswerPolicy::CallerRequest(OverlapAuthorizationRequest::Absent)
        | ClaimAnswerPolicy::RepositoryDefault(_) => plain_claim_authorization(
            reservations,
            conflicts,
            answering_worktree,
            context.path_case,
        )
        .map(NamedAuthorization::Acquire),
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::Path;
    use std::path::PathBuf;

    use super::ClaimCapacityRecovery;
    use super::ClaimExecution;
    use super::ClaimObservations;
    use crate::answer::OrderingReplacement;
    use crate::answer::OverlapAuthorizationRequest;
    use crate::cli::BINARY_NAME;
    use crate::cli::CliOutputFormat;
    use crate::config::Enrollment;
    use crate::coordination_identity::PresentedCoordinationRun;
    use crate::coordination_identity::RecoveryCommandLine;
    use crate::fixtures;
    use crate::fixtures::GitDriver;
    use crate::fixtures::OptionalLocks;
    use crate::ids::CoordinationRunId;
    use crate::ledger;
    use crate::ledger::ClaimSource;
    use crate::ledger::Ledger;
    use crate::ledger::ReservationPurpose;
    use crate::ledger::ScopeKind;
    use crate::ledger::WorktreeContext;
    use crate::ledger::checkout_names::COORDINATION_RUN_MARKER_FILE_NAME;
    use crate::ledger::publication::sync_tests;
    use crate::ledger::publication::sync_tests::MarkerSync;
    use crate::reconcile;
    use crate::scope::DeclaredReservationScopeSet;
    use crate::session;
    use crate::verb::claim::ClaimCoordinationRunSelection;
    use crate::verb::claim::ClaimRecoveryCommand;
    use crate::verb::claim::ClaimRequest;
    use crate::verb::claim::ClaimReservationSelection;
    use crate::verb::claim::PhaseStartSelection;

    const GIT: GitDriver = GitDriver {
        executable:          BINARY_NAME,
        optional_locks:      OptionalLocks::Taken,
        cleared_environment: &[],
    };

    #[test]
    fn a_locked_claim_restores_a_missing_link_before_git_removal() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        fixtures::build_scratch_repository(root, GIT);
        Ledger::initialize(root)?;
        let parent = tempfile::tempdir()?;
        let lane = parent.path().join("lane");
        GIT.add_worktree_without_hooks(root, &lane, "lane", "HEAD");
        let context = WorktreeContext::discover(&lane)?;
        let link = context.ledger_directory().join("worktrees/lane");
        let git = context
            .administrative_directory()
            .join(COORDINATION_RUN_MARKER_FILE_NAME);
        let selected = CoordinationRunId::new();
        let run = claim_after_pass(&lane, MarkerSync::Succeed, || {
            fs::remove_file(&link)?;
            fs::write(&git, CoordinationRunId::new().to_string())?;
            Ok(ClaimCoordinationRunSelection::Specified(
                PresentedCoordinationRun::from_run_argument(selected),
            ))
        })?;
        assert_eq!(run, selected);
        assert!(link.is_symlink());
        assert!(!git.try_exists()?);
        let id = ledger::read_worktree_identity(&context)?;
        assert!(context.observe_marker(id).names(selected));
        let marker = context.test_entry_marker(id)?;
        assert_eq!(
            link.canonicalize()?,
            marker.parent().ok_or("missing parent")?
        );
        Ok(())
    }

    #[test]
    fn plain_claim_publishes_before_unlock() -> Result<(), Box<dyn Error>> {
        for outcome in [MarkerSync::Succeed, MarkerSync::Fail] {
            plain_claim_marker_write(outcome)?;
        }
        Ok(())
    }

    fn plain_claim_marker_write(outcome: MarkerSync) -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        fixtures::build_scratch_repository(root, GIT);
        GIT.run(root, ["switch", "--quiet", "-c", "work"]);
        Ledger::initialize(root)?;
        claim_after_pass(root, outcome, || {
            Ok(ClaimCoordinationRunSelection::ContinueOrStart)
        })?;
        Ok(())
    }

    fn claim_after_pass(
        root: &Path,
        outcome: MarkerSync,
        prepare: impl FnOnce() -> Result<ClaimCoordinationRunSelection, Box<dyn Error>>,
    ) -> Result<CoordinationRunId, Box<dyn Error>> {
        let context = WorktreeContext::discover(root)?;
        let Enrollment::Enrolled(mut report) = reconcile::reconcile_with_upstream_reads(root)?
        else {
            return Err("missing configuration".into());
        };
        let mut observations = ClaimObservations {
            report:            &mut report,
            capacity_recovery: ClaimCapacityRecovery::default(),
            caller_alerts:     None,
        };
        let paths = vec![PathBuf::from("held.txt")];
        let request = ClaimRequest {
            reservation_selection:      ClaimReservationSelection::NewReservation,
            target:                     None,
            declared_scopes:            DeclaredReservationScopeSet::parse(
                paths.clone(),
                ScopeKind::File,
            )?,
            source:                     ClaimSource::Explicit,
            purpose:                    ReservationPurpose::NotProvidedByCaller,
            coordination_run_selection: prepare()?,
            phase_start:                PhaseStartSelection::CurrentHead,
            overlap_authorization:      OverlapAuthorizationRequest::Absent,
            answer_recovery:            ClaimRecoveryCommand {
                paths,
                selectors: Vec::new(),
                replacement: OrderingReplacement::Keep,
                output: CliOutputFormat::Json,
            },
        };
        let recovery = RecoveryCommandLine::try_from(
            [BINARY_NAME, "claim", "--path", "held.txt"]
                .into_iter()
                .map(Into::into)
                .collect::<Vec<_>>(),
        )?;
        let result = sync_tests::require_locked_marker(&context, outcome, || {
            session::with_test_harness_session(None, || {
                super::acquire_new(root, request, &recovery, &mut observations)
            })
        })??;
        let Enrollment::Enrolled(ClaimExecution::Claimed {
            reservation_id,
            coordination_run_id,
            marker_publication,
            ..
        }) = result
        else {
            return Err("missing claim".into());
        };
        assert!(matches!(
            (outcome, marker_publication),
            (
                MarkerSync::Succeed,
                super::CoordinationRunMarkerPublication::Published
            ) | (
                MarkerSync::Fail,
                super::CoordinationRunMarkerPublication::Unavailable { .. }
            )
        ));
        let events = Ledger::for_command_check(&context).journal_events_for_test()?;
        assert!(events.iter().any(|event| {
            event.actor.run == coordination_run_id
                && matches!(&event.operation, super::JournalOperation::Claim { reservation_id: id, .. } if *id == reservation_id)
        }));
        Ok(coordination_run_id)
    }
}
