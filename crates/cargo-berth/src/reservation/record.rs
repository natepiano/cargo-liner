//! One replayed reservation record and the readings taken from it.
//!
//! [`Reservation`] is the durable per-holder record replay accumulates: identity, revision,
//! scopes, provenance, lifecycle, and retained evidence. The remaining types are readings
//! taken from that record and handed to callers who must not see its fields --- freshness,
//! holder activity, evidence state, and the lifecycle snapshot the board and output contract
//! serialize.

use std::borrow::Cow;
use std::time::Duration;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::absent_holder::HolderIntegration;
use super::absent_holder::HolderIntegrationRecord;
use super::conflict::ReservationConflict;
use super::containment;
use super::evidence::ProtectedReservationTip;
use super::lifecycle::EditBlockingStatus;
use super::lifecycle::IntegrationEvidenceStatus;
use super::lifecycle::KeptWork;
use super::lifecycle::KeptWorkRelease;
use super::lifecycle::ReleaseDisposition;
use super::lifecycle::ReservationLifecycle;
use super::merge_extent::EffectiveMergeExtent;
use super::merge_extent::MergeExtent;
use super::merge_extent::ReservationProtection;
use super::replay::ReservationReplayError;
use super::retention::IntegrationTrunkSnapshot;
use super::retention::ProtectedTips;
use super::retention::RetainedProtectedTip;
use super::scoped_patch_evaluation::IntegrationProofSubjectRevision;
use super::scoped_patch_evaluation::RetainedScopedPatchTargetVerdicts;
use super::scoped_patch_evaluation::RetainedSuccessorScopedPatchTargetVerdicts;
use super::scoped_patch_evaluation::ScopedPatchEvaluationPriority;
use super::scoped_patch_evaluation::ScopedPatchTargetEvaluationSchedule;
use super::scoped_patch_evaluation::SuccessorScopedPatchTargetEvaluationSchedule;
use crate::answer::AuthorizedOverlap;
use crate::answer::AuthorizedOverlapSet;
use crate::answer::ConflictAuthorization;
use crate::coordination_identity::ClaimPhase;
use crate::coordination_identity::CoordinationIdentityProvenance;
use crate::ids::CoordinationRunId;
use crate::ids::GitObjectId;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::ids::ReservationRevision;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::ClaimSource;
use crate::ledger::ClaimTarget;
use crate::ledger::FINISHED_HISTORY_RETENTION;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalActor;
use crate::ledger::ProtectedPhaseStartHead;
use crate::ledger::ReservationPurpose;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::ledger::TargetSelectionOutcome;
use crate::ledger::TargetSource;
use crate::ledger::TrunkObservationAtClaim;
use crate::ledger::WorktreeAdministrativeLocator;
use crate::scope::PathCase;
use crate::session;
use crate::session::HarnessSessionId;

/// One reservation retained for overlap, evidence, and audit decisions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Reservation {
    pub(super) id:                                                ReservationId,
    pub(super) revision:                                          ReservationRevision,
    pub(super) integration_proof_subject:                         IntegrationProofSubjectRevision,
    pub(super) retained_scoped_patch_target_verdicts:             RetainedScopedPatchTargetVerdicts,
    pub(super) scoped_patch_target_evaluation_schedule: ScopedPatchTargetEvaluationSchedule,
    pub(super) retained_successor_scoped_patch_verdicts: RetainedSuccessorScopedPatchTargetVerdicts,
    pub(super) successor_scoped_patch_target_evaluation_schedule:
        SuccessorScopedPatchTargetEvaluationSchedule,
    /// Historical editing declarations; only Active makes this a live race extent.
    pub(super) race_scopes:                                       ReservationScopeSet,
    /// The files of `race_scopes` that a drift check added and that the unit did not declare.
    pub(super) drift_added:                                       Vec<ReservationScope>,
    /// The files of the released commits that this reservation did not hold at that time.
    pub(super) accepted_files:                                    Vec<ReservationScope>,
    /// Independently derived branch protection; widening never mutates this field.
    pub(super) merge_extent:                                      MergeExtent,
    pub(super) authorizations:                                    Vec<ConflictAuthorization>,
    pub(super) source:                                            ClaimSource,
    pub(super) caller:                                            ClaimCaller,
    pub(super) target:                                            RecordedTarget,
    pub(super) purpose:                                           ReservationPurpose,
    pub(super) head_snapshot:                                     ClaimHeadSnapshot,
    /// The active phase boundary established by a recorded rewrite.
    pub(super) reanchored_claim_head:                             Option<GitObjectId>,
    pub(super) phase_start_head:                                  ProtectedPhaseStartHead,
    pub(super) actor:                                             JournalActor,
    pub(super) coordination_identity_provenance:                  CoordinationIdentityProvenance,
    pub(super) lifecycle:                                         ReservationLifecycle,
    pub(super) protected_tips:                                    ProtectedTips,
    pub(super) integration_trunk_snapshot:                        IntegrationTrunkSnapshot,
    pub(super) integration_status:                                IntegrationEvidenceStatus,
    /// The work head and its integration commit when there is no checkpoint.
    #[serde(default)]
    pub(super) absent_holder_integration:                         HolderIntegrationRecord,
    /// Every commit that has proved this reservation's work at its target.
    pub(super) target_proof_commits:                              Vec<GitObjectId>,
    pub(super) worktree_root:                                     CanonicalWorktreeRoot,
    pub(super) worktree_locator:                                  WorktreeAdministrativeLocator,
    pub(super) claimed_at:                                        RecordedAt,
    pub(super) last_activity_at:                                  RecordedAt,
}

/// The session that a claim record proves as the caller of the claim.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ClaimCaller {
    /// This session made the claim.
    Session(HarnessSessionId),
    /// The record names no session, or cargo-berth made an enrollment or cover claim.
    Unproved,
}

impl ClaimCaller {
    pub(super) fn of(source: &ClaimSource, harness_session: Option<&HarnessSessionId>) -> Self {
        match (source, harness_session) {
            (ClaimSource::Enrolled | ClaimSource::Cover { .. }, _) | (_, None) => Self::Unproved,
            (_, Some(harness_session_id)) => Self::Session(harness_session_id.clone()),
        }
    }
}

/// Whether a reservation has a durable integration branch in the journal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum RecordedTarget {
    /// The claim or a later mutation selected this local branch.
    Recorded {
        target:   IntegrationTarget,
        source:   TargetSource,
        fallback: TargetSelectionOutcome,
    },
    /// A legacy claim awaits an initialization pin.
    Unrecorded,
}

impl RecordedTarget {
    /// Use the repository trunk for a legacy claim that has no recorded branch.
    pub(crate) const fn or_trunk<'target>(
        &'target self,
        repository_trunk: &'target IntegrationTarget,
    ) -> &'target IntegrationTarget {
        match self {
            Self::Recorded { target, .. } => target,
            Self::Unrecorded => repository_trunk,
        }
    }
}

impl From<&ClaimTarget> for RecordedTarget {
    fn from(claim_target: &ClaimTarget) -> Self {
        Self::Recorded {
            target:   claim_target.target.clone(),
            source:   claim_target.source,
            fallback: claim_target.fallback().clone(),
        }
    }
}

/// The complete protection and answer identity for one selected conflict ground.
pub(super) enum ConflictProtection<'reservations> {
    /// No unreleased holder protects anything on this ground.
    Clear,
    /// Race protection names its holder; merge protection names the oldest contributor.
    Protected {
        /// The durable holder identity to which an overlap answer must bind.
        representative: &'reservations Reservation,
        /// Every holder supplying these scopes; their answers can authorize reciprocal overlap.
        contributors:   Vec<&'reservations Reservation>,
        /// One holder's race scopes, or the normalized union of its checkout's merge scopes.
        scopes:         ReservationScopeSet,
    },
}

impl Reservation {
    /// Keep a prior landing commit reachable after a later target revalidation moves the proof.
    pub(super) fn retain_target_proof(&mut self, status: &IntegrationEvidenceStatus) {
        if let IntegrationEvidenceStatus::Integrated { trunk_oid, .. } = status
            && !self.target_proof_commits.contains(trunk_oid)
        {
            self.target_proof_commits.push(trunk_oid.clone());
        }
    }

    /// Record the authorization of one widen.
    ///
    /// A [`ConflictAuthorization::ExistingAnswersCoverEveryOverlap`] keeps only the bindings that
    /// no earlier one of this reservation holds, and is not recorded when none is left. It gives no
    /// permission, so a repeated binding changes no answer. Each widen binds every answered overlap
    /// again, so without this the reservation stores each binding once per widen.
    pub(super) fn record_widen_authorization(&mut self, authorization: &ConflictAuthorization) {
        let ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps } = authorization
        else {
            self.authorizations.push(authorization.clone());
            return;
        };
        let recorded = self
            .authorizations
            .iter()
            .filter_map(|recorded_authorization| match recorded_authorization {
                ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps } => {
                    Some(overlaps.as_slice())
                },
                ConflictAuthorization::NoConflict
                | ConflictAuthorization::Enrollment { .. }
                | ConflictAuthorization::Sequence { .. }
                | ConflictAuthorization::SequencePerHolder { .. }
                | ConflictAuthorization::SequenceWithExistingEdges { .. }
                | ConflictAuthorization::Defer { .. }
                | ConflictAuthorization::Override { .. } => None,
            })
            .flatten()
            .collect::<Vec<&AuthorizedOverlap>>();
        let unrecorded = overlaps
            .as_slice()
            .iter()
            .filter(|authorized_overlap| !recorded.contains(authorized_overlap))
            .cloned()
            .collect::<Vec<_>>();
        if let Ok(overlaps) = AuthorizedOverlapSet::try_from(unrecorded) {
            self.authorizations
                .push(ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps });
        }
    }

    /// Remove the answers of a released reservation.
    ///
    /// `partition` reads the answers of a requester that blocks edits and of the contributors to
    /// blocking protection. `ReservationFacts::apply_widen` rejects a released reservation.
    /// `ReservationFacts::without_answered_files` reads the answers that still apply. No other code
    /// reads this field. The `claim` and `widen` events keep each whole answer.
    pub(super) fn discard_authorizations(&mut self) { self.authorizations = Vec::new(); }

    /// Retain the current integration proof and advance its comparison subject.
    pub(super) fn retain_integration_proof(&mut self) -> Result<(), ReservationReplayError> {
        self.retain_target_proof(&self.integration_status.clone());
        self.advance_integration_proof_subject_revision()
    }

    pub(crate) fn target_proof_commits(&self) -> &[GitObjectId] { &self.target_proof_commits }
    /// The replayed target state of this reservation.
    pub(crate) const fn target(&self) -> &RecordedTarget { &self.target }

    /// The comparison commit retained with the target, or its unresolved state.
    pub(crate) const fn comparison_snapshot(&self) -> &IntegrationTrunkSnapshot {
        &self.integration_trunk_snapshot
    }
    /// Return the reservation's durable identity.
    pub(crate) const fn id(&self) -> ReservationId { self.id }

    /// The retained checkpoint stays through Outstanding and Released.
    pub(crate) const fn protected_checkpoint(&self) -> RetainedProtectedTip<'_> {
        self.protected_tips.current()
    }

    /// The protected tips that a later release or a rewrite replaced, oldest first.
    ///
    /// Another branch can still hold their commits. A released reservation has none.
    pub(crate) fn replaced_protected_tips(&self) -> &[ProtectedReservationTip] {
        self.protected_tips.replaced()
    }

    /// Each protected tip that can bring the work of the reservation to a branch.
    ///
    /// A current tip at the start of the claim brings no work, so it is not in the result.
    pub(crate) fn recorded_protected_tips(&self) -> impl Iterator<Item = &ProtectedReservationTip> {
        let current = match self.protected_checkpoint() {
            RetainedProtectedTip::Retained(protected_tip)
                if protected_tip.holds_work_after(self.phase_start_head.as_ref()) =>
            {
                Some(protected_tip)
            },
            RetainedProtectedTip::Retained(_) | RetainedProtectedTip::NotCheckpointed => None,
        };
        current.into_iter().chain(self.replaced_protected_tips())
    }

    /// Record a checkpoint or a replacement of the protected tip.
    pub(super) fn record_protected_tip(&mut self, protected_tip: &ProtectedReservationTip) {
        self.protected_tips
            .record(protected_tip, self.phase_start_head.as_ref());
    }

    pub(super) fn advance_revision(&mut self) -> Result<(), ReservationReplayError> {
        let revision: u64 = self.revision.into();
        self.revision = revision
            .checked_add(1)
            .map(ReservationRevision::from)
            .ok_or(ReservationReplayError::RevisionExhausted(self.id))?;
        Ok(())
    }

    pub(super) fn advance_integration_proof_subject_revision(
        &mut self,
    ) -> Result<(), ReservationReplayError> {
        self.integration_proof_subject = self
            .integration_proof_subject
            .0
            .checked_add(1)
            .map(IntegrationProofSubjectRevision)
            .ok_or(ReservationReplayError::IntegrationProofSubjectRevisionExhausted(self.id))?;
        self.retained_scoped_patch_target_verdicts = RetainedScopedPatchTargetVerdicts::default();
        self.scoped_patch_target_evaluation_schedule =
            ScopedPatchTargetEvaluationSchedule::default();
        self.retained_successor_scoped_patch_verdicts =
            RetainedSuccessorScopedPatchTargetVerdicts::default();
        self.successor_scoped_patch_target_evaluation_schedule =
            SuccessorScopedPatchTargetEvaluationSchedule::default();
        Ok(())
    }

    /// Return the revision of the content subject used by scoped patch equivalence.
    pub(crate) const fn integration_proof_subject_revision(
        &self,
    ) -> IntegrationProofSubjectRevision {
        self.integration_proof_subject
    }

    /// Borrow the durable scoped patch verdict for this reservation.
    pub(crate) const fn retained_scoped_patch_target_verdicts(
        &self,
    ) -> &RetainedScopedPatchTargetVerdicts {
        &self.retained_scoped_patch_target_verdicts
    }

    /// Return this proof subject's scheduling priority for one trunk target.
    pub(crate) fn scoped_patch_evaluation_priority(
        &self,
        target: &GitObjectId,
    ) -> ScopedPatchEvaluationPriority {
        self.scoped_patch_target_evaluation_schedule
            .priority(self.integration_proof_subject, target)
    }

    /// Borrow retained scoped patch verdicts for successor incorporation.
    pub(crate) const fn retained_successor_scoped_patch_target_verdicts(
        &self,
    ) -> &RetainedSuccessorScopedPatchTargetVerdicts {
        &self.retained_successor_scoped_patch_verdicts
    }

    /// Return this proof subject's scheduling priority for one successor head.
    pub(crate) fn successor_scoped_patch_evaluation_priority(
        &self,
        successor_head: &GitObjectId,
    ) -> ScopedPatchEvaluationPriority {
        self.successor_scoped_patch_target_evaluation_schedule
            .priority(self.integration_proof_subject, successor_head)
    }

    /// Return the reservation's owning actor.
    pub(crate) const fn actor(&self) -> &JournalActor { &self.actor }

    pub(crate) const fn is_unreleased(&self) -> bool {
        !matches!(self.lifecycle, ReservationLifecycle::Released { .. })
    }

    /// Return whether this reservation is still in `Active`, whoever holds it.
    ///
    /// Every eligibility predicate below is this test plus identity terms, so the `Active`
    /// lifecycle test is written once for all of them. Lifecycle tests that ask a different
    /// question live on their own: [`Self::edit_blocking_status`] admits an `Outstanding`
    /// holder whose work has not reached the trunk, and eligibility never does.
    const fn is_active(&self) -> bool { matches!(self.lifecycle, ReservationLifecycle::Active) }

    /// Return whether this active reservation belongs to the named run, in any worktree.
    ///
    /// Constraining the run and not the worktree is deliberate, so a run holding live work in
    /// a second worktree still answers `true`. Callers deciding the fate of a run-scoped
    /// record want that reach; callers deciding what one worktree may edit want
    /// [`Self::is_active_for_coordination_run_and_worktree`].
    pub(crate) fn is_active_for_coordination_run(
        &self,
        coordination_run_id: CoordinationRunId,
    ) -> bool {
        self.actor.run == coordination_run_id && self.is_active()
    }

    /// Return whether this active reservation belongs to the named run and worktree.
    ///
    /// Delegates to [`Self::is_active_for_coordination_run`] and adds the worktree term, so the
    /// narrower predicate is structurally a subset of this one.
    pub(crate) fn is_active_for_coordination_run_and_worktree(
        &self,
        coordination_run_id: CoordinationRunId,
        worktree_id: WorktreeId,
    ) -> bool {
        self.is_active_for_coordination_run(coordination_run_id)
            && self.actor.worktree == worktree_id
    }

    /// Return whether this holder occupies the named worktree for some other coordination run.
    ///
    /// The worktree is the coordination unit, so one run occupies it at a time. `Active` only:
    /// an `Outstanding` holder has released and is awaiting integration, and counting it as an
    /// occupant would lock a worktree out of paths its own previous session released.
    ///
    /// Occupancy holds only between two coordination identities a caller actually presented.
    /// A holder recorded as [`CoordinationIdentityProvenance::NotPresented`] was claimed under
    /// an identity this engine created for itself --- post-commit drift first-touches that way
    /// --- and treating it as an occupant locks a checkout out against its own `--run`.
    ///
    /// Only the *holder's* provenance is read here, and the two chains that reach this
    /// predicate treat the acting side differently.
    ///
    /// The **occupancy chain** --- `coordination_identity::validate_worktree_occupancy`
    /// through `RetainedReservationSet::worktree_occupancy` --- carries its acting side in the
    /// type. Both hops take a
    /// [`PresentedCoordinationRun`](crate::coordination_identity::PresentedCoordinationRun),
    /// whose field is private and whose only two constructors name the `--run` argument and
    /// `CARGO_BERTH_RUN`, so a caller holding a bare [`CoordinationRunId`] cannot reach this
    /// question at all. `ClaimRunValidation::validate`,
    /// `DriftRunValidation::authorize_scope_acquisition`, and
    /// `check::validate_edit_worktree_occupancy` obtain theirs there, and a fourth site has no
    /// other way to obtain one --- which is why the rule is symmetric by construction rather
    /// than by a variant match each site is asked to remember.
    ///
    /// The **overlap chain** applies no acting-side term at all.
    /// [`Self::is_foreign_to_coordination_run_in_worktree`] reaches this predicate from
    /// `drift_coverage_probe`, `bind_widened_scopes`, and ---
    /// through `AuthorizedEditingIdentity::is_foreign` --- `conflicts_for_edit` and
    /// `conflicts_for_first_touch`, and every hop carries a bare `CoordinationRunId` with no
    /// provenance beside it. That asymmetry is deliberate and stays: a same-worktree holder
    /// that presented an identity is foreign to any other run there, whatever that run
    /// presented.
    pub(super) fn occupies_worktree_for_another_coordination_run(
        &self,
        coordination_run_id: CoordinationRunId,
        worktree_id: WorktreeId,
    ) -> bool {
        self.actor.worktree == worktree_id
            && self.actor.run != coordination_run_id
            && self.is_active()
            && matches!(
                self.coordination_identity_provenance,
                CoordinationIdentityProvenance::Presented
            )
    }

    /// Return whether this holder is foreign to a run acting in the named worktree.
    ///
    /// Foreign is another worktree entirely, or this worktree while another run occupies it
    /// per [`Self::occupies_worktree_for_another_coordination_run`]. Both hook sites and the
    /// drift predicates ask exactly this question, so it is answered in one place.
    ///
    /// Occupancy carries its provenance term here by construction: a reservation this engine
    /// claimed under an identity it created for itself is never foreign inside its own
    /// worktree, so the hook, the drift conflict pass, and the drift coverage probe all read
    /// it as the acting identity's own work rather than someone else's.
    pub(super) fn is_foreign_to_coordination_run_in_worktree(
        &self,
        coordination_run_id: CoordinationRunId,
        worktree_id: WorktreeId,
    ) -> bool {
        self.actor.worktree != worktree_id
            || self.occupies_worktree_for_another_coordination_run(coordination_run_id, worktree_id)
    }

    /// Borrow the historical run declaration used by widening and checkpoint evidence.
    pub(crate) const fn scopes(&self) -> &ReservationScopeSet { &self.race_scopes }

    /// The files of the released commits that this reservation did not hold at that time, or `None`
    /// when there are none.
    pub(crate) fn accepted_file_scopes(&self) -> Option<ReservationScopeSet> {
        ReservationScopeSet::try_from(self.accepted_files.clone()).ok()
    }

    /// The files of `scopes` that this reservation accepted at a checkpoint and did not hold at
    /// that time.
    pub(super) fn accepted_files_in(
        &self,
        scopes: &ReservationScopeSet,
    ) -> Vec<ReservationScopePath> {
        scopes
            .as_slice()
            .iter()
            .filter(|scope| self.accepted_files.contains(scope))
            .map(|scope| scope.path.clone())
            .collect()
    }

    /// Add the files that a checkpoint accepts to `accepted_files`.
    pub(super) fn accept_files(&mut self, paths: &[ReservationScopePath]) {
        for path in paths {
            let file = ReservationScope::file(path.clone());
            if !self.accepted_files.contains(&file) {
                self.accepted_files.push(file);
            }
        }
    }

    /// The `race_scopes` and the `accepted_files`. The target must have all their work before the
    /// reservation ends as integrated, or before a stale checkpoint ends as `UnchangedScopes`.
    pub(crate) fn landing_scopes(&self) -> Cow<'_, ReservationScopeSet> {
        if self.accepted_files.is_empty() {
            return Cow::Borrowed(&self.race_scopes);
        }
        Cow::Owned(self.race_scopes.with_added(&self.accepted_files))
    }

    /// The `race_scopes` without the `accepted_files`.
    ///
    /// A rebase can resolve a conflict in an accepted file, so `git::rewritten_accepted_files`
    /// decides for that file whether the rewritten commits replace the protected tip.
    pub(crate) fn scopes_without_accepted_files(&self) -> Cow<'_, ReservationScopeSet> {
        if self.accepted_files.is_empty() {
            return Cow::Borrowed(&self.race_scopes);
        }
        let reserved = self
            .race_scopes
            .as_slice()
            .iter()
            .filter(|scope| !self.accepted_files.contains(scope))
            .cloned()
            .collect::<Vec<_>>();
        ReservationScopeSet::try_from(reserved).map_or(Cow::Borrowed(&self.race_scopes), Cow::Owned)
    }

    /// Borrow this run's declaration when acquiring additional editing paths.
    pub(crate) const fn declared_race_scopes(&self) -> &ReservationScopeSet { &self.race_scopes }

    /// The files that a drift check can remove when they hold no work.
    ///
    /// A drift check added each of them, and the unit declared none. Empty unless the reservation
    /// is active. `ReservationFacts::without_answered_files` removes the files that an answer
    /// names.
    ///
    /// The scopes of a claim are never in this list, so one scope always stays.
    pub(crate) fn removable_drift_files(&self) -> &[ReservationScope] {
        if self.is_active() {
            &self.drift_added
        } else {
            &[]
        }
    }

    /// Keep each drift-added file that `scopes` cover, because the unit or an order names it.
    ///
    /// Replay does not know the path case of the repository. Letter case is ignored, because a
    /// file that stays is safe.
    pub(super) fn keep_drift_files(&mut self, scopes: &[ReservationScope]) {
        self.drift_added.retain(|file| {
            !scopes
                .iter()
                .any(|scope| scope.overlaps(file, PathCase::Insensitive))
        });
    }

    /// The branch surface observed independently of this run's editing scope.
    pub(crate) const fn merge_extent(&self) -> &MergeExtent { &self.merge_extent }

    /// Evaluate a planned extent with the same lifecycle and decision rules as live checks.
    pub(crate) fn with_merge_extent(&self, merge_extent: MergeExtent) -> Self {
        Self {
            merge_extent,
            ..self.clone()
        }
    }

    /// Whether this reservation protects a refused scope for the holder worktree of `conflict`.
    pub(crate) fn contributes_to_conflict(
        &self,
        conflict: &ReservationConflict,
        worktree: WorktreeId,
        path_case: PathCase,
    ) -> bool {
        let ReservationProtection::Protected(scopes) = self.protection_in_worktree(worktree) else {
            return false;
        };
        self.actor.worktree == conflict.holder_worktree_id()
            && scopes.as_slice().iter().any(|held| {
                containment::overlaps_requested(held, &conflict.overlapping_scopes, path_case)
            })
    }

    /// Check the board protection without a containment test.
    pub(crate) fn protects_path_in_worktree(
        &self,
        worktree: WorktreeId,
        path: &[u8],
        path_case: PathCase,
    ) -> bool {
        match self.protection_in_worktree(worktree) {
            ReservationProtection::Clear => false,
            ReservationProtection::Protected(scopes) => scopes.contains_file_path(path, path_case),
        }
    }

    /// Return the activity time that the board uses for freshness.
    pub(crate) const fn last_activity_at(&self) -> &RecordedAt { &self.last_activity_at }

    /// Read the scope belonging to exactly the ground this checkout asks about.
    pub(super) fn protection_in_worktree(
        &self,
        acting_worktree: WorktreeId,
    ) -> ReservationProtection<'_> {
        if matches!(self.lifecycle, ReservationLifecycle::Released { .. }) {
            return ReservationProtection::Clear;
        }
        if self.is_plan_shrink() && self.is_active() {
            return ReservationProtection::Protected(&self.race_scopes);
        }
        if acting_worktree == self.actor.worktree {
            if self.is_active() {
                ReservationProtection::Protected(&self.race_scopes)
            } else {
                ReservationProtection::Clear
            }
        } else {
            self.merge_extent.protection()
        }
    }

    /// An explicit disposition, or an ended run with no merge surface, needs only audit retention.
    /// A clean claim that has not written yet remains nonterminal while its run is active.
    pub(crate) const fn is_terminal(&self) -> bool {
        matches!(self.lifecycle, ReservationLifecycle::Released { .. })
            || !self.is_active() && matches!(self.merge_extent, MergeExtent::Empty { .. })
    }

    /// Report the run-end fact independently of the branch's merge extent.
    pub(crate) const fn run_status(&self) -> ReservationRunStatus {
        if self.is_active() {
            ReservationRunStatus::Editing
        } else {
            ReservationRunStatus::Ended
        }
    }

    /// Publish whether the run still holds declared editing scope.
    pub(crate) fn race_extent(&self) -> RaceExtent {
        match self.run_status() {
            ReservationRunStatus::Editing => RaceExtent::Editing {
                scopes: self.race_scopes.clone(),
            },
            ReservationRunStatus::Ended => RaceExtent::Ended,
        }
    }

    /// Publish the merge extent as live protection, or as the record kept at release.
    pub(crate) fn effective_merge_extent(&self) -> EffectiveMergeExtent {
        match self.lifecycle {
            ReservationLifecycle::Active | ReservationLifecycle::Outstanding { .. } => {
                EffectiveMergeExtent::Live(self.merge_extent.clone())
            },
            ReservationLifecycle::Released { .. } => EffectiveMergeExtent::Released {
                at_release: self.merge_extent.clone(),
            },
        }
    }

    /// Borrow the external provenance recorded when this reservation was claimed.
    pub(crate) const fn source(&self) -> &ClaimSource { &self.source }

    /// Use the phase or work name from the claim, even when another session selects it.
    pub(crate) fn claim_phase(&self) -> ClaimPhase {
        if let ClaimSource::WorkPlan { phase, .. } = self.source() {
            return ClaimPhase::Named(phase.clone());
        }
        match &self.caller {
            ClaimCaller::Session(name) if !session::is_plain_session_id(name.as_str()) => {
                ClaimPhase::Work(name.clone())
            },
            ClaimCaller::Session(_) | ClaimCaller::Unproved => ClaimPhase::Unnamed,
        }
    }

    /// Return whether this reservation holds only a plan shrink.
    pub(crate) const fn is_plan_shrink(&self) -> bool {
        matches!(self.source, ClaimSource::PlanShrink)
    }

    /// Borrow the caller's explanation of the work this reservation protects.
    pub(crate) const fn purpose(&self) -> &ReservationPurpose { &self.purpose }

    /// Return the canonical root last validated for the owning worktree.
    pub(crate) const fn worktree_root(&self) -> &CanonicalWorktreeRoot { &self.worktree_root }

    /// Return the common-directory-relative administrative locator recorded for the holder.
    pub(crate) const fn worktree_locator(&self) -> &WorktreeAdministrativeLocator {
        &self.worktree_locator
    }

    /// Return the recorded tip of known kept work.
    pub(crate) const fn known_kept_tip(&self) -> Option<&GitObjectId> {
        match &self.lifecycle {
            ReservationLifecycle::Released {
                disposition:
                    ReleaseDisposition::KeptOnBranch(KeptWorkRelease {
                        work: KeptWork::Known(tip),
                        ..
                    }),
            } => Some(tip),
            _ => None,
        }
    }

    /// Return the reservation's progress state.
    pub(crate) const fn lifecycle(&self) -> &ReservationLifecycle { &self.lifecycle }

    /// Return the branch or detached commit recorded at acquisition.
    pub(crate) const fn head_snapshot(&self) -> &ClaimHeadSnapshot { &self.head_snapshot }

    /// Return the phase boundary established by a recorded rewrite.
    pub(crate) const fn reanchored_claim_head(&self) -> Option<&GitObjectId> {
        self.reanchored_claim_head.as_ref()
    }

    /// Return when this reservation was claimed.
    pub(crate) const fn claimed_at(&self) -> &RecordedAt { &self.claimed_at }

    /// Return the protected commit used as this active phase's drift baseline.
    pub(crate) const fn phase_start_head(&self) -> &ProtectedPhaseStartHead {
        &self.phase_start_head
    }

    /// Compute whether this reservation currently blocks foreign edits.
    pub(crate) const fn edit_blocking_status(&self) -> EditBlockingStatus {
        match self.lifecycle {
            ReservationLifecycle::Active => EditBlockingStatus::Blocking,
            ReservationLifecycle::Outstanding { .. } => match self.merge_extent.protection() {
                ReservationProtection::Clear => EditBlockingStatus::Clear,
                ReservationProtection::Protected(_) => EditBlockingStatus::Blocking,
            },
            ReservationLifecycle::Released { .. } => EditBlockingStatus::Clear,
        }
    }

    /// Classify freshness from owner activity events, never unrelated journal traffic.
    pub(crate) fn freshness(&self, observed_at: &RecordedAt) -> ReservationFreshness {
        const STALE_AFTER: Duration = Duration::from_hours(24);
        if self.last_activity_at.elapsed_until(observed_at) > STALE_AFTER {
            ReservationFreshness::Stale {
                last_activity_at: self.last_activity_at.clone(),
            }
        } else {
            ReservationFreshness::Fresh {
                last_activity_at: self.last_activity_at.clone(),
            }
        }
    }

    /// Whether this work finished with a proof before the audit window and still has that proof.
    ///
    /// The release record sets the last activity of an integrated release. A disposition that names
    /// a rewritten commit can be newer than that activity, so it never qualifies.
    pub(crate) fn has_settled_proof(&self, observed_at: &RecordedAt) -> bool {
        matches!(
            self.lifecycle,
            ReservationLifecycle::Released {
                disposition: ReleaseDisposition::Integrated,
            }
        ) && matches!(
            self.integration_status,
            IntegrationEvidenceStatus::Integrated { .. }
        ) && self.last_activity_at.elapsed_until(observed_at) > FINISHED_HISTORY_RETENTION
    }

    /// Return state-specific evidence without an optional protected tip.
    pub(crate) fn evidence_state(
        &self,
    ) -> Result<ReservationEvidenceState, ReservationReplayError> {
        match &self.lifecycle {
            ReservationLifecycle::Active => {
                let IntegrationTrunkSnapshot::AtClaim(trunk_at_claim) =
                    &self.integration_trunk_snapshot
                else {
                    return Err(ReservationReplayError::SnapshotStateMismatch(self.id));
                };
                Ok(ReservationEvidenceState::Active {
                    trunk_at_claim: trunk_at_claim.clone(),
                })
            },
            ReservationLifecycle::Outstanding { .. } => {
                let (protected_tip, trunk_snapshot) = self.checkpoint_evidence()?;
                Ok(ReservationEvidenceState::Outstanding {
                    protected_tip,
                    trunk_snapshot,
                    integration_status: self.integration_status.clone(),
                })
            },
            ReservationLifecycle::Released { disposition } => match self.protected_checkpoint() {
                RetainedProtectedTip::Retained(_) => {
                    let (protected_tip, trunk_snapshot) = self.checkpoint_evidence()?;
                    Ok(ReservationEvidenceState::Released {
                        protected_tip,
                        trunk_snapshot,
                        disposition: disposition.presentation(),
                        integration_status: self.integration_status.clone(),
                    })
                },
                RetainedProtectedTip::NotCheckpointed
                    if matches!(disposition, ReleaseDisposition::RewrittenIntegration(_)) =>
                {
                    let HolderIntegrationRecord::Verified(integration) =
                        &self.absent_holder_integration
                    else {
                        return Err(ReservationReplayError::MissingProtectedTip(self.id));
                    };
                    Ok(
                        ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
                            integration:        integration.clone(),
                            integration_status: self.integration_status.clone(),
                        },
                    )
                },
                RetainedProtectedTip::NotCheckpointed
                    if matches!(
                        disposition,
                        ReleaseDisposition::Abandoned(_)
                            | ReleaseDisposition::RetiredOrphan(_)
                            | ReleaseDisposition::KeptOnBranch(_)
                            | ReleaseDisposition::UnchangedScopes(_)
                    ) =>
                {
                    Ok(ReservationEvidenceState::ReleasedWithoutCheckpoint {
                        disposition: disposition.presentation(),
                    })
                },
                RetainedProtectedTip::NotCheckpointed => {
                    Err(ReservationReplayError::MissingProtectedTip(self.id))
                },
            },
        }
    }

    fn checkpoint_evidence(
        &self,
    ) -> Result<(ProtectedReservationTip, GitObjectId), ReservationReplayError> {
        let RetainedProtectedTip::Retained(protected_tip) = self.protected_checkpoint() else {
            return Err(ReservationReplayError::MissingProtectedTip(self.id));
        };
        let IntegrationTrunkSnapshot::AtCheckpoint(trunk_snapshot) =
            &self.integration_trunk_snapshot
        else {
            return Err(ReservationReplayError::MissingTrunkSnapshot(self.id));
        };
        Ok((protected_tip.clone(), trunk_snapshot.clone()))
    }
}

/// Whether a holder has explicitly demonstrated recent reservation activity.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum ReservationFreshness {
    /// A claim, widen, renew, or checkpoint occurred inside the freshness window.
    Fresh { last_activity_at: RecordedAt },
    /// No owner activity event occurred inside the freshness window.
    Stale { last_activity_at: RecordedAt },
}

/// Whether a conflicting holder is still recording coordination activity.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum ReservationHolderActivity {
    /// The holder recorded a claim, widen, renew, or checkpoint inside the freshness window.
    Active {
        #[schemars(with = "String", length(min = 1))]
        last_activity_at: RecordedAt,
    },
    /// The holder has gone quiet beyond the freshness window.
    Quiet {
        #[schemars(with = "String", length(min = 1))]
        last_activity_at: RecordedAt,
    },
}

impl From<ReservationFreshness> for ReservationHolderActivity {
    fn from(freshness: ReservationFreshness) -> Self {
        match freshness {
            ReservationFreshness::Fresh { last_activity_at } => Self::Active { last_activity_at },
            ReservationFreshness::Stale { last_activity_at } => Self::Quiet { last_activity_at },
        }
    }
}

/// State-specific evidence exposed without an optional protected commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReservationEvidenceState {
    /// Active work has no protected integration subject.
    Active {
        /// The trunk commit observed when the reservation was acquired.
        trunk_at_claim: TrunkObservationAtClaim,
    },
    /// A protected checkpoint awaits or has gained integration evidence.
    Outstanding {
        /// The retained checkpoint commit.
        protected_tip:      ProtectedReservationTip,
        /// The trunk commit observed with the checkpoint or latest resnapshot.
        trunk_snapshot:     GitObjectId,
        /// The most recently materialized integration result.
        integration_status: IntegrationEvidenceStatus,
    },
    /// A disposition was recorded while its evidence remains revalidatable.
    Released {
        /// The retained checkpoint commit.
        protected_tip:      ProtectedReservationTip,
        /// The trunk commit observed with the checkpoint or latest resnapshot.
        trunk_snapshot:     GitObjectId,
        /// The recorded terminal disposition.
        disposition:        ReleaseDisposition,
        /// The most recently materialized integration result.
        integration_status: IntegrationEvidenceStatus,
    },
    /// The journal records integration without a checkpoint.
    IntegrationVerifiedWithoutCheckpoint {
        /// The work head and the integration commit that contains it.
        integration:        HolderIntegration,
        /// Whether the current trunk contains the integration commit.
        integration_status: IntegrationEvidenceStatus,
    },
    /// A user-confirmed active-work retirement that has no checkpoint evidence.
    ReleasedWithoutCheckpoint {
        /// The abandonment or orphan-retirement decision that ended the work.
        disposition: ReleaseDisposition,
    },
}

/// A point-in-time reading of one reservation's lifecycle.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "reservation_lifecycle")]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum ReservationLifecycleSnapshot {
    /// Work remains active without a protected checkpoint.
    Active,
    /// A protected checkpoint awaits integration or terminal resolution.
    Outstanding {
        /// The retained checkpoint commit.
        protected_tip: ProtectedReservationTip,
    },
    /// A terminal disposition followed a protected checkpoint.
    ReleasedAfterCheckpoint {
        /// The retained checkpoint commit.
        protected_tip: ProtectedReservationTip,
        /// The recorded terminal disposition.
        disposition:   ReleaseDisposition,
    },
    /// A terminal disposition ended work that never reached a checkpoint.
    ReleasedWithoutCheckpoint {
        /// The recorded terminal disposition.
        disposition: ReleaseDisposition,
    },
}

impl From<ReservationEvidenceState> for ReservationLifecycleSnapshot {
    fn from(evidence_state: ReservationEvidenceState) -> Self {
        match evidence_state {
            ReservationEvidenceState::Active { .. } => Self::Active,
            ReservationEvidenceState::Outstanding { protected_tip, .. } => {
                Self::Outstanding { protected_tip }
            },
            ReservationEvidenceState::Released {
                protected_tip,
                disposition,
                ..
            } => Self::ReleasedAfterCheckpoint {
                protected_tip,
                disposition,
            },
            ReservationEvidenceState::ReleasedWithoutCheckpoint { disposition } => {
                Self::ReleasedWithoutCheckpoint { disposition }
            },
            ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint {
                integration, ..
            } => Self::ReleasedWithoutCheckpoint {
                disposition: ReleaseDisposition::RewrittenIntegration(integration.target),
            },
        }
    }
}

/// The effective editing scope, whose lifetime follows checkpoint and release.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum RaceExtent {
    /// This run may still edit the paths it declared or first touched.
    Editing {
        /// Declared or first-touched paths this live run may edit.
        scopes: ReservationScopeSet,
    },
    /// The run has checkpointed or released and refuses no later run in this checkout.
    Ended,
}

/// The authoritative editing lifetime carried by reconciliation bookkeeping.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReservationRunStatus {
    /// An empty merge extent ends the run only after the run has done work.
    #[default]
    Editing,
    /// A checkpoint or release has ended the run's editing protection.
    Ended,
}
