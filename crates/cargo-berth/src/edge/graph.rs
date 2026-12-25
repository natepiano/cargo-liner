//! The replayed ordering graph, its deferrals and override answers, and edge-declaration
//! validation.

use std::collections::HashMap;
use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;

use super::CycleClosingEdge;
use super::DeferralOrigin;
use super::EdgeDeclaration;
use super::IntegrationConstraintProjection;
use super::IntegrationDeferralConstraint;
use super::IntegrationDeferralStatus;
use super::IntegrationHold;
use super::IntegrationOrderingConstraint;
use super::IntegrationReservationFacts;
use super::IntegrationSubject;
use super::MissingReadinessFact;
use super::OrderingCycleRepairPlan;
use super::OrderingDeclarationError;
use super::OrderingEdge;
use super::OrderingOverlapScopeSet;
use super::OrderingReason;
use super::RepositoryReservationEvidence;
use super::RepositoryReservationSnapshot;
use super::RepositorySnapshot;
use super::cycle;
use crate::answer::AuthorizedOverlapSet;
use crate::answer::ClaimSequenceBinding;
use crate::answer::ConflictAuthorization;
use crate::answer::ContradictedOrdering;
use crate::answer::OverlapAuthorizationReason;
use crate::answer::RecordedOrdering;
use crate::answer::SequencedBlocker;
use crate::answer::SequencedHolder;
use crate::ids::EdgeId;
use crate::ids::EventId;
use crate::ids::ProjectionGeneration;
use crate::ids::ReservationId;
use crate::ledger::AnswerSubject;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::OrderingDirection;
use crate::reservation::Reservation;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationLifecycle;
use crate::reservation::ReservationReplayError;
use crate::reservation::RetainedReservationSet;
use crate::worktree::WorktreeHead;

#[derive(Clone, Debug, Eq, PartialEq)]
struct DeferredOverlap {
    declaration_event_id: EventId,
    deferred:             ReservationId,
    blocker:              ReservationId,
    scopes:               OrderingOverlapScopeSet,
    reason:               OverlapAuthorizationReason,
    origin:               DeferralOrigin,
    resolved:             DeferralResolution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DeferralResolution {
    Pending,
    Resolved,
}

#[derive(Clone, Copy)]
struct DeferredOverlapEndpoints {
    deferred: ReservationId,
    blocker:  ReservationId,
}

/// One live edge of a holder, read from the side of the other reservation.
struct HolderEdge {
    reservation_id: ReservationId,
    edge_id:        EdgeId,
    direction:      OrderingDirection,
}

/// The shared scopes one `Override` answer recorded between its requester and the holder it
/// answered; a later `sequence` between the pair covers them.
#[derive(Clone, Debug, Eq, PartialEq)]
struct OverriddenOverlap {
    requester: ReservationId,
    blocker:   ReservationId,
    scopes:    OrderingOverlapScopeSet,
}

/// Ordering work performed on the current test thread, counted at its execution sites.
#[cfg(test)]
#[derive(Clone, Copy, Default)]
pub(crate) struct OrderingWork {
    pub(crate) graph_replays: usize,
    pub(crate) cycle_checks:  usize,
}

#[cfg(test)]
thread_local! {
    static ORDERING_WORK: std::cell::Cell<OrderingWork> = const {
        std::cell::Cell::new(OrderingWork { graph_replays: 0, cycle_checks: 0 })
    };
}

/// Observe actual replay and whole-operation check counts without resetting other work.
#[cfg(test)]
pub(crate) fn ordering_work() -> OrderingWork { ORDERING_WORK.get() }

/// Adjacency, unresolved deferrals, and override answers rebuilt from append-only facts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct OrderingGraph {
    vertices:            HashSet<ReservationId>,
    edges:               Vec<OrderingEdge>,
    edge_ids:            HashSet<EdgeId>,
    endpoint_pairs:      HashSet<(ReservationId, ReservationId)>,
    adjacency:           HashMap<ReservationId, Vec<ReservationId>>,
    deferrals:           Vec<DeferredOverlap>,
    deferral_indices:    HashMap<(ReservationId, ReservationId), Vec<usize>>,
    overridden_overlaps: Vec<OverriddenOverlap>,
}

/// Select the work commit without inventing a checkpoint for an absent holder.
fn reservation_integration_subject(snapshot: &RepositoryReservationSnapshot) -> IntegrationSubject {
    match &snapshot.evidence {
        RepositoryReservationEvidence::Active => match &snapshot.worktree_head {
            WorktreeHead::Resolved(object_id) => IntegrationSubject::Commit {
                object_id: object_id.clone(),
            },
            WorktreeHead::Unavailable => IntegrationSubject::WorktreeHeadUnavailable,
        },
        RepositoryReservationEvidence::Outstanding { protected_tip, .. }
        | RepositoryReservationEvidence::Released { protected_tip, .. } => {
            IntegrationSubject::Commit {
                object_id: protected_tip.as_ref().clone(),
            }
        },
        RepositoryReservationEvidence::IntegrationVerifiedWithoutCheckpoint {
            integration, ..
        } => IntegrationSubject::Commit {
            object_id: integration.work_head.clone(),
        },
        RepositoryReservationEvidence::ReleasedWithoutCheckpoint { .. } => {
            IntegrationSubject::NotApplicable
        },
    }
}

/// One ordering input. A checkpoint claim carries only the fields ordering uses.
pub(crate) enum OrderingReplayRecord<'a> {
    Claim {
        event_id:       EventId,
        reservation_id: ReservationId,
        authorization:  &'a ConflictAuthorization,
    },
    Event(&'a JournalEvent),
}

impl OrderingGraph {
    /// Rebuild vertices, unresolved deferrals, edges, and adjacency in append order.
    pub(crate) fn replay(
        events: &[JournalEvent],
        reservations: &ReservationFacts,
    ) -> Result<Self, EdgeReplayError> {
        Self::replay_records(events.iter().map(OrderingReplayRecord::Event), reservations)
    }

    pub(crate) fn replay_records<'a>(
        records: impl IntoIterator<Item = OrderingReplayRecord<'a>>,
        reservations: &ReservationFacts,
    ) -> Result<Self, EdgeReplayError> {
        #[cfg(test)]
        ORDERING_WORK.update(|mut work| {
            work.graph_replays += 1;
            work
        });
        let graph = Self::replay_allowing_cycle(records)?;
        if cycle::contains_cycle(&graph.adjacency)
            && cycle::contains_cycle(&graph.live_adjacency(&graph.adjacency, reservations))
        {
            return Err(EdgeReplayError::Cycle);
        }
        Ok(graph)
    }

    /// Find the first cycle-closing edge still live after every journalled replacement.
    /// Historical cycles already retired by a later fact require no further repair.
    pub(crate) fn cycle_repair_plan(
        events: &[JournalEvent],
        reservations: &ReservationFacts,
    ) -> Result<OrderingCycleRepairPlan, EdgeReplayError> {
        let graph = Self::replay_allowing_cycle(events.iter().map(OrderingReplayRecord::Event))?;
        let mut adjacency: HashMap<ReservationId, Vec<ReservationId>> = HashMap::new();
        let permanently_ended = graph.permanently_ended(reservations);
        for edge in &graph.edges {
            if permanently_ended(&edge.before) || permanently_ended(&edge.after) {
                continue;
            }
            if cycle::would_create_cycle(&adjacency, edge.before, edge.after) {
                return Ok(OrderingCycleRepairPlan::Retire(CycleClosingEdge {
                    edge_id:              edge.edge_id,
                    declaration_event_id: edge.declaration_event_id,
                    predecessor:          edge.before,
                    successor:            edge.after,
                }));
            }
            adjacency.entry(edge.before).or_default().push(edge.after);
        }
        Ok(OrderingCycleRepairPlan::Acyclic)
    }

    fn replay_allowing_cycle<'a>(
        records: impl IntoIterator<Item = OrderingReplayRecord<'a>>,
    ) -> Result<Self, EdgeReplayError> {
        let mut graph = Self::default();
        for record in records {
            match record {
                OrderingReplayRecord::Claim {
                    event_id,
                    reservation_id,
                    authorization,
                } => graph.apply_claim(reservation_id, authorization, event_id)?,
                OrderingReplayRecord::Event(event) => {
                    graph.apply_operation(&event.operation, event.event_id())?;
                },
            }
        }
        for edge in &graph.edges {
            if !graph.vertices.contains(&edge.before) {
                return Err(EdgeReplayError::UnknownEndpoint(edge.before));
            }
            if !graph.vertices.contains(&edge.after) {
                return Err(EdgeReplayError::UnknownEndpoint(edge.after));
            }
        }
        Ok(graph)
    }

    /// Use the vertices from before the transaction. New claims have no reservation row yet.
    fn ended_endpoints(
        &self,
        reservations: &ReservationFacts,
        ended: impl Fn(&Reservation) -> bool,
    ) -> impl Fn(&ReservationId) -> bool {
        let live = reservations
            .iter()
            .filter(|reservation| !ended(reservation))
            .map(Reservation::id)
            .collect::<HashSet<_>>();
        move |id| self.vertices.contains(id) && !live.contains(id)
    }

    /// A later observation can change an outstanding reservation's empty merge extent.
    fn permanently_ended(
        &self,
        reservations: &ReservationFacts,
    ) -> impl Fn(&ReservationId) -> bool {
        self.ended_endpoints(reservations, |reservation| {
            matches!(
                reservation.lifecycle(),
                ReservationLifecycle::Released { .. }
            )
        })
    }

    fn live_adjacency(
        &self,
        adjacency: &HashMap<ReservationId, Vec<ReservationId>>,
        reservations: &ReservationFacts,
    ) -> HashMap<ReservationId, Vec<ReservationId>> {
        let permanently_ended = self.permanently_ended(reservations);
        let mut live = adjacency.clone();
        live.retain(|id, successors| {
            successors.retain(|successor| !permanently_ended(successor));
            !permanently_ended(id)
        });
        live
    }

    fn ensure_live_acyclic(
        &self,
        adjacency: &HashMap<ReservationId, Vec<ReservationId>>,
        reservations: &ReservationFacts,
    ) -> Result<(), super::OrderingCycle> {
        if cycle::ensure_acyclic(adjacency).is_ok() {
            return Ok(());
        }
        cycle::ensure_acyclic(&self.live_adjacency(adjacency, reservations))
    }

    /// Check the graph after applying one complete declaration, including replacements.
    pub(super) fn check_acyclic(
        &self,
        declaration: EventId,
        original: &Self,
        reservations: &ReservationFacts,
    ) -> Result<(), OrderingDeclarationError> {
        #[cfg(test)]
        ORDERING_WORK.update(|mut work| {
            work.cycle_checks += 1;
            work
        });
        original
            .ensure_live_acyclic(&self.adjacency, reservations)
            .map_err(|cycle| {
                // The live graph was acyclic before this declaration.
                let Some(proposed) = self.edges.iter().rev().find(|edge| {
                    edge.declaration_event_id == declaration
                        && cycle.contains_edge(edge.before, edge.after)
                }) else {
                    return OrderingDeclarationError::Replay(EdgeReplayError::Cycle);
                };
                OrderingDeclarationError::Cycle {
                    cycle,
                    before: proposed.before,
                    after: proposed.after,
                }
            })
    }

    pub(super) fn apply_operation(
        &mut self,
        operation: &JournalOperation,
        event_id: EventId,
    ) -> Result<(), EdgeReplayError> {
        match operation {
                JournalOperation::Claim {
                    reservation_id,
                    authorization,
                    ..
                } => self.apply_claim(*reservation_id, authorization, event_id)?,
                JournalOperation::Widen {
                    reservation_id,
                    authorization,
                    ..
                } => {
                    self.apply_authorization(*reservation_id, authorization, event_id)?;
                },
                JournalOperation::Answer {
                    subject: AnswerSubject::Bound { reservation_id, .. },
                    authorizations,
                    ..
                } => {
                    for authorization in authorizations {
                        self.apply_authorization(
                            *reservation_id,
                            authorization,
                            event_id,
                        )?;
                    }
                },
                JournalOperation::ResolveDefer {
                    deferred_reservation_id,
                    blocker_reservation_id,
                    edge_id,
                    direction,
                    reason,
                } => self.apply_resolution(
                    *deferred_reservation_id,
                    *blocker_reservation_id,
                    *edge_id,
                    *direction,
                    reason.clone(),
                    event_id,
                )?,
                JournalOperation::Sequence {
                    predecessor,
                    successor,
                    edge_id,
                    scopes,
                    reason,
                } => self.add_edge(OrderingEdge {
                    edge_id:              *edge_id,
                    before:               *predecessor,
                    after:                *successor,
                    scopes:               OrderingOverlapScopeSet(scopes.clone()),
                    reason:               reason.clone(),
                    declaration_event_id: event_id,
                    declaration:          EdgeDeclaration::Sequence,
                })?,
                JournalOperation::RetireCyclicOrderingEdge { edge } => {
                    self.retire_cyclic_edge(edge)?;
                },
                JournalOperation::OverlapRefused { .. }
                | JournalOperation::Checkpoint { .. }
                | JournalOperation::Resnapshot { .. }
                | JournalOperation::Retarget { .. }
                | JournalOperation::UnrecordedTargetsPinned { .. }
                | JournalOperation::Renew { .. }
                | JournalOperation::Release { .. }
                | JournalOperation::Narrow { .. }
                | JournalOperation::IntegrateAbsentHolder { .. }
                | JournalOperation::ReplaceReleaseDisposition { .. }
                | JournalOperation::EvidenceRevalidated { .. }
                | JournalOperation::ScopedPatchEquivalenceChecked { .. }
                | JournalOperation::ScopedPatchComparisonAttempted { .. }
                | JournalOperation::SuccessorScopedPatchEquivalenceChecked { .. }
                | JournalOperation::SuccessorScopedPatchComparisonAttempted { .. }
                | JournalOperation::Incursion { .. }
                | JournalOperation::ResolveIncursion { .. }
                | JournalOperation::ForcedIntegrationPermit { .. }
                | JournalOperation::ConsumeForcedIntegrationPermit { .. }
                | JournalOperation::Bypass { .. }
                | JournalOperation::RebindWorktree { .. }
                | JournalOperation::SelectSessionReservation { .. }
                | JournalOperation::ClearSessionSelection { .. }
                | JournalOperation::RebindSessionReservation { .. }
            | JournalOperation::DelegatePhaseReservation { .. }
                | JournalOperation::MergeExtentObserved { .. }
                | JournalOperation::HolderMergeExtentObserved { .. }
                | JournalOperation::RelocateWorktree { .. }
                // `JournalOperation::Answer` with no `reservation_id` has no requester endpoint,
                // so it holds nothing at integration.
                | JournalOperation::Answer {
                    subject: AnswerSubject::Unbound,
                    ..
                } => {},
            }
        Ok(())
    }

    /// Return the number of durable ordering relationships.
    #[cfg(test)]
    pub(crate) const fn edge_count(&self) -> usize { self.edges.len() }

    /// Check the live ordering limit after the claim adds and replaces edges.
    pub(crate) fn claim_exceeds_live_ordering_limit(
        &self,
        requester: ReservationId,
        authorization: &ConflictAuthorization,
        reservations: &RetainedReservationSet,
        maximum: u32,
    ) -> bool {
        let added = match authorization {
            ConflictAuthorization::Sequence {
                blocker, direction, ..
            } => vec![directed_endpoints(requester, *blocker, *direction)],
            ConflictAuthorization::SequencePerHolder { holders, .. } => holders
                .iter()
                .map(|holder| directed_endpoints(requester, holder.blocker, holder.direction))
                .collect(),
            ConflictAuthorization::SequenceWithExistingEdges { holders, .. } => holders
                .iter()
                .filter_map(|binding| match binding {
                    ClaimSequenceBinding::NewEdge { holder, .. } => Some(directed_endpoints(
                        requester,
                        holder.blocker,
                        holder.direction,
                    )),
                    ClaimSequenceBinding::ExistingEdge { .. } => None,
                })
                .collect(),
            ConflictAuthorization::NoConflict
            | ConflictAuthorization::Enrollment { .. }
            | ConflictAuthorization::Defer { .. }
            | ConflictAuthorization::Override { .. }
            | ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. } => return false,
        };
        self.exceeds_live_ordering_limit(reservations, &added, authorization.replaced(), maximum)
    }

    /// Check the same live ordering limit for a sequence or deferral resolution.
    pub(crate) fn sequence_exceeds_live_ordering_limit(
        &self,
        edge: &PreparedOrderingEdge,
        reservations: &RetainedReservationSet,
        maximum: u32,
    ) -> bool {
        self.exceeds_live_ordering_limit(reservations, &[(edge.before, edge.after)], &[], maximum)
    }

    fn exceeds_live_ordering_limit(
        &self,
        reservations: &RetainedReservationSet,
        added: &[(ReservationId, ReservationId)],
        replaced: &[ContradictedOrdering],
        maximum: u32,
    ) -> bool {
        let terminal = self.ended_endpoints(reservations.checkpoint(), Reservation::is_terminal);
        let is_live = |(before, after): &(ReservationId, ReservationId)| {
            !terminal(before) && !terminal(after)
        };
        let mut added = added.iter().copied().filter(&is_live).peekable();
        if added.peek().is_none() {
            return false;
        }
        let replaced = replaced
            .iter()
            .map(|edge| edge.edge_id)
            .collect::<HashSet<_>>();
        let retained = self.edges.iter().filter_map(|edge| {
            let endpoints = (edge.before, edge.after);
            (is_live(&endpoints) && !replaced.contains(&edge.edge_id)).then_some(endpoints)
        });
        let mut adjacency = HashMap::<ReservationId, Vec<ReservationId>>::new();
        for (before, after) in retained.chain(added) {
            adjacency.entry(before).or_default().push(after);
        }
        let count = transitive_reduction_edge_count(&adjacency);
        u64::try_from(count).map_or(true, |count| count > u64::from(maximum))
    }

    /// Iterate each distinct predecessor exactly once with its direct successors.
    pub(crate) fn predecessors(&self) -> impl Iterator<Item = GraphPredecessor<'_>> {
        self.adjacency
            .iter()
            .filter(|(_, successors)| !successors.is_empty())
            .map(|(reservation_id, successors)| GraphPredecessor {
                reservation_id: *reservation_id,
                successors,
            })
    }

    /// Build the gate-and-board projection without exposing graph internals.
    pub(crate) fn integration_constraints(
        &self,
        retained_reservation_set: &RetainedReservationSet,
        repository_snapshot: &RepositorySnapshot,
        projection_generation: ProjectionGeneration,
    ) -> Result<IntegrationConstraintProjection, MissingReadinessFact> {
        let reservation_facts = retained_reservation_set
            .iter()
            .map(|reservation| {
                let repository_reservation_snapshot =
                    repository_snapshot.reservation(reservation.id())?;
                let integration_subject =
                    reservation_integration_subject(repository_reservation_snapshot);
                Ok(IntegrationReservationFacts {
                    reservation_id: reservation.id(),
                    actor:          reservation.actor().clone(),
                    source:         reservation.source().clone(),
                    purpose:        reservation.purpose().clone(),
                    scopes:         reservation.scopes().clone(),
                    lifecycle:      reservation.lifecycle().presentation(),
                    subject:        integration_subject,
                })
            })
            .collect::<Result<Vec<_>, MissingReadinessFact>>()?;
        let mut holds = Vec::new();
        let mut ordering_constraints = Vec::new();
        for edge in &self.edges {
            let edge_readiness = edge.readiness(repository_snapshot)?;
            ordering_constraints.push(IntegrationOrderingConstraint {
                edge_id:              edge.edge_id,
                predecessor:          edge.before,
                successor:            edge.after,
                ordering_target:      edge.ordering_target(repository_snapshot),
                scopes:               edge.scopes.0.clone(),
                reason:               edge.reason.clone(),
                readiness:            edge_readiness,
                declaration:          edge.declaration,
                declaration_event_id: edge.declaration_event_id,
            });
            if edge_readiness.holds_successor() {
                holds.push(IntegrationHold::OrderingEdge {
                    edge_id:         edge.edge_id,
                    predecessor:     edge.before,
                    successor:       edge.after,
                    ordering_target: edge.ordering_target(repository_snapshot),
                    scopes:          edge.scopes.0.clone(),
                    reason:          edge.reason.clone(),
                    readiness:       edge_readiness,
                });
            }
        }
        holds.extend(
            self.deferrals
                .iter()
                .filter(|deferral| deferral.resolved == DeferralResolution::Pending)
                .map(|deferral| IntegrationHold::DeferredOverlap {
                    declaration_event_id: deferral.declaration_event_id,
                    deferred:             deferral.deferred,
                    blocker:              deferral.blocker,
                    scopes:               deferral.scopes.0.clone(),
                    reason:               deferral.reason.clone(),
                }),
        );
        let deferrals = self
            .deferrals
            .iter()
            .map(|deferral| IntegrationDeferralConstraint {
                declaration_event_id: deferral.declaration_event_id,
                deferred:             deferral.deferred,
                blocker:              deferral.blocker,
                scopes:               deferral.scopes.0.clone(),
                reason:               deferral.reason.clone(),
                origin:               deferral.origin,
                status:               match deferral.resolved {
                    DeferralResolution::Pending => IntegrationDeferralStatus::Unresolved,
                    DeferralResolution::Resolved => IntegrationDeferralStatus::Resolved,
                },
            })
            .collect();
        Ok(IntegrationConstraintProjection {
            generation: projection_generation,
            reservations: reservation_facts,
            holds,
            ordering_constraints,
            deferrals,
        })
    }

    /// Validate and prepare one edge between two reservations.
    ///
    /// A pending deferral between the pair is resolved whatever either endpoint's lifecycle, so a
    /// deferral whose counterpart has ended can still be ordered. Without one, both endpoints must
    /// be live, and the edge covers the scopes of every `Override` answer between the pair, or
    /// the predecessor's reserved scopes when no answer joins them.
    pub(crate) fn prepare_edge(
        &self,
        before: ReservationId,
        after: ReservationId,
        reason: OrderingReason,
        retained_reservation_set: &RetainedReservationSet,
    ) -> Result<PreparedOrderingEdge, EdgeDeclarationRejection> {
        if before == after {
            return Err(EdgeDeclarationRejection::SameEndpoint);
        }
        if !self.vertices.contains(&before) {
            return Err(EdgeDeclarationRejection::UnknownEndpoint(before));
        }
        if !self.vertices.contains(&after) {
            return Err(EdgeDeclarationRejection::UnknownEndpoint(after));
        }
        if self.endpoint_pairs.contains(&(before, after)) {
            return Err(EdgeDeclarationRejection::Duplicate);
        }
        let mut proposed = self.adjacency.clone();
        proposed.entry(before).or_default().push(after);
        self.ensure_live_acyclic(&proposed, retained_reservation_set.checkpoint())
            .map_err(EdgeDeclarationRejection::Cycle)?;
        let (scopes, declaration) = if let Some(deferred_overlap_resolution) =
            self.deferred_overlap_between(before, after)?
        {
            (
                deferred_overlap_resolution.scopes,
                PreparedEdgeDeclaration::DeferredResolution(deferred_overlap_resolution.endpoints),
            )
        } else {
            let predecessor = live_reservation(retained_reservation_set, before)?;
            live_reservation(retained_reservation_set, after)?;
            let scopes = self
                .overridden_scopes_between(before, after)
                .unwrap_or_else(|| OrderingOverlapScopeSet(predecessor.scopes().clone()));
            (scopes, PreparedEdgeDeclaration::Sequence)
        };
        Ok(PreparedOrderingEdge {
            edge_id: EdgeId::new(),
            before,
            after,
            scopes,
            reason,
            declaration,
        })
    }

    /// Bind one holder to its recorded relationship or to a new edge for this claim.
    pub(crate) fn bind_claim_sequence(
        &self,
        requester: ReservationId,
        blocker: SequencedBlocker,
        reason: &OverlapAuthorizationReason,
    ) -> ClaimSequenceBinding {
        let (before, after) = directed_endpoints(requester, blocker.blocker, blocker.direction);
        self.edges
            .iter()
            .find(|edge| edge.before == before && edge.after == after)
            .map_or_else(
                || ClaimSequenceBinding::NewEdge {
                    holder: SequencedHolder {
                        blocker:   blocker.blocker,
                        direction: blocker.direction,
                        edge_id:   EdgeId::new(),
                    },
                    reason: reason.clone(),
                },
                |edge| ClaimSequenceBinding::ExistingEdge {
                    holder: SequencedHolder {
                        blocker:   blocker.blocker,
                        direction: blocker.direction,
                        edge_id:   edge.edge_id,
                    },
                    reason: OverlapAuthorizationReason::from(&edge.reason),
                },
            )
    }

    /// Return every live edge between the holder `sequenced_blocker` names and one of
    /// `requesters` that points the opposite way to the order the answer chose.
    ///
    /// `requesters` are the claimant's nonterminal reservations in its own coordination run and
    /// worktree. An edge in the answer's own direction is no contradiction. A new reservation
    /// may add its own edge beside it; a named reservation reuses the existing directed edge.
    pub(crate) fn contradicted_orderings(
        &self,
        sequenced_blocker: SequencedBlocker,
        requesters: &HashSet<ReservationId>,
    ) -> Vec<ContradictedOrdering> {
        let holder = sequenced_blocker.blocker;
        self.holder_edges(holder)
            .filter(|holder_edge| {
                holder_edge.direction != sequenced_blocker.direction
                    && requesters.contains(&holder_edge.reservation_id)
            })
            .map(|holder_edge| ContradictedOrdering {
                reservation_id: holder_edge.reservation_id,
                edge_id: holder_edge.edge_id,
                holder,
            })
            .collect()
    }

    /// Return what the graph records between `holder` and the claimant's worktree.
    ///
    /// The edges between `holder` and one of `requesters` give the direction. Without such an
    /// edge, an answer that joins `holder` with one of `worktree_reservations` gives this claim
    /// no direction.
    pub(crate) fn recorded_ordering(
        &self,
        holder: ReservationId,
        requesters: &HashSet<ReservationId>,
        worktree_reservations: &HashSet<ReservationId>,
    ) -> RecordedOrdering {
        let directions = self
            .holder_edges(holder)
            .filter(|holder_edge| requesters.contains(&holder_edge.reservation_id))
            .map(|holder_edge| holder_edge.direction)
            .collect::<Vec<_>>();
        match directions.as_slice() {
            [first, others @ ..] if others.iter().all(|direction| direction == first) => {
                RecordedOrdering::Directed(*first)
            },
            [_, ..] => RecordedOrdering::BothWays,
            [] if self.answer_joins(holder, worktree_reservations) => RecordedOrdering::Undirected,
            [] => RecordedOrdering::Unanswered,
        }
    }

    /// Return whether an edge, a deferral or an `Override` answer joins `holder` with one of
    /// `worktree_reservations`.
    fn answer_joins(
        &self,
        holder: ReservationId,
        worktree_reservations: &HashSet<ReservationId>,
    ) -> bool {
        let joins_worktree = |first: ReservationId, second: ReservationId| {
            (first == holder && worktree_reservations.contains(&second))
                || (second == holder && worktree_reservations.contains(&first))
        };
        self.holder_edges(holder)
            .any(|holder_edge| worktree_reservations.contains(&holder_edge.reservation_id))
            || self
                .deferrals
                .iter()
                .any(|deferral| joins_worktree(deferral.deferred, deferral.blocker))
            || self
                .overridden_overlaps
                .iter()
                .any(|overlap| joins_worktree(overlap.requester, overlap.blocker))
    }

    /// Return each live edge of `holder` with its direction for the other reservation.
    fn holder_edges(&self, holder: ReservationId) -> impl Iterator<Item = HolderEdge> {
        self.edges.iter().filter_map(move |edge| {
            let (reservation_id, direction) = match (edge.before == holder, edge.after == holder) {
                (true, false) => (edge.after, OrderingDirection::HolderBeforeRequester),
                (false, true) => (edge.before, OrderingDirection::RequesterBeforeHolder),
                (true, true) | (false, false) => return None,
            };
            Some(HolderEdge {
                reservation_id,
                edge_id: edge.edge_id,
                direction,
            })
        })
    }

    /// Return whether this predecessor still has a nonterminal dependent successor.
    pub(crate) fn has_nonterminal_dependent(
        &self,
        predecessor: ReservationId,
        retained_reservation_set: &RetainedReservationSet,
    ) -> Result<bool, ReservationReplayError> {
        for successor in self.adjacency.get(&predecessor).into_iter().flatten() {
            if retained_reservation_set.is_unloaded_settled(*successor) {
                continue;
            }
            let reservation = retained_reservation_set.reservation(*successor)?;
            if !matches!(
                reservation.lifecycle(),
                ReservationLifecycle::Released { .. }
            ) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Request each released predecessor that a replay did not load and a nonterminal successor
    /// depends on.
    ///
    /// Reconciliation keeps the retention ref of such a predecessor, so it must read its record.
    pub(crate) fn request_unloaded_predecessors(
        &self,
        retained_reservation_set: &RetainedReservationSet,
    ) {
        for predecessor in self.adjacency.keys() {
            if !retained_reservation_set.is_unloaded_settled(*predecessor) {
                continue;
            }
            match self.has_nonterminal_dependent(*predecessor, retained_reservation_set) {
                Ok(true) => retained_reservation_set.request_reservation(*predecessor),
                Ok(false) => {},
                Err(_) => retained_reservation_set.require_complete_history(),
            }
        }
    }

    /// Find released predecessors whose final nonterminal successor is ending now.
    pub(crate) fn retention_refs_retired_by_terminal(
        &self,
        terminal_successor: ReservationId,
        retained_reservation_set: &RetainedReservationSet,
    ) -> Result<Vec<ReservationId>, ReservationReplayError> {
        let mut predecessors = Vec::new();
        'predecessors: for edge in self
            .edges
            .iter()
            .filter(|edge| edge.after == terminal_successor)
        {
            let predecessor = retained_reservation_set.reservation(edge.before)?;
            if !matches!(
                predecessor.lifecycle(),
                ReservationLifecycle::Released { .. }
            ) {
                continue;
            }
            for successor in self.adjacency.get(&edge.before).into_iter().flatten() {
                if *successor == terminal_successor
                    || retained_reservation_set.is_unloaded_settled(*successor)
                {
                    continue;
                }
                if !matches!(
                    retained_reservation_set
                        .reservation(*successor)?
                        .lifecycle(),
                    ReservationLifecycle::Released { .. }
                ) {
                    continue 'predecessors;
                }
            }
            if !predecessors.contains(&edge.before) {
                predecessors.push(edge.before);
            }
        }
        Ok(predecessors)
    }

    fn apply_claim(
        &mut self,
        reservation_id: ReservationId,
        authorization: &ConflictAuthorization,
        event_id: EventId,
    ) -> Result<(), EdgeReplayError> {
        self.add_vertex(reservation_id);
        self.apply_authorization(reservation_id, authorization, event_id)
    }

    pub(crate) fn has_claim(&self, reservation_id: ReservationId) -> bool {
        self.vertices.contains(&reservation_id)
    }

    fn add_vertex(&mut self, reservation_id: ReservationId) {
        self.vertices.insert(reservation_id);
        self.adjacency.entry(reservation_id).or_default();
    }

    fn apply_authorization(
        &mut self,
        requester: ReservationId,
        authorization: &ConflictAuthorization,
        event_id: EventId,
    ) -> Result<(), EdgeReplayError> {
        match authorization {
            ConflictAuthorization::NoConflict
            | ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. } => Ok(()),
            ConflictAuthorization::Override {
                overlaps, blocker, ..
            } => {
                let scopes = OrderingOverlapScopeSet::from_authorized_overlaps(*blocker, overlaps)?;
                self.overridden_overlaps.push(OverriddenOverlap {
                    requester,
                    blocker: *blocker,
                    scopes,
                });
                Ok(())
            },
            ConflictAuthorization::Enrollment { overlaps } => {
                self.apply_enrollment_deferrals(requester, overlaps, event_id)
            },
            ConflictAuthorization::Defer {
                overlaps,
                blocker,
                reason,
            } => {
                let scopes = OrderingOverlapScopeSet::from_authorized_overlaps(*blocker, overlaps)?;
                self.add_deferral(
                    requester,
                    *blocker,
                    scopes,
                    reason.clone(),
                    event_id,
                    DeferralOrigin::UserAnswer,
                );
                Ok(())
            },
            ConflictAuthorization::Sequence {
                overlaps,
                blocker,
                direction,
                edge_id,
                reason,
                replaced,
            } => {
                self.remove_replaced_edges(replaced)?;
                let (before, after) = directed_endpoints(requester, *blocker, *direction);
                let scopes = OrderingOverlapScopeSet::from_authorized_overlaps(*blocker, overlaps)?;
                self.add_edge(OrderingEdge {
                    edge_id: *edge_id,
                    before,
                    after,
                    scopes,
                    reason: OrderingReason::from(reason),
                    declaration_event_id: event_id,
                    declaration: EdgeDeclaration::Acquisition,
                })
            },
            ConflictAuthorization::SequenceWithExistingEdges {
                overlaps,
                holders,
                replaced,
            } => {
                self.apply_claim_sequence_bindings(requester, overlaps, holders, replaced, event_id)
            },
            ConflictAuthorization::SequencePerHolder {
                overlaps,
                holders,
                reason,
                replaced,
            } => {
                self.remove_replaced_edges(replaced)?;
                holders.iter().try_for_each(|holder| {
                    let (before, after) =
                        directed_endpoints(requester, holder.blocker, holder.direction);
                    let scopes = OrderingOverlapScopeSet::from_authorized_overlaps(
                        holder.blocker,
                        overlaps,
                    )?;
                    self.add_edge(OrderingEdge {
                        edge_id: holder.edge_id,
                        before,
                        after,
                        scopes,
                        reason: OrderingReason::from(reason),
                        declaration_event_id: event_id,
                        declaration: EdgeDeclaration::Acquisition,
                    })
                })
            },
        }
    }

    /// Preserve one enrollment deferral per counterpart and its exact shared scopes.
    fn apply_enrollment_deferrals(
        &mut self,
        requester: ReservationId,
        authorized_overlap_set: &AuthorizedOverlapSet,
        event_id: EventId,
    ) -> Result<(), EdgeReplayError> {
        let reason = OverlapAuthorizationReason::enrollment();
        let mut counterparts = HashSet::new();
        for overlap in authorized_overlap_set.as_slice() {
            let blocker = overlap.reservation_id;
            if counterparts.insert(blocker) {
                let scopes = OrderingOverlapScopeSet::from_authorized_overlaps(
                    blocker,
                    authorized_overlap_set,
                )?;
                self.add_deferral(
                    requester,
                    blocker,
                    scopes,
                    reason.clone(),
                    event_id,
                    DeferralOrigin::Enrollment,
                );
            }
        }
        Ok(())
    }

    /// Replay new edges and scope approvals bound to existing edges without duplicating them.
    fn apply_claim_sequence_bindings(
        &mut self,
        requester: ReservationId,
        authorized_overlap_set: &AuthorizedOverlapSet,
        holders: &[ClaimSequenceBinding],
        replaced: &[ContradictedOrdering],
        event_id: EventId,
    ) -> Result<(), EdgeReplayError> {
        self.remove_replaced_edges(replaced)?;
        for binding in holders {
            let holder = binding.holder();
            let (before, after) = directed_endpoints(requester, holder.blocker, holder.direction);
            let scopes = OrderingOverlapScopeSet::from_authorized_overlaps(
                holder.blocker,
                authorized_overlap_set,
            )?;
            match binding {
                ClaimSequenceBinding::NewEdge { reason, .. } => {
                    self.add_edge(OrderingEdge {
                        edge_id: holder.edge_id,
                        before,
                        after,
                        scopes,
                        reason: OrderingReason::from(reason),
                        declaration_event_id: event_id,
                        declaration: EdgeDeclaration::Acquisition,
                    })?;
                },
                ClaimSequenceBinding::ExistingEdge { reason, .. } => {
                    let edge = self
                        .edges
                        .iter_mut()
                        .find(|edge| {
                            edge.edge_id == holder.edge_id
                                && edge.before == before
                                && edge.after == after
                                && edge.reason == OrderingReason::from(reason)
                        })
                        .ok_or(EdgeReplayError::InvalidExistingEdge(holder.edge_id))?;
                    edge.scopes = edge.scopes.with_added(&scopes);
                },
            }
        }
        Ok(())
    }

    fn add_deferral(
        &mut self,
        deferred: ReservationId,
        blocker: ReservationId,
        scopes: OrderingOverlapScopeSet,
        reason: OverlapAuthorizationReason,
        event_id: EventId,
        origin: DeferralOrigin,
    ) {
        let deferral_index = self.deferrals.len();
        self.deferrals.push(DeferredOverlap {
            declaration_event_id: event_id,
            deferred,
            blocker,
            scopes,
            reason,
            origin,
            resolved: DeferralResolution::Pending,
        });
        self.deferral_indices
            .entry((deferred, blocker))
            .or_default()
            .push(deferral_index);
    }

    fn apply_resolution(
        &mut self,
        deferred: ReservationId,
        blocker: ReservationId,
        edge_id: EdgeId,
        direction: OrderingDirection,
        reason: OrderingReason,
        event_id: EventId,
    ) -> Result<(), EdgeReplayError> {
        let matching = self
            .deferral_indices
            .get(&(deferred, blocker))
            .into_iter()
            .flatten()
            .copied()
            .filter(|index| self.deferrals[*index].resolved == DeferralResolution::Pending)
            .collect::<Vec<_>>();
        if matching.is_empty() {
            return Err(EdgeReplayError::MissingDeferral { deferred, blocker });
        }
        let scopes = OrderingOverlapScopeSet::combine(
            matching.iter().map(|index| &self.deferrals[*index].scopes),
        )
        .map_err(|()| EdgeReplayError::MissingAuthorizedScopes(blocker))?;
        for index in matching {
            self.deferrals[index].resolved = DeferralResolution::Resolved;
        }
        let (before, after) = directed_endpoints(deferred, blocker, direction);
        self.add_edge(OrderingEdge {
            edge_id,
            before,
            after,
            scopes,
            reason,
            declaration_event_id: event_id,
            declaration: EdgeDeclaration::DeferredResolution,
        })
    }

    /// Retire each edge a `--replace` answer recorded, before that answer adds its own.
    ///
    /// The retired identifier stays in `edge_ids`, so no later fact can reuse it.
    fn remove_replaced_edges(
        &mut self,
        replaced: &[ContradictedOrdering],
    ) -> Result<(), EdgeReplayError> {
        for contradicted_ordering in replaced {
            self.remove_edge(contradicted_ordering.edge_id)?;
        }
        Ok(())
    }

    /// Remove one live relationship while retaining its non-recyclable edge identity.
    fn remove_edge(&mut self, edge_id: EdgeId) -> Result<(), EdgeReplayError> {
        let index = self
            .edges
            .iter()
            .position(|edge| edge.edge_id == edge_id)
            .ok_or(EdgeReplayError::UnknownReplacedEdge(edge_id))?;
        let edge = self.edges.remove(index);
        self.endpoint_pairs.remove(&(edge.before, edge.after));
        if let Some(successors) = self.adjacency.get_mut(&edge.before) {
            successors.retain(|successor| *successor != edge.after);
        }
        Ok(())
    }

    /// Bind a repair retirement to the exact journalled relationship it reviewed.
    fn retire_cyclic_edge(&mut self, edge: &CycleClosingEdge) -> Result<(), EdgeReplayError> {
        if !self.edges.iter().any(|existing| {
            existing.edge_id == edge.edge_id
                && existing.declaration_event_id == edge.declaration_event_id
                && (existing.before, existing.after) == (edge.predecessor, edge.successor)
        }) {
            return Err(EdgeReplayError::UnknownReplacedEdge(edge.edge_id));
        }
        self.remove_edge(edge.edge_id)
    }

    fn add_edge(&mut self, edge: OrderingEdge) -> Result<(), EdgeReplayError> {
        if !self.edge_ids.insert(edge.edge_id) {
            return Err(EdgeReplayError::DuplicateEdgeId(edge.edge_id));
        }
        if !self.endpoint_pairs.insert((edge.before, edge.after)) {
            return Err(EdgeReplayError::DuplicateEdge {
                before: edge.before,
                after:  edge.after,
            });
        }
        self.adjacency
            .entry(edge.before)
            .or_default()
            .push(edge.after);
        self.edges.push(edge);
        Ok(())
    }

    /// Return the pending deferral between the pair, or `None` when no pending deferral joins it.
    fn deferred_overlap_between(
        &self,
        first: ReservationId,
        second: ReservationId,
    ) -> Result<Option<DeferredOverlapResolution>, EdgeDeclarationRejection> {
        let first_orientation = self
            .deferrals
            .iter()
            .filter(|deferral| {
                deferral.deferred == first
                    && deferral.blocker == second
                    && deferral.resolved == DeferralResolution::Pending
            })
            .collect::<Vec<_>>();
        let second_orientation = self
            .deferrals
            .iter()
            .filter(|deferral| {
                deferral.deferred == second
                    && deferral.blocker == first
                    && deferral.resolved == DeferralResolution::Pending
            })
            .collect::<Vec<_>>();
        let matching = match (first_orientation.is_empty(), second_orientation.is_empty()) {
            (true, true) => return Ok(None),
            (false, false) => return Err(EdgeDeclarationRejection::AmbiguousDeferral),
            (false, true) => first_orientation,
            (true, false) => second_orientation,
        };
        let deferred_overlap_endpoints = DeferredOverlapEndpoints {
            deferred: matching[0].deferred,
            blocker:  matching[0].blocker,
        };
        Ok(
            OrderingOverlapScopeSet::combine(matching.into_iter().map(|deferral| &deferral.scopes))
                .ok()
                .map(|scopes| DeferredOverlapResolution {
                    endpoints: deferred_overlap_endpoints,
                    scopes,
                }),
        )
    }

    /// Combine the scopes of every `Override` answer between the pair, in either direction.
    fn overridden_scopes_between(
        &self,
        first: ReservationId,
        second: ReservationId,
    ) -> Option<OrderingOverlapScopeSet> {
        OrderingOverlapScopeSet::combine(
            self.overridden_overlaps
                .iter()
                .filter(|overlap| {
                    (overlap.requester == first && overlap.blocker == second)
                        || (overlap.requester == second && overlap.blocker == first)
                })
                .map(|overlap| &overlap.scopes),
        )
        .ok()
    }
}

/// One distinct graph predecessor and its direct successors.
pub(crate) struct GraphPredecessor<'graph> {
    /// The reservation that must be incorporated first.
    pub(crate) reservation_id: ReservationId,
    /// Every reservation directly held by this predecessor.
    pub(crate) successors:     &'graph [ReservationId],
}

/// Which journal operation records a prepared edge.
#[derive(Clone, Copy)]
enum PreparedEdgeDeclaration {
    /// The edge resolves the pending deferral between these endpoints.
    DeferredResolution(DeferredOverlapEndpoints),
    /// The edge orders two live reservations that no pending deferral joins.
    Sequence,
}

/// An edge validated for one locked `ResolveDefer` or `Sequence` append.
pub(crate) struct PreparedOrderingEdge {
    edge_id:     EdgeId,
    before:      ReservationId,
    after:       ReservationId,
    scopes:      OrderingOverlapScopeSet,
    reason:      OrderingReason,
    declaration: PreparedEdgeDeclaration,
}

impl PreparedOrderingEdge {
    /// Build the sole journal operation that records this edge.
    pub(crate) fn operation(&self) -> JournalOperation {
        match self.declaration {
            PreparedEdgeDeclaration::DeferredResolution(deferral) => {
                let direction = if self.before == deferral.deferred {
                    OrderingDirection::RequesterBeforeHolder
                } else {
                    OrderingDirection::HolderBeforeRequester
                };
                JournalOperation::ResolveDefer {
                    deferred_reservation_id: deferral.deferred,
                    blocker_reservation_id: deferral.blocker,
                    edge_id: self.edge_id,
                    direction,
                    reason: self.reason.clone(),
                }
            },
            PreparedEdgeDeclaration::Sequence => JournalOperation::Sequence {
                predecessor: self.before,
                successor:   self.after,
                edge_id:     self.edge_id,
                scopes:      self.scopes.0.clone(),
                reason:      self.reason.clone(),
            },
        }
    }

    /// Pair the stable edge identity with the event that committed its declaration.
    pub(crate) fn into_edge(self, declaration_event_id: EventId) -> OrderingEdge {
        OrderingEdge {
            edge_id: self.edge_id,
            before: self.before,
            after: self.after,
            scopes: self.scopes,
            reason: self.reason,
            declaration_event_id,
            declaration: match self.declaration {
                PreparedEdgeDeclaration::DeferredResolution(_) => {
                    EdgeDeclaration::DeferredResolution
                },
                PreparedEdgeDeclaration::Sequence => EdgeDeclaration::Sequence,
            },
        }
    }
}

struct DeferredOverlapResolution {
    endpoints: DeferredOverlapEndpoints,
    scopes:    OrderingOverlapScopeSet,
}

/// A request to create an edge cannot be admitted to the current graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EdgeDeclarationRejection {
    /// At least one endpoint does not name a retained reservation.
    UnknownEndpoint(ReservationId),
    /// One reservation cannot precede itself.
    SameEndpoint,
    /// The exact directed relationship already exists.
    Duplicate,
    /// Adding the relationship would make the graph cyclic.
    Cycle(super::OrderingCycle),
    /// An endpoint has ended and no pending deferral joins the two endpoints.
    TerminalEndpoint(ReservationId),
    /// Deferrals in both requester directions make the journal operation ambiguous.
    AmbiguousDeferral,
}

impl Display for EdgeDeclarationRejection {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownEndpoint(reservation_id) => {
                write!(formatter, "reservation {reservation_id} does not exist")
            },
            Self::SameEndpoint => formatter.write_str("an ordering edge requires two reservations"),
            Self::Duplicate => formatter.write_str("that ordering edge already exists"),
            Self::Cycle(cycle) => {
                write!(formatter, "that ordering edge would create cycle {cycle}")
            },
            Self::TerminalEndpoint(reservation_id) => write!(
                formatter,
                "reservation {reservation_id} has ended, and no pending deferral joins it to the \
                 other reservation"
            ),
            Self::AmbiguousDeferral => formatter.write_str(
                "both reservations recorded defer answers; the ordering resolution is ambiguous",
            ),
        }
    }
}

/// Journal facts cannot be reconstructed as a valid ordering graph.
#[derive(Clone, Debug)]
pub(crate) enum EdgeReplayError {
    /// A scope authorization did not match a live edge identity, direction and reason.
    InvalidExistingEdge(EdgeId),
    /// An edge identifier appeared more than once.
    DuplicateEdgeId(EdgeId),
    /// A directed endpoint pair appeared more than once.
    DuplicateEdge {
        /// The predecessor endpoint.
        before: ReservationId,
        /// The successor endpoint.
        after:  ReservationId,
    },
    /// Reservation replay could not establish which ordering endpoints remain live.
    Reservation(Box<ReservationReplayError>),
    /// The live graph contains a directed cycle.
    Cycle,
    /// An authorization did not retain scopes for its named blocker.
    MissingAuthorizedScopes(ReservationId),
    /// A resolution did not match a preceding deferral.
    MissingDeferral {
        /// The reservation that recorded the defer answer.
        deferred: ReservationId,
        /// The blocker named by that answer.
        blocker:  ReservationId,
    },
    /// An edge names a reservation that no claim created.
    UnknownEndpoint(ReservationId),
    /// A `--replace` answer retired an edge that was not live when it was recorded.
    UnknownReplacedEdge(EdgeId),
    /// A repair could not bind a live edge to its original journal record.
    MissingDeclaration(EventId),
}

impl Display for EdgeReplayError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reservation(error) => Display::fmt(error, formatter),
            Self::InvalidExistingEdge(edge_id) => write!(
                formatter,
                "scope authorization names an invalid existing edge {edge_id}"
            ),
            Self::DuplicateEdgeId(edge_id) => {
                write!(
                    formatter,
                    "ordering edge id {edge_id} appears more than once"
                )
            },
            Self::DuplicateEdge { before, after } => {
                write!(
                    formatter,
                    "ordering edge {before} -> {after} appears more than once"
                )
            },
            Self::Cycle => formatter.write_str("replayed ordering edges contain a cycle"),
            Self::MissingAuthorizedScopes(blocker) => write!(
                formatter,
                "ordering authorization for blocker {blocker} has no matching scopes"
            ),
            Self::MissingDeferral { deferred, blocker } => write!(
                formatter,
                "defer resolution {deferred} against {blocker} has no pending deferral"
            ),
            Self::UnknownEndpoint(reservation_id) => {
                write!(
                    formatter,
                    "ordering edge names unknown reservation {reservation_id}"
                )
            },
            Self::UnknownReplacedEdge(edge_id) => write!(
                formatter,
                "replaced ordering edge {edge_id} is not a live edge"
            ),
            Self::MissingDeclaration(event_id) => write!(
                formatter,
                "ordering edge declaration {event_id} is absent from the journal"
            ),
        }
    }
}

impl Error for EdgeReplayError {}

/// Borrow a nonterminal endpoint. A vertex the retained set no longer holds was pruned after it
/// ended, so it is terminal too.
fn live_reservation(
    retained_reservation_set: &RetainedReservationSet,
    reservation_id: ReservationId,
) -> Result<&Reservation, EdgeDeclarationRejection> {
    retained_reservation_set
        .reservation(reservation_id)
        .ok()
        .filter(|reservation| !reservation.is_terminal())
        .ok_or(EdgeDeclarationRejection::TerminalEndpoint(reservation_id))
}

/// Count edges with no alternate path in a directed acyclic graph. The count ignores scopes.
fn transitive_reduction_edge_count(
    adjacency: &HashMap<ReservationId, Vec<ReservationId>>,
) -> usize {
    let mut pending = Vec::new();
    let mut reachable = HashSet::new();
    let mut count = 0;
    for successors in adjacency.values() {
        if successors.len() == 1 {
            count += 1;
            continue;
        }
        // Start two edges away. A direct successor reached from here has an alternate path.
        pending.extend(
            successors
                .iter()
                .flat_map(|successor| adjacency.get(successor).into_iter().flatten())
                .copied(),
        );
        while let Some(vertex) = pending.pop() {
            if reachable.insert(vertex) {
                pending.extend(adjacency.get(&vertex).into_iter().flatten().copied());
            }
        }
        count += successors
            .iter()
            .filter(|successor| !reachable.contains(*successor))
            .count();
        reachable.clear();
    }
    count
}

const fn directed_endpoints(
    requester: ReservationId,
    blocker: ReservationId,
    direction: OrderingDirection,
) -> (ReservationId, ReservationId) {
    match direction {
        OrderingDirection::RequesterBeforeHolder => (requester, blocker),
        OrderingDirection::HolderBeforeRequester => (blocker, requester),
    }
}

#[cfg(test)]
pub(crate) use tests::released_cycle_events;

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::error::Error;
    use std::io;

    use super::DeferralResolution;
    use super::EdgeReplayError;
    use super::OrderingDeclarationError;
    use super::OrderingGraph;
    use crate::answer::AuthorizedOverlap;
    use crate::answer::AuthorizedOverlapSet;
    use crate::answer::ClaimSequenceBinding;
    use crate::answer::ConflictAuthorization;
    use crate::answer::ContradictedOrdering;
    use crate::answer::OverlapScopeRevision;
    use crate::answer::RecordedOrdering;
    use crate::answer::SequencedBlocker;
    use crate::answer::SequencedHolder;
    use crate::edge::DeferralOrigin;
    use crate::edge::EdgeDeclaration;
    use crate::ids::CoordinationRunId;
    use crate::ids::EdgeId;
    use crate::ids::EventId;
    use crate::ids::RepoInstanceId;
    use crate::ids::ReservationId;
    use crate::ids::WorktreeId;
    use crate::ledger::ClaimSource;
    use crate::ledger::JournalEvent;
    use crate::ledger::JournalOperation;
    use crate::ledger::OrderingDirection;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ScopeKind;
    use crate::reservation::RetainedReservationSet;

    fn replay_graph(events: &[JournalEvent]) -> Result<OrderingGraph, EdgeReplayError> {
        let reservations = RetainedReservationSet::replay(events)
            .map_err(|error| EdgeReplayError::Reservation(Box::new(error)))?;
        OrderingGraph::replay(events, reservations.checkpoint())
    }

    #[derive(Clone, Copy)]
    enum MiddleReservation {
        Active,
        EmptyOutstanding,
        Released,
        Pruned,
    }

    struct OrderingChain {
        first:  ReservationId,
        middle: ReservationId,
        last:   ReservationId,
        events: Vec<JournalEvent>,
    }

    impl OrderingChain {
        fn new(state: MiddleReservation) -> Result<Self, Box<dyn Error>> {
            let first = ReservationId::new();
            let middle = ReservationId::new();
            let last = ReservationId::new();
            let mut events = vec![
                enrolled_claim(first, &ConflictAuthorization::NoConflict)?,
                Self::ordered_claim(middle, &[first])?,
            ];
            let operations = match state {
                MiddleReservation::Active => vec![],
                MiddleReservation::Released | MiddleReservation::Pruned => {
                    vec![serde_json::json!({"op":"release", "reservation_id":middle,
                        "disposition":{"kind":"retired_orphan","evidence":"ended fixture"}})]
                },
                MiddleReservation::EmptyOutstanding => vec![
                    serde_json::json!({"op":"checkpoint","reservation_id":middle,
                        "protected_tip":"2222222222222222222222222222222222222222",
                        "trunk_snapshot":"1111111111111111111111111111111111111111"}),
                    serde_json::json!({"op":"merge_extent_observed","reservation_id":middle,
                        "run_status":"ended","extent":{"status":"empty","key":{
                            "trunk":"1111111111111111111111111111111111111111",
                            "head":"2222222222222222222222222222222222222222",
                            "working_tree":{"tracked_paths":[],"untracked_paths":[]}}}}),
                ],
            };
            for operation in operations {
                let mut event = enrolled_claim(middle, &ConflictAuthorization::NoConflict)?;
                event.actor = events[1].actor.clone();
                event.operation = serde_json::from_value(operation)?;
                events.push(event);
            }
            Ok(Self {
                first,
                middle,
                last,
                events,
            })
        }

        fn ordered_claim(
            id: ReservationId,
            blockers: &[ReservationId],
        ) -> Result<JournalEvent, Box<dyn Error>> {
            let holders = blockers
                .iter()
                .enumerate()
                .map(|(index, blocker)| SequencedHolder {
                    blocker:   *blocker,
                    direction: if index == 0 {
                        OrderingDirection::HolderBeforeRequester
                    } else {
                        OrderingDirection::RequesterBeforeHolder
                    },
                    edge_id:   EdgeId::new(),
                })
                .collect();
            enrolled_claim(
                id,
                &ConflictAuthorization::SequencePerHolder {
                    overlaps: overlaps_with(blockers)?,
                    holders,
                    reason: "order shared work".parse()?,
                    replaced: Vec::new(),
                },
            )
        }

        fn closing_claim(&self) -> Result<JournalEvent, Box<dyn Error>> {
            Self::ordered_claim(self.last, &[self.middle, self.first])
        }
    }

    pub(crate) fn released_cycle_events() -> Result<Vec<JournalEvent>, Box<dyn Error>> {
        let mut chain = OrderingChain::new(MiddleReservation::Released)?;
        chain.events.push(chain.closing_claim()?);
        Ok(chain.events)
    }

    #[test]
    fn ordering_cycle_sequence_ignores_only_permanent_ends() -> Result<(), Box<dyn Error>> {
        for state in [
            MiddleReservation::Active,
            MiddleReservation::EmptyOutstanding,
            MiddleReservation::Released,
            MiddleReservation::Pruned,
        ] {
            let mut chain = OrderingChain::new(state)?;
            chain
                .events
                .push(OrderingChain::ordered_claim(chain.last, &[chain.middle])?);
            let reservations = if matches!(state, MiddleReservation::Pruned) {
                RetainedReservationSet::replay(&[
                    chain.events[0].clone(),
                    chain.events.last().ok_or("missing claim")?.clone(),
                ])?
            } else {
                RetainedReservationSet::replay(&chain.events)?
            };
            let graph = OrderingGraph::replay(&chain.events, reservations.checkpoint())?;
            let result = graph.prepare_edge(
                chain.last,
                chain.first,
                "order shared work".parse()?,
                &reservations,
            );
            match state {
                MiddleReservation::Released | MiddleReservation::Pruned => {
                    result.map_err(|error| error.to_string())?;
                },
                MiddleReservation::Active | MiddleReservation::EmptyOutstanding => {
                    let Err(super::EdgeDeclarationRejection::Cycle(cycle)) = result else {
                        return Err("expected a named cycle".into());
                    };
                    assert!(cycle.contains_edge(chain.last, chain.first));
                },
            }
        }
        Ok(())
    }

    #[test]
    fn ordering_cycle_new_claim_counts_as_live() -> Result<(), Box<dyn Error>> {
        for state in [
            MiddleReservation::Active,
            MiddleReservation::EmptyOutstanding,
            MiddleReservation::Released,
        ] {
            let chain = OrderingChain::new(state)?;
            let reservations = RetainedReservationSet::replay(&chain.events)?;
            let original = OrderingGraph::replay(&chain.events, reservations.checkpoint())?;
            let mut graph = original.clone();
            let claim = chain.closing_claim()?;
            graph.apply_operation(&claim.operation, claim.event_id())?;
            let result =
                graph.check_acyclic(claim.event_id(), &original, reservations.checkpoint());
            if matches!(state, MiddleReservation::Released) {
                assert!(result.is_ok(), "{result:?}");
            } else {
                let Err(OrderingDeclarationError::Cycle { cycle, .. }) = result else {
                    return Err("expected a named cycle".into());
                };
                assert!(cycle.contains_edge(chain.last, chain.first));
            }
        }
        Ok(())
    }

    #[test]
    fn ordering_cycle_replay_keeps_released_edges() -> Result<(), Box<dyn Error>> {
        let events = released_cycle_events()?;
        assert_eq!(replay_graph(&events)?.edge_count(), 3);
        Ok(())
    }

    #[test]
    fn ordering_cycle_repair_ignores_released_edges() -> Result<(), Box<dyn Error>> {
        let events = released_cycle_events()?;
        assert!(matches!(
            OrderingGraph::cycle_repair_plan(
                &events,
                RetainedReservationSet::replay(&events)?.checkpoint()
            )?,
            super::OrderingCycleRepairPlan::Acyclic
        ));
        let mut chain = OrderingChain::new(MiddleReservation::Active)?;
        chain.events.push(chain.closing_claim()?);
        let reservations = RetainedReservationSet::replay(&chain.events)?;
        let plan = OrderingGraph::cycle_repair_plan(&chain.events, reservations.checkpoint())?;
        assert!(matches!(plan, super::OrderingCycleRepairPlan::Retire(edge)
            if edge.predecessor == chain.last && edge.successor == chain.first));
        Ok(())
    }

    #[test]
    fn existing_edge_scope_bindings_preserve_identity_and_reject_changed_relationships()
    -> Result<(), Box<dyn Error>> {
        let holder = ReservationId::new();
        let requester = ReservationId::new();
        let edge_id = EdgeId::new();
        let reason = "holder integrates first".parse()?;
        let events = [
            enrolled_claim(holder, &ConflictAuthorization::NoConflict)?,
            enrolled_claim(
                requester,
                &ConflictAuthorization::Sequence {
                    overlaps: overlaps_with(&[holder])?,
                    blocker: holder,
                    direction: OrderingDirection::HolderBeforeRequester,
                    edge_id,
                    reason,
                    replaced: Vec::new(),
                },
            )?,
        ];
        let mut graph = replay_graph(&events)?;
        let binding = graph.bind_claim_sequence(
            requester,
            SequencedBlocker {
                blocker:   holder,
                direction: OrderingDirection::HolderBeforeRequester,
            },
            &"a later claim's reason".parse()?,
        );
        assert!(
            matches!(&binding, ClaimSequenceBinding::ExistingEdge { reason, .. } if reason.to_string() == "holder integrates first")
        );
        assert_eq!(binding.holder().edge_id, edge_id);
        let added = scopes_at("extra.rs")?;
        let overlap = AuthorizedOverlapSet::from(AuthorizedOverlap {
            reservation_id: holder,
            scope_revision: OverlapScopeRevision::from(&added),
            scopes:         added.into(),
        });
        let authorization = ConflictAuthorization::SequenceWithExistingEdges {
            overlaps: overlap.clone(),
            holders:  vec![binding.clone()],
            replaced: Vec::new(),
        };
        graph.apply_authorization(requester, &authorization, EventId::new())?;
        assert_eq!(graph.edge_count(), 1);
        assert_eq!(graph.edges[0].edge_id, edge_id);
        assert_eq!(graph.edges[0].scopes.0.as_slice().len(), 2);
        for (changed_id, changed_direction, changed_reason) in [
            (
                EdgeId::new(),
                OrderingDirection::HolderBeforeRequester,
                binding.reason().clone(),
            ),
            (
                edge_id,
                OrderingDirection::RequesterBeforeHolder,
                binding.reason().clone(),
            ),
            (
                edge_id,
                OrderingDirection::HolderBeforeRequester,
                "changed reason".parse()?,
            ),
        ] {
            let invalid_conflict_authorization = ConflictAuthorization::SequenceWithExistingEdges {
                overlaps: overlap.clone(),
                holders:  vec![ClaimSequenceBinding::ExistingEdge {
                    holder: SequencedHolder {
                        blocker:   holder,
                        direction: changed_direction,
                        edge_id:   changed_id,
                    },
                    reason: changed_reason,
                }],
                replaced: Vec::new(),
            };
            assert!(matches!(
                graph.apply_authorization(
                    requester,
                    &invalid_conflict_authorization,
                    EventId::new()
                ),
                Err(EdgeReplayError::InvalidExistingEdge(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn enrolled_claim_replay_defers_each_counterpart_once() -> Result<(), Box<dyn Error>> {
        let first = ReservationId::new();
        let second = ReservationId::new();
        let third = ReservationId::new();
        let events = [
            enrolled_claim(first, &ConflictAuthorization::NoConflict)?,
            enrolled_claim(second, &enrollment(&[first])?)?,
            enrolled_claim(third, &enrollment(&[first, second])?)?,
        ];

        let graph = replay_graph(&events)?;

        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.vertices.len(), 3);
        assert_eq!(graph.deferrals.len(), 3);
        for (deferred, blocker, declaration_event_id) in [
            (second, first, events[1].event_id()),
            (third, first, events[2].event_id()),
            (third, second, events[2].event_id()),
        ] {
            let matching = graph
                .deferrals
                .iter()
                .filter(|deferral| deferral.deferred == deferred && deferral.blocker == blocker)
                .collect::<Vec<_>>();
            assert_eq!(matching.len(), 1);
            let deferral = matching[0];
            assert_eq!(deferral.declaration_event_id, declaration_event_id);
            assert_eq!(deferral.origin, DeferralOrigin::Enrollment);
            assert_eq!(deferral.resolved, DeferralResolution::Pending);
            assert_eq!(deferral.scopes.0, shared_scopes()?);
            assert!(deferral.reason.to_string().starts_with("Enrollment"));
        }
        Ok(())
    }

    #[test]
    fn enrollment_deferral_resolves_with_either_integration_order() -> Result<(), Box<dyn Error>> {
        let counterpart = ReservationId::new();
        let enrolled = ReservationId::new();
        let other_counterpart = ReservationId::new();
        let events = [
            enrolled_claim(counterpart, &ConflictAuthorization::NoConflict)?,
            enrolled_claim(other_counterpart, &ConflictAuthorization::NoConflict)?,
            enrolled_claim(enrolled, &enrollment(&[counterpart, other_counterpart])?)?,
        ];
        let retained_reservation_set = RetainedReservationSet::replay(&events)?;
        for (before, after) in [(enrolled, counterpart), (counterpart, enrolled)] {
            let mut graph = replay_graph(&events)?;
            let prepared_ordering_edge = graph
                .prepare_edge(
                    before,
                    after,
                    "land in this order".parse()?,
                    &retained_reservation_set,
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
            let JournalOperation::ResolveDefer {
                deferred_reservation_id,
                blocker_reservation_id,
                edge_id,
                direction,
                reason,
            } = prepared_ordering_edge.operation()
            else {
                return Err(io::Error::other("expected a deferral resolution").into());
            };
            let resolution_event_id = EventId::new();

            graph.apply_resolution(
                deferred_reservation_id,
                blocker_reservation_id,
                edge_id,
                direction,
                reason,
                resolution_event_id,
            )?;

            assert_eq!(graph.edge_count(), 1);
            let edge = &graph.edges[0];
            assert_eq!((edge.before, edge.after), (before, after));
            assert_eq!(edge.scopes.0, shared_scopes()?);
            assert_eq!(edge.declaration, EdgeDeclaration::DeferredResolution);
            assert_eq!(edge.declaration_event_id, resolution_event_id);
            assert_eq!(graph.deferrals[0].resolved, DeferralResolution::Resolved);
            assert_eq!(graph.deferrals[1].resolved, DeferralResolution::Pending);
            assert!(matches!(
                graph.deferred_overlap_between(before, after),
                Ok(None)
            ));
            assert!(matches!(
                graph.deferred_overlap_between(enrolled, other_counterpart),
                Ok(Some(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn sequence_without_deferral_covers_override_or_predecessor_scopes()
    -> Result<(), Box<dyn Error>> {
        let holder = ReservationId::new();
        let requester = ReservationId::new();
        let unanswered = ReservationId::new();
        let events = [
            enrolled_claim(holder, &ConflictAuthorization::NoConflict)?,
            enrolled_claim_at(
                requester,
                "requester.rs",
                &ConflictAuthorization::Override {
                    overlaps: overlaps_with(&[holder])?,
                    blocker:  holder,
                    reason:   "whichever lands first".parse()?,
                },
            )?,
            enrolled_claim_at(
                unanswered,
                "unanswered.rs",
                &ConflictAuthorization::NoConflict,
            )?,
        ];
        let graph = replay_graph(&events)?;
        let retained_reservation_set = RetainedReservationSet::replay(&events)?;

        for (before, after, expected_scopes) in [
            (holder, requester, shared_scopes()?),
            (unanswered, holder, scopes_at("unanswered.rs")?),
        ] {
            let prepared_ordering_edge = graph
                .prepare_edge(
                    before,
                    after,
                    "hold the lane".parse()?,
                    &retained_reservation_set,
                )
                .map_err(|error| io::Error::other(error.to_string()))?;
            let JournalOperation::Sequence {
                predecessor,
                successor,
                scopes,
                ..
            } = prepared_ordering_edge.operation()
            else {
                return Err(io::Error::other("expected a sequence operation").into());
            };
            assert_eq!((predecessor, successor), (before, after));
            assert_eq!(scopes, expected_scopes);
            assert_eq!(
                prepared_ordering_edge.into_edge(EventId::new()).declaration,
                EdgeDeclaration::Sequence
            );
        }
        Ok(())
    }

    /// A `--replace` answer retires the edge it contradicts in the record that adds its own, so
    /// replay holds only the re-ruled order; a replaced edge that is not live refuses replay.
    #[test]
    fn replaced_edge_retires_before_the_reruled_order_is_added() -> Result<(), Box<dyn Error>> {
        let holder = ReservationId::new();
        let earlier = ReservationId::new();
        let reruled = ReservationId::new();
        let earlier_edge = EdgeId::new();
        let reruled_edge = EdgeId::new();
        let sequence = |direction, edge_id, replaced| -> Result<_, Box<dyn Error>> {
            Ok(ConflictAuthorization::Sequence {
                overlaps: overlaps_with(&[holder])?,
                blocker: holder,
                direction,
                edge_id,
                reason: "the holder's order was re-ruled".parse()?,
                replaced,
            })
        };
        let contradicted = ContradictedOrdering {
            reservation_id: earlier,
            edge_id: earlier_edge,
            holder,
        };
        let holder_claim = enrolled_claim(holder, &ConflictAuthorization::NoConflict)?;
        let earlier_claim = enrolled_claim(
            earlier,
            &sequence(
                OrderingDirection::RequesterBeforeHolder,
                earlier_edge,
                Vec::new(),
            )?,
        )?;
        let reruled_claim = enrolled_claim(
            reruled,
            &sequence(
                OrderingDirection::HolderBeforeRequester,
                reruled_edge,
                vec![contradicted],
            )?,
        )?;
        let after_holder = SequencedBlocker {
            blocker:   holder,
            direction: OrderingDirection::HolderBeforeRequester,
        };
        let before_holder = SequencedBlocker {
            blocker:   holder,
            direction: OrderingDirection::RequesterBeforeHolder,
        };

        let graph = replay_graph(&[holder_claim.clone(), earlier_claim.clone()])?;
        let earlier_requester = HashSet::from([earlier]);
        assert_eq!(
            graph.contradicted_orderings(after_holder, &earlier_requester),
            vec![contradicted]
        );
        assert_eq!(
            graph.contradicted_orderings(before_holder, &earlier_requester),
            Vec::new()
        );

        let graph = replay_graph(&[holder_claim.clone(), earlier_claim, reruled_claim.clone()])?;
        assert_eq!(graph.edge_count(), 1);
        assert_eq!(
            graph.contradicted_orderings(after_holder, &HashSet::from([earlier, reruled])),
            Vec::new()
        );

        assert!(matches!(
            replay_graph(&[holder_claim, reruled_claim]),
            Err(EdgeReplayError::UnknownReplacedEdge(edge_id)) if edge_id == earlier_edge
        ));
        Ok(())
    }

    /// An edge gives its direction. An answer without an edge gives no direction. A holder without
    /// an answer stays unanswered.
    #[test]
    fn a_recorded_ordering_reads_edges_before_answers_without_a_direction()
    -> Result<(), Box<dyn Error>> {
        let ordered = ReservationId::new();
        let overridden = ReservationId::new();
        let unanswered = ReservationId::new();
        let requester = ReservationId::new();
        let sibling = ReservationId::new();
        let mut events = [ordered, overridden, unanswered]
            .into_iter()
            .map(|holder| enrolled_claim(holder, &ConflictAuthorization::NoConflict))
            .collect::<Result<Vec<_>, _>>()?;
        events.push(OrderingChain::ordered_claim(requester, &[ordered])?);
        events.push(enrolled_claim(
            sibling,
            &ConflictAuthorization::Override {
                overlaps: overlaps_with(&[overridden])?,
                blocker:  overridden,
                reason:   "both edit the shared file".parse()?,
            },
        )?);
        let graph = replay_graph(&events)?;
        let requesters = HashSet::from([requester]);
        let worktree_reservations = HashSet::from([requester, sibling]);
        let ordering =
            |holder| graph.recorded_ordering(holder, &requesters, &worktree_reservations);

        assert_eq!(
            ordering(ordered),
            RecordedOrdering::Directed(OrderingDirection::HolderBeforeRequester)
        );
        assert_eq!(ordering(overridden), RecordedOrdering::Undirected);
        assert_eq!(ordering(unanswered), RecordedOrdering::Unanswered);
        assert_eq!(
            graph.recorded_ordering(ordered, &HashSet::from([sibling]), &worktree_reservations),
            RecordedOrdering::Undirected
        );
        Ok(())
    }

    fn shared_scopes() -> Result<ReservationScopeSet, Box<dyn Error>> { scopes_at("shared.rs") }

    fn scopes_at(path: &str) -> Result<ReservationScopeSet, Box<dyn Error>> {
        Ok(ReservationScopeSet::try_from(vec![ReservationScope {
            path: path.parse()?,
            kind: ScopeKind::File,
        }])?)
    }

    fn enrollment(counterparts: &[ReservationId]) -> Result<ConflictAuthorization, Box<dyn Error>> {
        Ok(ConflictAuthorization::Enrollment {
            overlaps: overlaps_with(counterparts)?,
        })
    }

    fn overlaps_with(
        counterparts: &[ReservationId],
    ) -> Result<AuthorizedOverlapSet, Box<dyn Error>> {
        let scopes = shared_scopes()?;
        let overlaps = counterparts
            .iter()
            .map(|counterpart| AuthorizedOverlap {
                reservation_id: *counterpart,
                scope_revision: OverlapScopeRevision::from(&scopes),
                scopes:         scopes.clone().into(),
            })
            .collect::<Vec<_>>();
        Ok(AuthorizedOverlapSet::try_from(overlaps)?)
    }

    fn enrolled_claim(
        reservation_id: ReservationId,
        authorization: &ConflictAuthorization,
    ) -> Result<JournalEvent, Box<dyn Error>> {
        enrolled_claim_at(reservation_id, "shared.rs", authorization)
    }

    fn enrolled_claim_at(
        reservation_id: ReservationId,
        path: &str,
        authorization: &ConflictAuthorization,
    ) -> Result<JournalEvent, Box<dyn Error>> {
        Ok(serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "event_id": EventId::new(),
            "actor": {
                "repository": RepoInstanceId::new(),
                "worktree": WorktreeId::new(),
                "run": CoordinationRunId::new(),
            },
            "at": "2026-09-15T15:46:38.647Z",
            "projection_generation": 1,
            "op": "claim",
            "reservation_id": reservation_id,
            "scopes": scopes_at(path)?,
            "source": ClaimSource::Enrolled,
            "purpose": { "kind": "not_provided_by_caller" },
            "trunk_at_claim": "1111111111111111111111111111111111111111",
            "head_snapshot": {
                "kind": "branch",
                "full_ref": "refs/heads/enrolled",
                "head": "1111111111111111111111111111111111111111",
            },
            "phase_start_head": "1111111111111111111111111111111111111111",
            "worktree_root": "/tmp/enrolled",
            "worktree_administrative_locator": "worktrees/enrolled",
            "authorization": authorization,
            "coordination_identity_provenance": "not_presented",
        }))?)
    }
}
