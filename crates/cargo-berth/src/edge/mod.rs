//! Durable ordering edges and the readiness they derive from a repository snapshot.

mod cycle;
mod cycle_repair;
mod declaration;
mod graph;
mod snapshot;

use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::str::FromStr;

pub(crate) use cycle::OrderingCycle;
pub(crate) use cycle_repair::CycleClosingEdge;
pub(crate) use cycle_repair::OrderingCycleRepairPlan;
pub(crate) use declaration::CycleFreeOrderingOperation;
pub(crate) use declaration::OrderingDeclarationError;
pub(crate) use graph::EdgeDeclarationRejection;
pub(crate) use graph::EdgeReplayError;
pub(crate) use graph::OrderingGraph;
pub(crate) use graph::OrderingReplayRecord;
pub(crate) use graph::PreparedOrderingEdge;
#[cfg(test)]
pub(crate) use graph::ordering_work;
#[cfg(test)]
pub(crate) use graph::released_cycle_events;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
pub(crate) use snapshot::CrossTargetPredecessorEvidence;
pub(crate) use snapshot::CrossTargetPredecessorReachability;
pub(crate) use snapshot::EdgeJudgingTarget;
pub(crate) use snapshot::EdgeOrderingTarget;
pub(crate) use snapshot::JudgedTargetTip;
pub(crate) use snapshot::MissingReadinessFact;
pub(crate) use snapshot::PredecessorSuccessorIncorporation;
pub(crate) use snapshot::ReadinessError;
pub(crate) use snapshot::RepositoryReservationEvidence;
pub(crate) use snapshot::RepositoryReservationSnapshot;
pub(crate) use snapshot::RepositorySnapshot;
pub(crate) use snapshot::SuccessorIncorporationEvidence;
pub(crate) use snapshot::TargetObservation;

use crate::answer::AuthorizedOverlapSet;
use crate::answer::OverlapAuthorizationReason;
use crate::ids::EdgeId;
use crate::ids::EventId;
use crate::ids::GitObjectId;
use crate::ids::ProjectionGeneration;
use crate::ids::ReservationId;
use crate::ledger::ClaimSource;
use crate::ledger::JournalActor;
use crate::ledger::ReservationPurpose;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::PresentedReservationLifecycle;
use crate::reservation::ReleaseDisposition;

/// Why one reservation was declared to precede another.
#[derive(Clone, Debug, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(transparent)]
#[serde(transparent)]
pub(crate) struct OrderingReason(#[schemars(length(min = 1))] String);

impl FromStr for OrderingReason {
    type Err = EmptyOrderingReason;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let reason = value.trim();
        if reason.is_empty() {
            Err(EmptyOrderingReason)
        } else {
            Ok(Self(reason.to_owned()))
        }
    }
}

impl<'de> Deserialize<'de> for OrderingReason {
    fn deserialize<DeserializerType>(
        deserializer: DeserializerType,
    ) -> Result<Self, DeserializerType::Error>
    where
        DeserializerType: serde::Deserializer<'de>,
    {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl Display for OrderingReason {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { formatter.write_str(&self.0) }
}

impl From<&OverlapAuthorizationReason> for OrderingReason {
    fn from(reason: &OverlapAuthorizationReason) -> Self { Self(reason.to_string()) }
}

/// A validated non-empty set of paths covered by one ordering edge.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(transparent)]
struct OrderingOverlapScopeSet(ReservationScopeSet);

impl OrderingOverlapScopeSet {
    /// Keep every scope approved under this relationship across later claims.
    fn with_added(&self, added: &Self) -> Self { Self(self.0.with_added(added.0.as_slice())) }

    fn from_authorized_overlaps(
        blocker: ReservationId,
        authorized_overlap_set: &AuthorizedOverlapSet,
    ) -> Result<Self, EdgeReplayError> {
        let scopes = authorized_overlap_set
            .as_slice()
            .iter()
            .filter(|authorized_overlap| authorized_overlap.reservation_id == blocker)
            .flat_map(|authorized_overlap| authorized_overlap.scopes.as_slice().iter().cloned())
            .collect::<Vec<_>>();
        Self::from_scopes(scopes).map_err(|()| EdgeReplayError::MissingAuthorizedScopes(blocker))
    }

    fn combine<'scope>(scope_sets: impl Iterator<Item = &'scope Self>) -> Result<Self, ()> {
        let mut scopes = scope_sets
            .flat_map(|ordering_overlap_scope_set| {
                ordering_overlap_scope_set.0.as_slice().iter().cloned()
            })
            .collect::<Vec<_>>();
        scopes.sort_by(|left, right| {
            left.path
                .to_string()
                .cmp(&right.path.to_string())
                .then_with(|| left.kind.cmp(&right.kind))
        });
        scopes.dedup();
        Self::from_scopes(scopes)
    }

    fn from_scopes(scopes: Vec<ReservationScope>) -> Result<Self, ()> {
        ReservationScopeSet::try_from(scopes)
            .map(Self)
            .map_err(|_| ())
    }
}

/// Whether an edge was born with an acquisition, resolved a prior deferral, or ordered a pair.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EdgeDeclaration {
    /// A claim or widen carried the ordering decision itself.
    Acquisition,
    /// A later `sequence` operation converted a deferral into an order.
    DeferredResolution,
    /// A later `sequence` operation ordered two live reservations that no pending deferral
    /// joined.
    Sequence,
}

/// One persistent ordering relationship reconstructed from journal truth.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct OrderingEdge {
    /// The stable relationship identity rendered and referenced by later facts.
    pub(crate) edge_id:   EdgeId,
    /// The reservation whose protected work must be incorporated first.
    pub(crate) before:    ReservationId,
    /// The reservation held by this relationship.
    pub(crate) after:     ReservationId,
    /// The exact overlap paths that justified the order.
    scopes:               OrderingOverlapScopeSet,
    /// Why the user selected this order.
    reason:               OrderingReason,
    /// The journal fact that first recorded or resolved this edge.
    declaration_event_id: EventId,
    /// How the ordering relationship entered the journal.
    declaration:          EdgeDeclaration,
}

/// One read-only view of every integration constraint at a journal generation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct IntegrationConstraintProjection {
    /// The journal generation from which every reservation and hold was rebuilt.
    pub(crate) generation:           ProjectionGeneration,
    /// The retained reservation facts required by a denial or board row.
    pub(crate) reservations:         Vec<IntegrationReservationFacts>,
    /// Only relationships that currently hold at the accompanying repository snapshot.
    holds:                           Vec<IntegrationHold>,
    /// Every durable ordering relationship with its state at this repository snapshot.
    pub(crate) ordering_constraints: Vec<IntegrationOrderingConstraint>,
    /// Every recorded deferral, including answers that a later sequence resolved.
    pub(crate) deferrals:            Vec<IntegrationDeferralConstraint>,
}

/// One durable ordering relationship and its already-derived repository state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct IntegrationOrderingConstraint {
    /// The stable relationship identity.
    pub(crate) edge_id:              EdgeId,
    /// The reservation whose protected work comes first.
    pub(crate) predecessor:          ReservationId,
    /// The reservation constrained by this relationship.
    pub(crate) successor:            ReservationId,
    /// Branch whose history orders this edge; presentation only.
    #[serde(skip)]
    pub(crate) ordering_target:      EdgeOrderingTarget,
    /// The exact approved overlap scopes that justified this relationship.
    pub(crate) scopes:               ReservationScopeSet,
    /// Why the order was selected.
    pub(crate) reason:               OrderingReason,
    /// The settled-or-unsettled state derived once for this snapshot.
    pub(crate) readiness:            EdgeReadiness,
    /// Whether acquisition declared the edge or a sequence resolved a deferral or ordered a pair.
    pub(crate) declaration:          EdgeDeclaration,
    /// The event that declared the edge.
    pub(crate) declaration_event_id: EventId,
}

/// How an overlap became a deferred integration decision.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeferralOrigin {
    /// A user explicitly deferred the ordering decision.
    UserAnswer,
    /// Enrollment preserved shared edits pending an ordering decision.
    Enrollment,
}

/// One durable symmetric deferral retained for current constraints and answer audit.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct IntegrationDeferralConstraint {
    /// The event that recorded the deferral answer.
    pub(crate) declaration_event_id: EventId,
    /// The reservation whose acquisition carried the answer.
    pub(crate) deferred:             ReservationId,
    /// The exact counterpart named by the answer.
    pub(crate) blocker:              ReservationId,
    /// The exact approved overlap scopes.
    pub(crate) scopes:               ReservationScopeSet,
    /// Why direction was deferred.
    pub(crate) reason:               OverlapAuthorizationReason,
    /// How the deferral entered the journal.
    pub(crate) origin:               DeferralOrigin,
    /// Whether the symmetric hold still applies.
    pub(crate) status:               IntegrationDeferralStatus,
}

/// Whether a recorded deferral still holds or has been answered by sequencing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IntegrationDeferralStatus {
    /// Neither direction has been selected yet.
    Unresolved,
    /// A later sequence selected a direction and ended the symmetric hold.
    Resolved,
}

/// Reservation material shared by the trunk gate and the later board renderer.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub(crate) struct IntegrationReservationFacts {
    /// The reservation these facts describe.
    pub(crate) reservation_id: ReservationId,
    /// The actor that acquired the reservation.
    actor:                     JournalActor,
    /// The plan-and-phase or explicit provenance supplied at acquisition.
    pub(crate) source:         ClaimSource,
    /// The caller's explanation of the protected work.
    pub(crate) purpose:        ReservationPurpose,
    /// The complete normalized footprint, not only one edge's overlap.
    pub(crate) scopes:         ReservationScopeSet,
    /// The reservation's replayed progress state.
    pub(crate) lifecycle:      PresentedReservationLifecycle,
    /// The commit whose newly-reachable appearance identifies this reservation.
    pub(crate) subject:        IntegrationSubject,
}

/// The commit identity available for matching a reservation to a proposed ref update.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum IntegrationSubject {
    /// This commit is the reservation's current integration subject.
    Commit { object_id: GitObjectId },
    /// The holder worktree had no resolvable current head.
    WorktreeHeadUnavailable,
    /// A terminal reservation without a checkpoint has no integration subject.
    NotApplicable,
}

/// A directed edge or symmetric deferral that currently prevents integration.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum IntegrationHold {
    /// A derived ordering edge still holds its successor.
    OrderingEdge {
        /// The stable edge identity.
        edge_id:         EdgeId,
        /// The reservation that must be incorporated first.
        predecessor:     ReservationId,
        /// The reservation this hold blocks.
        successor:       ReservationId,
        /// Branch whose history orders this edge; presentation only.
        #[serde(skip)]
        ordering_target: EdgeOrderingTarget,
        /// The exact approved overlap scopes that justified this edge.
        scopes:          ReservationScopeSet,
        /// Why the order was selected.
        reason:          OrderingReason,
        /// The structurally holding readiness value and its precise recovery case.
        readiness:       EdgeReadiness,
    },
    /// A defer answer holds both named endpoints until a direction is selected.
    DeferredOverlap {
        /// The claim event that first recorded this unresolved answer.
        declaration_event_id: EventId,
        /// The reservation whose claim carried the answer.
        deferred:             ReservationId,
        /// The exact counterpart named by that answer.
        blocker:              ReservationId,
        /// The exact approved overlap scopes.
        scopes:               ReservationScopeSet,
        /// Why the ordering decision was deferred.
        reason:               OverlapAuthorizationReason,
    },
}

impl IntegrationConstraintProjection {
    /// Find the retained facts for one reservation.
    pub(crate) fn reservation(
        &self,
        reservation_id: ReservationId,
    ) -> Result<&IntegrationReservationFacts, MissingReadinessFact> {
        self.reservations
            .iter()
            .find(|reservation| reservation.reservation_id == reservation_id)
            .ok_or(MissingReadinessFact::Reservation(reservation_id))
    }

    /// Iterate only holds that prevent this reservation from integrating now.
    pub(crate) fn holds_for(
        &self,
        reservation_id: ReservationId,
    ) -> impl Iterator<Item = &IntegrationHold> {
        self.holds
            .iter()
            .filter(move |hold| hold.blocks(reservation_id))
    }
}

impl IntegrationHold {
    /// Return whether an order puts a predecessor first that is not yet on the ordering target.
    pub(crate) const fn awaits_predecessor_landing(&self) -> bool {
        match self {
            Self::OrderingEdge { readiness, .. } => match readiness {
                EdgeReadiness::Holding { hold } => match hold {
                    EdgeHold::AwaitingPredecessorCheckpoint
                    | EdgeHold::PredecessorNotOnOrderingTarget { .. } => true,
                    EdgeHold::AwaitingSuccessorIncorporation => false,
                },
                EdgeReadiness::Cancelled | EdgeReadiness::Fulfilled => false,
            },
            Self::DeferredOverlap { .. } => false,
        }
    }

    /// Return whether this relationship currently blocks the supplied reservation.
    fn blocks(&self, reservation_id: ReservationId) -> bool {
        match self {
            Self::OrderingEdge { successor, .. } => *successor == reservation_id,
            Self::DeferredOverlap {
                deferred, blocker, ..
            } => *deferred == reservation_id || *blocker == reservation_id,
        }
    }
}

impl OrderingEdge {
    /// Derive this edge's current state without running git or consulting liveness.
    pub(crate) fn readiness(
        &self,
        repository_snapshot: &RepositorySnapshot,
    ) -> Result<EdgeReadiness, MissingReadinessFact> {
        let successor = repository_snapshot.reservation(self.after)?;
        match &successor.evidence {
            RepositoryReservationEvidence::Active
            | RepositoryReservationEvidence::Outstanding { .. } => {},
            RepositoryReservationEvidence::Released {
                disposition: release_disposition,
                ..
            }
            | RepositoryReservationEvidence::ReleasedWithoutCheckpoint {
                disposition: release_disposition,
            } => {
                return Ok(match release_disposition {
                    ReleaseDisposition::Abandoned(_)
                    | ReleaseDisposition::RetiredOrphan(_)
                    | ReleaseDisposition::KeptOnBranch(_)
                    | ReleaseDisposition::UnchangedScopes(_) => EdgeReadiness::Cancelled,
                    ReleaseDisposition::Integrated
                    | ReleaseDisposition::RewrittenIntegration(_) => EdgeReadiness::Fulfilled,
                });
            },
            RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint { .. } => {
                return Ok(EdgeReadiness::Fulfilled);
            },
        }
        let predecessor = repository_snapshot.reservation(self.before)?;
        match &predecessor.evidence {
            RepositoryReservationEvidence::Active => Ok(EdgeReadiness::Holding {
                hold: EdgeHold::AwaitingPredecessorCheckpoint,
            }),
            RepositoryReservationEvidence::ReleasedWithoutCheckpoint {
                disposition: release_disposition,
            }
            | RepositoryReservationEvidence::Released {
                disposition: release_disposition,
                ..
            } if matches!(
                release_disposition,
                ReleaseDisposition::Abandoned(_)
                    | ReleaseDisposition::RetiredOrphan(_)
                    | ReleaseDisposition::KeptOnBranch(_)
                    | ReleaseDisposition::UnchangedScopes(_)
            ) =>
            {
                Ok(EdgeReadiness::Cancelled)
            },
            RepositoryReservationEvidence::Outstanding {
                integration_status, ..
            }
            | RepositoryReservationEvidence::Released {
                integration_status, ..
            }
            | RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint {
                integration_status,
                ..
            } => self.checkpoint_readiness(repository_snapshot, integration_status),
            RepositoryReservationEvidence::ReleasedWithoutCheckpoint { .. } => {
                Ok(EdgeReadiness::Cancelled)
            },
        }
    }

    fn checkpoint_readiness(
        &self,
        repository_snapshot: &RepositorySnapshot,
        integration_evidence_status: &IntegrationEvidenceStatus,
    ) -> Result<EdgeReadiness, MissingReadinessFact> {
        let shared_target = self.shares_judging_target(repository_snapshot);
        let evidence = if shared_target {
            PredecessorOrderingEvidence::from(integration_evidence_status)
        } else {
            self.cross_target_evidence(repository_snapshot)?
        };
        match evidence {
            PredecessorOrderingEvidence::NotOnTarget(reason) if shared_target => {
                Ok(EdgeReadiness::Holding {
                    hold: EdgeHold::PredecessorNotOnOrderingTarget { evidence: reason },
                })
            },
            evidence => match repository_snapshot
                .successor_incorporation_evidence(self.before, self.after)?
            {
                SuccessorIncorporationEvidence::ProtectedTipAncestor
                | SuccessorIncorporationEvidence::IntegratedTrunkAncestor
                | SuccessorIncorporationEvidence::ScopedPatchEquivalent => {
                    Ok(EdgeReadiness::Fulfilled)
                },
                SuccessorIncorporationEvidence::NotIncorporated => Ok(match evidence {
                    PredecessorOrderingEvidence::OnTarget => EdgeReadiness::Holding {
                        hold: EdgeHold::AwaitingSuccessorIncorporation,
                    },
                    PredecessorOrderingEvidence::NotOnTarget(reason) => EdgeReadiness::Holding {
                        hold: EdgeHold::PredecessorNotOnOrderingTarget { evidence: reason },
                    },
                }),
                SuccessorIncorporationEvidence::ObjectUnknown => Ok(match evidence {
                    PredecessorOrderingEvidence::OnTarget => EdgeReadiness::Holding {
                        hold: EdgeHold::AwaitingSuccessorIncorporation,
                    },
                    PredecessorOrderingEvidence::NotOnTarget(_) => EdgeReadiness::Holding {
                        hold: EdgeHold::PredecessorNotOnOrderingTarget {
                            evidence: UnintegratedPredecessorEvidence::ObjectUnknown,
                        },
                    },
                }),
            },
        }
    }

    fn shares_judging_target(&self, repository_snapshot: &RepositorySnapshot) -> bool {
        matches!(
            (
                repository_snapshot.judging_target(self.before),
                repository_snapshot.judging_target(self.after),
            ),
            (
                snapshot::EdgeJudgingTarget::Branch(before),
                snapshot::EdgeJudgingTarget::Branch(after)
            ) if before == after
        )
    }

    fn ordering_target(&self, repository_snapshot: &RepositorySnapshot) -> EdgeOrderingTarget {
        if self.shares_judging_target(repository_snapshot) {
            match repository_snapshot.judging_target(self.before) {
                EdgeJudgingTarget::Branch(integration_target)
                    if &integration_target == repository_snapshot.repository_trunk_target() =>
                {
                    EdgeOrderingTarget::RepositoryTrunk(integration_target)
                },
                EdgeJudgingTarget::Branch(integration_target) => {
                    EdgeOrderingTarget::SharedTarget(integration_target)
                },
                EdgeJudgingTarget::Unavailable => EdgeOrderingTarget::Unavailable,
            }
        } else {
            match repository_snapshot.judging_target(self.before) {
                EdgeJudgingTarget::Branch(predecessor)
                    if &predecessor == repository_snapshot.repository_trunk_target() =>
                {
                    EdgeOrderingTarget::RepositoryTrunk(predecessor)
                },
                EdgeJudgingTarget::Branch(predecessor) => EdgeOrderingTarget::CrossTarget {
                    predecessor,
                    trunk: repository_snapshot.repository_trunk_target().clone(),
                },
                EdgeJudgingTarget::Unavailable => EdgeOrderingTarget::Unavailable,
            }
        }
    }

    fn cross_target_evidence(
        &self,
        repository_snapshot: &RepositorySnapshot,
    ) -> Result<PredecessorOrderingEvidence, MissingReadinessFact> {
        if matches!(
            repository_snapshot.judging_target(self.before),
            snapshot::EdgeJudgingTarget::Unavailable
        ) || matches!(
            repository_snapshot.judging_target(self.after),
            snapshot::EdgeJudgingTarget::Unavailable
        ) {
            return Ok(PredecessorOrderingEvidence::NotOnTarget(
                UnintegratedPredecessorEvidence::ObjectUnknown,
            ));
        }
        Ok(
            match repository_snapshot.cross_target_predecessor(self.before)? {
                CrossTargetPredecessorReachability::OnTrunk(_) => {
                    PredecessorOrderingEvidence::OnTarget
                },
                CrossTargetPredecessorReachability::NotOnTrunk => {
                    PredecessorOrderingEvidence::NotOnTarget(
                        UnintegratedPredecessorEvidence::NotIntegrated,
                    )
                },
                CrossTargetPredecessorReachability::ObjectUnknown => {
                    PredecessorOrderingEvidence::NotOnTarget(
                        UnintegratedPredecessorEvidence::ObjectUnknown,
                    )
                },
            },
        )
    }
}

/// Whether a predecessor has reached the branch that orders this edge.
#[derive(Clone, Copy)]
enum PredecessorOrderingEvidence {
    OnTarget,
    NotOnTarget(UnintegratedPredecessorEvidence),
}

impl From<&IntegrationEvidenceStatus> for PredecessorOrderingEvidence {
    fn from(integration_evidence_status: &IntegrationEvidenceStatus) -> Self {
        match integration_evidence_status {
            IntegrationEvidenceStatus::Integrated { .. } => Self::OnTarget,
            IntegrationEvidenceStatus::NotIntegrated => {
                Self::NotOnTarget(UnintegratedPredecessorEvidence::NotIntegrated)
            },
            IntegrationEvidenceStatus::TrunkRewritten => {
                Self::NotOnTarget(UnintegratedPredecessorEvidence::TrunkRewritten)
            },
            IntegrationEvidenceStatus::ObjectUnknown => {
                Self::NotOnTarget(UnintegratedPredecessorEvidence::ObjectUnknown)
            },
        }
    }
}

/// The derived state of one ordering edge at a repository snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum EdgeReadiness {
    /// The edge still prevents its successor from integrating.
    Holding {
        /// What the successor is waiting on.
        hold: EdgeHold,
    },
    /// A user-confirmed abandonment or orphan retirement ended the constraint.
    Cancelled,
    /// The successor's current head contains the predecessor tip or equivalent scoped content.
    Fulfilled,
}

/// Why an ordering edge still holds its successor back.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub(crate) enum EdgeHold {
    /// The predecessor has no protected checkpoint to be reachable from.
    AwaitingPredecessorCheckpoint,
    /// The predecessor is not on the edge's ordering target: the shared target for a
    /// same-target edge, or the repository trunk across targets.
    #[serde(rename = "predecessor_not_on_trunk")]
    PredecessorNotOnOrderingTarget {
        /// Which unproven case applies, and therefore how it is resolved.
        evidence: UnintegratedPredecessorEvidence,
    },
    /// The ordering target contains the predecessor; the successor has not incorporated it.
    AwaitingSuccessorIncorporation,
}

/// Why the edge's ordering target does not prove a predecessor's protected evidence.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UnintegratedPredecessorEvidence {
    /// The ordering target does not contain the protected tip yet; wait for it to land.
    NotIntegrated,
    /// A rewrite of the ordering target invalidated the recorded evidence; re-record it with
    /// `resolve --integrated-as <target-oid>`.
    TrunkRewritten,
    /// Berth cannot judge the predecessor; `cargo-berth release` on it names the cause.
    ObjectUnknown,
}

impl EdgeReadiness {
    /// Return whether this state still prevents the successor from integrating.
    pub(crate) const fn holds_successor(self) -> bool { matches!(self, Self::Holding { .. }) }
}

/// An ordering reason cannot contain only whitespace.
#[derive(Debug)]
pub(crate) struct EmptyOrderingReason;

impl Display for EmptyOrderingReason {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter.write_str("an ordering reason cannot be empty")
    }
}

impl Error for EmptyOrderingReason {}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::CrossTargetPredecessorEvidence;
    use super::CrossTargetPredecessorReachability;
    use super::EdgeDeclaration;
    use super::EdgeHold;
    use super::EdgeReadiness;
    use super::OrderingEdge;
    use super::OrderingOverlapScopeSet;
    use super::OrderingReason;
    use super::PredecessorSuccessorIncorporation;
    use super::RepositoryReservationEvidence;
    use super::RepositoryReservationSnapshot;
    use super::RepositorySnapshot;
    use super::SuccessorIncorporationEvidence;
    use super::TargetObservation;
    use super::UnintegratedPredecessorEvidence;
    use crate::ids::EdgeId;
    use crate::ids::EventId;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ScopeKind;
    use crate::reservation::IntegrationEvidenceStatus;
    use crate::reservation::ReleaseDisposition;
    use crate::worktree::WorktreeHead;
    use crate::worktree::WorktreeLiveness;

    const LIVE_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
    const RETAINED_SCOPE_PATH: &str = "src/shared.rs";

    #[test]
    fn recovered_predecessor_edge_is_awaiting_checkpoint_until_abandoned()
    -> Result<(), Box<dyn Error>> {
        let predecessor = ReservationId::new();
        let successor = ReservationId::new();
        let live_head = LIVE_HEAD.parse::<GitObjectId>()?;
        let ordering_edge = OrderingEdge {
            edge_id:              EdgeId::new(),
            before:               predecessor,
            after:                successor,
            scopes:               OrderingOverlapScopeSet(ReservationScopeSet::try_from(vec![
                ReservationScope {
                    path: RETAINED_SCOPE_PATH.parse::<ReservationScopePath>()?,
                    kind: ScopeKind::File,
                },
            ])?),
            reason:               OrderingReason("predecessor lands first".to_owned()),
            declaration_event_id: EventId::new(),
            declaration:          EdgeDeclaration::DeferredResolution,
        };
        let trunk = crate::ledger::IntegrationTarget::from_branch_argument("main")
            .map_err(std::io::Error::other)?;
        let snapshot_with_predecessor_evidence = |evidence| {
            RepositorySnapshot::new(
                trunk.clone(),
                std::collections::BTreeMap::from([(
                    trunk.clone(),
                    TargetObservation::ObjectUnknown,
                )]),
                std::collections::HashMap::new(),
                vec![
                    RepositoryReservationSnapshot {
                        reservation_id: predecessor,
                        worktree_liveness: WorktreeLiveness::Live,
                        worktree_head: WorktreeHead::Resolved(live_head.clone()),
                        evidence,
                    },
                    RepositoryReservationSnapshot {
                        reservation_id:    successor,
                        worktree_liveness: WorktreeLiveness::Live,
                        worktree_head:     WorktreeHead::Resolved(live_head.clone()),
                        evidence:          RepositoryReservationEvidence::Active,
                    },
                ],
                Vec::new(),
                super::CrossTargetPredecessorEvidence::default(),
            )
        };

        let recovered_edge_readiness = ordering_edge.readiness(
            &snapshot_with_predecessor_evidence(RepositoryReservationEvidence::Active),
        )?;
        assert_eq!(
            recovered_edge_readiness,
            EdgeReadiness::Holding {
                hold: EdgeHold::AwaitingPredecessorCheckpoint,
            }
        );
        assert!(recovered_edge_readiness.holds_successor());

        let abandoned_edge_readiness =
            ordering_edge.readiness(&snapshot_with_predecessor_evidence(
                RepositoryReservationEvidence::ReleasedWithoutCheckpoint {
                    disposition: ReleaseDisposition::Abandoned(
                        "predecessor work was discarded".parse()?,
                    ),
                },
            ))?;
        assert_eq!(abandoned_edge_readiness, EdgeReadiness::Cancelled);
        assert!(!abandoned_edge_readiness.holds_successor());
        let kept = snapshot_with_predecessor_evidence(
            RepositoryReservationEvidence::ReleasedWithoutCheckpoint {
                disposition: ReleaseDisposition::KeptOnBranch("later phase".parse()?),
            },
        );
        assert_eq!(ordering_edge.readiness(&kept)?, EdgeReadiness::Cancelled);
        let reversed = OrderingEdge {
            before: successor,
            after: predecessor,
            ..ordering_edge
        };
        assert_eq!(reversed.readiness(&kept)?, EdgeReadiness::Cancelled);
        Ok(())
    }

    #[test]
    fn cross_target_unknown_successor_read_preserves_unknown_hold() -> Result<(), Box<dyn Error>> {
        let predecessor = ReservationId::new();
        let successor = ReservationId::new();
        let head = LIVE_HEAD.parse::<GitObjectId>()?;
        let trunk = crate::ledger::IntegrationTarget::from_branch_argument("main")
            .map_err(std::io::Error::other)?;
        let integration = crate::ledger::IntegrationTarget::from_branch_argument("integration")
            .map_err(std::io::Error::other)?;
        let ordering_edge = OrderingEdge {
            edge_id:              EdgeId::new(),
            before:               predecessor,
            after:                successor,
            scopes:               OrderingOverlapScopeSet(ReservationScopeSet::try_from(vec![
                ReservationScope {
                    path: RETAINED_SCOPE_PATH.parse::<ReservationScopePath>()?,
                    kind: ScopeKind::File,
                },
            ])?),
            reason:               OrderingReason("predecessor lands first".to_owned()),
            declaration_event_id: EventId::new(),
            declaration:          EdgeDeclaration::DeferredResolution,
        };
        let snapshot = RepositorySnapshot::new(
            trunk.clone(),
            std::collections::BTreeMap::from([
                (trunk.clone(), TargetObservation::Resolved(head.clone())),
                (
                    integration.clone(),
                    TargetObservation::Resolved(head.clone()),
                ),
            ]),
            std::collections::HashMap::from([(predecessor, integration), (successor, trunk)]),
            vec![
                RepositoryReservationSnapshot {
                    reservation_id:    predecessor,
                    worktree_liveness: WorktreeLiveness::Live,
                    worktree_head:     WorktreeHead::Resolved(head.clone()),
                    evidence:          RepositoryReservationEvidence::Outstanding {
                        protected_tip:      head.clone().into(),
                        integration_status: IntegrationEvidenceStatus::NotIntegrated,
                    },
                },
                RepositoryReservationSnapshot {
                    reservation_id:    successor,
                    worktree_liveness: WorktreeLiveness::Live,
                    worktree_head:     WorktreeHead::Resolved(head.clone()),
                    evidence:          RepositoryReservationEvidence::Active,
                },
            ],
            vec![(
                predecessor,
                PredecessorSuccessorIncorporation::Classified(std::collections::HashMap::from([(
                    head,
                    SuccessorIncorporationEvidence::ObjectUnknown,
                )])),
            )],
            CrossTargetPredecessorEvidence::new(std::collections::HashMap::from([(
                predecessor,
                CrossTargetPredecessorReachability::NotOnTrunk,
            )])),
        );
        assert_eq!(
            ordering_edge.readiness(&snapshot)?,
            EdgeReadiness::Holding {
                hold: EdgeHold::PredecessorNotOnOrderingTarget {
                    evidence: UnintegratedPredecessorEvidence::ObjectUnknown,
                },
            }
        );
        Ok(())
    }
}
