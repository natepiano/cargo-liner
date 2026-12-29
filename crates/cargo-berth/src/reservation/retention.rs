//! Every reservation replay retains, and the incursion incidents replayed alongside them.
//!
//! [`RetainedReservationSet`] is the only thing a journal replay produces: the reservations
//! it accumulated and the incursion incidents recorded against them. Every conflict,
//! coverage, and editing-identity question the crate asks is answered from this set, and
//! every journal operation is applied to it here.

use std::cell::LazyCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;

use serde::Deserialize;
use serde::Deserializer;
use serde::Serialize;
use serde::Serializer;
use serde_json::Error;
use serde_json::Value;

use super::absent_holder::HolderIntegration;
use super::absent_holder::HolderIntegrationRecord;
#[cfg(test)]
use super::absent_holder::RecordedWorkHead;
use super::conflict::ReservationConflict;
use super::containment::ActingHeadContainment;
use super::containment::ContainmentEvidence;
use super::evidence::ProtectedReservationTip;
use super::lifecycle::EditBlockingStatus;
use super::lifecycle::IntegrationEvidenceStatus;
use super::lifecycle::IntegrationProof;
use super::lifecycle::KeptWork;
use super::lifecycle::KeptWorkRelease;
use super::lifecycle::ReleaseDisposition;
use super::lifecycle::ReleaseRevalidationSubject;
use super::lifecycle::ReservationLifecycle;
use super::merge_extent::MergeExtent;
use super::merge_extent::ReservationProtection;
use super::overlap_answers::OverlapAnswers;
use super::partition::AuthorizedEditingIdentity;
use super::partition::DriftBlockingCoverage;
use super::partition::WidenScopeBinding;
use super::record::ClaimCaller;
use super::record::ConflictProtection;
use super::record::RecordedTarget;
use super::record::Reservation;
use super::replay::ReplayedClaim;
use super::replay::ReservationReplayError;
use super::scoped_patch_evaluation::IntegrationProofSubjectRevision;
use super::scoped_patch_evaluation::RetainedScopedPatchTargetVerdicts;
use super::scoped_patch_evaluation::RetainedSuccessorScopedPatchTargetVerdicts;
use super::scoped_patch_evaluation::ScopedPatchRules;
use super::scoped_patch_evaluation::ScopedPatchTargetEvaluationSchedule;
use super::scoped_patch_evaluation::ScopedPatchVerdictEvidence;
use super::scoped_patch_evaluation::SuccessorScopedPatchTargetEvaluationSchedule;
use super::scoped_patch_evaluation::SuccessorScopedPatchVerdictEvidence;
use crate::answer::AuthorizedOverlap;
use crate::answer::AuthorizedOverlapSet;
use crate::answer::ConflictAuthorization;
use crate::answer::CoverageMatch;
use crate::answer::OverlapCoverage;
use crate::answer::OverlapScopeRevision;
use crate::coordination_identity::PresentedCoordinationRun;
use crate::ids::CoordinationRunId;
use crate::ids::EventId;
use crate::ids::GitObjectId;
use crate::ids::ProjectionGeneration;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::ids::ReservationRevision;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::ledger::BlockedIncursionPath;
use crate::ledger::BlockedIncursionPathSet;
use crate::ledger::CanonicalWorktreeRoot;
use crate::ledger::CheckpointReservationParts;
use crate::ledger::EditAuthorization;
use crate::ledger::EnteringWriteProgress;
use crate::ledger::IncursionCoverageEvidence;
use crate::ledger::IncursionIncidentId;
use crate::ledger::IntegrationTarget;
use crate::ledger::JournalActor;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::JournalRelease;
use crate::ledger::ProtectedPhaseStartHead;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeAdditionSet;
use crate::ledger::ReservationScopeRemovalSet;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ReservationSnapshot;
use crate::ledger::ResolvedEditAuthorization;
use crate::ledger::ScopeKind;
use crate::ledger::TargetSelectionOutcome;
use crate::ledger::TargetSource;
use crate::ledger::TrunkObservationAtClaim;
use crate::ledger::WidenCause;
use crate::ledger::WorktreeAdministrativeLocator;
use crate::scope::PathCase;
use crate::session;
use crate::session::HarnessSessionIdentity;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

enum ClaimOwnership {
    Caller,
    Unproved,
}

/// The session of this process, compared with the session of each claim.
struct CallerClaims(HarnessSessionIdentity);

impl CallerClaims {
    fn of_current_process() -> Self { Self(session::current_process_harness_session()) }

    fn ownership(&self, holder: &Reservation) -> ClaimOwnership {
        match (&self.0, &holder.caller) {
            (
                HarnessSessionIdentity::Available {
                    harness_session_id, ..
                },
                ClaimCaller::Session(claimed_by),
            ) if harness_session_id == claimed_by => ClaimOwnership::Caller,
            _ => ClaimOwnership::Unproved,
        }
    }
}

/// Which settled history a fold holds.
#[derive(Clone, Debug, Default)]
enum HistoryCoverage {
    /// The fold holds every settled reservation and every incident.
    #[default]
    Complete,
    /// The checkpoint keeps the settled history of some worktrees. Copies of the fold share the
    /// requests, so the ledger sees a request that a copy makes.
    Partial(Arc<UnloadedHistory>),
}

impl PartialEq for HistoryCoverage {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Complete, Self::Complete) => true,
            (Self::Partial(history), Self::Partial(other)) => Arc::ptr_eq(history, other),
            (Self::Complete, Self::Partial(_)) | (Self::Partial(_), Self::Complete) => false,
        }
    }
}

impl Eq for HistoryCoverage {}

/// The settled history that a fold does not hold, and what its readers asked for.
#[derive(Debug)]
struct UnloadedHistory {
    settled:   HashMap<ReservationId, WorktreeId>,
    worktrees: BTreeSet<WorktreeId>,
    requests:  Mutex<HistoryRequests>,
}

/// The unloaded history that a reader needs before its answer is correct.
#[derive(Debug)]
enum HistoryRequests {
    Worktrees(BTreeSet<WorktreeId>),
    Complete,
}

impl UnloadedHistory {
    fn requests(&self) -> MutexGuard<'_, HistoryRequests> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn request_worktree(&self, worktree: WorktreeId) {
        if let HistoryRequests::Worktrees(worktrees) = &mut *self.requests() {
            worktrees.insert(worktree);
        }
    }
}

impl HistoryCoverage {
    /// Request the history of an unloaded reservation. An absent reservation makes no request.
    fn request_reservation(&self, reservation_id: ReservationId) {
        if let Self::Partial(history) = self
            && let Some(worktree) = history.settled.get(&reservation_id)
        {
            history.request_worktree(*worktree);
        }
    }

    fn request_incidents_of(&self, worktree: WorktreeId) {
        if let Self::Partial(history) = self
            && history.worktrees.contains(&worktree)
        {
            history.request_worktree(worktree);
        }
    }

    fn request_complete(&self) {
        if let Self::Partial(history) = self {
            *history.requests() = HistoryRequests::Complete;
        }
    }

    fn holds_unloaded(&self, reservation_id: ReservationId) -> bool {
        matches!(self, Self::Partial(history) if history.settled.contains_key(&reservation_id))
    }
}

fn is_foreign_file_holder(
    authorization: ResolvedEditAuthorization,
    claims: &CallerClaims,
    holder: &Reservation,
) -> bool {
    holder.edit_blocking_status() == EditBlockingStatus::Blocking
        && holder.is_foreign_to_coordination_run_in_worktree(
            authorization.coordination_run_id,
            authorization.worktree_id,
        )
        && matches!(claims.ownership(holder), ClaimOwnership::Unproved)
}

/// Overlap answers one [`JournalOperation::Answer`] recorded without acquiring a reservation.
///
/// The record protects nothing: it only authorizes edits by `worktree` on the overlaps its
/// answers name, and reciprocally edits by a holder those answers name. The `answer` event in
/// `JournalReplay::coordination_events` keeps each whole [`ConflictAuthorization`], so this record
/// keeps only the [`OverlapCoverage`] that `answer_records_cover` reads.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct AnswerRecord {
    /// The worktree that recorded the answers.
    worktree:         WorktreeId,
    /// The overlaps of each answer, bound to the holder observed under the ledger lock.
    overlap_coverage: Vec<OverlapCoverage>,
}

/// Every retained reservation after replaying the journal in append order.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct RetainedReservationSet {
    #[serde(flatten)]
    facts:               ReservationFacts,
    incursion_incidents: Vec<IncursionIncident>,
}

/// The reservation fold without incident facts.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ReservationFacts {
    /// A copy of these facts shares each reservation. Replay copies a shared one when it changes.
    #[serde(
        serialize_with = "serialize_shared",
        deserialize_with = "deserialize_shared"
    )]
    reservations:            Vec<Arc<Reservation>>,
    /// Answers recorded by `--defer` claims.
    #[serde(default)]
    answer_records:          Vec<AnswerRecord>,
    /// Whether foreign protection excludes work already present in the acting HEAD.
    ///
    /// Never serialized: a replayed set always holds [`ForeignProtectionPolicy::FullProtection`],
    /// and callers narrow it afterwards through [`Self::with_acting_head_containment`].
    #[serde(skip)]
    acting_head_containment: ForeignProtectionPolicy,
    /// Never serialized: only a drift replay omits settled history.
    #[serde(skip)]
    history_coverage:        HistoryCoverage,
}

/// The reservation fold with settled reservations omitted.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(try_from = "ReservationFacts")]
pub(crate) struct LiveReservationFacts(ReservationFacts);

/// The reservation facts that edit checks and gate selection need.
#[derive(Serialize)]
pub(crate) struct LiveReservationCheckpoint<'a> {
    reservations:   Vec<&'a Reservation>,
    answer_records: &'a [AnswerRecord],
}

/// One holder's representative `Reservation` and its complete `ConflictProtection` scopes, as
/// `ReservationFacts::protected_conflict_holders` selects them in replay order.
struct ProtectedConflictHolder<'reservations> {
    representative: &'reservations Reservation,
    scopes:         ReservationScopeSet,
}

/// Which scope `KeyedConflictProtection::overlapping_scopes` reports for one overlap.
#[derive(Clone, Copy)]
enum ReportedScope {
    /// The held scope contains the candidate scope, so the candidate names the overlap.
    Candidate,
    /// The candidate scope reaches past the held scope, so the held scope names the overlap.
    Held,
}

/// A `ProtectedConflictHolder` whose scopes are indexed by component keys: `file_keys` and
/// `tree_keys` find exact paths and ancestor trees, `descendant_keys` finds held scopes under
/// a candidate tree.
struct KeyedConflictProtection<'reservations> {
    holder:                 ProtectedConflictHolder<'reservations>,
    file_keys:              HashMap<Vec<String>, Vec<usize>>,
    tree_keys:              HashMap<Vec<String>, Vec<usize>>,
    descendant_keys:        BTreeMap<Vec<String>, Vec<usize>>,
    overlap_scope_revision: OverlapScopeRevision,
}

impl<'reservations> KeyedConflictProtection<'reservations> {
    fn new(holder: ProtectedConflictHolder<'reservations>, path_case: PathCase) -> Self {
        let mut file_keys = HashMap::<_, Vec<_>>::new();
        let mut tree_keys = HashMap::<_, Vec<_>>::new();
        let mut descendant_keys = BTreeMap::<_, Vec<_>>::new();
        for (index, scope) in holder.scopes.as_slice().iter().enumerate() {
            let key = scope.component_keys(path_case);
            let exact_keys = match scope.kind {
                ScopeKind::File => &mut file_keys,
                ScopeKind::Tree => &mut tree_keys,
            };
            exact_keys.entry(key.clone()).or_default().push(index);
            descendant_keys.entry(key).or_default().push(index);
        }
        let overlap_scope_revision = OverlapScopeRevision::from(&holder.scopes);
        Self {
            holder,
            file_keys,
            tree_keys,
            descendant_keys,
            overlap_scope_revision,
        }
    }

    fn overlapping_scopes(
        &self,
        candidate: &ReservationScopeSet,
        candidate_keys: &[Vec<String>],
    ) -> Vec<ReservationScope> {
        let mut matches = Vec::new();
        for (candidate_index, (scope, key)) in
            candidate.as_slice().iter().zip(candidate_keys).enumerate()
        {
            let ancestor_end = match scope.kind {
                ScopeKind::File => key.len() + 1,
                ScopeKind::Tree => key.len(),
            };
            for end in 1..ancestor_end {
                if let Some(indices) = self.tree_keys.get(&key[..end]) {
                    matches.extend(
                        indices
                            .iter()
                            .map(|index| (*index, candidate_index, ReportedScope::Candidate)),
                    );
                }
            }
            match scope.kind {
                ScopeKind::File => {
                    if let Some(indices) = self.file_keys.get(key.as_slice()) {
                        matches.extend(
                            indices
                                .iter()
                                .map(|index| (*index, candidate_index, ReportedScope::Candidate)),
                        );
                    }
                },
                ScopeKind::Tree => {
                    for (held_key, indices) in self.descendant_keys.range(key.clone()..) {
                        if !held_key.starts_with(key) {
                            break;
                        }
                        matches.extend(indices.iter().map(|index| {
                            let held = &self.holder.scopes.as_slice()[*index];
                            let reported_scope = if held_key == key && held.kind == ScopeKind::Tree
                            {
                                ReportedScope::Candidate
                            } else {
                                ReportedScope::Held
                            };
                            (*index, candidate_index, reported_scope)
                        }));
                    }
                },
            }
        }
        // `conflicts_overlapping_holders` visits held scopes in its outer loop and candidate
        // scopes in its inner loop; sorting by (held index, candidate index) keeps that order.
        matches.sort_unstable_by_key(|(held, candidate, _)| (*held, *candidate));
        matches
            .into_iter()
            .map(
                |(held, candidate_index, reported_scope)| match reported_scope {
                    ReportedScope::Candidate => candidate.as_slice()[candidate_index].clone(),
                    ReportedScope::Held => self.holder.scopes.as_slice()[held].clone(),
                },
            )
            .collect()
    }
}

/// One subject's standing and foreign `KeyedConflictProtection`, built once by
/// `RetainedReservationSet::drift_coverage_probe` and asked for every changed path.
pub(crate) struct DriftCoverageProbe<'reservations> {
    standing_holders: Vec<KeyedConflictProtection<'reservations>>,
    foreign_holders:  Vec<KeyedConflictProtection<'reservations>>,
    path_case:        PathCase,
    observed_at:      RecordedAt,
}

impl DriftCoverageProbe<'_> {
    /// Classify a candidate against this subject's standing and foreign protection.
    pub(crate) fn coverage(&self, candidate: &ReservationScopeSet) -> DriftBlockingCoverage {
        let candidate_keys = candidate
            .as_slice()
            .iter()
            .map(|scope| scope.component_keys(self.path_case))
            .collect::<Vec<_>>();
        if self.standing_holders.iter().any(|holder| {
            !holder
                .overlapping_scopes(candidate, &candidate_keys)
                .is_empty()
        }) {
            return DriftBlockingCoverage::NoForeignStanding;
        }
        let conflicts = self
            .foreign_holders
            .iter()
            .filter_map(|protected| {
                let overlapping_scopes = protected.overlapping_scopes(candidate, &candidate_keys);
                let Ok(overlapping_scopes) = ReservationScopeSet::try_from(overlapping_scopes)
                else {
                    return None;
                };
                Some(ReservationConflict::for_overlap(
                    protected.holder.representative,
                    protected.overlap_scope_revision.clone(),
                    overlapping_scopes.minimal_antichain(self.path_case),
                    &self.observed_at,
                ))
            })
            .collect::<Vec<_>>();
        if conflicts.is_empty() {
            DriftBlockingCoverage::Unclaimed
        } else {
            DriftBlockingCoverage::Foreign(conflicts)
        }
    }
}

/// How foreign work is compared against the acting checkout.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
enum ForeignProtectionPolicy {
    /// Retain the complete foreign merge extent.
    #[default]
    FullProtection,
    /// Exclude committed work that the acting checkout already contains.
    ExcludeContainedWork(ActingHeadContainment),
}

/// Whether replay has recorded a protected tip for this reservation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RetainedProtectedTip<'reservation> {
    /// An active reservation has not checkpointed a commit.
    NotCheckpointed,
    /// The checkpoint commit remains available after release.
    Retained(&'reservation ProtectedReservationTip),
}

/// The current protected tip of a reservation and the tips that it replaced.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum ProtectedTips {
    /// An active reservation has not checkpointed a commit.
    NotCheckpointed,
    /// Replay recorded at least one protected tip.
    Checkpointed {
        /// The latest protected tip.
        current:  ProtectedReservationTip,
        /// Each earlier protected tip that holds work of the reservation, oldest first.
        replaced: Vec<ProtectedReservationTip>,
    },
}

impl ProtectedTips {
    /// The latest protected tip.
    pub(super) const fn current(&self) -> RetainedProtectedTip<'_> {
        match self {
            Self::NotCheckpointed => RetainedProtectedTip::NotCheckpointed,
            Self::Checkpointed { current, .. } => RetainedProtectedTip::Retained(current),
        }
    }

    /// The earlier protected tips, oldest first.
    pub(super) fn replaced(&self) -> &[ProtectedReservationTip] {
        match self {
            Self::NotCheckpointed => &[],
            Self::Checkpointed { replaced, .. } => replaced,
        }
    }

    /// Make `protected_tip` the current tip and retain the tip that it replaces.
    ///
    /// A tip that holds no work after `phase_start_head` is not retained.
    pub(super) fn record(
        &mut self,
        protected_tip: &ProtectedReservationTip,
        phase_start_head: &GitObjectId,
    ) {
        match self {
            Self::NotCheckpointed => {
                *self = Self::Checkpointed {
                    current:  protected_tip.clone(),
                    replaced: Vec::new(),
                };
            },
            Self::Checkpointed { current, replaced } => {
                if current == protected_tip {
                    return;
                }
                let earlier = std::mem::replace(current, protected_tip.clone());
                if earlier.holds_work_after(phase_start_head) && !replaced.contains(&earlier) {
                    replaced.push(earlier);
                }
            },
        }
    }

    /// Remove the earlier tips when the reservation ends. The gate reads only open reservations.
    fn discard_replaced(&mut self) {
        match self {
            Self::NotCheckpointed => {},
            Self::Checkpointed { replaced, .. } => *replaced = Vec::new(),
        }
    }
}

/// The trunk comparison point retained for the reservation's current state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum IntegrationTrunkSnapshot {
    /// The trunk commit observed when the reservation was acquired.
    AtClaim(TrunkObservationAtClaim),
    /// The trunk commit observed with the protected tip.
    AtCheckpoint(GitObjectId),
}

/// One incursion incident and its current replayed disposition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct IncursionIncident {
    id:             IncursionIncidentId,
    reservation_id: ReservationId,
    blocked_paths:  BlockedIncursionPathSet,
    status:         IncursionIncidentStatus,
}

/// Whether an incursion still requires a user disposition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum IncursionIncidentStatus {
    /// No disposition record has answered this incident.
    Outstanding,
    /// One later journal event recorded the incident's disposition.
    Resolved {
        /// The worktree coordination run that recorded the disposition.
        resolving_actor:     JournalActor,
        /// The journal append that answered the incident.
        resolution_event_id: EventId,
        /// When the disposition was recorded.
        resolved_at:         RecordedAt,
    },
}

/// What a drift observation adds to the incursion incidents replay already carries.
pub(crate) enum IncursionObservation {
    /// Every entered path already belongs to this unanswered incident, which still stands.
    AlreadyOutstanding {
        /// The incident the caller should be pointed at rather than a fresh one.
        incident_id:   IncursionIncidentId,
        /// The entered paths that incident already covers, each with its holders.
        blocked_paths: BlockedIncursionPathSet,
    },
    /// Every entered path was already answered, and must not be raised again.
    AlreadyAnswered,
    /// These paths are new to this overlap and need a freshly created incident.
    NewlyObserved {
        /// The identity issued for the new incident.
        incident_id:   IncursionIncidentId,
        /// Only the entered paths no incident accounts for yet, each with its holders.
        blocked_paths: BlockedIncursionPathSet,
    },
}

/// How the incidents replay carries already account for one entered path.
enum IncursionPathCoverage {
    /// An unanswered incident already names this path under the same holders.
    Outstanding(IncursionIncidentId),
    /// A disposition already answered this path under the same holders.
    Answered,
    /// No incident accounts for this path yet.
    Uncovered,
}

/// Whether another presented coordination run occupies a worktree against the asking run.
///
/// The two answers are not a presence test dressed as one. `NoIncumbent` says this worktree
/// admits the asking run --- which includes the case where the run's own reservation is the
/// only one here --- and [`Self::Incumbent`] carries the holder because every fact the refusal
/// publishes is read off it: the run to name, the reservation id the `release` recovery action
/// takes as its argument. A bare `Option<&Reservation>` stated neither, so the sole caller
/// recovered both from a `let`-`else` and the name it bound.
#[derive(Debug)]
pub(crate) enum WorktreeOccupancy<'reservations> {
    /// No other presented run holds this worktree, so the asking run may take work in it.
    NoIncumbent,
    /// Another presented run holds it, in this reservation.
    Incumbent(&'reservations Reservation),
}

/// The predecessor of a saved successor comparison.
enum SuccessorComparisonPredecessor<'reservations> {
    /// The comparison is evidence for the orders of this predecessor.
    Measured(&'reservations mut Reservation),
    /// The predecessor is released with `ReleaseRevalidationSubject::None`. This cancels the
    /// orders that wait for it, so the comparison has no effect.
    OrdersCancelled,
}

/// How a resnapshot changes the baseline of the protected phase.
enum PhaseStartHeadUpdate {
    /// Older outstanding snapshots keep the phase baseline already retained.
    Preserve,
    /// An accepted rewrite or active resnapshot installs this baseline.
    Replace(ProtectedPhaseStartHead),
}

impl From<&ReservationSnapshot> for PhaseStartHeadUpdate {
    fn from(snapshot: &ReservationSnapshot) -> Self {
        match snapshot {
            ReservationSnapshot::Active { claim_snapshot } => {
                Self::Replace(ProtectedPhaseStartHead::from(claim_snapshot.clone()))
            },
            ReservationSnapshot::Outstanding {
                phase_start_head, ..
            } => phase_start_head
                .clone()
                .map_or(Self::Preserve, Self::Replace),
        }
    }
}

impl Deref for RetainedReservationSet {
    type Target = ReservationFacts;

    fn deref(&self) -> &Self::Target { &self.facts }
}

impl RetainedReservationSet {
    pub(crate) const fn checkpoint(&self) -> &ReservationFacts { &self.facts }

    /// Iterate over every reservation retained for constraints or audit history.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Reservation> { self.facts.iter() }

    pub(crate) fn into_live(self) -> LiveReservationFacts { self.facts.into_live() }

    /// Apply an incident operation or advance the reservation facts.
    pub(crate) fn apply(&mut self, event: &JournalEvent) -> Result<(), ReservationReplayError> {
        match &event.operation {
            JournalOperation::Incursion { .. } | JournalOperation::ResolveIncursion { .. } => {
                self.apply_incursion_journal_event(event)
            },
            _ => self.facts.apply(event),
        }
    }

    /// Replay journal operations into the current retained reservation set.
    ///
    /// Production reads the set the journal replay folds record by record; this whole-slice
    /// replay is the reference that fold is tested against.
    #[cfg(test)]
    pub(crate) fn replay(events: &[JournalEvent]) -> Result<Self, ReservationReplayError> {
        let mut reservations = Self::default();
        for event in events {
            reservations.apply(event)?;
        }
        Ok(reservations)
    }

    /// Narrow foreign protection to work the acting HEAD does not already contain.
    pub(crate) fn with_acting_head_containment(
        mut self,
        acting_head_containment: ActingHeadContainment,
    ) -> Self {
        self.facts = self
            .facts
            .with_acting_head_containment(acting_head_containment);
        self
    }

    /// Project actual-trunk evidence and releases before the prepared gate observes a proposal.
    /// The caller still appends these operations through the locked transaction.
    pub(crate) fn with_pending_settlements(
        &self,
        operations: &[JournalOperation],
    ) -> Result<Self, ReservationReplayError> {
        let mut settled = self.clone();
        settled.facts.apply_pending_settlements(operations)?;
        Ok(settled)
    }

    /// Project settlements and keep the edit's repository observation.
    pub(crate) fn with_pending_settlement_facts(
        &self,
        operations: &[JournalOperation],
        observed: ReservationFacts,
    ) -> Result<ReservationFacts, ReservationReplayError> {
        let mut facts = self.facts.clone();
        facts.acting_head_containment = observed.acting_head_containment;
        facts.apply_pending_settlements(operations)?;
        Ok(facts)
    }

    /// Project accepted rewrite anchors before constructing repository observations.
    pub(crate) fn with_pending_resnapshots(
        &self,
        operations: &[JournalOperation],
    ) -> Result<Self, ReservationReplayError> {
        let mut projected = self.clone();
        for operation in operations {
            if let JournalOperation::Resnapshot {
                reservation_id,
                snapshot,
            } = operation
            {
                projected
                    .facts
                    .apply_resnapshot(*reservation_id, snapshot, snapshot.into())?;
            }
        }
        Ok(projected)
    }

    /// Project incursion incidents a drift pass has decided but not yet appended.
    pub(crate) fn with_pending_incursions(
        &self,
        operations: &[JournalOperation],
    ) -> Result<Self, ReservationReplayError> {
        let mut projected = self.clone();
        for operation in operations {
            if let JournalOperation::Incursion {
                incident_id,
                reservation_id,
                blocked_paths,
            } = operation
            {
                projected.apply_incursion(
                    *incident_id,
                    *reservation_id,
                    blocked_paths.blocked_paths(),
                )?;
            }
        }
        Ok(projected)
    }

    /// Keep only the reservations, answers and incidents whose wire value `keeps` accepts. At most
    /// one wire value is in memory at a time.
    pub(crate) fn retain_wire_entries(
        &mut self,
        keeps: impl Fn(&Value) -> bool,
    ) -> Result<(), Error> {
        retain_wire_entries(&mut self.facts.reservations, Arc::as_ref, &keeps)?;
        retain_wire_entries(&mut self.facts.answer_records, |record| record, &keeps)?;
        retain_wire_entries(&mut self.incursion_incidents, |incident| incident, &keeps)
    }

    /// Split settled reservations by their positions in the complete fold.
    pub(crate) fn checkpoint_parts(
        &self,
    ) -> (LiveReservationCheckpoint<'_>, Vec<(usize, &Reservation)>) {
        let mut reservations = Vec::new();
        let mut settled = Vec::new();
        for (index, reservation) in self.iter().enumerate() {
            if matches!(
                reservation.lifecycle(),
                ReservationLifecycle::Released { .. }
            ) {
                settled.push((index, reservation));
            } else {
                reservations.push(reservation);
            }
        }
        (
            LiveReservationCheckpoint {
                reservations,
                answer_records: &self.facts.answer_records,
            },
            settled,
        )
    }

    /// Rejoin the parts in the original fold order.
    pub(crate) fn from_checkpoint_parts(parts: CheckpointReservationParts) -> Option<Self> {
        let CheckpointReservationParts {
            live: LiveReservationFacts(mut facts),
            settled,
            mut incidents,
            unloaded,
        } = parts;
        let unloaded_positions = unloaded
            .iter()
            .flat_map(|(_, settled)| settled.iter().map(|(_, position)| *position))
            .collect::<HashSet<_>>();
        let count = facts
            .reservations
            .len()
            .checked_add(settled.len())?
            .checked_add(unloaded_positions.len())?;
        let mut live = facts.reservations.into_iter();
        let mut settled = settled.into_iter().collect::<BTreeMap<_, _>>();
        facts.reservations = (0..count)
            .filter(|position| !unloaded_positions.contains(position))
            .map(|position| {
                settled
                    .remove(&position)
                    .map(Arc::new)
                    .or_else(|| live.next())
            })
            .collect::<Option<Vec<_>>>()?;
        if !settled.is_empty() || live.next().is_some() {
            return None;
        }
        incidents.sort_by_key(|(position, _)| *position);
        Some(Self {
            facts,
            incursion_incidents: incidents
                .into_iter()
                .map(|(_, incident)| incident)
                .collect(),
        })
    }

    /// Rejoin the parts, and record each request for history that they leave in the checkpoint.
    pub(crate) fn partial_from_checkpoint_parts(parts: CheckpointReservationParts) -> Option<Self> {
        let unloaded = UnloadedHistory {
            settled:   parts
                .unloaded
                .iter()
                .flat_map(|(worktree, settled)| settled.iter().map(|(id, _)| (*id, *worktree)))
                .collect(),
            worktrees: parts
                .unloaded
                .iter()
                .map(|(worktree, _)| *worktree)
                .collect(),
            requests:  Mutex::new(HistoryRequests::Worktrees(BTreeSet::new())),
        };
        let mut reservations = Self::from_checkpoint_parts(parts)?;
        reservations.facts.history_coverage = HistoryCoverage::Partial(Arc::new(unloaded));
        Some(reservations)
    }

    /// A partial replay can omit the settled reservations of other worktrees.
    pub(crate) fn has_settled_history(&self, worktree: WorktreeId) -> bool {
        match &self.facts.history_coverage {
            HistoryCoverage::Complete => true,
            HistoryCoverage::Partial(history) => !history.worktrees.contains(&worktree),
        }
    }

    /// Whether both sets hold the same settled history. A set with less history can give fewer
    /// facts at the same journal position.
    pub(crate) fn shares_history_with(&self, other: &Self) -> bool {
        self.facts.history_coverage == other.facts.history_coverage
    }

    /// Ask the ledger for the history that holds this reservation, if this set does not hold it.
    pub(crate) fn request_reservation(&self, reservation_id: ReservationId) {
        self.facts
            .history_coverage
            .request_reservation(reservation_id);
    }

    /// Ask the ledger for the complete state before it uses the current answer.
    pub(crate) fn require_complete_history(&self) {
        self.facts.history_coverage.request_complete();
    }

    /// Whether a reader asked for history that this set does not hold.
    pub(crate) fn has_history_request(&self) -> bool {
        self.needs_complete_history() || !self.requested_worktrees().is_empty()
    }

    /// Whether only the complete state can supply what a reader asked for.
    pub(crate) fn needs_complete_history(&self) -> bool {
        matches!(
            &self.facts.history_coverage,
            HistoryCoverage::Partial(history)
                if matches!(*history.requests(), HistoryRequests::Complete)
        )
    }

    /// The worktrees whose settled history a reader asked for.
    pub(crate) fn requested_worktrees(&self) -> BTreeSet<WorktreeId> {
        let HistoryCoverage::Partial(history) = &self.facts.history_coverage else {
            return BTreeSet::new();
        };
        match &*history.requests() {
            HistoryRequests::Worktrees(worktrees) => worktrees.clone(),
            HistoryRequests::Complete => BTreeSet::new(),
        }
    }

    /// Whether the checkpoint holds this reservation as settled and this set does not hold it.
    ///
    /// The caller learns that the reservation is released. A reader that needs more must use
    /// [`Self::reservation`], which requests the history.
    pub(crate) fn is_unloaded_settled(&self, reservation_id: ReservationId) -> bool {
        self.facts.history_coverage.holds_unloaded(reservation_id)
    }
}

impl ReservationFacts {
    /// Keep the reservations that still participate in edit and gate decisions.
    fn into_live(mut self) -> LiveReservationFacts {
        self.reservations
            .retain(|reservation| is_unreleased(reservation));
        LiveReservationFacts(self)
    }
}

impl TryFrom<ReservationFacts> for LiveReservationFacts {
    type Error = &'static str;

    fn try_from(facts: ReservationFacts) -> Result<Self, Self::Error> {
        if facts.iter().all(is_unreleased) {
            Ok(Self(facts))
        } else {
            Err("the live checkpoint part contains a settled reservation")
        }
    }
}

const fn is_unreleased(reservation: &Reservation) -> bool {
    !matches!(
        reservation.lifecycle(),
        ReservationLifecycle::Released { .. }
    )
}

impl LiveReservationFacts {
    /// Read the facts shared by live and complete edit decisions.
    pub(crate) const fn edit_facts(&self) -> &ReservationFacts { &self.0 }

    /// Return the unreleased reservations in replay order.
    pub(crate) fn into_reservations(self) -> Vec<Reservation> { self.0.into_reservations() }

    /// Keep tail records visible until the entire tail has been replayed.
    pub(crate) fn into_tail_fold(self) -> LiveReservationTailFold {
        LiveReservationTailFold(Some(self.0))
    }
}

/// A partial tail fold. A failed fold needs complete replay.
pub(crate) struct LiveReservationTailFold(Option<ReservationFacts>);

impl LiveReservationTailFold {
    pub(crate) fn apply(&mut self, event: &JournalEvent) {
        if let Some(facts) = &mut self.0
            && facts.apply(event).is_err()
        {
            self.0 = None;
        }
    }

    pub(crate) fn finish(self) -> Option<LiveReservationFacts> {
        self.0.map(ReservationFacts::into_live)
    }
}

impl ReservationFacts {
    fn apply_pending_settlements(
        &mut self,
        operations: &[JournalOperation],
    ) -> Result<(), ReservationReplayError> {
        for operation in operations {
            match operation {
                JournalOperation::EvidenceRevalidated {
                    reservation_id,
                    status,
                    ..
                } => self.apply_evidence(*reservation_id, status)?,
                JournalOperation::Release {
                    reservation_id,
                    release,
                } => {
                    // A pending settlement has no journal time yet.
                    self.apply_release(*reservation_id, release)?;
                },
                _ => {},
            }
        }
        Ok(())
    }

    /// Narrow foreign protection to work the acting HEAD does not already contain.
    pub(crate) fn with_acting_head_containment(
        mut self,
        acting_head_containment: ActingHeadContainment,
    ) -> Self {
        self.acting_head_containment =
            ForeignProtectionPolicy::ExcludeContainedWork(acting_head_containment);
        self
    }

    /// Evaluate claim acquisition for one acting worktree.
    pub(crate) fn conflicts_for_claim(
        &self,
        candidate: &ReservationScopeSet,
        acting_worktree_id: WorktreeId,
        path_case: PathCase,
    ) -> Vec<ReservationConflict> {
        self.conflicts(candidate, path_case, acting_worktree_id, |holder| {
            holder.actor.worktree != acting_worktree_id
        })
    }

    /// Authorize a claim that gives no answer, from the recorded answers that permit an edit.
    ///
    /// An answer recorded in the acting worktree counts, and so does an answer the holder's
    /// worktree gave to a reservation of the acting worktree. The conflicts come back unchanged
    /// when one overlap has no such answer for its holder, protection and scope. The returned
    /// authorization records the overlaps and gives no permission of its own.
    pub(crate) fn authorization_from_recorded_answers(
        &self,
        conflicts: Vec<ReservationConflict>,
        coordination_run_id: CoordinationRunId,
        worktree_id: WorktreeId,
        path_case: PathCase,
    ) -> Result<ConflictAuthorization, Vec<ReservationConflict>> {
        let identity = AuthorizedEditingIdentity::Run {
            coordination_run_id,
            worktree_id,
        };
        let is_answered = |conflict: &ReservationConflict| {
            self.iter()
                .find(|holder| holder.id == conflict.reservation_id)
                .is_some_and(|holder| {
                    identity
                        .answers_for(
                            self,
                            holder,
                            conflict.overlapping_scopes.as_slice(),
                            path_case,
                        )
                        .unanswered
                        .is_empty()
                })
        };
        if !conflicts.iter().all(is_answered) {
            return Err(conflicts);
        }
        Ok(existing_answers_authorization(
            conflicts.iter().map(AuthorizedOverlap::from).collect(),
        ))
    }

    /// A failed read can hide new paths outside the retained scopes.
    pub(crate) fn has_failed_foreign_holder_read(
        &self,
        authorization: ResolvedEditAuthorization,
    ) -> bool {
        let claims = LazyCell::new(CallerClaims::of_current_process);
        self.has_failed_holder_read(|holder| is_foreign_file_holder(authorization, &claims, holder))
    }

    /// The report includes other worktrees even when the caller owns their claims.
    pub(crate) fn has_failed_holder_read_outside(&self, worktree: WorktreeId) -> bool {
        self.has_failed_holder_read(|holder| {
            holder.actor().worktree != worktree
                && !matches!(holder.lifecycle(), ReservationLifecycle::Released { .. })
        })
    }

    fn has_failed_holder_read(&self, includes: impl Fn(&Reservation) -> bool) -> bool {
        self.iter().any(|holder| {
            matches!(holder.merge_extent(), MergeExtent::Unavailable { .. })
                && includes(holder)
                // A removed folder cannot contain uncommitted files.
                && !matches!(holder.worktree_root().as_ref().try_exists(), Ok(false))
        })
    }

    /// Check full protection before asking Git which paths the acting HEAD contains.
    pub(crate) fn has_foreign_drift_overlap(
        &self,
        dirty: &ReservationScopeSet,
        authorization: ResolvedEditAuthorization,
        path_case: PathCase,
    ) -> bool {
        !self
            .conflicts(dirty, path_case, authorization.worktree_id, |holder| {
                holder.is_foreign_to_coordination_run_in_worktree(
                    authorization.coordination_run_id,
                    authorization.worktree_id,
                )
            })
            .is_empty()
    }

    /// Apply `CallerClaims::ownership` to each reservation so a local claim cannot hide another
    /// holder.
    pub(crate) fn foreign_file_probe(
        &self,
        authorization: ResolvedEditAuthorization,
        containment: &ActingHeadContainment,
        path_case: PathCase,
    ) -> Result<DriftCoverageProbe<'_>, ContainmentEvidence> {
        if containment.evidence() == ContainmentEvidence::Incomplete {
            return Err(ContainmentEvidence::Incomplete);
        }
        let claims = CallerClaims::of_current_process();
        let worktree = authorization.worktree_id;
        let foreign_holders = self
            .iter()
            .filter(|holder| is_foreign_file_holder(authorization, &claims, holder))
            .filter_map(|holder| {
                let ReservationProtection::Protected(scopes) =
                    holder.protection_in_worktree(worktree)
                else {
                    return None;
                };
                let scopes = if holder.actor().worktree == worktree {
                    scopes.clone()
                } else {
                    ReservationScopeSet::try_from(
                        containment.remaining_protection(holder, worktree, scopes),
                    )
                    .ok()?
                };
                Some(KeyedConflictProtection::new(
                    ProtectedConflictHolder {
                        representative: holder,
                        scopes,
                    },
                    path_case,
                ))
            })
            .collect();
        Ok(DriftCoverageProbe {
            standing_holders: Vec::new(),
            foreign_holders,
            path_case,
            observed_at: RecordedAt::now(),
        })
    }

    /// Build the subject's `DriftCoverageProbe` once, so every changed path it reports is
    /// classified against the same standing and foreign `KeyedConflictProtection`.
    pub(crate) fn drift_coverage_probe(
        &self,
        subject_worktree_id: WorktreeId,
        subject_coordination_run_id: CoordinationRunId,
        path_case: PathCase,
    ) -> DriftCoverageProbe<'_> {
        let observed_at = RecordedAt::now();
        let standing_holders =
            self.protected_conflict_holders(path_case, subject_worktree_id, |holder| {
                !holder.is_foreign_to_coordination_run_in_worktree(
                    subject_coordination_run_id,
                    subject_worktree_id,
                )
            });
        let foreign_holders =
            self.protected_conflict_holders(path_case, subject_worktree_id, |holder| {
                holder.is_foreign_to_coordination_run_in_worktree(
                    subject_coordination_run_id,
                    subject_worktree_id,
                )
            });
        DriftCoverageProbe {
            standing_holders: standing_holders
                .into_iter()
                .map(|holder| KeyedConflictProtection::new(holder, path_case))
                .collect(),
            foreign_holders: foreign_holders
                .into_iter()
                .map(|holder| KeyedConflictProtection::new(holder, path_case))
                .collect(),
            path_case,
            observed_at,
        }
    }

    /// Classify all blocking coverage of one changed path in drift-table order.
    ///
    /// The `NoForeignStanding` probe is the exact inverse of the foreignness the conflict pass
    /// applies: the subject's worktree, holding either the subject's own work or work no longer
    /// `Active`.
    ///
    /// The answer is for the present ledger. `drift/classification.rs` narrows a committed
    /// path's `Foreign` holders to those whose claim did not follow the commit that wrote it.
    ///
    /// The two identity parameters carry the *subject's* actor, not the invoking run. Coverage
    /// is asked once per reporting subject, so a caller that passed the invoking run would
    /// silently change which holders block for every subject that is not its own.
    #[cfg(test)]
    pub(crate) fn blocking_coverage_for_drift(
        &self,
        candidate: &ReservationScopeSet,
        subject_worktree_id: WorktreeId,
        subject_coordination_run_id: CoordinationRunId,
        path_case: PathCase,
    ) -> DriftBlockingCoverage {
        self.drift_coverage_probe(subject_worktree_id, subject_coordination_run_id, path_case)
            .coverage(candidate)
    }

    /// Re-run exact overlap binding against one reservation's complete widened scope set.
    ///
    /// Foreignness is [`Reservation::is_foreign_to_coordination_run_in_worktree`], the same
    /// predicate the pre-edit hook, the drift conflict pass, and the drift coverage probe ask.
    /// Widening once tested the run and the worktree by hand, with no lifecycle and no
    /// provenance term, and so demanded an answer for a same-worktree holder the hook had
    /// already decided this identity may edit.
    ///
    /// The recorded [`ConflictAuthorization`] binds each answered overlap of the complete set. An
    /// overlap without an answer is not bound. The binding is a record and gives no permission.
    /// Only `added_scopes` decide refusal: a
    /// foreign holder's [`MergeExtent`] grows while the subject works, so a scope the subject
    /// acquired cleanly can fall inside that holder's protection later. Refusing on the
    /// complete set then froze the whole run --- one unanswered overlap on `Cargo.toml`
    /// refusing a first-touch widening for an unrelated new file, with
    /// [`crate::verb::claim`] reporting the requested path as blocked while the holder's
    /// shared scope named a path the edit never touched. Refusing a widening cannot retract a
    /// scope the subject already holds, so an overlap that grew onto one is
    /// [`IncursionIncident`] work, recorded against the path that actually overlaps.
    pub(crate) fn bind_widened_scopes(
        &self,
        subject: &Reservation,
        added_scopes: &ReservationScopeAdditionSet,
        path_case: PathCase,
    ) -> WidenScopeBinding {
        let mut widened_scopes = subject.race_scopes.as_slice().to_vec();
        widened_scopes.extend(added_scopes.as_slice().iter().cloned());
        let complete_scopes = ReservationScopeSet::try_from(widened_scopes).map_or_else(
            |_| subject.race_scopes.clone(),
            |scopes| scopes.minimal_antichain(path_case),
        );
        let conflicts = self.conflicts_with_holders(
            &complete_scopes,
            path_case,
            subject.actor.worktree,
            |holder| {
                holder.is_foreign_to_coordination_run_in_worktree(
                    subject.actor.run,
                    subject.actor.worktree,
                )
            },
        );
        let mut blocked = Vec::new();
        let mut answered_overlaps = Vec::new();
        for (holder, conflict) in conflicts {
            let answers = OverlapAnswers::for_widening(
                self,
                subject,
                holder,
                conflict.overlapping_scopes.as_slice(),
                path_case,
            );
            let is_blocked = answers.unanswered.iter().any(|scope| {
                added_scopes
                    .as_slice()
                    .iter()
                    .any(|added_scope| added_scope.overlaps(scope, path_case))
            });
            if is_blocked {
                blocked.push(conflict);
            } else if let Ok(scopes) = ReservationScopeSet::try_from(answers.answered) {
                answered_overlaps.push(AuthorizedOverlap {
                    reservation_id: conflict.reservation_id,
                    scope_revision: conflict.overlap_scope_revision,
                    scopes:         scopes.into(),
                });
            }
        }
        if !blocked.is_empty() {
            return WidenScopeBinding::Blocked(blocked);
        }
        WidenScopeBinding::Authorized(existing_answers_authorization(answered_overlaps))
    }

    /// Check for an overlap that could need a complete counterpart scope revision.
    pub(crate) fn foreign_protection_overlaps(
        &self,
        scope: &ReservationScope,
        acting_worktree: WorktreeId,
        path_case: PathCase,
    ) -> bool {
        self.iter()
            .filter(|reservation| reservation.actor().worktree != acting_worktree)
            .any(
                |reservation| match reservation.protection_in_worktree(acting_worktree) {
                    ReservationProtection::Clear => false,
                    ReservationProtection::Protected(protection) => protection
                        .as_slice()
                        .iter()
                        .any(|held| held.overlaps(scope, path_case)),
                },
            )
    }

    /// Evaluate an edit check using only authorization resolved by the process.
    pub(crate) fn conflicts_for_edit(
        &self,
        candidate: &ReservationScopeSet,
        resolved_edit_authorization: ResolvedEditAuthorization,
        path_case: PathCase,
    ) -> Vec<ReservationConflict> {
        let authorized_editing_identity =
            self.resolve_editing_identity(resolved_edit_authorization);
        self.conflicts_for_authorized_edit(candidate, authorized_editing_identity, path_case)
    }

    /// Evaluate a locked first-touch claim for one exact reservation actor.
    pub(crate) fn conflicts_for_first_touch(
        &self,
        candidate: &ReservationScopeSet,
        coordination_run_id: CoordinationRunId,
        worktree_id: WorktreeId,
        path_case: PathCase,
    ) -> Vec<ReservationConflict> {
        self.conflicts_for_authorized_edit(
            candidate,
            AuthorizedEditingIdentity::Run {
                coordination_run_id,
                worktree_id,
            },
            path_case,
        )
    }

    fn conflicts_for_authorized_edit(
        &self,
        candidate: &ReservationScopeSet,
        authorized_editing_identity: AuthorizedEditingIdentity,
        path_case: PathCase,
    ) -> Vec<ReservationConflict> {
        let acting_worktree = authorized_editing_identity.worktree();
        let conflicts =
            self.conflicts_with_holders(candidate, path_case, acting_worktree, |holder| {
                // A checkpoint gap hold belongs to the worktree, even if its marker is absent.
                authorized_editing_identity.is_foreign(holder)
                    && (!holder.is_plan_shrink() || holder.actor().worktree != acting_worktree)
            });
        let mut unanswered_conflicts = Vec::new();
        for (holder, mut conflict) in conflicts {
            let answers = authorized_editing_identity.answers_for(
                self,
                holder,
                conflict.overlapping_scopes.as_slice(),
                path_case,
            );
            if let Ok(overlapping_scopes) = ReservationScopeSet::try_from(answers.unanswered) {
                conflict.overlapping_scopes = overlapping_scopes;
                unanswered_conflicts.push(conflict);
            }
        }
        unanswered_conflicts
    }

    /// Validate a process-resolved edit identity against retained active reservations.
    pub(crate) fn resolve_editing_identity(
        &self,
        resolved_edit_authorization: ResolvedEditAuthorization,
    ) -> AuthorizedEditingIdentity {
        let edit_authorization = resolved_edit_authorization.edit_authorization();
        let session_is_active = match edit_authorization {
            EditAuthorization::Session {
                coordination_run_id,
                reservation_id,
                worktree_id,
            } => self.iter().any(|reservation| {
                reservation.id == reservation_id
                    && reservation.is_active_for_coordination_run_and_worktree(
                        coordination_run_id,
                        worktree_id,
                    )
            }),
            EditAuthorization::Environment { .. }
            | EditAuthorization::Marker { .. }
            | EditAuthorization::SoleActivePhase { .. }
            | EditAuthorization::Unidentified => false,
        };
        let marker_is_active = match edit_authorization {
            EditAuthorization::Marker {
                coordination_run_id,
                worktree_id,
            }
            | EditAuthorization::SoleActivePhase {
                coordination_run_id,
                worktree_id,
                ..
            } => self.iter().any(|reservation| {
                reservation
                    .is_active_for_coordination_run_and_worktree(coordination_run_id, worktree_id)
            }),
            EditAuthorization::Session { .. }
            | EditAuthorization::Environment { .. }
            | EditAuthorization::Unidentified => false,
        };
        match edit_authorization {
            EditAuthorization::Session {
                coordination_run_id,
                reservation_id,
                worktree_id,
            } if session_is_active => AuthorizedEditingIdentity::SessionReservation {
                coordination_run_id,
                reservation_id,
                worktree_id,
            },
            EditAuthorization::Environment {
                coordination_run_id,
                worktree_id,
            } => AuthorizedEditingIdentity::Run {
                coordination_run_id,
                worktree_id,
            },
            EditAuthorization::Marker {
                coordination_run_id,
                worktree_id,
            }
            | EditAuthorization::SoleActivePhase {
                coordination_run_id,
                worktree_id,
                ..
            } if marker_is_active => AuthorizedEditingIdentity::Run {
                coordination_run_id,
                worktree_id,
            },
            EditAuthorization::Session { .. }
            | EditAuthorization::Marker { .. }
            | EditAuthorization::SoleActivePhase { .. }
            | EditAuthorization::Unidentified => AuthorizedEditingIdentity::Unidentified {
                worktree_id: resolved_edit_authorization.worktree_id,
            },
        }
    }

    /// Iterate over the reservations in these facts. Live facts hold only unreleased reservations.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Reservation> {
        self.reservations.iter().map(Deref::deref)
    }

    /// Return the only active ordinary reservation in this worktree.
    pub(crate) fn sole_active_phase(&self, worktree_id: WorktreeId) -> Option<&Reservation> {
        let mut phases = self.active_phases(worktree_id);
        let phase = phases.next()?;
        phases.next().is_none().then_some(phase)
    }

    /// Select active ordinary reservations in this worktree.
    pub(crate) fn active_phases(
        &self,
        worktree_id: WorktreeId,
    ) -> impl Iterator<Item = &Reservation> {
        self.iter().filter(move |reservation| {
            reservation.actor().worktree == worktree_id
                && !reservation.is_plan_shrink()
                && matches!(reservation.lifecycle(), ReservationLifecycle::Active)
        })
    }

    fn reservation(
        &self,
        reservation_id: ReservationId,
    ) -> Result<&Reservation, ReservationReplayError> {
        self.iter()
            .find(|reservation| reservation.id == reservation_id)
            .ok_or_else(|| self.missing_reservation(reservation_id))
    }

    /// Request the reservation if the checkpoint holds it. The ledger then loads its history and
    /// discards this error.
    fn missing_reservation(&self, reservation_id: ReservationId) -> ReservationReplayError {
        self.history_coverage.request_reservation(reservation_id);
        ReservationReplayError::UnknownReservation(reservation_id)
    }
}

impl RetainedReservationSet {
    /// Find one retained reservation by its non-recyclable identity.
    pub(crate) fn reservation(
        &self,
        reservation_id: ReservationId,
    ) -> Result<&Reservation, ReservationReplayError> {
        self.facts.reservation(reservation_id)
    }

    /// Return the recorded integration branch, interpreting an old unrecorded claim at trunk.
    pub(crate) fn target_of(
        &self,
        reservation_id: ReservationId,
        repository_trunk: &IntegrationTarget,
    ) -> Result<IntegrationTarget, ReservationReplayError> {
        self.reservation(reservation_id)
            .map(|reservation| reservation.target().or_trunk(repository_trunk).clone())
    }

    /// Whether any legacy claim still lacks a durable integration branch.
    pub(crate) fn has_unrecorded_targets(&self) -> bool {
        self.iter()
            .any(|reservation| matches!(reservation.target(), RecordedTarget::Unrecorded))
    }

    /// Identities that initialization will pin in its next journal operation.
    pub(crate) fn unrecorded_target_ids(&self) -> Vec<ReservationId> {
        self.iter()
            .filter_map(|reservation| {
                matches!(reservation.target(), RecordedTarget::Unrecorded)
                    .then_some(reservation.id())
            })
            .collect()
    }
    /// Find one retained incursion by its durable identity.
    pub(crate) fn incursion_incident(
        &self,
        incident_id: IncursionIncidentId,
    ) -> Result<&IncursionIncident, ReservationReplayError> {
        self.incursion_incidents
            .iter()
            .find(|incident| incident.id() == incident_id)
            .ok_or_else(|| {
                self.facts.history_coverage.request_complete();
                ReservationReplayError::UnknownIncursionIncident(incident_id)
            })
    }

    /// Classify an observed incursion against the incidents replay already carries.
    ///
    /// Coverage is decided one path at a time rather than by comparing whole sets. A
    /// straying edit is observed again on every drift run, so an observation that adds
    /// one path to an overlap already reported arrives as a superset of it; matching on
    /// set equality created a second incident that re-covered the first one's ground, and
    /// each then had to be answered separately.
    ///
    /// An answered path stays answered. The edit remains on disk after a disposition is
    /// recorded, so re-raising it would hand the caller a warning no answer can clear.
    ///
    /// Each entered path arrives with the holders that block it, so a path answered
    /// under one holder stays answered when an unrelated path adds a second holder to
    /// the same observation.
    ///
    /// An incursion belongs to the run and worktree that entered the path, not to one of
    /// its reservations: every reservation of that run in that worktree observes the same
    /// working tree. An incident recorded against any of them covers the path for all of
    /// them. Keying coverage on the one reservation raised an answered overlap again
    /// against each sibling the run claimed later, though none of them had touched it.
    pub(crate) fn observe_incursion(
        &self,
        entering: &Reservation,
        blocked_paths: &BlockedIncursionPathSet,
    ) -> IncursionObservation {
        let incidents = self
            .incursion_incidents_of_coordination_identity(entering)
            .collect::<Vec<_>>();
        let mut outstanding = None;
        let mut outstanding_paths = Vec::new();
        let mut uncovered_paths = Vec::new();
        for blocked in blocked_paths.as_slice() {
            match Self::incursion_path_coverage(&incidents, blocked) {
                IncursionPathCoverage::Outstanding(incident_id) => {
                    outstanding.get_or_insert(incident_id);
                    outstanding_paths.push(blocked);
                },
                IncursionPathCoverage::Answered => {},
                IncursionPathCoverage::Uncovered => uncovered_paths.push(blocked),
            }
        }
        if let Ok(blocked_paths) = BlockedIncursionPathSet::try_from(
            uncovered_paths.into_iter().cloned().collect::<Vec<_>>(),
        ) {
            return IncursionObservation::NewlyObserved {
                incident_id: IncursionIncidentId::new(),
                blocked_paths,
            };
        }
        match (
            outstanding,
            BlockedIncursionPathSet::try_from(
                outstanding_paths.into_iter().cloned().collect::<Vec<_>>(),
            ),
        ) {
            (Some(incident_id), Ok(blocked_paths)) => IncursionObservation::AlreadyOutstanding {
                incident_id,
                blocked_paths,
            },
            _ => IncursionObservation::AlreadyAnswered,
        }
    }

    /// Decide whether any retained incident already accounts for one entered path.
    ///
    /// New evidence covers entering commits regardless of holder growth. Older incidents
    /// retain their holder-subset rule; working-tree and unavailable-history observations
    /// have distinct coverage states rather than pretending to have an empty commit set.
    fn incursion_path_coverage(
        incidents: &[&IncursionIncident],
        blocked: &BlockedIncursionPath,
    ) -> IncursionPathCoverage {
        let mut answered = false;
        for incident in incidents {
            let Some(recorded) = incident
                .blocked_paths()
                .as_slice()
                .iter()
                .find(|recorded| recorded.path == blocked.path)
            else {
                continue;
            };
            let covered = match (&recorded.coverage, &blocked.coverage) {
                (IncursionCoverageEvidence::LegacyHolderCoverage, _) => blocked
                    .holders
                    .as_slice()
                    .iter()
                    .all(|holder| recorded.holders.as_slice().contains(holder)),
                (
                    IncursionCoverageEvidence::KnownEnteringCommits { commits: recorded },
                    IncursionCoverageEvidence::KnownEnteringCommits { commits: observed },
                ) => observed
                    .as_slice()
                    .iter()
                    .all(|commit| recorded.as_slice().contains(commit)),
                (
                    IncursionCoverageEvidence::WorkingTreeWrites,
                    IncursionCoverageEvidence::KnownEnteringCommits { commits },
                ) => matches!(
                    commits.write_progress(),
                    EnteringWriteProgress::InitialWriteCommitted
                ),
                (
                    IncursionCoverageEvidence::KnownEnteringCommits { .. }
                    | IncursionCoverageEvidence::WorkingTreeWrites,
                    IncursionCoverageEvidence::WorkingTreeWrites,
                )
                | (
                    IncursionCoverageEvidence::HistoryUnavailable,
                    IncursionCoverageEvidence::HistoryUnavailable,
                ) => true,
                _ => false,
            };
            if !covered {
                continue;
            }
            match incident.status() {
                IncursionIncidentStatus::Outstanding => {
                    return IncursionPathCoverage::Outstanding(incident.id());
                },
                IncursionIncidentStatus::Resolved { .. } => answered = true,
            }
        }
        if answered {
            IncursionPathCoverage::Answered
        } else {
            IncursionPathCoverage::Uncovered
        }
    }

    /// Iterate every incident recorded against a reservation of `reservation`'s run and worktree.
    ///
    /// The run must match exactly. Another run in the same worktree is a different party
    /// even when it holds nothing there, so this does not ask
    /// [`Reservation::is_foreign_to_coordination_run_in_worktree`].
    pub(crate) fn incursion_incidents_of_coordination_identity(
        &self,
        reservation: &Reservation,
    ) -> impl Iterator<Item = &IncursionIncident> {
        let (worktree, run) = (reservation.actor.worktree, reservation.actor.run);
        self.facts.history_coverage.request_incidents_of(worktree);
        let reservation_ids = self
            .facts
            .reservations
            .iter()
            .filter(|charged| {
                #[cfg(test)]
                test_work::record(Work::IncursionReservation);
                charged.actor.has_coordination_identity(worktree, run)
            })
            .map(|charged| charged.id)
            .collect::<HashSet<_>>();
        self.incursion_incidents
            .iter()
            .filter(move |incident| reservation_ids.contains(&incident.reservation_id))
    }

    /// Iterate over the incursion incidents that still require a disposition.
    pub(crate) fn outstanding_incursion_incidents(
        &self,
    ) -> impl Iterator<Item = &IncursionIncident> {
        self.incursion_incidents
            .iter()
            .filter(|incident| matches!(incident.status(), IncursionIncidentStatus::Outstanding))
    }

    /// Iterate every retained incident for outstanding and resolved audit sections.
    pub(crate) fn incursion_incidents(&self) -> impl Iterator<Item = &IncursionIncident> {
        self.incursion_incidents.iter()
    }

    fn apply_incursion_journal_event(
        &mut self,
        event: &JournalEvent,
    ) -> Result<(), ReservationReplayError> {
        match &event.operation {
            JournalOperation::Incursion {
                incident_id,
                reservation_id,
                blocked_paths,
            } => self.apply_incursion(*incident_id, *reservation_id, blocked_paths.blocked_paths()),
            JournalOperation::ResolveIncursion { incident_id } => self.apply_incursion_resolution(
                *incident_id,
                &event.actor,
                event.event_id(),
                event.recorded_at(),
            ),
            _ => Ok(()),
        }
    }

    fn apply_incursion(
        &mut self,
        incident_id: IncursionIncidentId,
        reservation_id: ReservationId,
        blocked_paths: &BlockedIncursionPathSet,
    ) -> Result<(), ReservationReplayError> {
        self.reservation(reservation_id)?;
        if self
            .incursion_incidents
            .iter()
            .any(|incident| incident.id == incident_id)
        {
            return Err(ReservationReplayError::DuplicateIncursionIncident(
                incident_id,
            ));
        }
        self.incursion_incidents.push(IncursionIncident {
            id: incident_id,
            reservation_id,
            blocked_paths: blocked_paths.clone(),
            status: IncursionIncidentStatus::Outstanding,
        });
        Ok(())
    }

    fn apply_incursion_resolution(
        &mut self,
        incident_id: IncursionIncidentId,
        resolving_actor: &JournalActor,
        resolution_event_id: EventId,
        resolved_at: &RecordedAt,
    ) -> Result<(), ReservationReplayError> {
        let history_coverage = &self.facts.history_coverage;
        let incident = self
            .incursion_incidents
            .iter_mut()
            .find(|incident| incident.id == incident_id)
            .ok_or_else(|| {
                history_coverage.request_complete();
                ReservationReplayError::UnknownIncursionIncident(incident_id)
            })?;
        if matches!(incident.status, IncursionIncidentStatus::Resolved { .. }) {
            return Err(ReservationReplayError::IncursionIncidentAlreadyResolved(
                incident_id,
            ));
        }
        incident.status = IncursionIncidentStatus::Resolved {
            resolving_actor: resolving_actor.clone(),
            resolution_event_id,
            resolved_at: resolved_at.clone(),
        };
        Ok(())
    }
}

impl ReservationFacts {
    /// Answer whether another coordination run occupies this worktree against `acting_run`.
    ///
    /// The worktree is the coordination unit, so one run holds it at a time. Two terms narrow
    /// which holder counts as the incumbent, and both live in
    /// [`Reservation::occupies_worktree_for_another_coordination_run`] rather than here.
    /// `Active` only: an `Outstanding` holder has released and is awaiting integration, and
    /// blocking on it would lock a worktree out of paths its own previous session released.
    /// [`Presented`](crate::coordination_identity::CoordinationIdentityProvenance::Presented)
    /// only: occupancy is a rule between two
    /// coordination identities a caller presented, so a holder claimed under an identity this
    /// engine created for itself, and one predating the record, both decline to occupy.
    ///
    /// `acting_run` is the other term of that same rule, and it arrives as a
    /// [`PresentedCoordinationRun`] for the reason the holder's provenance is read at all: a
    /// caller with only a bare [`CoordinationRunId`] has not shown that anyone presented it,
    /// so it may not ask this question.
    pub(crate) fn worktree_occupancy(
        &self,
        worktree_id: WorktreeId,
        acting_run: PresentedCoordinationRun,
    ) -> WorktreeOccupancy<'_> {
        self.iter()
            .find(|reservation| {
                reservation.occupies_worktree_for_another_coordination_run(
                    acting_run.coordination_run_id(),
                    worktree_id,
                )
            })
            .map_or(WorktreeOccupancy::NoIncumbent, WorktreeOccupancy::Incumbent)
    }

    /// Return whether the run still has another reservation in `Active`, in any worktree.
    ///
    /// The run, not the run and the worktree: this deliberately calls
    /// [`Reservation::is_active_for_coordination_run`] rather than the two-field eligibility
    /// predicate, because the caller is asking whether the run itself still owns live work.
    pub(crate) fn has_other_active_reservation(
        &self,
        coordination_run_id: CoordinationRunId,
        excluded_reservation_id: ReservationId,
    ) -> bool {
        self.iter().any(|reservation| {
            reservation.id != excluded_reservation_id
                && reservation.is_active_for_coordination_run(coordination_run_id)
        })
    }

    pub(crate) fn into_reservations(self) -> Vec<Reservation> {
        self.reservations
            .into_iter()
            .map(Arc::unwrap_or_clone)
            .collect()
    }

    /// Dispatch one journal operation to the replay step that owns it.
    fn apply(&mut self, event: &JournalEvent) -> Result<(), ReservationReplayError> {
        match &event.operation {
            JournalOperation::MergeExtentObserved {
                reservation_id,
                extent,
                ..
            } => self.apply_merge_extent(*reservation_id, extent),
            JournalOperation::HolderMergeExtentObserved {
                extent,
                reservations,
            } => reservations
                .as_slice()
                .iter()
                .try_for_each(|observed| self.apply_merge_extent(observed.reservation_id, extent)),
            JournalOperation::Claim { .. }
            | JournalOperation::Widen { .. }
            | JournalOperation::Narrow { .. }
            | JournalOperation::Renew { .. }
            | JournalOperation::Release { .. }
            | JournalOperation::IntegrateAbsentHolder { .. }
            | JournalOperation::ReplaceReleaseDisposition { .. } => {
                self.apply_holder_lifecycle_journal_event(event)
            },
            JournalOperation::Retarget {
                reservation_id,
                target,
                source,
                target_commit,
            } => self.apply_retarget(*reservation_id, target, *source, target_commit),
            JournalOperation::UnrecordedTargetsPinned { target } => {
                self.history_coverage.request_complete();
                self.pin_unrecorded_targets(target)
            },
            JournalOperation::Checkpoint { .. }
            | JournalOperation::Resnapshot { .. }
            | JournalOperation::EvidenceRevalidated { .. }
            | JournalOperation::ScopedPatchEquivalenceChecked { .. }
            | JournalOperation::ScopedPatchComparisonAttempted { .. }
            | JournalOperation::SuccessorScopedPatchEquivalenceChecked { .. }
            | JournalOperation::SuccessorScopedPatchComparisonAttempted { .. } => {
                self.apply_integration_evidence_journal_event(event)
            },
            JournalOperation::RebindWorktree { .. } | JournalOperation::RelocateWorktree { .. } => {
                self.apply_worktree_binding_journal_event(event)
            },
            JournalOperation::Answer { authorizations, .. } => {
                self.answer_records.push(AnswerRecord {
                    worktree:         event.actor.worktree,
                    overlap_coverage: ConflictAuthorization::collect_overlap_coverage(
                        authorizations,
                    ),
                });
                Ok(())
            },
            JournalOperation::Sequence {
                predecessor,
                successor,
                scopes,
                ..
            } => {
                self.keep_drift_files(*predecessor, scopes.as_slice());
                self.keep_drift_files(*successor, scopes.as_slice());
                Ok(())
            },
            JournalOperation::Incursion { .. }
            | JournalOperation::ResolveIncursion { .. }
            | JournalOperation::OverlapRefused { .. }
            | JournalOperation::ResolveDefer { .. }
            | JournalOperation::RetireCyclicOrderingEdge { .. }
            | JournalOperation::ForcedIntegrationPermit { .. }
            | JournalOperation::ConsumeForcedIntegrationPermit { .. }
            | JournalOperation::SelectSessionReservation { .. }
            | JournalOperation::ClearSessionSelection { .. }
            | JournalOperation::RebindSessionReservation { .. }
            | JournalOperation::DelegatePhaseReservation { .. }
            | JournalOperation::Bypass { .. } => Ok(()),
        }
    }

    /// Replace one reservation's recorded merge extent.
    fn apply_merge_extent(
        &mut self,
        reservation_id: ReservationId,
        extent: &MergeExtent,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        reservation.merge_extent = extent.clone();
        Ok(())
    }

    /// Apply the operations that acquire, extend, renew, or retire a holder's reservation.
    fn apply_holder_lifecycle_journal_event(
        &mut self,
        event: &JournalEvent,
    ) -> Result<(), ReservationReplayError> {
        match &event.operation {
            JournalOperation::Claim {
                reservation_id,
                scopes,
                source,
                target,
                purpose,
                trunk_at_claim,
                head_snapshot,
                phase_start_head,
                worktree_root,
                worktree_administrative_locator,
                authorization,
                coordination_identity_provenance,
                ..
            } => self.apply_claim(
                ReplayedClaim {
                    id: *reservation_id,
                    scopes,
                    source,
                    target,
                    purpose,
                    trunk_at_claim,
                    head_snapshot,
                    phase_start_head,
                    actor: &event.actor,
                    worktree_root,
                    worktree_locator: worktree_administrative_locator,
                    authorization,
                    coordination_identity_provenance: *coordination_identity_provenance,
                    recorded_at: event.recorded_at(),
                },
                ClaimCaller::of(source, event.harness_session()),
            ),
            JournalOperation::Widen {
                reservation_id,
                added_scopes,
                cause,
                authorization,
                ..
            } => self.apply_widen(
                *reservation_id,
                added_scopes,
                cause,
                authorization,
                event.recorded_at(),
            ),
            JournalOperation::Narrow {
                reservation_id,
                removed_scopes,
            } => self.apply_narrow(*reservation_id, removed_scopes),
            JournalOperation::Renew { reservation_id } => {
                let reservation = self.find_mut(*reservation_id)?;
                reservation.last_activity_at = event.recorded_at().clone();
                reservation.advance_revision()
            },
            JournalOperation::Release {
                reservation_id,
                release,
            } => {
                let reservation = self.apply_release(*reservation_id, release)?;
                reservation.last_activity_at = event.recorded_at().clone();
                Ok(())
            },
            JournalOperation::IntegrateAbsentHolder {
                reservation_id,
                evidence,
            } => {
                let reservation =
                    self.apply_absent_holder_integration(*reservation_id, evidence)?;
                reservation.last_activity_at = event.recorded_at().clone();
                Ok(())
            },
            JournalOperation::ReplaceReleaseDisposition {
                reservation_id,
                superseded,
                replacement,
            } => self.apply_replacement(*reservation_id, superseded, replacement),
            _ => Ok(()),
        }
    }

    /// Apply the operations that protect, resnapshot, or judge a holder's integration subject.
    fn apply_integration_evidence_journal_event(
        &mut self,
        event: &JournalEvent,
    ) -> Result<(), ReservationReplayError> {
        match &event.operation {
            JournalOperation::Checkpoint {
                reservation_id,
                protected_tip,
                trunk_snapshot,
                accepted_files,
            } => self.apply_checkpoint(
                *reservation_id,
                protected_tip,
                trunk_snapshot,
                accepted_files,
                event.recorded_at(),
            ),
            JournalOperation::Resnapshot {
                reservation_id,
                snapshot,
            } => self.apply_resnapshot(*reservation_id, snapshot, snapshot.into()),
            JournalOperation::EvidenceRevalidated {
                reservation_id,
                status,
                ..
            } => self.apply_evidence(*reservation_id, status),
            JournalOperation::ScopedPatchEquivalenceChecked {
                reservation_id,
                subject,
                target,
                verdict,
                witness,
                evaluator_version,
                position_rules,
            } => self.apply_scoped_patch_equivalence_check(
                *reservation_id,
                *subject,
                target,
                &ScopedPatchVerdictEvidence {
                    verdict: *verdict,
                    witness: witness.clone(),
                    rules:   ScopedPatchRules {
                        evaluator_version: *evaluator_version,
                        position_rules:    *position_rules,
                    },
                },
                event.projection_generation(),
            ),
            JournalOperation::ScopedPatchComparisonAttempted {
                reservation_id,
                subject,
                target,
            } => self.apply_scoped_patch_comparison_attempt(
                *reservation_id,
                *subject,
                target,
                event.projection_generation(),
            ),
            JournalOperation::SuccessorScopedPatchEquivalenceChecked {
                predecessor_reservation_id,
                subject,
                successor_head,
                verdict,
                evaluator_version,
                position_rules,
            } => self.apply_successor_scoped_patch_equivalence_check(
                *predecessor_reservation_id,
                *subject,
                successor_head,
                &SuccessorScopedPatchVerdictEvidence {
                    verdict: *verdict,
                    rules:   ScopedPatchRules {
                        evaluator_version: *evaluator_version,
                        position_rules:    *position_rules,
                    },
                },
                event.projection_generation(),
            ),
            JournalOperation::SuccessorScopedPatchComparisonAttempted {
                predecessor_reservation_id,
                subject,
                successor_head,
            } => self.apply_successor_scoped_patch_comparison_attempt(
                *predecessor_reservation_id,
                *subject,
                successor_head,
                event.projection_generation(),
            ),
            _ => Ok(()),
        }
    }

    /// Apply the operations that move a reservation to another worktree or another root.
    fn apply_worktree_binding_journal_event(
        &mut self,
        event: &JournalEvent,
    ) -> Result<(), ReservationReplayError> {
        match &event.operation {
            JournalOperation::RebindWorktree {
                reservation_id,
                previous_worktree_id,
                current_worktree_id,
                current_worktree_root,
                current_worktree_administrative_locator,
                ..
            } => self.apply_worktree_rebinding(
                *reservation_id,
                *previous_worktree_id,
                *current_worktree_id,
                current_worktree_root,
                current_worktree_administrative_locator,
            ),
            JournalOperation::RelocateWorktree {
                reservation_id,
                worktree_id,
                previous_root,
                current_root,
            } => self.apply_worktree_relocation(
                *reservation_id,
                *worktree_id,
                previous_root,
                current_root,
            ),
            _ => Ok(()),
        }
    }

    fn apply_worktree_rebinding(
        &mut self,
        reservation_id: ReservationId,
        previous_worktree_id: WorktreeId,
        current_worktree_id: WorktreeId,
        current_worktree_root: &CanonicalWorktreeRoot,
        current_worktree_locator: &WorktreeAdministrativeLocator,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        if reservation.actor.worktree != previous_worktree_id {
            return Err(ReservationReplayError::WorktreeRebindingMismatch(
                reservation_id,
            ));
        }
        reservation.actor.worktree = current_worktree_id;
        reservation.worktree_root = current_worktree_root.clone();
        reservation.worktree_locator = current_worktree_locator.clone();
        reservation.advance_revision()
    }

    fn apply_worktree_relocation(
        &mut self,
        reservation_id: ReservationId,
        worktree_id: WorktreeId,
        previous_root: &CanonicalWorktreeRoot,
        current_root: &CanonicalWorktreeRoot,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        if reservation.actor.worktree != worktree_id || reservation.worktree_root != *previous_root
        {
            return Err(ReservationReplayError::WorktreeRelocationMismatch(
                reservation_id,
            ));
        }
        reservation.worktree_root = current_root.clone();
        reservation.advance_revision()
    }

    fn apply_claim(
        &mut self,
        replayed_claim: ReplayedClaim<'_>,
        caller: ClaimCaller,
    ) -> Result<(), ReservationReplayError> {
        self.history_coverage.request_reservation(replayed_claim.id);
        if self.history_coverage.holds_unloaded(replayed_claim.id)
            || self
                .reservations
                .iter()
                .any(|reservation| reservation.id == replayed_claim.id)
        {
            return Err(ReservationReplayError::DuplicateClaim(replayed_claim.id));
        }
        self.reservations.push(Arc::new(Reservation {
            id: replayed_claim.id,
            revision: ReservationRevision::from(1),
            integration_proof_subject: IntegrationProofSubjectRevision::INITIAL,
            retained_scoped_patch_target_verdicts: RetainedScopedPatchTargetVerdicts::default(),
            scoped_patch_target_evaluation_schedule: ScopedPatchTargetEvaluationSchedule::default(),
            retained_successor_scoped_patch_verdicts:
                RetainedSuccessorScopedPatchTargetVerdicts::default(),
            successor_scoped_patch_target_evaluation_schedule:
                SuccessorScopedPatchTargetEvaluationSchedule::default(),
            race_scopes: replayed_claim.scopes.clone(),
            drift_added: Vec::new(),
            accepted_files: Vec::new(),
            merge_extent: MergeExtent::NotDerived {
                protection: replayed_claim.scopes.clone(),
            },
            authorizations: vec![replayed_claim.authorization.clone()],
            source: replayed_claim.source.clone(),
            caller,
            target: replayed_claim.target.as_deref().map_or(
                RecordedTarget::Unrecorded,
                super::record::RecordedTarget::from,
            ),
            purpose: replayed_claim.purpose.clone(),
            head_snapshot: replayed_claim.head_snapshot.clone(),
            reanchored_claim_head: None,
            phase_start_head: replayed_claim.phase_start_head.clone(),
            actor: replayed_claim.actor.clone(),
            coordination_identity_provenance: replayed_claim.coordination_identity_provenance,
            lifecycle: ReservationLifecycle::Active,
            absent_holder_integration: HolderIntegrationRecord::NotRecorded,
            protected_tips: ProtectedTips::NotCheckpointed,
            integration_trunk_snapshot: IntegrationTrunkSnapshot::AtClaim(
                replayed_claim.trunk_at_claim.clone(),
            ),
            integration_status: IntegrationEvidenceStatus::NotIntegrated,
            target_proof_commits: Vec::new(),
            worktree_root: replayed_claim.worktree_root.clone(),
            worktree_locator: replayed_claim.worktree_locator.clone(),
            claimed_at: replayed_claim.recorded_at.clone(),
            last_activity_at: replayed_claim.recorded_at.clone(),
        }));
        Ok(())
    }

    /// Replay an editing acquisition only; branch protection changes exclusively by observation.
    fn apply_widen(
        &mut self,
        reservation_id: ReservationId,
        added_scopes: &ReservationScopeAdditionSet,
        cause: &WidenCause,
        authorization: &ConflictAuthorization,
        recorded_at: &RecordedAt,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        if matches!(reservation.lifecycle, ReservationLifecycle::Released { .. }) {
            return Err(ReservationReplayError::WidenRequiresUnreleased(
                reservation_id,
            ));
        }
        // An explicit widening also names a drift-added file that the reservation already holds.
        // An old drift record can name a file that the claim declared. That file stays declared.
        let mut scopes = reservation.race_scopes.as_slice().to_vec();
        let new_scopes = added_scopes
            .as_slice()
            .iter()
            .filter(|scope| !scopes.contains(scope))
            .cloned()
            .collect::<Vec<_>>();
        scopes.extend_from_slice(&new_scopes);
        reservation.race_scopes = ReservationScopeSet::try_from(scopes)
            .map_err(|_| ReservationReplayError::EmptyScopeSet(reservation_id))?;
        if matches!(
            reservation.lifecycle,
            ReservationLifecycle::Outstanding { .. }
        ) {
            reservation.integration_status = IntegrationEvidenceStatus::NotIntegrated;
        }
        reservation.advance_integration_proof_subject_revision()?;
        reservation.last_activity_at = recorded_at.clone();
        reservation.advance_revision()?;
        match cause {
            WidenCause::Drift => reservation.drift_added.extend(
                new_scopes
                    .into_iter()
                    .filter(|scope| scope.kind == ScopeKind::File),
            ),
            WidenCause::Explicit { .. } => reservation.keep_drift_files(added_scopes.as_slice()),
        }
        reservation.record_widen_authorization(authorization);
        Ok(())
    }

    /// Replay the removal of files that hold no work. Branch protection stays as it is.
    fn apply_narrow(
        &mut self,
        reservation_id: ReservationId,
        removed_scopes: &ReservationScopeRemovalSet,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        let removed = removed_scopes.as_slice();
        let scopes = reservation
            .race_scopes
            .as_slice()
            .iter()
            .filter(|scope| !removed.contains(scope))
            .cloned()
            .collect::<Vec<_>>();
        reservation.race_scopes = ReservationScopeSet::try_from(scopes)
            .map_err(|_| ReservationReplayError::EmptyScopeSet(reservation_id))?;
        reservation
            .drift_added
            .retain(|scope| !removed.contains(scope));
        reservation.advance_integration_proof_subject_revision()?;
        reservation.advance_revision()
    }

    /// Keep the drift-added files of one reservation that `scopes` name.
    ///
    /// A reservation that is not loaded is finished, so no drift check removes its files.
    fn keep_drift_files(&mut self, reservation_id: ReservationId, scopes: &[ReservationScope]) {
        if let Some(reservation) = self.reservations.iter_mut().find(|reservation| {
            reservation.id == reservation_id && !reservation.drift_added.is_empty()
        }) {
            Arc::make_mut(reservation).keep_drift_files(scopes);
        }
    }

    fn apply_checkpoint(
        &mut self,
        reservation_id: ReservationId,
        protected_tip: &ProtectedReservationTip,
        trunk_snapshot: &GitObjectId,
        accepted_files: &[ReservationScopePath],
        recorded_at: &RecordedAt,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        reservation
            .lifecycle
            .checkpoint(protected_tip.clone())
            .map_err(|error| {
                ReservationReplayError::InvalidLifecycleTransition(reservation_id, error)
            })?;
        reservation.record_protected_tip(protected_tip);
        reservation.integration_trunk_snapshot =
            IntegrationTrunkSnapshot::AtCheckpoint(trunk_snapshot.clone());
        reservation.integration_status = IntegrationEvidenceStatus::NotIntegrated;
        reservation.accept_files(accepted_files);
        reservation.last_activity_at = recorded_at.clone();
        reservation.advance_revision()
    }

    fn apply_resnapshot(
        &mut self,
        reservation_id: ReservationId,
        snapshot: &ReservationSnapshot,
        phase_start_head: PhaseStartHeadUpdate,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        match snapshot {
            ReservationSnapshot::Active { claim_snapshot } => {
                if !matches!(reservation.lifecycle, ReservationLifecycle::Active) {
                    return Err(ReservationReplayError::SnapshotStateMismatch(
                        reservation_id,
                    ));
                }
                reservation.reanchored_claim_head = Some(claim_snapshot.clone());
            },
            ReservationSnapshot::Outstanding {
                protected_tip,
                trunk_oid,
                accepted_files,
                ..
            } => {
                reservation.accept_files(accepted_files);
                reservation
                    .lifecycle
                    .resnapshot(protected_tip.clone())
                    .map_err(|error| {
                        ReservationReplayError::InvalidLifecycleTransition(reservation_id, error)
                    })?;
                reservation.record_protected_tip(protected_tip);
                reservation.integration_trunk_snapshot =
                    IntegrationTrunkSnapshot::AtCheckpoint(trunk_oid.clone());
                reservation.integration_status = IntegrationEvidenceStatus::NotIntegrated;
            },
        }
        if let PhaseStartHeadUpdate::Replace(phase_start_head) = phase_start_head {
            reservation.phase_start_head = phase_start_head;
        }
        reservation.advance_integration_proof_subject_revision()?;
        reservation.advance_revision()
    }

    fn apply_retarget(
        &mut self,
        reservation_id: ReservationId,
        target: &IntegrationTarget,
        source: TargetSource,
        target_commit: &GitObjectId,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        reservation.integration_trunk_snapshot = match reservation.lifecycle {
            ReservationLifecycle::Active => IntegrationTrunkSnapshot::AtClaim(
                TrunkObservationAtClaim::Resolved(target_commit.clone()),
            ),
            ReservationLifecycle::Outstanding { .. } => {
                IntegrationTrunkSnapshot::AtCheckpoint(target_commit.clone())
            },
            ReservationLifecycle::Released { .. } => {
                return Err(ReservationReplayError::RetargetRequiresUnreleased(
                    reservation_id,
                ));
            },
        };
        reservation.integration_status = IntegrationEvidenceStatus::NotIntegrated;
        reservation.target = RecordedTarget::Recorded {
            target: target.clone(),
            source,
            fallback: TargetSelectionOutcome::Selected,
        };
        reservation.advance_integration_proof_subject_revision()?;
        reservation.advance_revision()
    }

    fn pin_unrecorded_targets(
        &mut self,
        target: &IntegrationTarget,
    ) -> Result<(), ReservationReplayError> {
        for reservation in &mut self.reservations {
            if matches!(reservation.target, RecordedTarget::Unrecorded) {
                let reservation = Arc::make_mut(reservation);
                reservation.target = RecordedTarget::Recorded {
                    target:   target.clone(),
                    source:   TargetSource::RepositoryTrunk,
                    fallback: TargetSelectionOutcome::Selected,
                };
                reservation.advance_revision()?;
            }
        }
        Ok(())
    }

    fn apply_release(
        &mut self,
        reservation_id: ReservationId,
        release: &JournalRelease,
    ) -> Result<&mut Reservation, ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        let disposition = release.replay_disposition(reservation.source());
        if matches!(disposition, ReleaseDisposition::Integrated)
            && !matches!(
                reservation.integration_status,
                IntegrationEvidenceStatus::Integrated { .. }
            )
        {
            return Err(ReservationReplayError::IntegratedReleaseWithoutEvidence(
                reservation_id,
            ));
        }
        if let ReleaseDisposition::RewrittenIntegration(trunk_commit) = &disposition {
            if !matches!(
                reservation.integration_status,
                IntegrationEvidenceStatus::Integrated { .. }
            ) {
                reservation.integration_status = trunk_commit.integration_status();
            }
            reservation.retain_integration_proof()?;
        }
        match disposition {
            ReleaseDisposition::Abandoned(_)
            | ReleaseDisposition::RetiredOrphan(_)
            | ReleaseDisposition::KeptOnBranch(_)
            | ReleaseDisposition::UnchangedScopes(_) => reservation
                .lifecycle
                .release_without_checkpoint(disposition)
                .map_err(|error| {
                    ReservationReplayError::InvalidLifecycleTransition(reservation_id, error)
                })?,
            ReleaseDisposition::Integrated | ReleaseDisposition::RewrittenIntegration(_) => {
                reservation
                    .lifecycle
                    .release(disposition)
                    .map_err(|error| {
                        ReservationReplayError::InvalidLifecycleTransition(reservation_id, error)
                    })?;
            },
        }
        reservation.discard_authorizations();
        reservation.protected_tips.discard_replaced();
        reservation.advance_revision()?;
        Ok(reservation)
    }

    fn apply_absent_holder_integration(
        &mut self,
        reservation_id: ReservationId,
        evidence: &HolderIntegration,
    ) -> Result<&mut Reservation, ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        evidence.validate_replayed_head(reservation)?;
        reservation
            .lifecycle
            .integrate_absent_holder(evidence.target.clone())
            .map_err(|error| {
                ReservationReplayError::InvalidLifecycleTransition(reservation_id, error)
            })?;
        reservation.absent_holder_integration = HolderIntegrationRecord::Verified(evidence.clone());
        reservation.integration_status = evidence.target.integration_status();
        reservation.retain_integration_proof()?;
        reservation.discard_authorizations();
        reservation.advance_revision()?;
        Ok(reservation)
    }

    fn apply_evidence(
        &mut self,
        reservation_id: ReservationId,
        status: &IntegrationEvidenceStatus,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        match &reservation.lifecycle {
            ReservationLifecycle::Active => {
                return Err(ReservationReplayError::ActiveEvidenceRevalidation(
                    reservation_id,
                ));
            },
            ReservationLifecycle::Outstanding { .. } => {},
            ReservationLifecycle::Released { disposition } => {
                if matches!(
                    disposition.revalidation_subject(),
                    ReleaseRevalidationSubject::None
                ) {
                    return Err(ReservationReplayError::DecisionHasNoGitEvidence(
                        reservation_id,
                    ));
                }
            },
        }
        match (&reservation.lifecycle, status) {
            // The protected tip of a released reservation no longer changes, and this proof says
            // the tip is an ancestor of `trunk_oid`. `cross_target_predecessor_evidence` tests that
            // tip itself, and the tip reaches every trunk that `trunk_oid` reaches, so the tip
            // already gives each answer that `trunk_oid` could give. Without this, a released
            // reservation keeps one more proof commit at each trunk advance.
            (
                ReservationLifecycle::Released { .. },
                IntegrationEvidenceStatus::Integrated {
                    proof: IntegrationProof::ProtectedTipAncestor,
                    ..
                },
            ) => {},
            _ => reservation.retain_target_proof(status),
        }
        reservation.integration_status = status.clone();
        reservation.advance_revision()
    }

    fn apply_scoped_patch_equivalence_check(
        &mut self,
        reservation_id: ReservationId,
        subject: IntegrationProofSubjectRevision,
        target: &GitObjectId,
        evidence: &ScopedPatchVerdictEvidence,
        generation: ProjectionGeneration,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.scoped_patch_comparison_subject_mut(reservation_id, subject)?;
        reservation
            .retained_scoped_patch_target_verdicts
            .record(subject, target, evidence);
        reservation
            .scoped_patch_target_evaluation_schedule
            .record(subject, target, generation);
        reservation.advance_revision()
    }

    fn apply_scoped_patch_comparison_attempt(
        &mut self,
        reservation_id: ReservationId,
        subject: IntegrationProofSubjectRevision,
        target: &GitObjectId,
        generation: ProjectionGeneration,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.scoped_patch_comparison_subject_mut(reservation_id, subject)?;
        reservation
            .scoped_patch_target_evaluation_schedule
            .record(subject, target, generation);
        reservation.advance_revision()
    }

    fn apply_successor_scoped_patch_equivalence_check(
        &mut self,
        predecessor_reservation_id: ReservationId,
        subject: IntegrationProofSubjectRevision,
        successor_head: &GitObjectId,
        evidence: &SuccessorScopedPatchVerdictEvidence,
        generation: ProjectionGeneration,
    ) -> Result<(), ReservationReplayError> {
        let SuccessorComparisonPredecessor::Measured(predecessor) =
            self.successor_comparison_predecessor_mut(predecessor_reservation_id, subject)?
        else {
            return Ok(());
        };
        predecessor.retained_successor_scoped_patch_verdicts.record(
            subject,
            successor_head,
            evidence,
        );
        predecessor
            .successor_scoped_patch_target_evaluation_schedule
            .record(subject, successor_head, generation);
        predecessor.advance_revision()
    }

    fn apply_successor_scoped_patch_comparison_attempt(
        &mut self,
        predecessor_reservation_id: ReservationId,
        subject: IntegrationProofSubjectRevision,
        successor_head: &GitObjectId,
        generation: ProjectionGeneration,
    ) -> Result<(), ReservationReplayError> {
        let SuccessorComparisonPredecessor::Measured(predecessor) =
            self.successor_comparison_predecessor_mut(predecessor_reservation_id, subject)?
        else {
            return Ok(());
        };
        predecessor
            .successor_scoped_patch_target_evaluation_schedule
            .record(subject, successor_head, generation);
        predecessor.advance_revision()
    }

    /// Find the predecessor of a saved successor comparison.
    ///
    /// Earlier programs could write the comparison after the release of the same pass (List 3093).
    /// Return `OrdersCancelled` if the predecessor is released with
    /// `ReleaseRevalidationSubject::None` and `subject` is its current proof subject.
    fn successor_comparison_predecessor_mut(
        &mut self,
        predecessor_reservation_id: ReservationId,
        subject: IntegrationProofSubjectRevision,
    ) -> Result<SuccessorComparisonPredecessor<'_>, ReservationReplayError> {
        let predecessor = self.reservation(predecessor_reservation_id)?;
        if predecessor.integration_proof_subject == subject
            && let ReservationLifecycle::Released { disposition } = &predecessor.lifecycle
            && matches!(
                disposition.revalidation_subject(),
                ReleaseRevalidationSubject::None
            )
        {
            return Ok(SuccessorComparisonPredecessor::OrdersCancelled);
        }
        self.scoped_patch_comparison_subject_mut(predecessor_reservation_id, subject)
            .map(SuccessorComparisonPredecessor::Measured)
    }

    fn scoped_patch_comparison_subject_mut(
        &mut self,
        reservation_id: ReservationId,
        subject: IntegrationProofSubjectRevision,
    ) -> Result<&mut Reservation, ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        match &reservation.lifecycle {
            ReservationLifecycle::Active => {
                return Err(ReservationReplayError::ActiveScopedPatchComparison(
                    reservation_id,
                ));
            },
            ReservationLifecycle::Outstanding { .. } => {},
            ReservationLifecycle::Released { disposition } => {
                if matches!(
                    disposition.revalidation_subject(),
                    ReleaseRevalidationSubject::None
                ) {
                    return Err(ReservationReplayError::DecisionHasNoGitEvidence(
                        reservation_id,
                    ));
                }
            },
        }
        if reservation.integration_proof_subject != subject {
            return Err(ReservationReplayError::IntegrationProofSubjectMismatch(
                reservation_id,
            ));
        }
        Ok(reservation)
    }

    fn apply_replacement(
        &mut self,
        reservation_id: ReservationId,
        superseded: &ReleaseDisposition,
        replacement: &ReleaseDisposition,
    ) -> Result<(), ReservationReplayError> {
        let reservation = self.find_mut(reservation_id)?;
        if !matches!(
            replacement,
            ReleaseDisposition::RewrittenIntegration(_) | ReleaseDisposition::RetiredOrphan(_)
        ) {
            return Err(ReservationReplayError::InvalidReplacementDisposition(
                reservation_id,
            ));
        }
        reservation
            .lifecycle
            .replace_release_disposition(
                superseded,
                replacement.clone().map_kept(|reason| KeptWorkRelease {
                    reason,
                    work: KeptWork::Unknown,
                }),
            )
            .map_err(|error| {
                ReservationReplayError::InvalidLifecycleTransition(reservation_id, error)
            })?;
        if let ReleaseDisposition::RewrittenIntegration(trunk_commit) = replacement {
            reservation.integration_status = trunk_commit.integration_status();
            if let HolderIntegrationRecord::Verified(integration) =
                &mut reservation.absent_holder_integration
            {
                integration.target = trunk_commit.clone();
            }
        }
        if matches!(replacement, ReleaseDisposition::RewrittenIntegration(_)) {
            reservation.retain_integration_proof()?;
        } else {
            reservation.advance_integration_proof_subject_revision()?;
        }
        reservation.advance_revision()
    }

    fn find_mut(
        &mut self,
        reservation_id: ReservationId,
    ) -> Result<&mut Reservation, ReservationReplayError> {
        let history_coverage = &self.history_coverage;
        self.reservations
            .iter_mut()
            .find(|reservation| reservation.id == reservation_id)
            .map(Arc::make_mut)
            .ok_or_else(|| {
                history_coverage.request_reservation(reservation_id);
                ReservationReplayError::UnknownReservation(reservation_id)
            })
    }
}

impl ReservationFacts {
    fn conflicts(
        &self,
        candidate: &ReservationScopeSet,
        path_case: PathCase,
        acting_worktree: WorktreeId,
        holder_is_foreign: impl Fn(&Reservation) -> bool,
    ) -> Vec<ReservationConflict> {
        self.conflicts_with_holders(candidate, path_case, acting_worktree, holder_is_foreign)
            .into_iter()
            .map(|(_, conflict)| conflict)
            .collect()
    }

    /// Whether an [`AnswerRecord`] of `worktree` covers one counterpart revision and scope.
    pub(super) fn answer_records_cover(
        &self,
        worktree: WorktreeId,
        counterpart_id: ReservationId,
        counterpart_scope_revision: &OverlapScopeRevision,
        overlap_scope: &ReservationScope,
        path_case: PathCase,
    ) -> bool {
        self.answered_coverage(worktree).any(|overlap_coverage| {
            matches!(
                overlap_coverage.coverage(
                    counterpart_id,
                    counterpart_scope_revision,
                    overlap_scope,
                    path_case,
                ),
                CoverageMatch::Covered
            )
        })
    }

    /// Whether an [`AnswerRecord`] of `worktree` names `counterpart_id` for any scope.
    pub(crate) fn answer_records_name(
        &self,
        worktree: WorktreeId,
        counterpart_id: ReservationId,
    ) -> bool {
        self.answered_coverage(worktree)
            .flat_map(OverlapCoverage::overlaps)
            .any(|overlap| overlap.reservation_id == counterpart_id)
    }

    /// The [`OverlapCoverage`] of each [`AnswerRecord`] of `worktree`.
    fn answered_coverage(&self, worktree: WorktreeId) -> impl Iterator<Item = &OverlapCoverage> {
        self.answer_records
            .iter()
            .filter(move |answer_record| answer_record.worktree == worktree)
            .flat_map(|answer_record| &answer_record.overlap_coverage)
    }

    /// Remove each of `files` that an answer or its overlap names on the side of `worktree`.
    ///
    /// An answer names one reservation of a worktree, and a drift check can add the file to another
    /// one or at a later time. Thus an answer keeps the file in each reservation of both worktrees.
    /// A released reservation has no answers. Letter case is ignored, because a file that stays is
    /// safe.
    pub(crate) fn without_answered_files(
        &self,
        worktree: WorktreeId,
        mut files: Vec<ReservationScope>,
    ) -> Vec<ReservationScope> {
        let holders = self
            .iter()
            .filter(|reservation| reservation.actor.worktree == worktree)
            .map(|reservation| reservation.id)
            .collect::<HashSet<_>>();
        let acquired = self.iter().flat_map(|reservation| {
            reservation
                .authorizations
                .iter()
                .flat_map(ConflictAuthorization::overlaps)
                .map(|overlap| (reservation.actor.worktree, overlap))
        });
        let answered = self.answer_records.iter().flat_map(|answer_record| {
            answer_record
                .overlap_coverage
                .iter()
                .flat_map(OverlapCoverage::overlaps)
                .map(|overlap| (answer_record.worktree, overlap))
        });
        for (_, overlap) in acquired.chain(answered).filter(|(answering, overlap)| {
            *answering == worktree || holders.contains(&overlap.reservation_id)
        }) {
            files.retain(|file| {
                !overlap
                    .scopes
                    .as_slice()
                    .iter()
                    .any(|scope| scope.overlaps(file, PathCase::Insensitive))
            });
        }
        files
    }

    /// Select race protection locally and the complete merge protection of a foreign checkout.
    ///
    /// Unavailable derivations can retain different evidence for each holder. Replay keeps
    /// claim order, so the first contributor supplies a stable answer identity while every
    /// contributor supplies protection. Both conflict reporting and answer coverage read here.
    pub(super) fn protection_for_conflict<'reservations>(
        &'reservations self,
        holder: &'reservations Reservation,
        acting_worktree: WorktreeId,
        path_case: PathCase,
    ) -> ConflictProtection<'reservations> {
        if holder.actor.worktree == acting_worktree {
            return match holder.protection_in_worktree(acting_worktree) {
                ReservationProtection::Clear => ConflictProtection::Clear,
                ReservationProtection::Protected(scopes) => ConflictProtection::Protected {
                    representative: holder,
                    contributors:   vec![holder],
                    scopes:         scopes.clone(),
                },
            };
        }
        let mut protected_holders = self.iter().filter_map(|reservation| {
            if reservation.actor.worktree != holder.actor.worktree
                || reservation.edit_blocking_status() != EditBlockingStatus::Blocking
            {
                return None;
            }
            match reservation.protection_in_worktree(acting_worktree) {
                ReservationProtection::Clear => None,
                ReservationProtection::Protected(scopes) => {
                    let remaining = match &self.acting_head_containment {
                        ForeignProtectionPolicy::FullProtection => scopes.as_slice().to_vec(),
                        ForeignProtectionPolicy::ExcludeContainedWork(containment) => {
                            containment.remaining_protection(reservation, acting_worktree, scopes)
                        },
                    };
                    (!remaining.is_empty()).then_some((reservation, remaining))
                },
            }
        });
        let Some((representative, first_scopes)) = protected_holders.next() else {
            return ConflictProtection::Clear;
        };
        let mut contributors = vec![representative];
        let mut scopes = first_scopes;
        for (contributor, contributor_scopes) in protected_holders {
            contributors.push(contributor);
            scopes.extend(contributor_scopes);
        }
        // The first contributor guarantees the collection is nonempty.
        let Ok(scopes) = ReservationScopeSet::try_from(scopes) else {
            return ConflictProtection::Clear;
        };
        let scopes = scopes.minimal_antichain(path_case);
        ConflictProtection::Protected {
            representative,
            contributors,
            scopes,
        }
    }

    /// The scopes that the overlap rule protects from `acting_worktree` for the checkout of
    /// `holder`.
    ///
    /// With a containment, the earlier work that the acting HEAD contains is not in the result.
    pub(crate) fn scopes_protected_from(
        &self,
        holder: &Reservation,
        acting_worktree: WorktreeId,
        path_case: PathCase,
    ) -> Vec<ReservationScope> {
        match self.protection_for_conflict(holder, acting_worktree, path_case) {
            ConflictProtection::Clear => Vec::new(),
            ConflictProtection::Protected { scopes, .. } => scopes.as_slice().to_vec(),
        }
    }

    fn conflicts_with_holders(
        &self,
        candidate: &ReservationScopeSet,
        path_case: PathCase,
        acting_worktree: WorktreeId,
        holder_is_foreign: impl Fn(&Reservation) -> bool,
    ) -> Vec<(&Reservation, ReservationConflict)> {
        let observed_at = RecordedAt::now();
        let holders =
            self.protected_conflict_holders(path_case, acting_worktree, holder_is_foreign);
        conflicts_overlapping_holders(&holders, candidate, path_case, &observed_at)
    }

    fn protected_conflict_holders(
        &self,
        path_case: PathCase,
        acting_worktree: WorktreeId,
        holder_is_foreign: impl Fn(&Reservation) -> bool,
    ) -> Vec<ProtectedConflictHolder<'_>> {
        let mut represented_merge_worktrees = HashSet::new();
        self.iter()
            .filter(|holder| holder.edit_blocking_status() == EditBlockingStatus::Blocking)
            .filter(|holder| holder_is_foreign(holder))
            .filter_map(|holder| {
                // Build the whole checkout union once; same-checkout race holders stay separate.
                if holder.actor.worktree != acting_worktree
                    && !represented_merge_worktrees.insert(holder.actor.worktree)
                {
                    return None;
                }
                let ConflictProtection::Protected {
                    representative: holder,
                    scopes,
                    ..
                } = self.protection_for_conflict(holder, acting_worktree, path_case)
                else {
                    return None;
                };
                Some(ProtectedConflictHolder {
                    representative: holder,
                    scopes,
                })
            })
            .collect()
    }

    /// Include every holder whose scope full reconciliation can still update.
    pub(crate) fn unreleased_limit_reached(&self, maximum: u32) -> bool {
        let count = self
            .iter()
            .filter(|holder| !matches!(holder.lifecycle(), ReservationLifecycle::Released { .. }))
            .count();
        count_reaches_limit(count, maximum)
    }

    /// Count live reservations and pending claims in the same transaction.
    pub(crate) fn reservation_limit_reached(&self, maximum: u32, pending_claims: usize) -> bool {
        let count = self
            .reservations
            .iter()
            .filter(|reservation| !reservation.is_terminal())
            .count();
        count_reaches_limit(count.saturating_add(pending_claims), maximum)
    }
}

/// Keep the `entries` whose wire value `keeps` accepts. `wire` gives the part of an entry that is
/// serialized.
fn retain_wire_entries<Entry, Wire: Serialize>(
    entries: &mut Vec<Entry>,
    wire: impl Fn(&Entry) -> &Wire,
    keeps: impl Fn(&Value) -> bool,
) -> Result<(), Error> {
    let mut encoding = Ok(());
    entries.retain(|entry| match serde_json::to_value(wire(entry)) {
        Ok(value) => keeps(&value),
        Err(error) => {
            encoding = Err(error);
            true
        },
    });
    encoding
}

/// Write shared reservations as a plain list.
fn serialize_shared<SerializerType: Serializer>(
    reservations: &[Arc<Reservation>],
    serializer: SerializerType,
) -> Result<SerializerType::Ok, SerializerType::Error> {
    serializer.collect_seq(reservations.iter().map(Deref::deref))
}

/// Read a plain list into shared reservations.
fn deserialize_shared<'de, DeserializerType: Deserializer<'de>>(
    deserializer: DeserializerType,
) -> Result<Vec<Arc<Reservation>>, DeserializerType::Error> {
    Vec::<Reservation>::deserialize(deserializer)
        .map(|reservations| reservations.into_iter().map(Arc::new).collect())
}

fn count_reaches_limit(count: usize, maximum: u32) -> bool {
    u64::try_from(count).map_or(true, |count| count >= u64::from(maximum))
}

/// Intersect holders through component keys, preserving the original overlap order.
fn conflicts_overlapping_holders<'reservations>(
    holders: &[ProtectedConflictHolder<'reservations>],
    candidate: &ReservationScopeSet,
    path_case: PathCase,
    observed_at: &RecordedAt,
) -> Vec<(&'reservations Reservation, ReservationConflict)> {
    let candidate_keys = candidate
        .as_slice()
        .iter()
        .map(|scope| scope.component_keys(path_case))
        .collect::<Vec<_>>();
    holders
        .iter()
        .filter_map(|holder| {
            let protected = KeyedConflictProtection::new(
                ProtectedConflictHolder {
                    representative: holder.representative,
                    scopes:         holder.scopes.clone(),
                },
                path_case,
            );
            let scopes = protected.overlapping_scopes(candidate, &candidate_keys);
            let scopes = ReservationScopeSet::try_from(scopes).ok()?;
            Some((
                holder.representative,
                ReservationConflict::for_overlap(
                    holder.representative,
                    protected.overlap_scope_revision,
                    scopes.minimal_antichain(path_case),
                    observed_at,
                ),
            ))
        })
        .collect()
}

/// Intersect each `ProtectedConflictHolder` from `protected_conflict_holders` with one candidate
/// by comparing every held scope with every candidate scope.
#[cfg(test)]
fn conflicts_overlapping_holders_by_scan<'reservations>(
    holders: &[ProtectedConflictHolder<'reservations>],
    candidate: &ReservationScopeSet,
    path_case: PathCase,
    observed_at: &RecordedAt,
) -> Vec<(&'reservations Reservation, ReservationConflict)> {
    holders
        .iter()
        .filter_map(|protected| {
            let holder = protected.representative;
            let held_scopes = &protected.scopes;
            let overlapping_scopes = held_scopes
                .as_slice()
                .iter()
                .flat_map(|held_scope| {
                    candidate
                        .as_slice()
                        .iter()
                        .filter(|candidate_scope| held_scope.overlaps(candidate_scope, path_case))
                        .map(|candidate_scope| {
                            if held_scope.contains(candidate_scope, path_case) {
                                candidate_scope.clone()
                            } else {
                                held_scope.clone()
                            }
                        })
                })
                .collect::<Vec<_>>();
            ReservationScopeSet::try_from(overlapping_scopes)
                .ok()
                .map(|overlapping_scopes| {
                    (
                        holder,
                        ReservationConflict::for_overlap(
                            holder,
                            OverlapScopeRevision::from(held_scopes),
                            overlapping_scopes.minimal_antichain(path_case),
                            observed_at,
                        ),
                    )
                })
        })
        .collect()
}

impl IncursionIncident {
    /// Return the incident's durable identity.
    pub(crate) const fn id(&self) -> IncursionIncidentId { self.id }

    /// Return the reservation whose worktree entered foreign scopes.
    pub(crate) const fn reservation_id(&self) -> ReservationId { self.reservation_id }

    /// Borrow the repository paths entered by this incident, each with its holders.
    pub(crate) const fn blocked_paths(&self) -> &BlockedIncursionPathSet { &self.blocked_paths }

    /// Return the incident's current replayed disposition.
    pub(crate) const fn status(&self) -> &IncursionIncidentStatus { &self.status }
}

/// The authorization of scopes that earlier answers cover.
fn existing_answers_authorization(overlaps: Vec<AuthorizedOverlap>) -> ConflictAuthorization {
    AuthorizedOverlapSet::try_from(overlaps).map_or(ConflictAuthorization::NoConflict, |overlaps| {
        ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps }
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use serde_json::Error;
    use serde_json::Value;
    use serde_json::json;

    use super::AuthorizedEditingIdentity;
    use super::DriftBlockingCoverage;
    use super::DriftCoverageProbe;
    use super::EditBlockingStatus;
    use super::IncursionIncident;
    use super::IncursionIncidentStatus;
    use super::IncursionObservation;
    use super::IntegrationEvidenceStatus;
    use super::KeyedConflictProtection;
    use super::ProtectedConflictHolder;
    use super::ProtectedReservationTip;
    use super::Reservation;
    use super::ReservationConflict;
    use super::ReservationReplayError;
    use super::RetainedReservationSet;
    use super::WidenScopeBinding;
    use super::WorktreeOccupancy;
    use super::conflicts_overlapping_holders;
    use super::conflicts_overlapping_holders_by_scan;
    use crate::answer::AuthorizedOverlap;
    use crate::answer::AuthorizedOverlapSet;
    use crate::answer::ClaimSequenceBinding;
    use crate::answer::ConflictAuthorization;
    use crate::answer::OverlapAuthorizationReason;
    use crate::answer::OverlapScopeRevision;
    use crate::answer::SequencedHolder;
    use crate::coordination_identity::CoordinationIdentityProvenance;
    use crate::coordination_identity::PresentedCoordinationRun;
    use crate::ids::CoordinationRunId;
    use crate::ids::EdgeId;
    use crate::ids::GitObjectId;
    use crate::ids::InvalidReservationScopePath;
    use crate::ids::ProjectionGeneration;
    use crate::ids::RecordedAt;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;
    use crate::ids::WorktreeId;
    use crate::ledger::BlockedIncursionPath;
    use crate::ledger::BlockedIncursionPathSet;
    use crate::ledger::ForeignReservationIdSet;
    use crate::ledger::IncursionCoverageEvidence;
    use crate::ledger::IncursionIncidentId;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::JournalEvent;
    use crate::ledger::JournalOperation;
    use crate::ledger::OrderingDirection;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeAdditionSet;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ScopeKind;
    use crate::reservation::IntegrationWitness;
    use crate::reservation::RecordedTarget;
    use crate::reservation::SuccessorScopedPatchEquivalenceVerdict as Verdict;
    use crate::reservation::SuccessorScopedPatchTargetVerdictAvailability as Availability;
    use crate::reservation::record::ReservationEvidenceState;
    use crate::reservation::scoped_patch_evaluation::DurableScopedPatchComparison;
    use crate::reservation::scoped_patch_evaluation::ScopedPatchEvaluationPriority;
    use crate::reservation::scoped_patch_evaluation::ScopedPatchTargetVerdictAvailability;
    use crate::scope::PathCase;

    const FOREIGN_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a22";
    const INCIDENT_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a23";
    const SECOND_FOREIGN_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a24";
    const SECOND_INCIDENT_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a25";
    const SIBLING_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a26";
    const OTHER_WORKTREE_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a27";
    const OTHER_RUN_RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a28";
    const PROTECTED_TIP: &str = "2222222222222222222222222222222222222222";
    const REPLACEMENT_TIP: &str = "3333333333333333333333333333333333333333";
    const SECOND_REPLACEMENT_TIP: &str = "6666666666666666666666666666666666666666";
    const RESERVATION_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f";
    const SECOND_RUN_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a20";
    const SECOND_TRUNK_OID: &str = "4444444444444444444444444444444444444444";
    const THIRD_TRUNK_OID: &str = "5555555555555555555555555555555555555555";
    const TRUNK_OID: &str = "1111111111111111111111111111111111111111";
    const WORKTREE_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d";
    const SECOND_WORKTREE_ID: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a21";

    #[test]
    fn target_of_resolves_recorded_unrecorded_and_unknown() -> Result<(), Box<dyn std::error::Error>>
    {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let trunk =
            IntegrationTarget::from_branch_argument("main").map_err(std::io::Error::other)?;
        let integration = IntegrationTarget::from_branch_argument("integration")
            .map_err(std::io::Error::other)?;
        let claim = claim_event("presented")?;
        let legacy = RetainedReservationSet::replay(std::slice::from_ref(&claim))?;
        assert_eq!(legacy.target_of(reservation_id, &trunk)?, trunk.clone());
        assert!(legacy.target_of(ReservationId::new(), &trunk).is_err());
        let retarget = journal_event(
            2,
            &json!({
                "op": "retarget", "reservation_id": RESERVATION_ID,
                "target": "refs/heads/integration", "source": "claim_argument",
                "target_commit": SECOND_TRUNK_OID
            }),
        )?;
        let recorded = RetainedReservationSet::replay(&[claim, retarget])?;
        assert_eq!(recorded.target_of(reservation_id, &trunk)?, integration);
        Ok(())
    }

    #[test]
    fn legacy_target_is_pinned_once_and_retarget_reanchors_active_comparison()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let main =
            IntegrationTarget::from_branch_argument("main").map_err(std::io::Error::other)?;
        let integration = IntegrationTarget::from_branch_argument("integration")
            .map_err(std::io::Error::other)?;
        let claim = claim_event("presented")?;
        let legacy = RetainedReservationSet::replay(std::slice::from_ref(&claim))?;
        assert!(legacy.has_unrecorded_targets());
        assert!(matches!(
            legacy.reservation(reservation_id)?.target(),
            RecordedTarget::Unrecorded
        ));
        let pin = journal_event(
            2,
            &json!({"op": "unrecorded_targets_pinned", "target": "refs/heads/main"}),
        )?;
        let pinned = RetainedReservationSet::replay(&[claim.clone(), pin.clone()])?;
        assert!(!pinned.has_unrecorded_targets());
        assert!(
            matches!(pinned.reservation(reservation_id)?.target(), RecordedTarget::Recorded { target, .. } if target == &main)
        );
        let retarget = journal_event(
            3,
            &json!({"op": "retarget", "reservation_id": RESERVATION_ID, "target": "refs/heads/integration", "source": "claim_argument", "target_commit": SECOND_TRUNK_OID}),
        )?;
        let replaced = RetainedReservationSet::replay(&[claim, pin, retarget])?;
        assert!(
            matches!(replaced.reservation(reservation_id)?.target(), RecordedTarget::Recorded { target, .. } if target == &integration)
        );
        assert_eq!(
            replaced.reservation(reservation_id)?.comparison_snapshot(),
            &super::IntegrationTrunkSnapshot::AtClaim(
                crate::ledger::TrunkObservationAtClaim::Resolved(SECOND_TRUNK_OID.parse()?)
            )
        );
        assert!(matches!(
            replaced.reservation(reservation_id)?.target(),
            RecordedTarget::Recorded { .. }
        ));
        assert_ne!(
            pinned
                .reservation(reservation_id)?
                .integration_proof_subject_revision(),
            replaced
                .reservation(reservation_id)?
                .integration_proof_subject_revision()
        );
        Ok(())
    }

    #[test]
    fn released_reservation_rejects_retarget() -> Result<(), Box<dyn std::error::Error>> {
        let events = lifecycle_events()?;
        let retarget = journal_event(
            7,
            &json!({"op": "retarget", "reservation_id": RESERVATION_ID, "target": "refs/heads/integration", "source": "claim_argument", "target_commit": SECOND_TRUNK_OID}),
        )?;
        let mut released = events[..4].to_vec();
        released.push(retarget);
        assert!(
            matches!(RetainedReservationSet::replay(&released), Err(super::ReservationReplayError::RetargetRequiresUnreleased(id)) if id == RESERVATION_ID.parse()?)
        );
        Ok(())
    }

    #[test]
    fn checkpointed_retarget_resets_evidence_and_comparison_revision()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, checkpoint, integrated, ..] = lifecycle_events()?;
        let before = RetainedReservationSet::replay(&[
            claim.clone(),
            checkpoint.clone(),
            integrated.clone(),
        ])?;
        assert!(matches!(
            before.reservation(reservation_id)?.evidence_state()?,
            ReservationEvidenceState::Outstanding {
                integration_status: IntegrationEvidenceStatus::Integrated { .. },
                ..
            }
        ));
        let retarget = journal_event(
            4,
            &json!({"op": "retarget", "reservation_id": RESERVATION_ID, "target": "refs/heads/integration", "source": "claim_argument", "target_commit": SECOND_TRUNK_OID}),
        )?;
        let after = RetainedReservationSet::replay(&[claim, checkpoint, integrated, retarget])?;
        assert_eq!(
            after.reservation(reservation_id)?.comparison_snapshot(),
            &super::IntegrationTrunkSnapshot::AtCheckpoint(SECOND_TRUNK_OID.parse()?)
        );
        assert!(matches!(
            after.reservation(reservation_id)?.evidence_state()?,
            ReservationEvidenceState::Outstanding {
                integration_status: IntegrationEvidenceStatus::NotIntegrated,
                ..
            }
        ));
        assert_ne!(
            before
                .reservation(reservation_id)?
                .integration_proof_subject_revision(),
            after
                .reservation(reservation_id)?
                .integration_proof_subject_revision()
        );
        Ok(())
    }

    #[test]
    fn checkpoint_free_replay_keeps_journaled_head_after_extent_changes()
    -> Result<(), Box<dyn std::error::Error>> {
        let observation = |head: &str| {
            json!({
                "op": "merge_extent_observed", "reservation_id": RESERVATION_ID,
                "extent": {"status": "empty", "key": {
                    "trunk": TRUNK_OID, "head": head,
                    "working_tree": {"tracked_paths": [], "untracked_paths": []},
                }},
                "run_status": "ended",
            })
        };
        let events = [
            claim_event("presented")?,
            journal_event(2, &observation(PROTECTED_TIP))?,
            journal_event(
                3,
                &json!({
                    "op": "integrate_absent_holder", "reservation_id": RESERVATION_ID,
                    "evidence": {
                        "work_head": PROTECTED_TIP, "target": TRUNK_OID,
                        "reason": "holder_absent_and_head_integrated",
                    },
                }),
            )?,
            journal_event(4, &observation(SECOND_TRUNK_OID))?,
        ];
        let replayed = RetainedReservationSet::replay(&events)?;
        let reservation = replayed.reservation(RESERVATION_ID.parse()?)?;
        let changed_head = SECOND_TRUNK_OID.parse::<GitObjectId>()?;
        assert!(matches!(
            reservation.recorded_work_head(),
            super::RecordedWorkHead::Clean(head) if *head == changed_head
        ));
        let ReservationEvidenceState::IntegrationVerifiedWithoutCheckpoint { integration, .. } =
            reservation.evidence_state()?
        else {
            return Err("replay should retain the checkpoint-free integration".into());
        };
        assert_eq!(integration.work_head, PROTECTED_TIP.parse::<GitObjectId>()?);
        assert_eq!(
            integration.target.as_ref(),
            &TRUNK_OID.parse::<GitObjectId>()?
        );
        Ok(())
    }

    /// A program from before `left_branch` records the commit of the holder and never reads the
    /// field. Both versions must replay the record of the other.
    #[test]
    fn an_integration_record_replays_when_all_the_work_is_on_the_left_branch()
    -> Result<(), Box<dyn std::error::Error>> {
        let scopes = json!([{"kind": "file", "path": "src/lib.rs"}]);
        let events = [
            claim_event("presented")?,
            journal_event(
                2,
                &json!({
                    "op": "merge_extent_observed", "reservation_id": RESERVATION_ID,
                    "extent": {"status": "protected", "scopes": scopes, "key": {
                        "trunk": TRUNK_OID, "head": SECOND_TRUNK_OID,
                        "working_tree": {"tracked_paths": [], "untracked_paths": []},
                        "left_branch": {"tip": PROTECTED_TIP, "scopes": scopes},
                    }},
                    "run_status": "editing",
                }),
            )?,
            journal_event(
                3,
                &json!({
                    "op": "integrate_absent_holder", "reservation_id": RESERVATION_ID,
                    "evidence": {
                        "work_head": SECOND_TRUNK_OID, "target": TRUNK_OID,
                        "reason": "holder_absent_and_head_integrated",
                    },
                }),
            )?,
        ];
        RetainedReservationSet::replay(&events)?;
        Ok(())
    }

    fn integration_events_with_kept_work(
        work_head: &str,
        untracked_paths: &[&str],
    ) -> Result<[JournalEvent; 3], Error> {
        let scopes = json!([{"kind": "file", "path": "src/lib.rs"}]);
        Ok([
            claim_event("presented")?,
            journal_event(
                2,
                &json!({
                    "op": "merge_extent_observed", "reservation_id": RESERVATION_ID,
                    "extent": {
                        "status": "unavailable", "failure": "missing upstream",
                        "retained_evidence": {
                            "status": "protected", "scopes": scopes, "kept": scopes,
                            "key": {
                                "trunk": TRUNK_OID, "head": PROTECTED_TIP,
                                "working_tree": {"tracked_paths": [], "untracked_paths": untracked_paths},
                            },
                        },
                    },
                    "run_status": "editing",
                }),
            )?,
            journal_event(
                3,
                &json!({
                    "op": "integrate_absent_holder", "reservation_id": RESERVATION_ID,
                    "evidence": {
                        "work_head": work_head, "target": TRUNK_OID,
                        "reason": "holder_absent_and_head_integrated",
                    },
                }),
            )?,
        ])
    }

    #[test]
    fn an_older_integration_record_replays_with_kept_work() -> Result<(), Box<dyn std::error::Error>>
    {
        let events = integration_events_with_kept_work(PROTECTED_TIP, &[])?;
        RetainedReservationSet::replay(&events)?;
        Ok(())
    }

    #[test]
    fn kept_work_prevents_live_verification_of_a_clean_head()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = integration_events_with_kept_work(PROTECTED_TIP, &[])?;
        let replayed = RetainedReservationSet::replay(&events[..2])?;
        let reservation = replayed.reservation(RESERVATION_ID.parse()?)?;
        assert!(matches!(
            reservation.recorded_work_head(),
            super::RecordedWorkHead::Unverified
        ));
        Ok(())
    }

    #[test]
    fn replay_rejects_a_different_head_with_kept_work() -> Result<(), Box<dyn std::error::Error>> {
        let events = integration_events_with_kept_work(SECOND_TRUNK_OID, &[])?;
        assert!(matches!(
            RetainedReservationSet::replay(&events),
            Err(ReservationReplayError::IntegratedReleaseWithoutEvidence(id)) if id == RESERVATION_ID.parse()?
        ));
        Ok(())
    }

    #[test]
    fn replay_rejects_a_pending_path_with_kept_work() -> Result<(), Box<dyn std::error::Error>> {
        let events = integration_events_with_kept_work(PROTECTED_TIP, &["src/lib.rs"])?;
        assert!(matches!(
            RetainedReservationSet::replay(&events),
            Err(ReservationReplayError::IntegratedReleaseWithoutEvidence(id)) if id == RESERVATION_ID.parse()?
        ));
        Ok(())
    }

    fn assert_release_activity(kind: &str) -> Result<(), Box<dyn std::error::Error>> {
        let claim = claim_event("presented")?;
        let release = journal_event(
            2,
            &json!({
                "op": "release",
                "at": "2026-08-25T12:00:00.000Z",
                "reservation_id": RESERVATION_ID,
                "disposition": {"kind": kind, "evidence": "review complete"},
                "source": "command",
            }),
        )?;
        let released_at = release.recorded_at().clone();
        let reservations = RetainedReservationSet::replay(&[claim, release])?;
        let reservation = reservations.reservation(RESERVATION_ID.parse()?)?;
        assert_eq!(reservation.last_activity_at, released_at);
        Ok(())
    }

    #[test]
    fn keep_work_records_release_activity() -> Result<(), Box<dyn std::error::Error>> {
        assert_release_activity("kept_on_branch")
    }

    #[test]
    fn abandon_records_release_activity() -> Result<(), Box<dyn std::error::Error>> {
        assert_release_activity("abandoned")
    }

    #[test]
    fn retire_orphan_records_release_activity() -> Result<(), Box<dyn std::error::Error>> {
        assert_release_activity("retired_orphan")
    }

    #[test]
    fn absent_holder_integration_records_release_activity() -> Result<(), Box<dyn std::error::Error>>
    {
        let integration = journal_event(
            2,
            &json!({
                "op": "integrate_absent_holder",
                "at": "2026-08-25T12:00:00.000Z",
                "reservation_id": RESERVATION_ID,
                "evidence": {
                    "work_head": PROTECTED_TIP,
                    "target": PROTECTED_TIP,
                    "reason": "holder_head_integrated",
                },
            }),
        )?;
        let integrated_at = integration.recorded_at().clone();
        let reservations =
            RetainedReservationSet::replay(&[claim_event("presented")?, integration])?;
        let reservation = reservations.reservation(RESERVATION_ID.parse()?)?;
        assert_eq!(reservation.last_activity_at, integrated_at);
        Ok(())
    }

    #[test]
    fn older_settled_checkpoint_keeps_its_saved_activity() -> Result<(), Box<dyn std::error::Error>>
    {
        let claim = claim_event("presented")?;
        let prior_activity = claim.recorded_at().clone();
        let release = journal_event(
            2,
            &json!({
                "op": "release",
                "at": "2026-08-25T12:00:00.000Z",
                "reservation_id": RESERVATION_ID,
                "disposition": {"kind": "kept_on_branch", "evidence": "continue tomorrow"},
            }),
        )?;
        let reservations = RetainedReservationSet::replay(&[claim, release])?;
        let (_, settled) = reservations.checkpoint_parts();
        let mut saved = serde_json::to_value(settled)?;
        // Older writers saved the activity time before release.
        saved[0][1]["last_activity_at"] = json!(prior_activity);
        let restored: Vec<(usize, Reservation)> = serde_json::from_value(saved)?;
        let [(_, reservation)] = restored.as_slice() else {
            return Err("expected one settled reservation".into());
        };
        assert!(reservation.is_terminal());
        assert_eq!(reservation.last_activity_at, prior_activity);
        Ok(())
    }

    #[test]
    fn replay_retains_active_outstanding_released_and_rewritten_states()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [
            claim,
            checkpoint,
            integrated,
            release,
            rewritten,
            resnapshot,
        ] = lifecycle_events()?;

        let active = RetainedReservationSet::replay(std::slice::from_ref(&claim))?;
        assert!(matches!(
            active
                .reservation(reservation_id)
                .and_then(super::Reservation::evidence_state),
            Ok(ReservationEvidenceState::Active { .. })
        ));
        let outstanding = RetainedReservationSet::replay(&[claim.clone(), checkpoint.clone()])?;
        assert!(matches!(
            outstanding
                .reservation(reservation_id)
                .and_then(super::Reservation::evidence_state),
            Ok(ReservationEvidenceState::Outstanding { .. })
        ));
        let released = RetainedReservationSet::replay(&[
            claim.clone(),
            checkpoint.clone(),
            integrated.clone(),
            release.clone(),
        ])?;
        assert!(matches!(
            released
                .reservation(reservation_id)
                .and_then(super::Reservation::evidence_state),
            Ok(ReservationEvidenceState::Released {
                integration_status: IntegrationEvidenceStatus::Integrated { .. },
                ..
            })
        ));
        let lost_evidence = RetainedReservationSet::replay(&[
            claim.clone(),
            checkpoint.clone(),
            integrated.clone(),
            release.clone(),
            rewritten.clone(),
        ])?;
        assert!(matches!(
            lost_evidence
                .reservation(reservation_id)
                .and_then(super::Reservation::evidence_state),
            Ok(ReservationEvidenceState::Released {
                integration_status: IntegrationEvidenceStatus::TrunkRewritten,
                ..
            })
        ));
        assert_eq!(
            lost_evidence
                .reservation(reservation_id)?
                .edit_blocking_status(),
            EditBlockingStatus::Clear
        );
        assert!(
            matches!(
                RetainedReservationSet::replay(&[
                    claim, checkpoint, integrated, release, rewritten, resnapshot,
                ]),
                Err(super::ReservationReplayError::InvalidLifecycleTransition(candidate, _))
                    if candidate == reservation_id
            ),
            "a resnapshot of a released reservation must make the journal unreadable"
        );
        Ok(())
    }

    /// An older version wrote the `checkpoint` and `resnapshot` records without `accepted_files`.
    #[test]
    fn records_without_accepted_files_replay_to_no_accepted_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, checkpoint, .., resnapshot] = lifecycle_events()?;
        let events = [claim, checkpoint, resnapshot];

        for events in [&events[..2], &events[..]] {
            let reservations = RetainedReservationSet::replay(events)?;
            let reservation = reservations.reservation(reservation_id)?;
            assert_eq!(reservation.accepted_file_scopes(), None);
        }
        Ok(())
    }

    #[test]
    fn replay_retains_each_replaced_protected_tip_until_release()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, checkpoint, integrated, release, _, resnapshot] = lifecycle_events()?;
        let mut events = vec![claim, checkpoint, resnapshot.clone(), resnapshot];

        let open = RetainedReservationSet::replay(&events)?;
        events.extend([integrated, release]);
        let released = RetainedReservationSet::replay(&events)?;

        assert_eq!(
            open.reservation(reservation_id)?.replaced_protected_tips(),
            [PROTECTED_TIP.parse::<ProtectedReservationTip>()?]
        );
        assert_eq!(
            released
                .reservation(reservation_id)?
                .replaced_protected_tips(),
            []
        );
        Ok(())
    }

    /// `ProtectedTips::record` compares a tip with `Reservation::phase_start_head`, not with
    /// `Reservation::reanchored_claim_head`. No rebase writes these events today, because the
    /// commit range of an empty checkpoint has no commit to map.
    #[test]
    fn replay_does_not_retain_a_rebased_empty_checkpoint() -> Result<(), Box<dyn std::error::Error>>
    {
        let rewrite_of_active_claim = json!({
            "op": "resnapshot",
            "reservation_id": RESERVATION_ID,
            "snapshot": {"stage": "active", "claim_snapshot": PROTECTED_TIP},
        });
        let empty_checkpoint = json!({
            "op": "checkpoint",
            "reservation_id": RESERVATION_ID,
            "protected_tip": PROTECTED_TIP,
            "trunk_snapshot": TRUNK_OID,
        });
        let rebase = json!({
            "op": "resnapshot",
            "reservation_id": RESERVATION_ID,
            "snapshot": {
                "stage": "outstanding",
                "protected_tip": REPLACEMENT_TIP,
                "trunk_oid": TRUNK_OID,
                "phase_start_head": REPLACEMENT_TIP,
            },
        });
        let second_release = json!({
            "op": "resnapshot",
            "reservation_id": RESERVATION_ID,
            "snapshot": {
                "stage": "outstanding",
                "protected_tip": SECOND_REPLACEMENT_TIP,
                "trunk_oid": TRUNK_OID,
            },
        });
        let events = [
            claim_event("presented")?,
            journal_event(2, &rewrite_of_active_claim)?,
            journal_event(3, &empty_checkpoint)?,
            journal_event(4, &rebase)?,
            journal_event(5, &second_release)?,
        ];

        let reservations = RetainedReservationSet::replay(&events)?;

        assert_eq!(
            reservations
                .reservation(RESERVATION_ID.parse()?)?
                .replaced_protected_tips(),
            []
        );
        Ok(())
    }

    #[test]
    fn replay_ignores_a_journaled_blocking_status_after_release()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [
            claim,
            checkpoint,
            integrated,
            release,
            recorded_blocking_evidence,
            _,
        ] = lifecycle_events()?;

        let retained_reservations = RetainedReservationSet::replay(&[
            claim,
            checkpoint,
            integrated,
            release,
            recorded_blocking_evidence,
        ])?;

        assert_eq!(
            retained_reservations
                .reservation(reservation_id)?
                .edit_blocking_status(),
            EditBlockingStatus::Clear
        );
        Ok(())
    }

    #[test]
    fn replay_rejects_widen_after_release() -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, checkpoint, integrated, release, ..] = lifecycle_events()?;
        let widen = journal_event(
            5,
            &json!({
                "op": "widen",
                "reservation_id": RESERVATION_ID,
                "added_scopes": [{"path": "added.rs", "kind": "file"}],
                "cause": {"kind": "explicit", "reason": "widen after release"},
                "authorization": {"kind": "no_conflict"},
                "edit_blocking_status": "blocking"
            }),
        )?;

        let Err(error) =
            RetainedReservationSet::replay(&[claim, checkpoint, integrated, release, widen])
        else {
            return Err(
                std::io::Error::other("release followed by widen should be rejected").into(),
            );
        };
        assert!(matches!(
            error,
            super::ReservationReplayError::WidenRequiresUnreleased(candidate)
                if candidate == reservation_id
        ));
        Ok(())
    }

    #[test]
    fn widening_outstanding_scopes_invalidates_scoped_patch_integration_evidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, checkpoint, ..] = lifecycle_events()?;
        let integrated = journal_event(
            3,
            &json!({
                "op": "evidence_revalidated",
                "reservation_id": RESERVATION_ID,
                "status": {
                    "status": "integrated",
                    "trunk_oid": TRUNK_OID,
                    "proof": "scoped_patch_equivalent"
                },
                "edit_blocking_status": "clear"
            }),
        )?;
        let widen = journal_event(
            4,
            &json!({
                "op": "widen",
                "reservation_id": RESERVATION_ID,
                "added_scopes": [{"path": "added.rs", "kind": "file"}],
                "cause": {"kind": "explicit", "reason": "reviewed scope expansion"},
                "authorization": {"kind": "no_conflict"},
                "edit_blocking_status": "clear"
            }),
        )?;

        let retained_reservations =
            RetainedReservationSet::replay(&[claim, checkpoint, integrated, widen])?;
        let reservation = retained_reservations.reservation(reservation_id)?;

        assert!(matches!(
            reservation.evidence_state(),
            Ok(ReservationEvidenceState::Outstanding {
                integration_status: IntegrationEvidenceStatus::NotIntegrated,
                ..
            })
        ));
        assert_eq!(
            reservation.edit_blocking_status(),
            EditBlockingStatus::Blocking
        );
        assert!(
            reservation
                .scopes()
                .as_slice()
                .iter()
                .any(|scope| scope.path.to_string() == "added.rs")
        );
        Ok(())
    }

    #[test]
    fn replay_retains_positive_and_negative_scoped_patch_verdicts()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let target = TRUNK_OID.parse::<GitObjectId>()?;
        let [claim, checkpoint, ..] = lifecycle_events()?;

        for (verdict_name, expected) in [
            ("integrated", DurableScopedPatchComparison::Equivalent),
            ("not_integrated", DurableScopedPatchComparison::Different),
            ("trunk_rewritten", DurableScopedPatchComparison::Different),
        ] {
            let checked = scoped_patch_equivalence_checked(3, 1, verdict_name)?;
            let reservations =
                RetainedReservationSet::replay(&[claim.clone(), checkpoint.clone(), checked])?;
            let reservation = reservations.reservation(reservation_id)?;

            assert_eq!(
                reservation
                    .retained_scoped_patch_target_verdicts()
                    .lookup(reservation.integration_proof_subject_revision(), &target,),
                ScopedPatchTargetVerdictAvailability::Hit {
                    comparison: expected,
                    witness:    IntegrationWitness::EvaluatedTrunk,
                }
            );
        }
        assert_verdict_version_precedence()?;
        Ok(())
    }

    /// Exercise both verdict domains with conflicting versions in either journal order.
    fn assert_verdict_version_precedence() -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let target = TRUNK_OID.parse::<GitObjectId>()?;
        let [claim, checkpoint, ..] = lifecycle_events()?;
        for domain in [VerdictDomain::Target, VerdictDomain::Successor] {
            for current_comparison in [
                DurableScopedPatchComparison::Different,
                DurableScopedPatchComparison::Equivalent,
            ] {
                let legacy_comparison = match current_comparison {
                    DurableScopedPatchComparison::Equivalent => {
                        DurableScopedPatchComparison::Different
                    },
                    DurableScopedPatchComparison::Different => {
                        DurableScopedPatchComparison::Equivalent
                    },
                };
                let mut current = versioned_verdict_operation(domain, current_comparison);
                current["evaluator_version"] = json!("historical_candidate");
                current["position_rules"] = json!("shared_history");
                let legacy = versioned_verdict_operation(domain, legacy_comparison);
                let decoded: JournalOperation = serde_json::from_value(legacy.clone())?;
                assert!(
                    serde_json::to_value(&decoded)?
                        .get("evaluator_version")
                        .is_none()
                );
                let legacy_only = RetainedReservationSet::replay(&[
                    claim.clone(),
                    checkpoint.clone(),
                    journal_event(3, &legacy)?,
                ])?;
                assert_versioned_verdict_lookup(
                    legacy_only.reservation(reservation_id)?,
                    &target,
                    domain,
                    match legacy_comparison {
                        DurableScopedPatchComparison::Different => None,
                        DurableScopedPatchComparison::Equivalent => {
                            Some(DurableScopedPatchComparison::Equivalent)
                        },
                    },
                );
                for current_first in [false, true] {
                    let (first, second) = if current_first {
                        (&current, &legacy)
                    } else {
                        (&legacy, &current)
                    };
                    let retained = RetainedReservationSet::replay(&[
                        claim.clone(),
                        checkpoint.clone(),
                        journal_event(3, first)?,
                        journal_event(4, second)?,
                    ])?;
                    assert_versioned_verdict_lookup(
                        retained.reservation(reservation_id)?,
                        &target,
                        domain,
                        Some(current_comparison),
                    );
                }
            }
        }
        Ok(())
    }

    /// The retained verdict cache a legacy wire operation lands in.
    #[derive(Clone, Copy)]
    enum VerdictDomain {
        Target,
        Successor,
    }

    /// Construct a legacy wire operation for either retained verdict domain.
    fn versioned_verdict_operation(
        domain: VerdictDomain,
        comparison: DurableScopedPatchComparison,
    ) -> Value {
        let equivalent = comparison == DurableScopedPatchComparison::Equivalent;
        match domain {
            VerdictDomain::Successor => {
                json!({"op": "successor_scoped_patch_equivalence_checked",
                    "predecessor_reservation_id": RESERVATION_ID, "subject": 1,
                    "successor_head": TRUNK_OID,
                    "verdict": if equivalent { "equivalent" } else { "different" }})
            },
            VerdictDomain::Target => {
                json!({"op": "scoped_patch_equivalence_checked",
                    "reservation_id": RESERVATION_ID, "subject": 1, "target": TRUNK_OID,
                    "verdict": if equivalent { "integrated" } else { "not_integrated" }})
            },
        }
    }

    /// Check a cache hit or retry without reaching into retained storage.
    fn assert_versioned_verdict_lookup(
        reservation: &crate::reservation::Reservation,
        target: &GitObjectId,
        domain: VerdictDomain,
        expected: Option<DurableScopedPatchComparison>,
    ) {
        let subject = reservation.integration_proof_subject_revision();
        match domain {
            VerdictDomain::Successor => {
                let actual = reservation
                    .retained_successor_scoped_patch_target_verdicts()
                    .lookup(subject, target);
                let expected = match expected {
                    Some(DurableScopedPatchComparison::Equivalent) => {
                        Availability::Hit(Verdict::Equivalent)
                    },
                    Some(DurableScopedPatchComparison::Different) => {
                        Availability::Hit(Verdict::Different)
                    },
                    None => Availability::Miss,
                };
                assert_eq!(actual, expected);
            },
            VerdictDomain::Target => {
                let actual = reservation
                    .retained_scoped_patch_target_verdicts()
                    .lookup(subject, target);
                let expected =
                    expected.map_or(ScopedPatchTargetVerdictAvailability::Miss, |comparison| {
                        ScopedPatchTargetVerdictAvailability::Hit {
                            comparison,
                            witness: IntegrationWitness::EvaluatedTrunk,
                        }
                    });
                assert_eq!(actual, expected);
            },
        }
    }

    /// Earlier programs wrote the comparison of a successor after a release in the same pass.
    #[test]
    fn a_successor_comparison_after_a_release_without_revalidation_changes_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        for disposition in [
            json!({"kind": "unchanged_scopes", "evidence": {"target_commit": TRUNK_OID}}),
            json!({"kind": "abandoned", "evidence": "the work is not needed"}),
            json!({"kind": "retired_orphan", "evidence": "the worktree is gone"}),
            json!({"kind": "kept_on_branch", "evidence": "continue tomorrow"}),
        ] {
            assert_successor_comparison_changes_nothing_after(&disposition)?;
        }
        Ok(())
    }

    fn assert_successor_comparison_changes_nothing_after(
        disposition: &Value,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, checkpoint, ..] = lifecycle_events()?;
        let release = journal_event(
            3,
            &json!({"op": "release", "reservation_id": RESERVATION_ID,
                "disposition": disposition}),
        )?;
        let released = [claim, checkpoint, release];
        let expected = RetainedReservationSet::replay(&released)?;
        let checked = versioned_verdict_operation(
            VerdictDomain::Successor,
            DurableScopedPatchComparison::Different,
        );
        let attempted = json!({"op": "successor_scoped_patch_comparison_attempted",
            "predecessor_reservation_id": RESERVATION_ID, "subject": 1,
            "successor_head": TRUNK_OID});
        for mut comparison in [checked, attempted] {
            let replay = |comparison: &Value| -> Result<_, Box<dyn std::error::Error>> {
                let mut events = released.to_vec();
                events.push(journal_event(4, comparison)?);
                Ok(RetainedReservationSet::replay(&events))
            };
            assert_eq!(
                replay(&comparison)??.reservation(reservation_id)?,
                expected.reservation(reservation_id)?,
                "{disposition}: {comparison}"
            );
            comparison["subject"] = json!(2);
            assert!(
                matches!(
                    replay(&comparison)?,
                    Err(ReservationReplayError::DecisionHasNoGitEvidence(id))
                        if id == reservation_id
                ),
                "a different proof subject stays an error: {disposition}: {comparison}"
            );
        }
        Ok(())
    }

    #[test]
    fn replay_preserves_historical_witness_and_resolves_legacy_witness_to_target()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let target = TRUNK_OID.parse::<GitObjectId>()?;
        let historical_witness = SECOND_TRUNK_OID.parse()?;
        let [claim, checkpoint, ..] = lifecycle_events()?;

        for (wire_witness, expected_witness) in [
            (
                Some(json!({"kind": "historical", "commit": SECOND_TRUNK_OID})),
                IntegrationWitness::Historical(historical_witness),
            ),
            (None, IntegrationWitness::EvaluatedTrunk),
        ] {
            let mut operation = json!({
                "op": "scoped_patch_equivalence_checked",
                "reservation_id": RESERVATION_ID,
                "subject": 1,
                "target": TRUNK_OID,
                "verdict": "integrated"
            });
            if let Some(witness) = wire_witness {
                operation["witness"] = witness;
            }
            let checked = journal_event(3, &operation)?;
            let reservations =
                RetainedReservationSet::replay(&[claim.clone(), checkpoint.clone(), checked])?;
            let reservation = reservations.reservation(reservation_id)?;
            let lookup = reservation
                .retained_scoped_patch_target_verdicts()
                .lookup(reservation.integration_proof_subject_revision(), &target);
            assert_eq!(
                lookup,
                ScopedPatchTargetVerdictAvailability::Hit {
                    comparison: DurableScopedPatchComparison::Equivalent,
                    witness:    expected_witness.clone(),
                }
            );
            let ScopedPatchTargetVerdictAvailability::Hit { witness, .. } = lookup else {
                return Err("replayed verdict must remain available".into());
            };
            let expected_commit = match expected_witness {
                IntegrationWitness::EvaluatedTrunk => &target,
                IntegrationWitness::Historical(ref commit) => commit.as_ref(),
            };
            assert_eq!(witness.resolve(&target).as_ref(), expected_commit);
            assert_eq!(
                reservation.scoped_patch_evaluation_priority(&target),
                ScopedPatchEvaluationPriority::LastAttemptedAt(ProjectionGeneration::from(3))
            );
            assert!(matches!(
                reservation.evidence_state()?,
                ReservationEvidenceState::Outstanding {
                    integration_status: IntegrationEvidenceStatus::NotIntegrated,
                    ..
                }
            ));
        }
        Ok(())
    }

    #[test]
    fn retained_scoped_patch_verdicts_keep_two_targets_and_evict_the_oldest()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let first_target = TRUNK_OID.parse::<GitObjectId>()?;
        let second_target = SECOND_TRUNK_OID.parse::<GitObjectId>()?;
        let third_target = THIRD_TRUNK_OID.parse::<GitObjectId>()?;
        let [claim, checkpoint, ..] = lifecycle_events()?;
        let first = scoped_patch_equivalence_checked_at(3, TRUNK_OID, "integrated")?;
        let second = scoped_patch_equivalence_checked_at(4, SECOND_TRUNK_OID, "not_integrated")?;
        let first_two = RetainedReservationSet::replay(&[
            claim.clone(),
            checkpoint.clone(),
            first.clone(),
            second.clone(),
        ])?;
        let reservation = first_two.reservation(reservation_id)?;

        assert_eq!(
            reservation.retained_scoped_patch_target_verdicts().lookup(
                reservation.integration_proof_subject_revision(),
                &first_target
            ),
            ScopedPatchTargetVerdictAvailability::Hit {
                comparison: DurableScopedPatchComparison::Equivalent,
                witness:    IntegrationWitness::EvaluatedTrunk,
            }
        );
        assert_eq!(
            reservation.retained_scoped_patch_target_verdicts().lookup(
                reservation.integration_proof_subject_revision(),
                &second_target,
            ),
            ScopedPatchTargetVerdictAvailability::Hit {
                comparison: DurableScopedPatchComparison::Different,
                witness:    IntegrationWitness::EvaluatedTrunk,
            }
        );

        let third = scoped_patch_equivalence_checked_at(5, THIRD_TRUNK_OID, "integrated")?;
        let retained = RetainedReservationSet::replay(&[claim, checkpoint, first, second, third])?;
        let reservation = retained.reservation(reservation_id)?;

        assert_no_retained_scoped_patch_target_verdict(reservation, &first_target);
        assert_eq!(
            reservation.retained_scoped_patch_target_verdicts().lookup(
                reservation.integration_proof_subject_revision(),
                &second_target,
            ),
            ScopedPatchTargetVerdictAvailability::Hit {
                comparison: DurableScopedPatchComparison::Different,
                witness:    IntegrationWitness::EvaluatedTrunk,
            }
        );
        assert_eq!(
            reservation.retained_scoped_patch_target_verdicts().lookup(
                reservation.integration_proof_subject_revision(),
                &third_target,
            ),
            ScopedPatchTargetVerdictAvailability::Hit {
                comparison: DurableScopedPatchComparison::Equivalent,
                witness:    IntegrationWitness::EvaluatedTrunk,
            }
        );
        assert_eq!(
            reservation.scoped_patch_evaluation_priority(&first_target),
            ScopedPatchEvaluationPriority::NotAttempted
        );
        assert_eq!(
            reservation.scoped_patch_evaluation_priority(&second_target),
            ScopedPatchEvaluationPriority::LastAttemptedAt(ProjectionGeneration::from(4))
        );
        assert_eq!(
            reservation.scoped_patch_evaluation_priority(&third_target),
            ScopedPatchEvaluationPriority::LastAttemptedAt(ProjectionGeneration::from(5))
        );
        Ok(())
    }

    #[test]
    fn proof_subject_changes_remove_retained_verdicts_after_widen_resnapshot_and_replacement()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let target = TRUNK_OID.parse::<GitObjectId>()?;
        let [claim, checkpoint, integrated, release, ..] = lifecycle_events()?;
        let checked = scoped_patch_equivalence_checked(3, 1, "integrated")?;
        let widen = journal_event(
            4,
            &json!({
                "op": "widen",
                "reservation_id": RESERVATION_ID,
                "added_scopes": [{"path": "added.rs", "kind": "file"}],
                "cause": {"kind": "explicit", "reason": "reviewed scope expansion"},
                "authorization": {"kind": "no_conflict"},
                "edit_blocking_status": "blocking"
            }),
        )?;
        let widened = RetainedReservationSet::replay(&[
            claim.clone(),
            checkpoint.clone(),
            checked.clone(),
            widen,
        ])?;
        assert_no_retained_scoped_patch_target_verdict(
            widened.reservation(reservation_id)?,
            &target,
        );

        let resnapshot = journal_event(
            4,
            &json!({
                "op": "resnapshot",
                "reservation_id": RESERVATION_ID,
                "snapshot": {
                    "stage": "outstanding",
                    "protected_tip": REPLACEMENT_TIP,
                    "trunk_oid": TRUNK_OID
                }
            }),
        )?;
        let resnapshotted = RetainedReservationSet::replay(&[
            claim.clone(),
            checkpoint.clone(),
            checked.clone(),
            resnapshot,
        ])?;
        assert_no_retained_scoped_patch_target_verdict(
            resnapshotted.reservation(reservation_id)?,
            &target,
        );

        assert_eq!(
            resnapshotted
                .reservation(reservation_id)?
                .phase_start_head()
                .as_ref(),
            &target,
        );
        assert_reanchored_verdicts_cleared(&claim, &checkpoint, &checked, reservation_id, &target)?;

        let replacement = journal_event(
            6,
            &json!({
                "op": "replace_release_disposition",
                "reservation_id": RESERVATION_ID,
                "superseded": {"kind": "integrated"},
                "replacement": {
                    "kind": "rewritten_integration",
                    "evidence": REPLACEMENT_TIP
                }
            }),
        )?;
        let replaced = RetainedReservationSet::replay(&[
            claim,
            checkpoint,
            integrated,
            release,
            checked,
            replacement,
        ])?;
        assert_no_retained_scoped_patch_target_verdict(
            replaced.reservation(reservation_id)?,
            &target,
        );
        Ok(())
    }

    /// An explicit baseline replacement invalidates retained comparisons together with the tip.
    fn assert_reanchored_verdicts_cleared(
        claim: &JournalEvent,
        checkpoint: &JournalEvent,
        checked: &JournalEvent,
        reservation_id: ReservationId,
        target: &GitObjectId,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let reanchor = journal_event(
            4,
            &json!({
                "op": "resnapshot",
                "reservation_id": RESERVATION_ID,
                "snapshot": {
                    "stage": "outstanding",
                    "protected_tip": REPLACEMENT_TIP,
                    "trunk_oid": TRUNK_OID,
                    "phase_start_head": SECOND_TRUNK_OID
                }
            }),
        )?;
        let reanchored = RetainedReservationSet::replay(&[
            claim.clone(),
            checkpoint.clone(),
            checked.clone(),
            reanchor,
        ])?;
        let reservation = reanchored.reservation(reservation_id)?;
        assert_eq!(
            reservation.phase_start_head().as_ref(),
            &SECOND_TRUNK_OID.parse::<GitObjectId>()?
        );
        assert_no_retained_scoped_patch_target_verdict(reservation, target);

        Ok(())
    }

    #[test]
    fn replay_preserves_phase_start_and_complete_widened_scope_kinds()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, ..] = lifecycle_events()?;
        let widen = journal_event(
            2,
            &json!({
                "op": "widen",
                "reservation_id": RESERVATION_ID,
                "added_scopes": [
                    {"path": "generated", "kind": "tree"},
                    {"path": "single.txt", "kind": "file"}
                ],
                "cause": {"kind": "explicit", "reason": "reviewed test expansion"},
                "authorization": {"kind": "no_conflict"},
                "edit_blocking_status": "blocking"
            }),
        )?;

        let reservations = RetainedReservationSet::replay(&[claim, widen])?;
        let reservation = reservations.reservation(reservation_id)?;
        assert_eq!(
            reservation.phase_start_head().as_ref().to_string(),
            TRUNK_OID
        );
        let Some(generated) = reservation
            .scopes()
            .as_slice()
            .iter()
            .find(|scope| scope.path.to_string() == "generated")
        else {
            return Err(std::io::Error::other("widened tree should replay").into());
        };
        let Some(single) = reservation
            .scopes()
            .as_slice()
            .iter()
            .find(|scope| scope.path.to_string() == "single.txt")
        else {
            return Err(std::io::Error::other("widened file should replay").into());
        };
        assert_eq!(generated.kind, ScopeKind::Tree);
        assert_eq!(single.kind, ScopeKind::File);
        assert!(generated.contains(
            &crate::ledger::ReservationScope {
                path: "generated/child.rs".parse()?,
                kind: ScopeKind::File,
            },
            PathCase::Sensitive,
        ));
        assert!(!single.contains(
            &crate::ledger::ReservationScope {
                path: "single.txt/child".parse()?,
                kind: ScopeKind::File,
            },
            PathCase::Sensitive,
        ));
        assert_eq!(
            reservation.edit_blocking_status(),
            EditBlockingStatus::Blocking
        );
        Ok(())
    }

    #[test]
    fn first_touch_overlap_indexes_unrelated_scope_paths() -> Result<(), Box<dyn std::error::Error>>
    {
        let reservations =
            RetainedReservationSet::replay(&[claim_event_for(RESERVATION_ID, "presented")?])?;
        let held = ReservationScopeSet::try_from(
            (0..128)
                .map(|index| {
                    Ok(ReservationScope {
                        path: format!("held_{index}/file.rs").parse()?,
                        kind: ScopeKind::File,
                    })
                })
                .collect::<Result<Vec<_>, InvalidReservationScopePath>>()?,
        )?;
        let candidate = ReservationScopeSet::try_from(
            (0..128)
                .map(|index| {
                    Ok(ReservationScope {
                        path: format!("candidate_{index}/file.rs").parse()?,
                        kind: ScopeKind::File,
                    })
                })
                .collect::<Result<Vec<_>, InvalidReservationScopePath>>()?,
        )?;
        let holders = [ProtectedConflictHolder {
            representative: reservations.reservation(RESERVATION_ID.parse()?)?,
            scopes:         held,
        }];
        let work = crate::test_work::WorkCounter::start();
        let conflicts = conflicts_overlapping_holders(
            &holders,
            &candidate,
            PathCase::Sensitive,
            &RecordedAt::now(),
        );
        let counts = work.finish();
        assert_eq!(conflicts, Vec::new());
        assert!(
            counts.scope_comparisons <= 256,
            "unrelated roots must not be compared: {counts:?}"
        );
        Ok(())
    }

    #[test]
    fn keyed_drift_coverage_matches_the_scope_scan() -> Result<(), Box<dyn std::error::Error>> {
        let mut events = Vec::new();
        for (index, id) in [
            RESERVATION_ID,
            FOREIGN_RESERVATION_ID,
            SIBLING_RESERVATION_ID,
        ]
        .iter()
        .enumerate()
        {
            let mut claim = serde_json::to_value(claim_event_for(id, "presented")?)?;
            claim["projection_generation"] = json!(index + 1);
            events.push(serde_json::from_value(claim)?);
        }
        let reservations = RetainedReservationSet::replay(&events)?;
        let held_scopes = [
            test_scope_set(&[
                ("Src", ScopeKind::Tree),
                ("src/lib.rs", ScopeKind::File),
                ("same", ScopeKind::File),
                ("same", ScopeKind::Tree),
                ("same", ScopeKind::File),
                ("İ/leaf", ScopeKind::File),
            ])?,
            test_scope_set(&[
                ("src/lib.rs", ScopeKind::File),
                ("src/deep", ScopeKind::Tree),
                ("src/deep/leaf", ScopeKind::Tree),
                ("other", ScopeKind::File),
                ("same", ScopeKind::Tree),
                ("same", ScopeKind::File),
            ])?,
            test_scope_set(&[("own", ScopeKind::Tree), ("OWN", ScopeKind::File)])?,
        ];
        let candidate_pool = indexed_coverage_candidates()?;
        for path_case in [PathCase::Sensitive, PathCase::Insensitive] {
            let holders = reservations
                .facts
                .reservations
                .iter()
                .zip(&held_scopes)
                .map(|(representative, scopes)| ProtectedConflictHolder {
                    representative,
                    scopes: scopes.clone(),
                })
                .collect::<Vec<_>>();
            let drift_coverage_probe = DriftCoverageProbe {
                standing_holders: vec![KeyedConflictProtection::new(
                    ProtectedConflictHolder {
                        representative: holders[2].representative,
                        scopes:         holders[2].scopes.clone(),
                    },
                    path_case,
                )],
                foreign_holders: holders[..2]
                    .iter()
                    .map(|holder| {
                        KeyedConflictProtection::new(
                            ProtectedConflictHolder {
                                representative: holder.representative,
                                scopes:         holder.scopes.clone(),
                            },
                            path_case,
                        )
                    })
                    .collect(),
                path_case,
                observed_at: RecordedAt::now(),
            };
            for first in candidate_pool.as_slice() {
                assert_indexed_coverage(
                    &drift_coverage_probe,
                    &holders,
                    &ReservationScopeSet::try_from(vec![first.clone()])?,
                );
                for second in candidate_pool.as_slice() {
                    let candidates =
                        ReservationScopeSet::try_from(vec![first.clone(), second.clone()])?;
                    assert_indexed_coverage(&drift_coverage_probe, &holders, &candidates);
                }
            }
            assert_indexed_coverage(&drift_coverage_probe, &holders, &candidate_pool);
        }
        Ok(())
    }

    fn indexed_coverage_candidates() -> Result<ReservationScopeSet, Box<dyn std::error::Error>> {
        test_scope_set(&[
            ("src", ScopeKind::File),
            ("src", ScopeKind::Tree),
            ("SRC", ScopeKind::Tree),
            ("Src/lib.rs", ScopeKind::File),
            ("src/lib.rs", ScopeKind::Tree),
            ("src/deep/leaf/file", ScopeKind::File),
            ("src/deep", ScopeKind::Tree),
            ("same", ScopeKind::File),
            ("SAME", ScopeKind::Tree),
            ("same/child", ScopeKind::File),
            ("other", ScopeKind::Tree),
            ("other/child", ScopeKind::File),
            ("own/leaf", ScopeKind::File),
            ("OWN", ScopeKind::Tree),
            ("i̇", ScopeKind::Tree),
            ("İ/LEAF", ScopeKind::File),
            ("unclaimed", ScopeKind::Tree),
            ("src-sibling", ScopeKind::File),
        ])
    }

    fn test_scope_set(
        specs: &[(&str, ScopeKind)],
    ) -> Result<ReservationScopeSet, Box<dyn std::error::Error>> {
        let scopes = specs
            .iter()
            .map(|(path, kind)| {
                Ok(ReservationScope {
                    path: path.parse()?,
                    kind: *kind,
                })
            })
            .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
        Ok(ReservationScopeSet::try_from(scopes)?)
    }

    fn assert_indexed_coverage(
        drift_coverage_probe: &DriftCoverageProbe<'_>,
        holders: &[ProtectedConflictHolder<'_>],
        candidate: &ReservationScopeSet,
    ) {
        let standing = conflicts_overlapping_holders_by_scan(
            &holders[2..],
            candidate,
            drift_coverage_probe.path_case,
            &drift_coverage_probe.observed_at,
        );
        let foreign = conflicts_overlapping_holders_by_scan(
            &holders[..2],
            candidate,
            drift_coverage_probe.path_case,
            &drift_coverage_probe.observed_at,
        )
        .into_iter()
        .map(|(_, conflict)| conflict)
        .collect::<Vec<_>>();
        match drift_coverage_probe.coverage(candidate) {
            DriftBlockingCoverage::NoForeignStanding => assert_ne!(standing, Vec::new()),
            DriftBlockingCoverage::Unclaimed => assert!(standing.is_empty() && foreign.is_empty()),
            DriftBlockingCoverage::Foreign(actual) => {
                assert_eq!(standing, Vec::new());
                assert_eq!(actual, foreign);
            },
        }
    }

    #[test]
    fn keyed_drift_queries_reuse_thirteen_holders_scope_keys()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservations = thirteen_mixed_scope_holders()?;
        let drift_coverage_probe = reservations.drift_coverage_probe(
            SECOND_WORKTREE_ID.parse()?,
            SECOND_RUN_ID.parse()?,
            PathCase::Insensitive,
        );
        assert_eq!(drift_coverage_probe.foreign_holders.len(), 13);
        assert_eq!(
            drift_coverage_probe
                .foreign_holders
                .iter()
                .map(|held| held.holder.scopes.as_slice().len())
                .sum::<usize>(),
            4732
        );
        let work = crate::test_work::WorkCounter::start();
        for index in 0..100 {
            let path = if index % 2 == 0 {
                format!("mixed/scope-{index:03}")
            } else {
                format!("mixed/scope-{index:03}/child")
            };
            let inside = test_scope_set(&[(&path, ScopeKind::File)])?;
            let DriftBlockingCoverage::Foreign(conflicts) = drift_coverage_probe.coverage(&inside)
            else {
                return Err("an indexed inside path should name all thirteen holders".into());
            };
            assert_eq!(conflicts.len(), 13);
            for (holder_index, conflict) in conflicts.iter().enumerate() {
                assert_eq!(
                    conflict.reservation_id,
                    drift_coverage_probe.foreign_holders[holder_index]
                        .holder
                        .representative
                        .id
                );
                assert_eq!(conflict.overlapping_scopes, inside);
            }
            let outside =
                test_scope_set(&[(&format!("outside/scope-{index:03}"), ScopeKind::Tree)])?;
            assert!(matches!(
                drift_coverage_probe.coverage(&outside),
                DriftBlockingCoverage::Unclaimed
            ));
        }
        let counts = work.finish();
        // 200 candidate keys and at most 1,300 reported overlap keys; held scopes stay indexed.
        assert!(counts.scope_keys <= 1_500, "{counts:?}");
        assert_eq!(counts.scope_comparisons, 0, "{counts:?}");
        Ok(())
    }

    fn thirteen_mixed_scope_holders() -> Result<RetainedReservationSet, Box<dyn std::error::Error>>
    {
        let scopes = (0..364)
            .map(|index| {
                json!({
                    "path": format!("mixed/scope-{index:03}"),
                    "kind": if index % 2 == 0 { "file" } else { "tree" },
                })
            })
            .collect::<Vec<_>>();
        let mut events = Vec::new();
        for index in 0..13 {
            let id = format!("01900a1b-2c3d-7e4f-8a5b-{:012x}", 100 + index);
            let mut claim = serde_json::to_value(claim_event_for(&id, "presented")?)?;
            claim["actor"]["worktree"] =
                json!(format!("01900a1b-2c3d-7e4f-8a5b-{:012x}", 500 + index));
            claim["projection_generation"] = json!(index * 2 + 1);
            events.push(serde_json::from_value(claim)?);
            events.push(journal_event(
                index * 2 + 2,
                &json!({
                    "op": "merge_extent_observed", "reservation_id": id,
                    "extent": { "status": "protected", "key": {
                        "trunk": TRUNK_OID, "head": PROTECTED_TIP,
                        "working_tree": { "tracked_paths": [], "untracked_paths": [] },
                    }, "scopes": scopes }, "run_status": "editing",
                }),
            )?);
        }
        Ok(RetainedReservationSet::replay(&events)?)
    }

    #[test]
    fn drift_queries_reuse_representative_scope_keys() -> Result<(), Box<dyn std::error::Error>> {
        let merge_scopes = (0..364)
            .map(|index| json!({"path": format!("merge/file-{index:03}.rs"), "kind": "file"}))
            .collect::<Vec<_>>();
        let extent = json!({
            "status": "protected",
            "key": {
                "trunk": TRUNK_OID,
                "head": PROTECTED_TIP,
                "working_tree": {"tracked_paths": [], "untracked_paths": []},
            },
            "scopes": merge_scopes,
        });
        let holder_ids = (0..13)
            .map(|index| format!("01900a1b-2c3d-7e4f-8a5b-{:012x}", 100 + index))
            .collect::<Vec<_>>();
        let mut events = Vec::new();
        for (index, holder_id) in holder_ids.iter().enumerate() {
            let generation = u64::try_from(index)? * 2 + 1;
            let mut claim = serde_json::to_value(claim_event_for(holder_id, "presented")?)?;
            claim["projection_generation"] = json!(generation);
            events.push(serde_json::from_value(claim)?);
            events.push(journal_event(
                generation + 1,
                &json!({
                    "op": "merge_extent_observed",
                    "reservation_id": holder_id,
                    "extent": extent,
                    "run_status": "editing",
                }),
            )?);
        }
        let mut subject_claim = serde_json::to_value(claim_event("presented")?)?;
        subject_claim["actor"]["worktree"] = json!(SECOND_WORKTREE_ID);
        subject_claim["actor"]["run"] = json!(SECOND_RUN_ID);
        subject_claim["projection_generation"] = json!(27);
        events.push(serde_json::from_value(subject_claim)?);
        let reservations = RetainedReservationSet::replay(&events)?;
        let subject = reservations.reservation(RESERVATION_ID.parse::<ReservationId>()?)?;
        let drift_coverage_probe = reservations.drift_coverage_probe(
            subject.actor().worktree,
            subject.actor().run,
            PathCase::Sensitive,
        );
        let representative_id = holder_ids[0].parse::<ReservationId>()?;
        let work = crate::test_work::WorkCounter::start();
        for index in 0..100 {
            let inside = serde_json::from_value::<ReservationScopeSet>(json!([
                {"path": format!("merge/file-{index:03}.rs"), "kind": "file"}
            ]))?;
            let DriftBlockingCoverage::Foreign(conflicts) = drift_coverage_probe.coverage(&inside)
            else {
                return Err("an inside path should name the foreign holder".into());
            };
            assert_eq!(conflicts.len(), 1);
            assert_eq!(conflicts[0].reservation_id, representative_id);
            assert_eq!(conflicts[0].overlapping_scopes, inside);

            let outside = serde_json::from_value::<ReservationScopeSet>(json!([
                {"path": format!("outside/file-{index:03}.rs"), "kind": "file"}
            ]))?;
            assert!(matches!(
                drift_coverage_probe.coverage(&outside),
                DriftBlockingCoverage::Unclaimed
            ));
        }
        let counts = work.finish();
        // Shared protection is indexed once, then each candidate and reported overlap once.
        assert!(counts.scope_keys <= 300, "{counts:?}");
        assert_eq!(counts.scope_comparisons, 0, "{counts:?}");
        Ok(())
    }

    /// Drift coverage follows the holder's identity, run included while it is `Active`.
    #[test]
    fn drift_blocking_coverage_treats_another_active_run_in_this_worktree_as_foreign()
    -> Result<(), Box<dyn std::error::Error>> {
        let [claim, ..] = lifecycle_events()?;
        let reservations = RetainedReservationSet::replay(&[claim])?;
        let candidate = serde_json::from_value::<ReservationScopeSet>(json!([
            {"path": "src/lib.rs", "kind": "file"}
        ]))?;
        let holder_run_id = reservations
            .reservation(RESERVATION_ID.parse::<ReservationId>()?)?
            .actor()
            .run;
        let second_run_id = SECOND_RUN_ID.parse::<CoordinationRunId>()?;
        let worktree_id = WORKTREE_ID.parse::<WorktreeId>()?;
        let second_worktree_id = SECOND_WORKTREE_ID.parse::<WorktreeId>()?;

        assert!(matches!(
            reservations.blocking_coverage_for_drift(
                &candidate,
                worktree_id,
                holder_run_id,
                PathCase::Sensitive
            ),
            DriftBlockingCoverage::NoForeignStanding
        ));
        let DriftBlockingCoverage::Foreign(another_run) = reservations.blocking_coverage_for_drift(
            &candidate,
            worktree_id,
            second_run_id,
            PathCase::Sensitive,
        ) else {
            return Err(
                std::io::Error::other("another run in this worktree should be foreign").into(),
            );
        };
        assert_eq!(another_run[0].reservation_id.to_string(), RESERVATION_ID);
        let DriftBlockingCoverage::Foreign(different_worktree) = reservations
            .blocking_coverage_for_drift(
                &candidate,
                second_worktree_id,
                holder_run_id,
                PathCase::Sensitive,
            )
        else {
            return Err(std::io::Error::other("another worktree should be foreign").into());
        };
        assert_eq!(
            different_worktree[0].reservation_id.to_string(),
            RESERVATION_ID
        );
        Ok(())
    }

    /// An `Outstanding` holder never makes its own worktree foreign to a later run.
    ///
    /// The holder has released and is only awaiting integration, so a second run in the same
    /// checkout must be free to claim, edit, and commit over those paths. Blocking here once
    /// made a worktree fight what its previous session left behind.
    #[test]
    fn an_outstanding_holder_never_blocks_another_run_in_its_own_worktree()
    -> Result<(), Box<dyn std::error::Error>> {
        let [claim, checkpoint, ..] = lifecycle_events()?;
        let reservations = RetainedReservationSet::replay(&[claim, checkpoint])?;
        let candidate = serde_json::from_value::<ReservationScopeSet>(json!([
            {"path": "src/lib.rs", "kind": "file"}
        ]))?;
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let second_run_id = SECOND_RUN_ID.parse::<CoordinationRunId>()?;
        let worktree_id = WORKTREE_ID.parse::<WorktreeId>()?;
        assert_eq!(
            reservations
                .reservation(reservation_id)?
                .edit_blocking_status(),
            EditBlockingStatus::Blocking
        );

        assert!(matches!(
            reservations.worktree_occupancy(
                worktree_id,
                PresentedCoordinationRun::from_run_argument(second_run_id)
            ),
            WorktreeOccupancy::NoIncumbent
        ));
        assert!(matches!(
            reservations.blocking_coverage_for_drift(
                &candidate,
                worktree_id,
                second_run_id,
                PathCase::Sensitive
            ),
            DriftBlockingCoverage::Unclaimed
        ));
        assert_eq!(
            reservations.conflicts_for_first_touch(
                &candidate,
                second_run_id,
                worktree_id,
                PathCase::Sensitive,
            ),
            [] as [ReservationConflict; 0]
        );
        Ok(())
    }

    /// The incumbent an occupancy refusal names is the worktree's own active holder.
    #[test]
    fn an_active_holder_is_the_incumbent_only_for_another_run_in_its_worktree()
    -> Result<(), Box<dyn std::error::Error>> {
        let [claim, ..] = lifecycle_events()?;
        let reservations = RetainedReservationSet::replay(&[claim])?;
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let holder_run_id = reservations.reservation(reservation_id)?.actor().run;
        let second_run_id = SECOND_RUN_ID.parse::<CoordinationRunId>()?;
        let worktree_id = WORKTREE_ID.parse::<WorktreeId>()?;
        let second_worktree_id = SECOND_WORKTREE_ID.parse::<WorktreeId>()?;

        let WorktreeOccupancy::Incumbent(incumbent) = reservations.worktree_occupancy(
            worktree_id,
            PresentedCoordinationRun::from_run_argument(second_run_id),
        ) else {
            return Err(std::io::Error::other("the active holder should be the incumbent").into());
        };
        assert_eq!(incumbent.id(), reservation_id);
        assert_eq!(incumbent.actor().run, holder_run_id);
        assert!(matches!(
            reservations.worktree_occupancy(
                worktree_id,
                PresentedCoordinationRun::from_run_argument(holder_run_id)
            ),
            WorktreeOccupancy::NoIncumbent
        ));
        assert!(matches!(
            reservations.worktree_occupancy(
                second_worktree_id,
                PresentedCoordinationRun::from_run_argument(second_run_id)
            ),
            WorktreeOccupancy::NoIncumbent
        ));
        Ok(())
    }

    /// Only a presented incumbent occupies its worktree against a second coordination run.
    ///
    /// `NotPresented` is the post-commit drift holder: claimed under an identity this engine
    /// created because nobody supplied one, and refusing on it locked a checkout out against
    /// its own `--run`. The stored value is asserted alongside the refusal so the record and
    /// the rule cannot drift apart.
    #[test]
    fn only_a_presented_incumbent_occupies_its_worktree_against_another_run()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let second_run_id = SECOND_RUN_ID.parse::<CoordinationRunId>()?;
        let worktree_id = WORKTREE_ID.parse::<WorktreeId>()?;
        let candidate = serde_json::from_value::<ReservationScopeSet>(json!([
            {"path": "src/lib.rs", "kind": "file"}
        ]))?;

        for (recorded, stored, occupies) in [
            ("presented", CoordinationIdentityProvenance::Presented, true),
            (
                "not_presented",
                CoordinationIdentityProvenance::NotPresented,
                false,
            ),
        ] {
            let reservations = RetainedReservationSet::replay(&[claim_event(recorded)?])?;
            let holder = reservations.reservation(reservation_id)?;
            assert_eq!(holder.coordination_identity_provenance, stored);
            assert_eq!(
                holder.edit_blocking_status(),
                EditBlockingStatus::Blocking,
                "provenance decides occupancy, never whether an active holder blocks at all"
            );
            assert_eq!(
                matches!(
                    reservations.worktree_occupancy(
                        worktree_id,
                        PresentedCoordinationRun::from_run_argument(second_run_id)
                    ),
                    WorktreeOccupancy::Incumbent(_)
                ),
                occupies,
                "{stored:?} incumbent occupancy"
            );
            assert_eq!(
                !reservations
                    .conflicts_for_first_touch(
                        &candidate,
                        second_run_id,
                        worktree_id,
                        PathCase::Sensitive,
                    )
                    .is_empty(),
                occupies,
                "{stored:?} incumbent first-touch conflict"
            );
            assert_eq!(
                matches!(
                    reservations.blocking_coverage_for_drift(
                        &candidate,
                        worktree_id,
                        second_run_id,
                        PathCase::Sensitive,
                    ),
                    DriftBlockingCoverage::Foreign(_)
                ),
                occupies,
                "{stored:?} incumbent drift coverage"
            );
        }
        Ok(())
    }

    /// Provenance governs only the worktree the holder sits in; another worktree stays foreign.
    ///
    /// The refusal being relaxed is the same-worktree occupancy rule alone. A holder claimed
    /// under an identity the engine created for itself still protects its own checkout's paths
    /// from every other worktree, which is the coordination the engine exists to provide.
    #[test]
    fn an_unpresented_holder_stays_foreign_to_every_other_worktree()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservations = RetainedReservationSet::replay(&[claim_event("not_presented")?])?;
        let candidate = serde_json::from_value::<ReservationScopeSet>(json!([
            {"path": "src/lib.rs", "kind": "file"}
        ]))?;
        let holder_run_id = reservations
            .reservation(RESERVATION_ID.parse::<ReservationId>()?)?
            .actor()
            .run;
        let second_worktree_id = SECOND_WORKTREE_ID.parse::<WorktreeId>()?;

        let DriftBlockingCoverage::Foreign(conflicts) = reservations.blocking_coverage_for_drift(
            &candidate,
            second_worktree_id,
            holder_run_id,
            PathCase::Sensitive,
        ) else {
            return Err(std::io::Error::other("another worktree should be foreign").into());
        };
        assert_eq!(conflicts[0].reservation_id.to_string(), RESERVATION_ID);
        assert_ne!(
            reservations.conflicts_for_claim(&candidate, second_worktree_id, PathCase::Sensitive),
            [] as [ReservationConflict; 0]
        );
        Ok(())
    }

    #[test]
    fn a_released_reservation_with_lost_evidence_never_blocks_edits()
    -> Result<(), Box<dyn std::error::Error>> {
        let [claim, checkpoint, integrated, release, rewritten, _] = lifecycle_events()?;
        let reservations =
            RetainedReservationSet::replay(&[claim, checkpoint, integrated, release, rewritten])?;
        let candidate = serde_json::from_value::<ReservationScopeSet>(json!([
            {"path": "src/lib.rs", "kind": "file"}
        ]))?;
        let second_run_id = SECOND_RUN_ID.parse::<CoordinationRunId>()?;
        let worktree_id = WORKTREE_ID.parse::<WorktreeId>()?;
        let second_worktree_id = SECOND_WORKTREE_ID.parse::<WorktreeId>()?;
        assert_eq!(
            reservations
                .reservation(RESERVATION_ID.parse::<ReservationId>()?)?
                .edit_blocking_status(),
            EditBlockingStatus::Clear
        );

        assert_eq!(
            reservations.conflicts_for_first_touch(
                &candidate,
                second_run_id,
                worktree_id,
                PathCase::Sensitive,
            ),
            [] as [ReservationConflict; 0]
        );
        assert_eq!(
            reservations.conflicts_for_claim(&candidate, worktree_id, PathCase::Sensitive),
            [] as [ReservationConflict; 0]
        );
        let foreign_first_touch = reservations.conflicts_for_first_touch(
            &candidate,
            second_run_id,
            second_worktree_id,
            PathCase::Sensitive,
        );
        assert_eq!(foreign_first_touch, [] as [ReservationConflict; 0]);
        let foreign_claim =
            reservations.conflicts_for_claim(&candidate, second_worktree_id, PathCase::Sensitive);
        assert_eq!(foreign_claim, [] as [ReservationConflict; 0]);
        Ok(())
    }

    /// An active holder blocks another worktree and another run in its own worktree.
    ///
    /// The run term is confined to `Active` holders, so it never makes a worktree fight
    /// what a previous session left behind --- see
    /// [`an_outstanding_holder_never_blocks_another_run_in_its_own_worktree`]. Recorded
    /// overlap answers still bind the worktree alone, so `identifies_requester` answers
    /// `true` for either run.
    #[test]
    fn an_active_reservation_blocks_another_worktree_and_another_run_in_its_own()
    -> Result<(), Box<dyn std::error::Error>> {
        let [claim, ..] = lifecycle_events()?;
        let reservations = RetainedReservationSet::replay(&[claim])?;
        let candidate = serde_json::from_value::<ReservationScopeSet>(json!([
            {"path": "src/lib.rs", "kind": "file"}
        ]))?;
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let second_run_id = SECOND_RUN_ID.parse::<CoordinationRunId>()?;
        let worktree_id = WORKTREE_ID.parse::<WorktreeId>()?;
        let second_worktree_id = SECOND_WORKTREE_ID.parse::<WorktreeId>()?;
        let active_holder = reservations.reservation(reservation_id)?;
        assert_eq!(
            active_holder.edit_blocking_status(),
            EditBlockingStatus::Blocking
        );
        assert!(
            AuthorizedEditingIdentity::Run {
                coordination_run_id: second_run_id,
                worktree_id,
            }
            .identifies_requester(active_holder)
        );
        assert!(
            AuthorizedEditingIdentity::SessionReservation {
                coordination_run_id: second_run_id,
                reservation_id,
                worktree_id,
            }
            .identifies_requester(active_holder)
        );

        let same_worktree_first_touch = reservations.conflicts_for_first_touch(
            &candidate,
            second_run_id,
            worktree_id,
            PathCase::Sensitive,
        );
        assert_eq!(
            same_worktree_first_touch
                .iter()
                .map(|conflict| conflict.reservation_id)
                .collect::<Vec<_>>(),
            [reservation_id]
        );
        assert_eq!(
            reservations.conflicts_for_claim(&candidate, worktree_id, PathCase::Sensitive),
            [] as [ReservationConflict; 0]
        );
        let foreign_first_touch = reservations.conflicts_for_first_touch(
            &candidate,
            second_run_id,
            second_worktree_id,
            PathCase::Sensitive,
        );
        assert_eq!(
            foreign_first_touch
                .iter()
                .map(|conflict| conflict.reservation_id)
                .collect::<Vec<_>>(),
            [reservation_id]
        );
        let foreign_claim =
            reservations.conflicts_for_claim(&candidate, second_worktree_id, PathCase::Sensitive);
        assert_eq!(
            foreign_claim
                .iter()
                .map(|conflict| conflict.reservation_id)
                .collect::<Vec<_>>(),
            [reservation_id]
        );
        Ok(())
    }

    #[test]
    fn incursion_identity_lookup_matches_the_reservation_scan()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut other_worktree = claim_event_for(OTHER_WORKTREE_RESERVATION_ID, "presented")?;
        other_worktree.actor.worktree = SECOND_WORKTREE_ID.parse()?;
        let mut other_run = claim_event_for(OTHER_RUN_RESERVATION_ID, "presented")?;
        other_run.actor.run = SECOND_RUN_ID.parse()?;
        let mut events = vec![
            claim_event("presented")?,
            claim_event_for(SIBLING_RESERVATION_ID, "presented")?,
            other_worktree,
            other_run,
        ];
        let charged_ids = [
            SIBLING_RESERVATION_ID,
            OTHER_WORKTREE_RESERVATION_ID,
            RESERVATION_ID,
            OTHER_RUN_RESERVATION_ID,
            SIBLING_RESERVATION_ID,
        ];
        let incident_ids = (0..charged_ids.len())
            .map(|index| format!("01900a1b-2c3d-7e4f-8a5b-{:012x}", 500 + index))
            .collect::<Vec<_>>();
        for (index, charged_id) in charged_ids.iter().enumerate() {
            events.push(journal_event(
                u64::try_from(index)? + 5,
                &json!({
                    "op": "incursion", "incident_id": incident_ids[index],
                    "reservation_id": charged_id,
                    "blocked_paths": [{"path": "src/lib.rs", "holders": [FOREIGN_RESERVATION_ID]}],
                }),
            )?);
        }
        let mut reservations = RetainedReservationSet::replay(&events)?;
        // Replay rejects unknown charges; inject one to exercise the filter's exclusion rule.
        let mut unknown = reservations.incursion_incidents[0].clone();
        unknown.id = SECOND_INCIDENT_ID.parse()?;
        unknown.reservation_id = FOREIGN_RESERVATION_ID.parse()?;
        reservations.incursion_incidents.insert(2, unknown);
        for subject in reservations.iter() {
            let actual = reservations
                .incursion_incidents_of_coordination_identity(subject)
                .map(IncursionIncident::id)
                .collect::<Vec<_>>();
            let expected = incursion_incidents_by_reservation_scan(&reservations, subject)
                .map(IncursionIncident::id)
                .collect::<Vec<_>>();
            assert_eq!(actual, expected);
            assert_ne!(actual, Vec::new());
        }
        let same_party = reservations
            .incursion_incidents_of_coordination_identity(
                reservations.reservation(RESERVATION_ID.parse()?)?,
            )
            .map(|incident| incident.id().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            same_party,
            [0, 2, 4].map(|index| incident_ids[index].clone())
        );
        Ok(())
    }

    /// The membership rule as a scan over every reservation, an independent ordering reference.
    fn incursion_incidents_by_reservation_scan<'retained>(
        reservations: &'retained RetainedReservationSet,
        subject: &Reservation,
    ) -> impl Iterator<Item = &'retained IncursionIncident> {
        let (worktree, run) = (subject.actor.worktree, subject.actor.run);
        reservations
            .incursion_incidents
            .iter()
            .filter(move |incident| {
                reservations
                    .reservation(incident.reservation_id)
                    .is_ok_and(|charged| charged.actor.has_coordination_identity(worktree, run))
            })
    }

    #[test]
    fn incursion_observation_scans_reservations_once_for_hundreds_of_incidents()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservations = hundreds_of_incursion_incidents()?;
        assert_eq!(reservations.facts.reservations.len(), 600);
        assert_eq!(reservations.incursion_incidents.len(), 600);
        let entering = &reservations.facts.reservations[0];
        let holders = ForeignReservationIdSet::try_from(vec![FOREIGN_RESERVATION_ID.parse()?])?;
        let observed = BlockedIncursionPathSet::try_from(
            (0..64)
                .map(|index| {
                    Ok(BlockedIncursionPath {
                        path:     format!("entered/file-{:03}.rs", 599 - index).parse()?,
                        holders:  holders.clone(),
                        coverage: IncursionCoverageEvidence::LegacyHolderCoverage,
                    })
                })
                .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?,
        )?;
        let work = crate::test_work::WorkCounter::start();
        let observation = reservations.observe_incursion(entering, &observed);
        let IncursionObservation::AlreadyOutstanding {
            incident_id,
            blocked_paths,
        } = observation
        else {
            return Err("the retained incidents should cover every observed path".into());
        };
        assert_eq!(incident_id, reservations.incursion_incidents[599].id());
        assert_eq!(blocked_paths, observed);
        // The 64 paths share one identity scan across the 600 retained reservations.
        assert_eq!(work.finish().incursion_reservations, 600);
        Ok(())
    }

    fn hundreds_of_incursion_incidents()
    -> Result<RetainedReservationSet, Box<dyn std::error::Error>> {
        let mut events = Vec::new();
        for index in 0..600 {
            let id = format!("01900a1b-2c3d-7e4f-8a5b-{:012x}", 1000 + index);
            let mut claim = serde_json::to_value(claim_event_for(&id, "presented")?)?;
            claim["projection_generation"] = json!(index + 1);
            events.push(serde_json::from_value(claim)?);
        }
        for index in 0..600 {
            events.push(journal_event(
                index + 601,
                &json!({
                    "op": "incursion",
                    "incident_id": format!("01900a1b-2c3d-7e4f-8a5b-{:012x}", 2000 + index),
                    "reservation_id": format!("01900a1b-2c3d-7e4f-8a5b-{:012x}", 1000 + index),
                    "blocked_paths": [{
                        "path": format!("entered/file-{index:03}.rs"),
                        "holders": [FOREIGN_RESERVATION_ID],
                    }],
                }),
            )?);
        }
        Ok(RetainedReservationSet::replay(&events)?)
    }

    #[test]
    fn an_answered_incursion_is_never_raised_again_for_the_same_overlap()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, ..] = lifecycle_events()?;
        let incursion = journal_event(
            2,
            &json!({
                "op": "incursion",
                "incident_id": INCIDENT_ID,
                "reservation_id": RESERVATION_ID,
                "foreign_reservation_ids": [FOREIGN_RESERVATION_ID],
                "paths": ["src/lib.rs"],
            }),
        )?;
        let resolution = journal_event(
            3,
            &json!({"op": "resolve_incursion", "incident_id": INCIDENT_ID}),
        )?;
        let resolving_actor = resolution.actor.clone();

        let outstanding = RetainedReservationSet::replay(&[claim.clone(), incursion.clone()])?;
        let incident = outstanding
            .incursion_incidents()
            .next()
            .ok_or("replay should retain the incursion")?;
        let blocked_paths = incident.blocked_paths().clone();
        assert!(matches!(
            outstanding.observe_incursion(outstanding.reservation(reservation_id)?, &blocked_paths),
            IncursionObservation::AlreadyOutstanding { .. }
        ));

        let answered = RetainedReservationSet::replay(&[claim, incursion, resolution])?;
        let answered_incident =
            answered.incursion_incident(INCIDENT_ID.parse::<IncursionIncidentId>()?)?;
        let IncursionIncidentStatus::Resolved {
            resolving_actor: replayed_resolving_actor,
            ..
        } = answered_incident.status()
        else {
            return Err("the resolution event should answer the incident".into());
        };
        assert_eq!(replayed_resolving_actor, &resolving_actor);
        assert!(
            matches!(
                answered.observe_incursion(answered.reservation(reservation_id)?, &blocked_paths),
                IncursionObservation::AlreadyAnswered
            ),
            "the straying edit stays on disk, so a fresh incident could never be cleared"
        );
        Ok(())
    }

    #[test]
    fn a_working_tree_answer_covers_its_first_commit_but_not_a_further_commit()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, ..] = lifecycle_events()?;
        let incursion = journal_event(
            2,
            &json!({
                "op": "incursion", "incident_id": INCIDENT_ID,
                "reservation_id": RESERVATION_ID,
                "blocked_paths": [{"path": "src/lib.rs", "holders": [FOREIGN_RESERVATION_ID],
                    "coverage": {"kind": "working_tree_writes"}}],
            }),
        )?;
        let resolution = journal_event(
            3,
            &json!({"op": "resolve_incursion", "incident_id": INCIDENT_ID}),
        )?;
        let answered = RetainedReservationSet::replay(&[claim, incursion, resolution])?;
        let incident = answered.incursion_incident(INCIDENT_ID.parse()?)?;
        let mut path = incident.blocked_paths().as_slice()[0].clone();
        let first = "1111111111111111111111111111111111111111".parse::<GitObjectId>()?;
        let second = "2222222222222222222222222222222222222222".parse::<GitObjectId>()?;
        path.coverage = IncursionCoverageEvidence::KnownEnteringCommits {
            commits: vec![first.clone()].try_into()?,
        };
        let first_observation = vec![path.clone()].try_into()?;
        assert!(matches!(
            answered.observe_incursion(answered.reservation(reservation_id)?, &first_observation),
            IncursionObservation::AlreadyAnswered
        ));
        path.coverage = IncursionCoverageEvidence::KnownEnteringCommits {
            commits: vec![first, second].try_into()?,
        };
        let further_observation = vec![path].try_into()?;
        assert!(matches!(
            answered.observe_incursion(answered.reservation(reservation_id)?, &further_observation),
            IncursionObservation::NewlyObserved { .. }
        ));
        Ok(())
    }

    /// An incident charged to one reservation covers every reservation of its run and
    /// worktree, and no other party.
    ///
    /// A run that claimed a sibling in the same worktree after its first reservation entered
    /// a path observes that path again in the sibling's phase range. Keying coverage on the
    /// entering reservation raised it against the sibling as a new incident, both while the
    /// first stood and after it was answered.
    #[test]
    fn an_incursion_covers_same_run_worktree_siblings_and_no_other_party()
    -> Result<(), Box<dyn std::error::Error>> {
        let sibling_id = SIBLING_RESERVATION_ID.parse::<ReservationId>()?;
        let other_worktree_id = OTHER_WORKTREE_RESERVATION_ID.parse::<ReservationId>()?;
        let other_run_id = OTHER_RUN_RESERVATION_ID.parse::<ReservationId>()?;
        let incident_id = INCIDENT_ID.parse::<IncursionIncidentId>()?;
        let mut other_worktree = claim_event_for(OTHER_WORKTREE_RESERVATION_ID, "presented")?;
        other_worktree.actor.worktree = SECOND_WORKTREE_ID.parse::<WorktreeId>()?;
        let mut other_run = claim_event_for(OTHER_RUN_RESERVATION_ID, "presented")?;
        other_run.actor.run = SECOND_RUN_ID.parse::<CoordinationRunId>()?;
        let claims = vec![
            claim_event("presented")?,
            claim_event_for(SIBLING_RESERVATION_ID, "presented")?,
            other_worktree,
            other_run,
        ];
        let incursion = journal_event(
            2,
            &json!({
                "op": "incursion",
                "incident_id": INCIDENT_ID,
                "reservation_id": RESERVATION_ID,
                "blocked_paths": [{"path": "src/lib.rs", "holders": [FOREIGN_RESERVATION_ID]}],
            }),
        )?;
        let resolution = journal_event(
            3,
            &json!({"op": "resolve_incursion", "incident_id": INCIDENT_ID}),
        )?;
        let holders =
            serde_json::from_value::<ForeignReservationIdSet>(json!([FOREIGN_RESERVATION_ID]))?;
        let observed = blocked_paths(&[("src/lib.rs", &holders)])?;

        let outstanding =
            RetainedReservationSet::replay(&[claims.clone(), vec![incursion.clone()]].concat())?;
        let IncursionObservation::AlreadyOutstanding {
            incident_id: shared,
            ..
        } = outstanding.observe_incursion(outstanding.reservation(sibling_id)?, &observed)
        else {
            return Err("the sibling should report under the standing incident".into());
        };
        assert_eq!(shared, incident_id);

        let answered =
            RetainedReservationSet::replay(&[claims, vec![incursion, resolution]].concat())?;
        assert!(matches!(
            answered.observe_incursion(answered.reservation(sibling_id)?, &observed),
            IncursionObservation::AlreadyAnswered
        ));

        for retained in [&outstanding, &answered] {
            for party in [other_worktree_id, other_run_id] {
                assert!(
                    matches!(
                        retained.observe_incursion(retained.reservation(party)?, &observed),
                        IncursionObservation::NewlyObserved { .. }
                    ),
                    "{party} is another party, so the incident is not its own"
                );
            }
        }
        Ok(())
    }

    /// A pass that has decided an incursion but not appended it covers the siblings it
    /// reports afterwards, as the appended record would.
    #[test]
    fn a_pending_incursion_covers_a_sibling_reported_later_in_the_pass()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let sibling_id = SIBLING_RESERVATION_ID.parse::<ReservationId>()?;
        let incident_id = INCIDENT_ID.parse::<IncursionIncidentId>()?;
        let claims = RetainedReservationSet::replay(&[
            claim_event("presented")?,
            claim_event_for(SIBLING_RESERVATION_ID, "presented")?,
        ])?;
        let holders =
            serde_json::from_value::<ForeignReservationIdSet>(json!([FOREIGN_RESERVATION_ID]))?;
        let observed = blocked_paths(&[("src/lib.rs", &holders)])?;

        let projected = claims.with_pending_incursions(&[JournalOperation::Incursion {
            incident_id,
            reservation_id,
            blocked_paths: observed.clone().into(),
        }])?;

        let IncursionObservation::AlreadyOutstanding {
            incident_id: shared,
            ..
        } = projected.observe_incursion(projected.reservation(sibling_id)?, &observed)
        else {
            return Err("the sibling should report under the pending incident".into());
        };
        assert_eq!(shared, incident_id);
        Ok(())
    }

    /// Drift holds several copies of one state, so a copy must not repeat each reservation.
    #[test]
    fn a_copy_shares_every_reservation_that_it_does_not_change()
    -> Result<(), Box<dyn std::error::Error>> {
        let events = [
            claim_event("presented")?,
            claim_event_for(SIBLING_RESERVATION_ID, "presented")?,
        ];
        let original = RetainedReservationSet::replay(&events)?;
        let mut copy = original.clone();
        copy.facts
            .find_mut(RESERVATION_ID.parse()?)?
            .advance_revision()?;

        let [changed, unchanged] = [0, 1].map(|index| {
            Arc::ptr_eq(
                &original.facts.reservations[index],
                &copy.facts.reservations[index],
            )
        });
        assert!(!changed && unchanged);
        assert_ne!(copy, original);
        assert_eq!(original, RetainedReservationSet::replay(&events)?);
        Ok(())
    }

    /// A second entered path must not re-raise the first one alongside it.
    #[test]
    fn an_incursion_adding_one_path_creates_an_incident_for_that_path_alone()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, ..] = lifecycle_events()?;
        let incursion = journal_event(
            2,
            &json!({
                "op": "incursion",
                "incident_id": INCIDENT_ID,
                "reservation_id": RESERVATION_ID,
                "foreign_reservation_ids": [FOREIGN_RESERVATION_ID],
                "paths": ["src/lib.rs"],
            }),
        )?;
        let outstanding = RetainedReservationSet::replay(&[claim, incursion])?;
        let incident = outstanding
            .incursion_incidents()
            .next()
            .ok_or("replay should retain the incursion")?;
        let holders = incident
            .blocked_paths()
            .holders_of(&"src/lib.rs".parse::<ReservationScopePath>()?)
            .ok_or("the incident should name the entered path")?
            .clone();
        let widened = blocked_paths(&[("src/lib.rs", &holders), ("src/other.rs", &holders)])?;

        let observation =
            outstanding.observe_incursion(outstanding.reservation(reservation_id)?, &widened);
        let IncursionObservation::NewlyObserved { blocked_paths, .. } = observation else {
            return Err("a genuinely new path must still raise an incident".into());
        };
        assert_eq!(
            blocked_paths
                .paths()
                .as_slice()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["src/other.rs".to_owned()],
            "the outstanding incident already covers src/lib.rs, so it must not be re-raised"
        );
        Ok(())
    }

    /// An answered path stays answered when an unrelated path adds a second holder.
    ///
    /// Reporting both paths under the union of their holders once made the answered path
    /// stop matching its own incident, and it was raised a third time. Each path now
    /// carries only the holders that block it, so the union cannot be expressed.
    #[test]
    fn an_answered_path_stays_answered_when_another_path_adds_a_holder()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, ..] = lifecycle_events()?;
        let incursion = journal_event(
            2,
            &json!({
                "op": "incursion",
                "incident_id": INCIDENT_ID,
                "reservation_id": RESERVATION_ID,
                "blocked_paths": [
                    {"path": "src/lib.rs", "holders": [FOREIGN_RESERVATION_ID]},
                ],
            }),
        )?;
        let resolution = journal_event(
            3,
            &json!({"op": "resolve_incursion", "incident_id": INCIDENT_ID}),
        )?;
        let answered = RetainedReservationSet::replay(&[claim, incursion, resolution])?;
        let first_holder = ForeignReservationIdSet::try_from(vec![
            FOREIGN_RESERVATION_ID.parse::<ReservationId>()?,
        ])?;
        let both_holders = ForeignReservationIdSet::try_from(vec![
            FOREIGN_RESERVATION_ID.parse::<ReservationId>()?,
            SECOND_FOREIGN_RESERVATION_ID.parse::<ReservationId>()?,
        ])?;
        let observed =
            blocked_paths(&[("src/lib.rs", &first_holder), ("Cargo.lock", &both_holders)])?;

        let IncursionObservation::NewlyObserved { blocked_paths, .. } =
            answered.observe_incursion(answered.reservation(reservation_id)?, &observed)
        else {
            return Err("the path under a new holder must raise an incident".into());
        };
        assert_eq!(
            blocked_paths
                .paths()
                .as_slice()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["Cargo.lock".to_owned()],
            "src/lib.rs was answered under its own holder and must not be raised again"
        );
        Ok(())
    }

    /// The independent-array record layout replays to the same coverage as a paired one.
    #[test]
    fn independent_array_and_paired_incursion_records_replay_alike()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, ..] = lifecycle_events()?;
        let independent = journal_event(
            2,
            &json!({
                "op": "incursion",
                "incident_id": INCIDENT_ID,
                "reservation_id": RESERVATION_ID,
                "foreign_reservation_ids": [FOREIGN_RESERVATION_ID, SECOND_FOREIGN_RESERVATION_ID],
                "paths": ["src/lib.rs", "src/other.rs"],
            }),
        )?;
        let paired = journal_event(
            3,
            &json!({
                "op": "incursion",
                "incident_id": SECOND_INCIDENT_ID,
                "reservation_id": RESERVATION_ID,
                "blocked_paths": [
                    {"path": "src/lib.rs", "holders": [FOREIGN_RESERVATION_ID, SECOND_FOREIGN_RESERVATION_ID]},
                    {"path": "src/other.rs", "holders": [FOREIGN_RESERVATION_ID, SECOND_FOREIGN_RESERVATION_ID]},
                ],
            }),
        )?;
        let retained = RetainedReservationSet::replay(&[claim, independent, paired])?;
        let [from_independent, from_paired] = retained
            .incursion_incidents()
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| "replay should retain both incidents")?;
        assert_eq!(
            from_independent.blocked_paths(),
            from_paired.blocked_paths(),
            "an independent-array record pairs every path with the whole holder set"
        );

        let both_holders = ForeignReservationIdSet::try_from(vec![
            FOREIGN_RESERVATION_ID.parse::<ReservationId>()?,
            SECOND_FOREIGN_RESERVATION_ID.parse::<ReservationId>()?,
        ])?;
        let observed = blocked_paths(&[("src/other.rs", &both_holders)])?;
        let IncursionObservation::AlreadyOutstanding { incident_id, .. } =
            retained.observe_incursion(retained.reservation(reservation_id)?, &observed)
        else {
            return Err("either record should already cover the path".into());
        };
        assert_eq!(incident_id, INCIDENT_ID.parse::<IncursionIncidentId>()?);
        Ok(())
    }

    #[test]
    fn a_holder_merge_extent_record_replays_as_one_record_per_listed_reservation()
    -> Result<(), Box<dyn std::error::Error>> {
        let claims = [
            claim_event_for(RESERVATION_ID, "presented")?,
            claim_event_for(SIBLING_RESERVATION_ID, "presented")?,
        ];
        let key = json!({
            "trunk": TRUNK_OID,
            "head": PROTECTED_TIP,
            "working_tree": {"tracked_paths": [], "untracked_paths": ["src/lib.rs"]},
        });
        let protected = json!({
            "status": "protected",
            "key": key,
            "scopes": [{"path": "src/lib.rs", "kind": "file"}],
        });
        let empty = json!({"status": "empty", "key": key});
        let mut single = claims.to_vec();
        let mut grouped = claims.to_vec();
        for (projection_generation, extent) in [(2, &protected), (4, &empty)] {
            single.push(journal_event(
                projection_generation,
                &json!({"op": "merge_extent_observed", "reservation_id": RESERVATION_ID,
                        "extent": extent, "run_status": "editing"}),
            )?);
            single.push(journal_event(
                projection_generation + 1,
                &json!({"op": "merge_extent_observed", "reservation_id": SIBLING_RESERVATION_ID,
                        "extent": extent, "run_status": "ended"}),
            )?);
            grouped.push(journal_event(
                projection_generation,
                &json!({"op": "holder_merge_extent_observed", "extent": extent, "reservations": [
                    {"reservation_id": RESERVATION_ID, "run_status": "editing"},
                    {"reservation_id": SIBLING_RESERVATION_ID, "run_status": "ended"},
                ]}),
            )?);
        }

        let from_single = RetainedReservationSet::replay(&single)?;
        let from_grouped = RetainedReservationSet::replay(&grouped)?;
        assert_eq!(from_grouped, from_single);
        let expected = serde_json::from_value::<super::MergeExtent>(empty.clone())?;
        for reservation_id in [RESERVATION_ID, SIBLING_RESERVATION_ID] {
            assert_eq!(
                from_grouped
                    .reservation(reservation_id.parse::<ReservationId>()?)?
                    .merge_extent(),
                &expected
            );
        }
        assert!(
            journal_event(
                6,
                &json!({"op": "holder_merge_extent_observed", "extent": empty, "reservations": []}),
            )
            .is_err(),
            "a record naming no reservation must make the journal unreadable"
        );
        Ok(())
    }

    fn blocked_paths(
        entries: &[(&str, &ForeignReservationIdSet)],
    ) -> Result<BlockedIncursionPathSet, Box<dyn std::error::Error>> {
        Ok(BlockedIncursionPathSet::try_from(
            entries
                .iter()
                .map(|(path, holders)| {
                    Ok(BlockedIncursionPath {
                        path:     path.parse::<ReservationScopePath>()?,
                        holders:  (*holders).clone(),
                        coverage: IncursionCoverageEvidence::LegacyHolderCoverage,
                    })
                })
                .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?,
        )?)
    }

    fn assert_no_retained_scoped_patch_target_verdict(
        reservation: &super::Reservation,
        target: &GitObjectId,
    ) {
        assert_eq!(
            reservation
                .retained_scoped_patch_target_verdicts()
                .lookup(reservation.integration_proof_subject_revision(), target,),
            ScopedPatchTargetVerdictAvailability::Miss
        );
    }

    fn scoped_patch_equivalence_checked(
        projection_generation: u64,
        subject: u64,
        verdict: &str,
    ) -> Result<JournalEvent, Error> {
        journal_event(
            projection_generation,
            &json!({
                "op": "scoped_patch_equivalence_checked",
                "evaluator_version": "historical_candidate",
                "position_rules": "shared_history",
                "reservation_id": RESERVATION_ID,
                "subject": subject,
                "target": TRUNK_OID,
                "verdict": verdict
            }),
        )
    }

    fn scoped_patch_equivalence_checked_at(
        projection_generation: u64,
        target: &str,
        verdict: &str,
    ) -> Result<JournalEvent, Error> {
        journal_event(
            projection_generation,
            &json!({
                "op": "scoped_patch_equivalence_checked",
                "evaluator_version": "historical_candidate",
                "position_rules": "shared_history",
                "reservation_id": RESERVATION_ID,
                "subject": 1,
                "target": target,
                "verdict": verdict
            }),
        )
    }

    /// A journal from before `answer` records, and a set serialized before `answer_records`
    /// existed, both load with no answer records. A set with an answer record stores only the
    /// worktree and the `OverlapCoverage` of each answer, and loads back unchanged.
    #[test]
    fn a_journal_and_set_from_before_answer_records_load() -> Result<(), Box<dyn std::error::Error>>
    {
        let [claim, checkpoint, ..] = lifecycle_events()?;
        let retained = RetainedReservationSet::replay(&[claim.clone(), checkpoint])?;
        let mut serialized = serde_json::to_value(&retained)?;
        let removed = serialized
            .as_object_mut()
            .and_then(|fields| fields.remove("answer_records"));
        assert_eq!(removed, Some(json!([])));
        let loaded = serde_json::from_value::<RetainedReservationSet>(serialized)?;
        assert_eq!(loaded, retained);

        let shared_scopes = test_scope_set(&[("shared.rs", ScopeKind::File)])?;
        let overlaps = AuthorizedOverlapSet::from(authorized_overlap(
            FOREIGN_RESERVATION_ID.parse()?,
            &OverlapScopeRevision::from(&shared_scopes),
            &shared_scopes,
        ));
        let defer = ConflictAuthorization::Defer {
            overlaps,
            blocker: FOREIGN_RESERVATION_ID.parse()?,
            reason: "decide the order later".parse()?,
        };
        let answered = RetainedReservationSet::replay(&[claim, answer_event(2, &[defer])?])?;
        let serialized = serde_json::to_value(&answered)?;
        let answer_record_fields = serialized["answer_records"][0]
            .as_object()
            .map(|fields| fields.keys().map(String::as_str).collect::<BTreeSet<_>>());
        assert_eq!(
            answer_record_fields,
            Some(BTreeSet::from(["overlap_coverage", "worktree"]))
        );
        assert_eq!(
            serde_json::from_value::<RetainedReservationSet>(serialized)?,
            answered
        );
        Ok(())
    }

    /// Rule R: an `evidence_revalidated` record of a `Released` reservation with a
    /// `ProtectedTipAncestor` proof adds no `target_proof_commits` entry. A
    /// `RewrittenWitnessAncestor` proof, and any proof of an `Outstanding` reservation, still add
    /// one.
    #[test]
    fn a_released_tip_anchored_proof_adds_no_target_proof_commit()
    -> Result<(), Box<dyn std::error::Error>> {
        let reservation_id = RESERVATION_ID.parse::<ReservationId>()?;
        let [claim, checkpoint, integrated, release, ..] = lifecycle_events()?;
        let later_trunks = [SECOND_TRUNK_OID, THIRD_TRUNK_OID];
        let proof_commits =
            |events: &[JournalEvent]| -> Result<Vec<GitObjectId>, Box<dyn std::error::Error>> {
                Ok(RetainedReservationSet::replay(events)?
                    .reservation(reservation_id)?
                    .target_proof_commits()
                    .to_vec())
            };
        let revalidations = |proof: &str| {
            later_trunks
                .iter()
                .zip(5..)
                .map(|(trunk_oid, projection_generation)| {
                    integrated_evidence(projection_generation, trunk_oid, proof)
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let released = [
            claim.clone(),
            checkpoint.clone(),
            integrated.clone(),
            release,
        ];
        let first_proof = vec![TRUNK_OID.parse::<GitObjectId>()?];
        let every_proof = [TRUNK_OID, SECOND_TRUNK_OID, THIRD_TRUNK_OID]
            .iter()
            .map(|trunk_oid| trunk_oid.parse::<GitObjectId>())
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(proof_commits(&released)?, first_proof);

        let tip_anchored = [
            released.as_slice(),
            revalidations("protected_tip_ancestor")?.as_slice(),
        ]
        .concat();
        assert_eq!(proof_commits(&tip_anchored)?, first_proof);
        let tip_anchored_set = RetainedReservationSet::replay(&tip_anchored)?;
        assert!(matches!(
            &tip_anchored_set.reservation(reservation_id)?.integration_status,
            IntegrationEvidenceStatus::Integrated { trunk_oid, .. }
                if trunk_oid.to_string() == THIRD_TRUNK_OID
        ));

        let witness_anchored = [
            released.as_slice(),
            revalidations("rewritten_witness_ancestor")?.as_slice(),
        ]
        .concat();
        assert_eq!(proof_commits(&witness_anchored)?, every_proof);

        let outstanding = [
            [claim, checkpoint, integrated].as_slice(),
            revalidations("protected_tip_ancestor")?.as_slice(),
        ]
        .concat();
        assert_eq!(proof_commits(&outstanding)?, every_proof);
        Ok(())
    }

    /// Repeated widens under `ExistingAnswersCoverEveryOverlap` store one copy of each binding,
    /// and a widen that adds no binding records nothing.
    #[test]
    fn repeated_widen_bindings_are_stored_once() -> Result<(), Box<dyn std::error::Error>> {
        let holder_id = FOREIGN_RESERVATION_ID.parse::<ReservationId>()?;
        let holder_scopes = test_scope_set(&[("src", ScopeKind::Tree)])?;
        let holder_revision = OverlapScopeRevision::from(&holder_scopes);
        let stale_revision =
            OverlapScopeRevision::from(&test_scope_set(&[("src/old.rs", ScopeKind::File)])?);
        let library = test_scope_set(&[("src/lib.rs", ScopeKind::File)])?;
        let old = test_scope_set(&[("src/old.rs", ScopeKind::File)])?;
        let main = test_scope_set(&[("src/main.rs", ScopeKind::File)])?;
        let covered = authorized_overlap(holder_id, &holder_revision, &library);
        let stale = authorized_overlap(holder_id, &stale_revision, &old);
        let added = authorized_overlap(holder_id, &holder_revision, &main);
        let widen_authorizations = [
            vec![covered.clone(), stale.clone()],
            vec![covered.clone(), stale.clone()],
            vec![covered.clone(), added.clone()],
        ]
        .into_iter()
        .map(|overlaps| {
            Ok(ConflictAuthorization::ExistingAnswersCoverEveryOverlap {
                overlaps: AuthorizedOverlapSet::try_from(overlaps)?,
            })
        })
        .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
        let retained = RetainedReservationSet::replay(&widen_events(&widen_authorizations)?)?;
        let requester = retained.reservation(RESERVATION_ID.parse()?)?;
        let stored_bindings = requester
            .authorizations
            .iter()
            .filter_map(|authorization| match authorization {
                ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps } => {
                    Some(overlaps.as_slice())
                },
                _ => None,
            })
            .flatten()
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(stored_bindings, [covered, stale, added]);
        assert_eq!(
            requester.authorizations.len(),
            3,
            "the second widen records nothing"
        );
        Ok(())
    }

    /// A widening of an older version recorded each overlap as answered, also one without an
    /// answer. Such a record permits no claim and no edit.
    #[test]
    fn an_old_widening_record_without_an_answer_gives_no_permission()
    -> Result<(), Box<dyn std::error::Error>> {
        let holder_id = FOREIGN_RESERVATION_ID.parse::<ReservationId>()?;
        let shared = test_scope_set(&[("shared.rs", ScopeKind::File)])?;
        let revision = OverlapScopeRevision::from(&shared);
        let recorded = ConflictAuthorization::ExistingAnswersCoverEveryOverlap {
            overlaps: authorized_overlap(holder_id, &revision, &shared).into(),
        };
        assert!(
            recorded.covers(
                holder_id,
                &revision,
                &shared.as_slice()[0],
                PathCase::Sensitive
            ),
            "the old record must match the current protection of the holder"
        );
        let retained = RetainedReservationSet::replay(&[
            file_claim_event(
                FOREIGN_RESERVATION_ID,
                SECOND_WORKTREE_ID,
                &["shared.rs"],
                &ConflictAuthorization::NoConflict,
            )?,
            file_claim_event(
                RESERVATION_ID,
                WORKTREE_ID,
                &["shared.rs"],
                &ConflictAuthorization::NoConflict,
            )?,
            widen_event(RESERVATION_ID, "added.rs", &recorded)?,
        ])?;
        assert!(!permits_claim_and_edit(&retained, &shared)?);
        Ok(())
    }

    /// An old widening record without an answer permits no later widening to its path. This applies
    /// to a record of the reservation that widens and to a record of its sibling.
    #[test]
    fn an_old_widening_record_without_an_answer_permits_no_widening()
    -> Result<(), Box<dyn std::error::Error>> {
        let holder_id = FOREIGN_RESERVATION_ID.parse::<ReservationId>()?;
        let shared = test_scope_set(&[("shared.rs", ScopeKind::File)])?;
        let recorded = ConflictAuthorization::ExistingAnswersCoverEveryOverlap {
            overlaps: authorized_overlap(holder_id, &OverlapScopeRevision::from(&shared), &shared)
                .into(),
        };
        let added = ReservationScopeAdditionSet::try_from(shared.as_slice().to_vec())?;
        for recorder in [RESERVATION_ID, SIBLING_RESERVATION_ID] {
            let retained = RetainedReservationSet::replay(&[
                file_claim_event(
                    FOREIGN_RESERVATION_ID,
                    SECOND_WORKTREE_ID,
                    &["shared.rs"],
                    &ConflictAuthorization::NoConflict,
                )?,
                file_claim_event(
                    RESERVATION_ID,
                    WORKTREE_ID,
                    &["own.rs"],
                    &ConflictAuthorization::NoConflict,
                )?,
                file_claim_event(
                    SIBLING_RESERVATION_ID,
                    WORKTREE_ID,
                    &["sibling.rs"],
                    &ConflictAuthorization::NoConflict,
                )?,
                widen_event(recorder, "added.rs", &recorded)?,
            ])?;
            let WidenScopeBinding::Blocked(conflicts) = retained.bind_widened_scopes(
                retained.reservation(RESERVATION_ID.parse()?)?,
                &added,
                PathCase::Sensitive,
            ) else {
                return Err("the old record must not permit the widening".into());
            };
            assert_eq!(conflicts.len(), 1);
            assert_eq!(conflicts[0].reservation_id, holder_id);
        }
        Ok(())
    }

    /// A claim or a widening of a sibling can use a recorded answer. Its own record of that answer
    /// gives no permission after the release of the reservation that got the answer.
    #[test]
    fn a_copy_of_an_answer_ends_with_the_reservation_that_got_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let holder_id = FOREIGN_RESERVATION_ID.parse::<ReservationId>()?;
        let shared = test_scope_set(&[("shared.rs", ScopeKind::File)])?;
        let overlaps = AuthorizedOverlapSet::from(authorized_overlap(
            holder_id,
            &OverlapScopeRevision::from(&shared),
            &shared,
        ));
        let answer = ConflictAuthorization::Override {
            overlaps: overlaps.clone(),
            blocker:  holder_id,
            reason:   "both changes can stay".parse()?,
        };
        let copy = ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps };
        let sibling_claim = vec![file_claim_event(
            SIBLING_RESERVATION_ID,
            WORKTREE_ID,
            &["shared.rs"],
            &copy,
        )?];
        let sibling_widening = vec![
            file_claim_event(
                SIBLING_RESERVATION_ID,
                WORKTREE_ID,
                &["sibling.rs"],
                &ConflictAuthorization::NoConflict,
            )?,
            widen_event(SIBLING_RESERVATION_ID, "shared.rs", &copy)?,
        ];
        for sibling in [sibling_claim, sibling_widening] {
            let mut events = vec![
                file_claim_event(
                    FOREIGN_RESERVATION_ID,
                    SECOND_WORKTREE_ID,
                    &["shared.rs"],
                    &ConflictAuthorization::NoConflict,
                )?,
                file_claim_event(RESERVATION_ID, WORKTREE_ID, &["shared.rs"], &answer)?,
            ];
            events.extend(sibling);
            let retained = RetainedReservationSet::replay(&events)?;
            assert!(permits_claim_and_edit(&retained, &shared)?);

            events.push(journal_event(
                9,
                &json!({
                    "op": "release",
                    "reservation_id": RESERVATION_ID,
                    "disposition": {"kind": "abandoned", "evidence": "the work is not needed"},
                }),
            )?);
            let retained = RetainedReservationSet::replay(&events)?;
            assert!(!permits_claim_and_edit(&retained, &shared)?);
        }
        Ok(())
    }

    /// A sibling reservation has the answer for one file. A widening to the tree of that file uses
    /// it, as an edit check does.
    #[test]
    fn a_widening_to_a_tree_uses_the_answer_of_a_sibling() -> Result<(), Box<dyn std::error::Error>>
    {
        let holder_id = FOREIGN_RESERVATION_ID.parse::<ReservationId>()?;
        let library = test_scope_set(&[("src/lib.rs", ScopeKind::File)])?;
        let answer = ConflictAuthorization::Override {
            overlaps: authorized_overlap(
                holder_id,
                &OverlapScopeRevision::from(&library),
                &library,
            )
            .into(),
            blocker:  holder_id,
            reason:   "both changes can stay".parse()?,
        };
        let retained = RetainedReservationSet::replay(&[
            file_claim_event(
                FOREIGN_RESERVATION_ID,
                SECOND_WORKTREE_ID,
                &["src/lib.rs"],
                &ConflictAuthorization::NoConflict,
            )?,
            file_claim_event(
                SIBLING_RESERVATION_ID,
                WORKTREE_ID,
                &["src/lib.rs"],
                &answer,
            )?,
            file_claim_event(
                RESERVATION_ID,
                WORKTREE_ID,
                &["own.rs"],
                &ConflictAuthorization::NoConflict,
            )?,
        ])?;
        let source = ReservationScopeAdditionSet::try_from(
            test_scope_set(&[("src", ScopeKind::Tree)])?
                .as_slice()
                .to_vec(),
        )?;

        assert!(matches!(
            retained.bind_widened_scopes(
                retained.reservation(RESERVATION_ID.parse()?)?,
                &source,
                PathCase::Sensitive
            ),
            WidenScopeBinding::Authorized(
                ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. }
            )
        ));
        Ok(())
    }

    /// The holder's side answers for two paths. Only the second reservation of the requester's
    /// worktree declares one of them, so only that path is permitted.
    #[test]
    fn an_answer_of_the_holder_permits_only_a_declared_path()
    -> Result<(), Box<dyn std::error::Error>> {
        let requester_id = RESERVATION_ID.parse::<ReservationId>()?;
        let shared = test_scope_set(&[("shared.rs", ScopeKind::File)])?;
        let undeclared = test_scope_set(&[("undeclared.rs", ScopeKind::File)])?;
        let both = test_scope_set(&[
            ("shared.rs", ScopeKind::File),
            ("undeclared.rs", ScopeKind::File),
        ])?;
        let answer = ConflictAuthorization::Override {
            overlaps: authorized_overlap(requester_id, &OverlapScopeRevision::from(&both), &both)
                .into(),
            blocker:  requester_id,
            reason:   "both changes can stay".parse()?,
        };
        let retained = RetainedReservationSet::replay(&[
            file_claim_event(
                RESERVATION_ID,
                WORKTREE_ID,
                &["own.rs"],
                &ConflictAuthorization::NoConflict,
            )?,
            file_claim_event(
                SIBLING_RESERVATION_ID,
                WORKTREE_ID,
                &["shared.rs"],
                &ConflictAuthorization::NoConflict,
            )?,
            file_claim_event(
                FOREIGN_RESERVATION_ID,
                SECOND_WORKTREE_ID,
                &["shared.rs", "undeclared.rs"],
                &answer,
            )?,
        ])?;
        assert!(permits_claim_and_edit(&retained, &shared)?);
        assert!(!permits_claim_and_edit(&retained, &undeclared)?);
        Ok(())
    }

    /// In one worktree, an answer names one reservation of the requester, not the oldest one.
    #[test]
    fn an_answer_in_one_worktree_names_its_own_requester() -> Result<(), Box<dyn std::error::Error>>
    {
        let requester_id = SIBLING_RESERVATION_ID.parse::<ReservationId>()?;
        let shared = test_scope_set(&[("shared.rs", ScopeKind::File)])?;
        let answer = ConflictAuthorization::Override {
            overlaps: authorized_overlap(
                requester_id,
                &OverlapScopeRevision::from(&shared),
                &shared,
            )
            .into(),
            blocker:  requester_id,
            reason:   "both changes can stay".parse()?,
        };
        for (authorization, conflicts) in [(ConflictAuthorization::NoConflict, 1), (answer, 0)] {
            let mut holder = serde_json::to_value(file_claim_event(
                FOREIGN_RESERVATION_ID,
                WORKTREE_ID,
                &["shared.rs"],
                &authorization,
            )?)?;
            holder["actor"]["run"] = json!(CoordinationRunId::new());
            let retained = RetainedReservationSet::replay(&[
                file_claim_event(
                    RESERVATION_ID,
                    WORKTREE_ID,
                    &["own.rs"],
                    &ConflictAuthorization::NoConflict,
                )?,
                file_claim_event(
                    SIBLING_RESERVATION_ID,
                    WORKTREE_ID,
                    &["shared.rs"],
                    &ConflictAuthorization::NoConflict,
                )?,
                serde_json::from_value(holder)?,
            ])?;
            let actor = &retained.reservation(requester_id)?.actor;
            assert_eq!(
                retained
                    .conflicts_for_first_touch(
                        &shared,
                        actor.run,
                        actor.worktree,
                        PathCase::Sensitive,
                    )
                    .len(),
                conflicts
            );
        }
        Ok(())
    }

    /// A widening and an edit check compute one protection for each holder, and one of the
    /// worktree of the requester against each holder, whatever the number of older overlap scopes
    /// and of sibling reservations. Without an answer, they do not compare the scopes of a sibling.
    #[test]
    fn a_widening_computes_protections_for_each_holder_not_each_scope()
    -> Result<(), Box<dyn std::error::Error>> {
        let older = (0..364)
            .map(|index| format!("older/{index:03}.rs"))
            .collect::<Vec<_>>();
        let older = older.iter().map(String::as_str).collect::<Vec<_>>();
        let third_worktree = WorktreeId::new().to_string();
        let retained = RetainedReservationSet::replay(&[
            file_claim_event(
                FOREIGN_RESERVATION_ID,
                SECOND_WORKTREE_ID,
                &older,
                &ConflictAuthorization::NoConflict,
            )?,
            file_claim_event(
                SECOND_FOREIGN_RESERVATION_ID,
                &third_worktree,
                &older,
                &ConflictAuthorization::NoConflict,
            )?,
            file_claim_event(
                RESERVATION_ID,
                WORKTREE_ID,
                &older,
                &ConflictAuthorization::NoConflict,
            )?,
            file_claim_event(
                SIBLING_RESERVATION_ID,
                WORKTREE_ID,
                &older,
                &ConflictAuthorization::NoConflict,
            )?,
        ])?;
        let subject = retained.reservation(RESERVATION_ID.parse()?)?;
        let added = ReservationScopeAdditionSet::try_from(
            test_scope_set(&[("added.rs", ScopeKind::File)])?
                .as_slice()
                .to_vec(),
        )?;

        let work = crate::test_work::WorkCounter::start();
        let binding = retained.bind_widened_scopes(subject, &added, PathCase::Sensitive);
        let counts = work.finish();
        assert_eq!(counts.holder_protections, 4);
        assert!(counts.scope_comparisons <= 4 * older.len(), "{counts:?}");
        assert!(
            matches!(
                binding,
                WidenScopeBinding::Authorized(ConflictAuthorization::NoConflict)
            ),
            "the older overlaps have no answer, so the widening binds none"
        );

        let work = crate::test_work::WorkCounter::start();
        let conflicts = retained.conflicts_for_first_touch(
            subject.declared_race_scopes(),
            subject.actor.run,
            subject.actor.worktree,
            PathCase::Sensitive,
        );
        let counts = work.finish();
        assert_eq!(counts.holder_protections, 4);
        assert_eq!(counts.scope_comparisons, 0);
        assert_eq!(conflicts.len(), 2);
        Ok(())
    }

    /// Whether the shared worktree can claim and edit `scopes`. Both must give one answer.
    fn permits_claim_and_edit(
        retained: &RetainedReservationSet,
        scopes: &ReservationScopeSet,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let actor = &retained.reservation(RESERVATION_ID.parse()?)?.actor;
        let claim = retained
            .authorization_from_recorded_answers(
                retained.conflicts_for_claim(scopes, actor.worktree, PathCase::Sensitive),
                actor.run,
                actor.worktree,
                PathCase::Sensitive,
            )
            .is_ok();
        let edit = retained
            .conflicts_for_first_touch(scopes, actor.run, actor.worktree, PathCase::Sensitive)
            .is_empty();
        assert_eq!(claim, edit);
        Ok(claim)
    }

    /// A claim of `paths` by the shared run in `worktree_id` under `authorization`.
    fn file_claim_event(
        reservation_id: &str,
        worktree_id: &str,
        paths: &[&str],
        authorization: &ConflictAuthorization,
    ) -> Result<JournalEvent, Error> {
        let mut claim = serde_json::to_value(claim_event_for(reservation_id, "presented")?)?;
        claim["actor"]["worktree"] = json!(worktree_id);
        claim["scopes"] = paths
            .iter()
            .map(|path| json!({"path": path, "kind": "file"}))
            .collect();
        claim["authorization"] = json!(authorization);
        serde_json::from_value(claim)
    }

    /// A widen of `reservation_id` by one path under `authorization`.
    fn widen_event(
        reservation_id: &str,
        path: &str,
        authorization: &ConflictAuthorization,
    ) -> Result<JournalEvent, Error> {
        journal_event(
            8,
            &json!({
                "op": "widen",
                "reservation_id": reservation_id,
                "added_scopes": [{"path": path, "kind": "file"}],
                "cause": {"kind": "drift"},
                "authorization": authorization,
                "edit_blocking_status": "blocking"
            }),
        )
    }

    /// A holder claim, the shared claim, and one widen of the shared claim under each of
    /// `authorizations`.
    fn widen_events(authorizations: &[ConflictAuthorization]) -> Result<Vec<JournalEvent>, Error> {
        let claims = [
            claim_event_for(FOREIGN_RESERVATION_ID, "presented")?,
            claim_event("presented")?,
        ];
        let widens = authorizations
            .iter()
            .zip(3..)
            .map(|(authorization, projection_generation)| {
                journal_event(
                    projection_generation,
                    &json!({
                        "op": "widen",
                        "reservation_id": RESERVATION_ID,
                        "added_scopes": [{"path": format!("added_{projection_generation}.rs"), "kind": "file"}],
                        "cause": {"kind": "explicit", "reason": "repeated widen"},
                        "authorization": authorization,
                        "edit_blocking_status": "blocking"
                    }),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(claims.into_iter().chain(widens).collect())
    }

    /// An old drift check recorded each changed file, also a file that the claim declared.
    #[test]
    fn a_drift_widen_of_a_declared_file_keeps_it_declared() -> Result<(), Box<dyn std::error::Error>>
    {
        let claim = file_claim_event(
            RESERVATION_ID,
            WORKTREE_ID,
            &["declared.rs"],
            &ConflictAuthorization::NoConflict,
        )?;
        let widen = journal_event(
            8,
            &json!({
                "op": "widen",
                "reservation_id": RESERVATION_ID,
                "added_scopes": [
                    {"path": "declared.rs", "kind": "file"},
                    {"path": "added.rs", "kind": "file"},
                ],
                "cause": {"kind": "drift"},
                "authorization": ConflictAuthorization::NoConflict,
                "edit_blocking_status": "blocking"
            }),
        )?;

        let widened = RetainedReservationSet::replay(&[claim, widen])?;
        let widened = widened.reservation(RESERVATION_ID.parse()?)?;

        let added = test_scope_set(&[("added.rs", ScopeKind::File)])?;
        assert_eq!(widened.drift_added, added.as_slice());
        let held = test_scope_set(&[
            ("declared.rs", ScopeKind::File),
            ("added.rs", ScopeKind::File),
        ])?;
        assert_eq!(widened.scopes(), &held);
        Ok(())
    }

    /// An answer names one reservation of a worktree. Its file stays in each reservation of both
    /// worktrees, and it can leave again when the answering reservation is released.
    #[test]
    fn an_answer_keeps_its_file_in_every_reservation_of_both_worktrees()
    -> Result<(), Box<dyn std::error::Error>> {
        let worktree = WORKTREE_ID.parse::<WorktreeId>()?;
        let second_worktree = SECOND_WORKTREE_ID.parse::<WorktreeId>()?;
        let holder_id = RESERVATION_ID.parse::<ReservationId>()?;
        let files = test_scope_set(&[
            ("shared.rs", ScopeKind::File),
            ("other.rs", ScopeKind::File),
        ])?;
        let files = files.as_slice();
        let shared = test_scope_set(&[("shared.rs", ScopeKind::File)])?;
        let answer = ConflictAuthorization::Override {
            overlaps: authorized_overlap(holder_id, &OverlapScopeRevision::from(&shared), &shared)
                .into(),
            blocker:  holder_id,
            reason:   "both changes can stay".parse()?,
        };
        let holder = claim_event("presented")?;
        let answered = file_claim_event(
            FOREIGN_RESERVATION_ID,
            SECOND_WORKTREE_ID,
            &["shared.rs"],
            &answer,
        )?;
        let release = journal_event(
            3,
            &json!({
                "op": "release",
                "reservation_id": FOREIGN_RESERVATION_ID,
                "disposition": {"kind": "abandoned", "evidence": "the work is not needed"},
            }),
        )?;

        let mut retained = RetainedReservationSet::replay(&[holder, answered])?;
        for side in [worktree, second_worktree] {
            assert_eq!(
                retained.without_answered_files(side, files.to_vec()),
                files[1..]
            );
        }
        assert_eq!(
            retained.without_answered_files(WorktreeId::new(), files.to_vec()),
            files
        );

        retained.apply(&release)?;
        assert_eq!(
            retained.without_answered_files(worktree, files.to_vec()),
            files
        );
        Ok(())
    }

    /// Only drift-added files can leave, and one scope always stays.
    #[test]
    fn a_narrow_removes_drift_files_but_never_the_last_scope()
    -> Result<(), Box<dyn std::error::Error>> {
        let id = RESERVATION_ID.parse::<ReservationId>()?;
        let no_conflict = ConflictAuthorization::NoConflict;
        let claim = claim_event("presented")?;
        let widen = widen_event(RESERVATION_ID, "added.rs", &no_conflict)?;
        let narrow = |scopes: &[ReservationScope]| {
            journal_event(
                9,
                &json!({
                    "op": "narrow",
                    "reservation_id": RESERVATION_ID,
                    "removed_scopes": scopes,
                    "at": "2026-08-23T18:34:54.123Z",
                }),
            )
        };
        let widened = RetainedReservationSet::replay(&[claim.clone(), widen.clone()])?;
        let widened = widened.reservation(id)?;
        let removable = widened.removable_drift_files().to_vec();
        assert_eq!(removable.len(), 1);
        assert_eq!(removable[0].path.as_str(), "added.rs");

        let narrowed =
            RetainedReservationSet::replay(&[claim.clone(), widen.clone(), narrow(&removable)?])?;
        let narrowed = narrowed.reservation(id)?;
        let declared = RetainedReservationSet::replay(std::slice::from_ref(&claim))?;
        assert_eq!(narrowed.scopes(), declared.reservation(id)?.scopes());
        assert_eq!(narrowed.removable_drift_files(), []);
        assert_eq!(narrowed.last_activity_at, widened.last_activity_at);

        let emptied = narrow(widened.scopes().as_slice())?;
        assert!(matches!(
            RetainedReservationSet::replay(&[claim, widen, emptied]),
            Err(ReservationReplayError::EmptyScopeSet(emptied_id)) if emptied_id == id
        ));
        Ok(())
    }

    /// Check `answer_records_cover` against the expected matches for each answer kind.
    #[test]
    fn answer_records_cover_as_their_whole_authorizations_did()
    -> Result<(), Box<dyn std::error::Error>> {
        let answering_worktree = WORKTREE_ID.parse::<WorktreeId>()?;
        let holder_id = FOREIGN_RESERVATION_ID.parse::<ReservationId>()?;
        let second_holder_id = SECOND_FOREIGN_RESERVATION_ID.parse::<ReservationId>()?;
        let shared = test_scope_set(&[("shared.rs", ScopeKind::File)])?;
        let other = test_scope_set(&[("other.rs", ScopeKind::File)])?;
        let bound_revision = OverlapScopeRevision::from(&shared);
        let widened_revision = OverlapScopeRevision::from(&test_scope_set(&[
            ("shared.rs", ScopeKind::File),
            ("other.rs", ScopeKind::File),
        ])?);
        let overlaps = AuthorizedOverlapSet::try_from(vec![
            authorized_overlap(holder_id, &bound_revision, &shared),
            authorized_overlap(second_holder_id, &bound_revision, &other),
        ])?;
        let answers = every_answer_kind(overlaps, holder_id, second_holder_id)?;
        let scope_holders = [
            (&shared.as_slice()[0], holder_id),
            (&other.as_slice()[0], second_holder_id),
        ];
        let bound_revisions = [&bound_revision];
        let revisions = [&bound_revision, &widened_revision];
        for answer in &answers {
            let covered_revisions: &[_] = match answer {
                ConflictAuthorization::NoConflict => &[],
                ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. } => &bound_revisions,
                ConflictAuthorization::Enrollment { .. }
                | ConflictAuthorization::Sequence { .. }
                | ConflictAuthorization::SequencePerHolder { .. }
                | ConflictAuthorization::SequenceWithExistingEdges { .. }
                | ConflictAuthorization::Defer { .. }
                | ConflictAuthorization::Override { .. } => &revisions,
            };
            let retained = RetainedReservationSet::replay(&[
                claim_event("presented")?,
                answer_event(2, std::slice::from_ref(answer))?,
            ])?;
            let mut covered_cases = 0_usize;
            for worktree in [answering_worktree, SECOND_WORKTREE_ID.parse()?] {
                for counterpart_id in [holder_id, second_holder_id, ReservationId::new()] {
                    for revision in revisions {
                        for (overlap_scope, expected_holder_id) in scope_holders {
                            let expected_coverage = worktree == answering_worktree
                                && counterpart_id == expected_holder_id
                                && covered_revisions.contains(&revision);
                            assert_eq!(
                                retained.answer_records_cover(
                                    worktree,
                                    counterpart_id,
                                    revision,
                                    overlap_scope,
                                    PathCase::Sensitive,
                                ),
                                expected_coverage,
                                "{answer:?} {worktree} {counterpart_id} \
                                 {revision:?} {overlap_scope:?}"
                            );
                            covered_cases += usize::from(expected_coverage);
                        }
                    }
                }
            }
            let expected_covered_cases = match answer {
                ConflictAuthorization::NoConflict => 0,
                ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. } => 2,
                _ => 4,
            };
            assert_eq!(covered_cases, expected_covered_cases, "{answer:?}");
        }
        Ok(())
    }

    /// One `ConflictAuthorization` of each kind over `overlaps`, each naming `holder_id` and,
    /// for a per-holder sequence, `second_holder_id`.
    fn every_answer_kind(
        overlaps: AuthorizedOverlapSet,
        holder_id: ReservationId,
        second_holder_id: ReservationId,
    ) -> Result<[ConflictAuthorization; 8], Box<dyn std::error::Error>> {
        let sequenced_holder = SequencedHolder {
            blocker:   holder_id,
            direction: OrderingDirection::HolderBeforeRequester,
            edge_id:   EdgeId::new(),
        };
        let reason = "integrate after the holder".parse::<OverlapAuthorizationReason>()?;
        Ok([
            ConflictAuthorization::NoConflict,
            ConflictAuthorization::Enrollment {
                overlaps: overlaps.clone(),
            },
            ConflictAuthorization::Sequence {
                overlaps:  overlaps.clone(),
                blocker:   holder_id,
                direction: sequenced_holder.direction,
                edge_id:   sequenced_holder.edge_id,
                reason:    reason.clone(),
                replaced:  Vec::new(),
            },
            ConflictAuthorization::SequencePerHolder {
                overlaps: overlaps.clone(),
                holders:  vec![
                    sequenced_holder,
                    SequencedHolder {
                        blocker: second_holder_id,
                        ..sequenced_holder
                    },
                ],
                reason:   reason.clone(),
                replaced: Vec::new(),
            },
            ConflictAuthorization::SequenceWithExistingEdges {
                overlaps: overlaps.clone(),
                holders:  vec![ClaimSequenceBinding::ExistingEdge {
                    holder: sequenced_holder,
                    reason: reason.clone(),
                }],
                replaced: Vec::new(),
            },
            ConflictAuthorization::Defer {
                overlaps: overlaps.clone(),
                blocker:  holder_id,
                reason:   reason.clone(),
            },
            ConflictAuthorization::Override {
                overlaps: overlaps.clone(),
                blocker: holder_id,
                reason,
            },
            ConflictAuthorization::ExistingAnswersCoverEveryOverlap { overlaps },
        ])
    }

    /// One holder binding at `scope_revision` that covers `scopes`.
    fn authorized_overlap(
        reservation_id: ReservationId,
        scope_revision: &OverlapScopeRevision,
        scopes: &ReservationScopeSet,
    ) -> AuthorizedOverlap {
        AuthorizedOverlap {
            reservation_id,
            scope_revision: scope_revision.clone(),
            scopes: scopes.clone().into(),
        }
    }

    /// An `answer` record of `authorizations` by the shared actor.
    fn answer_event(
        projection_generation: u64,
        authorizations: &[ConflictAuthorization],
    ) -> Result<JournalEvent, Error> {
        journal_event(
            projection_generation,
            &json!({
                "op": "answer",
                "scopes": [{"path": "shared.rs", "kind": "file"}],
                "authorizations": authorizations,
            }),
        )
    }

    /// An `evidence_revalidated` record that the shared reservation is integrated at `trunk_oid`
    /// by `proof`.
    fn integrated_evidence(
        projection_generation: u64,
        trunk_oid: &str,
        proof: &str,
    ) -> Result<JournalEvent, Error> {
        journal_event(
            projection_generation,
            &json!({
                "op": "evidence_revalidated",
                "reservation_id": RESERVATION_ID,
                "status": {"status": "integrated", "trunk_oid": trunk_oid, "proof": proof},
                "edit_blocking_status": "clear",
            }),
        )
    }

    /// Build the shared claim event, recording the provenance of the identity it was made under.
    fn claim_event(provenance: &str) -> Result<JournalEvent, Error> {
        claim_event_for(RESERVATION_ID, provenance)
    }

    /// Build a claim of `reservation_id` under the shared actor and scope.
    fn claim_event_for(reservation_id: &str, provenance: &str) -> Result<JournalEvent, Error> {
        let claim = json!({
            "op": "claim",
            "reservation_id": reservation_id,
            "scopes": [{"path": "src", "kind": "tree"}],
            "source": {"kind": "explicit"},
            "purpose": {"kind": "not_provided_by_caller"},
            "trunk_at_claim": TRUNK_OID,
            "head_snapshot": {"kind": "branch", "full_ref": "refs/heads/phase", "head": PROTECTED_TIP},
            "phase_start_head": TRUNK_OID,
            "worktree_root": "/repo",
            "worktree_administrative_locator": ".",
            "authorization": {"kind": "no_conflict"},
            "coordination_identity_provenance": provenance,
        });
        journal_event(1, &claim)
    }

    fn lifecycle_events() -> Result<[JournalEvent; 6], Error> {
        let claim = claim_event("presented")?;
        let checkpoint = journal_event(
            2,
            &json!({
                "op": "checkpoint",
                "reservation_id": RESERVATION_ID,
                "protected_tip": PROTECTED_TIP,
                "trunk_snapshot": TRUNK_OID,
            }),
        )?;
        let integrated = journal_event(
            3,
            &json!({
                "op": "evidence_revalidated",
                "reservation_id": RESERVATION_ID,
                "status": {"status": "integrated", "trunk_oid": TRUNK_OID},
                "edit_blocking_status": "clear",
            }),
        )?;
        let release = journal_event(
            4,
            &json!({
                "op": "release",
                "reservation_id": RESERVATION_ID,
                "disposition": {"kind": "integrated"},
            }),
        )?;
        let rewritten = journal_event(
            5,
            &json!({
                "op": "evidence_revalidated",
                "reservation_id": RESERVATION_ID,
                "status": {"status": "trunk_rewritten"},
                "edit_blocking_status": "blocking",
            }),
        )?;
        let resnapshot = journal_event(
            6,
            &json!({
                "op": "resnapshot",
                "reservation_id": RESERVATION_ID,
                "snapshot": {
                    "stage": "outstanding",
                    "protected_tip": REPLACEMENT_TIP,
                    "trunk_oid": TRUNK_OID
                },
            }),
        )?;
        Ok([
            claim, checkpoint, integrated, release, rewritten, resnapshot,
        ])
    }

    fn journal_event(projection_generation: u64, operation: &Value) -> Result<JournalEvent, Error> {
        let mut event = json!({
            "schema_version": 2,
            "event_id": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1b",
            "actor": {
                "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c",
                "worktree": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1d",
                "run": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1e"
            },
            "at": "2026-08-23T17:34:54.123Z",
            "projection_generation": projection_generation,
        });
        if let (Some(event), Some(operation)) = (event.as_object_mut(), operation.as_object()) {
            event.extend(operation.clone());
        }
        serde_json::from_value(event)
    }
}
