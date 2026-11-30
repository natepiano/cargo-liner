//! Recorded overlap answers, the durable authorization context each one preserves, and the
//! board's split of them by whether the reservation that answered is still live.

use std::collections::HashMap;
use std::collections::HashSet;
use std::slice;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::error::BoardError;
use super::rows;
use super::rows::DeferralConsequence;
use super::rows::WaitingAction;
use crate::answer::AuthorizedOverlap;
use crate::answer::AuthorizedOverlapSet;
use crate::answer::ConflictAuthorization;
use crate::answer::ContradictedOrdering;
use crate::answer::OverlapAuthorizationReason;
use crate::answer::SequencedHolder;
use crate::edge::DeferralOrigin;
use crate::edge::EdgeReadiness;
use crate::edge::EdgeReplayError;
use crate::edge::IntegrationConstraintProjection;
use crate::edge::IntegrationOrderingConstraint;
use crate::edge::OrderingReason;
use crate::ids::EdgeId;
use crate::ids::EventId;
use crate::ids::ReservationId;
use crate::ledger::AnswerSubject;
use crate::ledger::JournalEvent;
use crate::ledger::JournalOperation;
use crate::ledger::OrderingDirection;
use crate::ledger::ReservationScope;
use crate::ledger::WidenCause;
use crate::reservation::EditBlockingStatus;

/// One durable answer to an overlap with another reservation's scopes.
///
/// A widen that overlaps no foreign reservation, or whose overlaps earlier answers already cover,
/// answers nothing: it is scope growth, kept in the journal and never listed here.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub(crate) enum RecordedOverlapAnswer {
    Enrollment {
        reservation_id:        ReservationId,
        exact_approved_scopes: AuthorizedOverlapSet,
        acquisition:           AnswerAcquisition,
        consequence:           DeferralConsequence,
    },
    Sequence {
        edge_id:               EdgeId,
        reservation_id:        ReservationId,
        blocker:               ReservationId,
        direction:             OrderingDirection,
        exact_approved_scopes: AuthorizedOverlapSet,
        authorization_reason:  OverlapAuthorizationReason,
        acquisition:           AnswerAcquisition,
        consequence:           OrderingConsequence,
        /// The earlier edges to `blocker` this answer's `--replace` retired; empty without it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        replaced:              Vec<ContradictedOrdering>,
    },
    Defer {
        reservation_id:        ReservationId,
        blocker:               ReservationId,
        exact_approved_scopes: AuthorizedOverlapSet,
        authorization_reason:  OverlapAuthorizationReason,
        acquisition:           AnswerAcquisition,
        consequence:           DeferralConsequence,
    },
    Override {
        reservation_id:        ReservationId,
        blocker:               ReservationId,
        exact_approved_scopes: AuthorizedOverlapSet,
        authorization_reason:  OverlapAuthorizationReason,
        acquisition:           AnswerAcquisition,
        consequence:           OverrideConsequence,
    },
    OrderingCreatedFromDeferral {
        edge_id:               EdgeId,
        deferred:              ReservationId,
        blocker:               ReservationId,
        direction:             OrderingDirection,
        exact_approved_scopes: Vec<AuthorizedOverlap>,
        deferral_reasons:      Vec<OverlapAuthorizationReason>,
        ordering_reason:       OrderingReason,
        consequence:           OrderingConsequence,
    },
}

impl RecordedOverlapAnswer {
    /// Whether this answer names the reservation as requester or as an approved holder.
    pub(super) fn names(&self, id: ReservationId) -> bool {
        match self {
            Self::Enrollment {
                reservation_id,
                exact_approved_scopes,
                ..
            } => {
                *reservation_id == id
                    || exact_approved_scopes
                        .as_slice()
                        .iter()
                        .any(|authorized_overlap| authorized_overlap.reservation_id == id)
            },
            Self::Sequence {
                reservation_id,
                blocker,
                ..
            }
            | Self::Defer {
                reservation_id,
                blocker,
                ..
            }
            | Self::Override {
                reservation_id,
                blocker,
                ..
            } => [*reservation_id, *blocker].contains(&id),
            Self::OrderingCreatedFromDeferral {
                deferred, blocker, ..
            } => [*deferred, *blocker].contains(&id),
        }
    }
}

/// How many recorded overlap answers belong to reservations that are already released.
///
/// The board lists these answers only as a count; the journal keeps each one in full.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(transparent)]
pub(super) struct ReleasedOverlapAnswerCount(usize);

/// The overlap answers the board presents: live reservations' answers in full, and a count of
/// the answers that released reservations recorded.
pub(super) struct BoardOverlapAnswers {
    pub(super) live:     Vec<RecordedOverlapAnswer>,
    pub(super) released: ReleasedOverlapAnswerCount,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "origin", rename_all = "snake_case")]
pub(crate) enum AnswerAcquisition {
    Claim,
    /// A claim recorded an answer on this reservation without widening it.
    Answer,
    Enrollment,
    Widen {
        added_scopes:         Vec<ReservationScope>,
        cause:                WidenCause,
        edit_blocking_status: EditBlockingStatus,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum OrderingConsequence {
    Holding {
        action: WaitingAction,
    },
    Cancelled,
    Fulfilled,
    /// A later `--replace` answer retired this edge and ordered the same holder the other way.
    Replaced {
        /// The reservation whose answer retired the edge.
        reservation_id: ReservationId,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OverrideConsequence {
    EditingAuthorizedWithoutIntegrationOrder,
}

/// Recorded overlap answers split as they are read, so only a live answer computes its consequence.
struct AnswerSplit<'live> {
    live_reservations: &'live HashSet<ReservationId>,
    live:              Vec<RecordedOverlapAnswer>,
    released:          usize,
}

impl AnswerSplit<'_> {
    /// Keep one answer in full while its answering reservation is live, or count it once released.
    ///
    /// The answering reservation is the one whose scope acquisition the answer settled: the
    /// requester, or the deferred side of a sequenced deferral.
    fn record(
        &mut self,
        answering_reservation: ReservationId,
        answer: impl FnOnce() -> Result<RecordedOverlapAnswer, BoardError>,
    ) -> Result<(), BoardError> {
        if self.live_reservations.contains(&answering_reservation) {
            self.live.push(answer()?);
        } else {
            self.released += 1;
        }
        Ok(())
    }
}

/// One durable authorization answer's own inputs, apart from where the board appends it.
struct RecordedAuthorizationRow<'authorization> {
    reservation_id: ReservationId,
    authorization:  &'authorization ConflictAuthorization,
    acquisition:    AnswerAcquisition,
}

/// The overlap approvals one deferral accumulated before its ordering answer was recorded.
struct AccumulatedDeferralApprovals {
    exact_approved_scopes: Vec<AuthorizedOverlap>,
    deferral_reasons:      Vec<OverlapAuthorizationReason>,
}

/// The journal fact that ended an ordering edge while preserving its recorded answer.
enum OrderingEdgeRetirement {
    /// A later answer selected a different order for this reservation.
    Replaced { reservation_id: ReservationId },
    /// Explicit repair cancelled only the relationship that closed a cycle.
    CycleRepair,
}

/// The ordering edge `edge_id` a recorded answer or resolution names, or
/// [`BoardError::MissingOrderingEdge`] when replay holds no such edge.
fn recorded_ordering_edge(
    constraints: &IntegrationConstraintProjection,
    edge_id: EdgeId,
) -> Result<&IntegrationOrderingConstraint, BoardError> {
    constraints
        .ordering_constraints
        .iter()
        .find(|edge| edge.edge_id == edge_id)
        .ok_or(BoardError::MissingOrderingEdge(edge_id))
}

/// The consequence of the sequence answer that recorded `edge_id`:
/// A replaced edge retains its replacement, an explicitly repaired edge is cancelled, and
/// an edge that is still live reports its readiness.
fn sequence_consequence(
    constraints: &IntegrationConstraintProjection,
    retired_edges: &HashMap<EdgeId, OrderingEdgeRetirement>,
    edge_id: EdgeId,
) -> Result<OrderingConsequence, BoardError> {
    retired_edges.get(&edge_id).map_or_else(
        || recorded_ordering_edge(constraints, edge_id).map(ordering_consequence),
        |retirement| {
            Ok(match retirement {
                OrderingEdgeRetirement::Replaced { reservation_id } => {
                    OrderingConsequence::Replaced {
                        reservation_id: *reservation_id,
                    }
                },
                OrderingEdgeRetirement::CycleRepair => OrderingConsequence::Cancelled,
            })
        },
    )
}

/// The entries of a several-holder answer's `replaced` that retired an edge to `holder`, the
/// share that holder's own row shows.
fn replaced_toward(
    replaced: &[ContradictedOrdering],
    holder: ReservationId,
) -> Vec<ContradictedOrdering> {
    replaced
        .iter()
        .filter(|contradicted_ordering| contradicted_ordering.holder == holder)
        .copied()
        .collect()
}

fn ordering_consequence(edge: &IntegrationOrderingConstraint) -> OrderingConsequence {
    match edge.readiness {
        EdgeReadiness::Holding { hold } => OrderingConsequence::Holding {
            action: rows::waiting_action(hold, &edge.ordering_target),
        },
        EdgeReadiness::Cancelled => OrderingConsequence::Cancelled,
        EdgeReadiness::Fulfilled => OrderingConsequence::Fulfilled,
    }
}

/// Split every recorded overlap answer by whether its answering reservation is still live.
pub(super) fn board_overlap_answers(
    events: &[JournalEvent],
    constraints: &IntegrationConstraintProjection,
    live_reservations: &HashSet<ReservationId>,
) -> Result<BoardOverlapAnswers, BoardError> {
    let resolved_pairs = resolved_defer_pairs(events);
    let retired_edges = retired_edges(events);
    let mut answers = AnswerSplit {
        live_reservations,
        live: Vec::new(),
        released: 0,
    };
    for journal_event in events {
        match &journal_event.operation {
            JournalOperation::Claim {
                reservation_id,
                authorization,
                ..
            } => append_authorization_answer(
                &mut answers,
                RecordedAuthorizationRow {
                    reservation_id: *reservation_id,
                    authorization,
                    acquisition: claim_acquisition(authorization),
                },
                &resolved_pairs,
                &retired_edges,
                constraints,
            )?,
            JournalOperation::Widen {
                reservation_id,
                added_scopes,
                cause,
                authorization,
                edit_blocking_status,
            } => append_authorization_answer(
                &mut answers,
                RecordedAuthorizationRow {
                    reservation_id: *reservation_id,
                    authorization,
                    acquisition: AnswerAcquisition::Widen {
                        added_scopes:         added_scopes.as_slice().to_vec(),
                        cause:                cause.clone(),
                        edit_blocking_status: *edit_blocking_status,
                    },
                },
                &resolved_pairs,
                &retired_edges,
                constraints,
            )?,
            // `JournalOperation::Answer` without a `reservation_id` has no answering row to list.
            JournalOperation::Answer {
                subject: AnswerSubject::Bound { reservation_id, .. },
                authorizations,
                ..
            } => authorizations.iter().try_for_each(|authorization| {
                append_authorization_answer(
                    &mut answers,
                    RecordedAuthorizationRow {
                        reservation_id: *reservation_id,
                        authorization,
                        acquisition: AnswerAcquisition::Answer,
                    },
                    &resolved_pairs,
                    &retired_edges,
                    constraints,
                )
            })?,
            JournalOperation::ResolveDefer {
                deferred_reservation_id,
                blocker_reservation_id,
                edge_id,
                direction,
                reason,
            } => {
                let AccumulatedDeferralApprovals {
                    exact_approved_scopes,
                    deferral_reasons,
                } = accumulated_deferral_approvals(
                    events,
                    constraints,
                    journal_event.event_id(),
                    *deferred_reservation_id,
                    *blocker_reservation_id,
                );
                let consequence = sequence_consequence(constraints, &retired_edges, *edge_id)?;
                answers.record(*deferred_reservation_id, || {
                    Ok(RecordedOverlapAnswer::OrderingCreatedFromDeferral {
                        edge_id: *edge_id,
                        deferred: *deferred_reservation_id,
                        blocker: *blocker_reservation_id,
                        direction: *direction,
                        exact_approved_scopes,
                        deferral_reasons,
                        ordering_reason: reason.clone(),
                        consequence,
                    })
                })?;
            },
            _ => {},
        }
    }
    Ok(BoardOverlapAnswers {
        live:     answers.live,
        released: ReleasedOverlapAnswerCount(answers.released),
    })
}

const fn claim_acquisition(authorization: &ConflictAuthorization) -> AnswerAcquisition {
    match authorization {
        ConflictAuthorization::Enrollment { .. } => AnswerAcquisition::Enrollment,
        _ => AnswerAcquisition::Claim,
    }
}

/// Keep the reason each retired edge no longer appears in the live ordering constraints.
fn retired_edges(events: &[JournalEvent]) -> HashMap<EdgeId, OrderingEdgeRetirement> {
    let replacements = events
        .iter()
        .flat_map(|event| reservation_answers(&event.operation).bound())
        .flat_map(|(reservation_id, authorizations)| {
            authorizations.iter().flat_map(move |authorization| {
                authorization
                    .replaced()
                    .iter()
                    .map(move |contradicted_ordering| {
                        (
                            contradicted_ordering.edge_id,
                            OrderingEdgeRetirement::Replaced { reservation_id },
                        )
                    })
            })
        });
    let repairs = events.iter().filter_map(|event| match &event.operation {
        JournalOperation::RetireCyclicOrderingEdge { edge } => {
            Some((edge.edge_id, OrderingEdgeRetirement::CycleRepair))
        },
        _ => None,
    });
    replacements.chain(repairs).collect()
}

fn resolved_defer_pairs(events: &[JournalEvent]) -> HashSet<(ReservationId, ReservationId)> {
    events
        .iter()
        .filter_map(|journal_event| match &journal_event.operation {
            JournalOperation::ResolveDefer {
                deferred_reservation_id,
                blocker_reservation_id,
                ..
            } => Some((*deferred_reservation_id, *blocker_reservation_id)),
            _ => None,
        })
        .collect()
}

fn accumulated_deferral_approvals(
    events: &[JournalEvent],
    constraints: &IntegrationConstraintProjection,
    resolution_event_id: EventId,
    deferred_reservation_id: ReservationId,
    blocker_reservation_id: ReservationId,
) -> AccumulatedDeferralApprovals {
    let mut exact_approved_scopes = Vec::new();
    let mut deferral_reasons = Vec::new();
    let is_pair = |deferred, blocker| {
        (deferred == deferred_reservation_id && blocker == blocker_reservation_id)
            || (deferred == blocker_reservation_id && blocker == deferred_reservation_id)
    };
    let mut enrollment_reasons = constraints
        .deferrals
        .iter()
        .filter(|deferral| {
            deferral.origin == DeferralOrigin::Enrollment
                && is_pair(deferral.deferred, deferral.blocker)
        })
        .map(|deferral| &deferral.reason);
    let prior_answers = events
        .iter()
        .take_while(|prior| prior.event_id() != resolution_event_id)
        .flat_map(|prior| reservation_answers(&prior.operation).bound())
        .flat_map(|(requester, authorizations)| {
            authorizations
                .iter()
                .map(move |authorization| (requester, authorization))
        });
    for (requester, authorization) in prior_answers {
        if requester == deferred_reservation_id
            && let ConflictAuthorization::Defer {
                overlaps,
                blocker,
                reason,
            } = authorization
            && *blocker == blocker_reservation_id
        {
            exact_approved_scopes.extend(overlaps.as_slice().iter().cloned());
            deferral_reasons.push(reason.clone());
        }
        if let ConflictAuthorization::Enrollment { overlaps } = authorization {
            let mut approved = overlaps
                .as_slice()
                .iter()
                .filter(|overlap| is_pair(requester, overlap.reservation_id))
                .peekable();
            if approved.peek().is_some() {
                exact_approved_scopes.extend(approved.cloned());
                // `constraints.deferrals` retains one deferral per enrollment pair in journal
                // order.
                deferral_reasons.extend(enrollment_reasons.next().cloned());
            }
        }
    }
    AccumulatedDeferralApprovals {
        exact_approved_scopes,
        deferral_reasons,
    }
}

/// The reservation binding of the answers recorded by one journal operation.
enum ReservationAnswers<'operation> {
    /// This operation records no overlap answer.
    NoAnswer,
    /// The answer was recorded without an answering reservation.
    Unbound,
    /// The answer belongs to this retained reservation.
    Bound {
        reservation_id: ReservationId,
        authorizations: &'operation [ConflictAuthorization],
    },
}

impl<'operation> ReservationAnswers<'operation> {
    fn bound(self) -> impl Iterator<Item = (ReservationId, &'operation [ConflictAuthorization])> {
        match self {
            Self::Bound {
                reservation_id,
                authorizations,
            } => Some((reservation_id, authorizations)),
            Self::NoAnswer | Self::Unbound => None,
        }
        .into_iter()
    }
}

/// Read whether an operation records an answer and which reservation binds it.
fn reservation_answers(operation: &JournalOperation) -> ReservationAnswers<'_> {
    match operation {
        JournalOperation::Answer {
            subject: AnswerSubject::Bound { reservation_id, .. },
            authorizations,
            ..
        } => ReservationAnswers::Bound {
            reservation_id: *reservation_id,
            authorizations,
        },
        JournalOperation::Answer {
            subject: AnswerSubject::Unbound,
            ..
        } => ReservationAnswers::Unbound,
        _ => match operation.acquisition_authorization() {
            Some((reservation_id, authorization)) => ReservationAnswers::Bound {
                reservation_id,
                authorizations: slice::from_ref(authorization),
            },
            None => ReservationAnswers::NoAnswer,
        },
    }
}

fn append_authorization_answer(
    answers: &mut AnswerSplit<'_>,
    row: RecordedAuthorizationRow<'_>,
    resolved_pairs: &HashSet<(ReservationId, ReservationId)>,
    retired_edges: &HashMap<EdgeId, OrderingEdgeRetirement>,
    constraints: &IntegrationConstraintProjection,
) -> Result<(), BoardError> {
    match row.authorization {
        ConflictAuthorization::Enrollment { overlaps } => append_enrollment_answer(
            answers,
            row.reservation_id,
            overlaps,
            row.acquisition,
            resolved_pairs,
            constraints,
        )?,
        ConflictAuthorization::Sequence {
            overlaps,
            blocker,
            direction,
            edge_id,
            reason,
            replaced,
        } => {
            let consequence = sequence_consequence(constraints, retired_edges, *edge_id)?;
            answers.record(row.reservation_id, || {
                Ok(RecordedOverlapAnswer::Sequence {
                    edge_id: *edge_id,
                    reservation_id: row.reservation_id,
                    blocker: *blocker,
                    direction: *direction,
                    exact_approved_scopes: overlaps.clone(),
                    authorization_reason: reason.clone(),
                    acquisition: row.acquisition,
                    consequence,
                    replaced: replaced.clone(),
                })
            })?;
        },
        // `append_holder_sequence_answers` emits one row per holder with its own binding, direction
        // and edge, so the board lists `ConflictAuthorization::SequencePerHolder` exactly as one
        // `RecordedOverlapAnswer::Sequence` answer per holder.
        ConflictAuthorization::SequencePerHolder {
            overlaps,
            holders,
            reason,
            replaced,
        } => append_holder_sequence_answers(
            answers,
            row,
            overlaps,
            holders.iter().map(|holder| (holder, reason)),
            replaced,
            retired_edges,
            constraints,
        )?,
        ConflictAuthorization::SequenceWithExistingEdges {
            overlaps,
            holders,
            replaced,
        } => append_holder_sequence_answers(
            answers,
            row,
            overlaps,
            holders
                .iter()
                .map(|binding| (binding.holder(), binding.reason())),
            replaced,
            retired_edges,
            constraints,
        )?,
        ConflictAuthorization::Defer {
            overlaps,
            blocker,
            reason,
        } if !resolved_pairs.contains(&(row.reservation_id, *blocker)) => append_defer_answer(
            answers,
            row.reservation_id,
            overlaps,
            *blocker,
            reason,
            row.acquisition,
            constraints,
        )?,
        ConflictAuthorization::Override {
            overlaps,
            blocker,
            reason,
        } => append_override_answer(
            answers,
            row.reservation_id,
            overlaps,
            *blocker,
            reason,
            row.acquisition,
        )?,
        // `ConflictAuthorization::NoConflict`, `ExistingAnswersCoverEveryOverlap`, and a `Defer`
        // resolved by a later sequence record no answer of their own: there is no foreign overlap,
        // earlier answers cover the overlaps, or the later sequence resolved the deferral.
        ConflictAuthorization::NoConflict
        | ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. }
        | ConflictAuthorization::Defer { .. } => {},
    }
    Ok(())
}

/// Render an unresolved deferral with the current lifecycle of its blocker.
fn append_defer_answer(
    answers: &mut AnswerSplit<'_>,
    reservation_id: ReservationId,
    overlaps: &AuthorizedOverlapSet,
    blocker: ReservationId,
    reason: &OverlapAuthorizationReason,
    acquisition: AnswerAcquisition,
    constraints: &IntegrationConstraintProjection,
) -> Result<(), BoardError> {
    answers.record(reservation_id, || {
        let blocker_lifecycle = &constraints.reservation(blocker)?.lifecycle;
        Ok(RecordedOverlapAnswer::Defer {
            reservation_id,
            blocker,
            exact_approved_scopes: overlaps.clone(),
            authorization_reason: reason.clone(),
            acquisition,
            consequence: DeferralConsequence::with_live_deferred([blocker_lifecycle]),
        })
    })
}

/// Render an editing override without implying an integration order.
fn append_override_answer(
    answers: &mut AnswerSplit<'_>,
    reservation_id: ReservationId,
    overlaps: &AuthorizedOverlapSet,
    blocker: ReservationId,
    reason: &OverlapAuthorizationReason,
    acquisition: AnswerAcquisition,
) -> Result<(), BoardError> {
    answers.record(reservation_id, || {
        Ok(RecordedOverlapAnswer::Override {
            reservation_id,
            blocker,
            exact_approved_scopes: overlaps.clone(),
            authorization_reason: reason.clone(),
            acquisition,
            consequence: OverrideConsequence::EditingAuthorizedWithoutIntegrationOrder,
        })
    })
}

/// List each holder's approved scopes under its original or newly recorded edge.
fn append_holder_sequence_answers<'authorization>(
    answers: &mut AnswerSplit<'_>,
    row: RecordedAuthorizationRow<'_>,
    overlaps: &AuthorizedOverlapSet,
    holders: impl Iterator<
        Item = (
            &'authorization SequencedHolder,
            &'authorization OverlapAuthorizationReason,
        ),
    >,
    replaced: &[ContradictedOrdering],
    retired_edges: &HashMap<EdgeId, OrderingEdgeRetirement>,
    constraints: &IntegrationConstraintProjection,
) -> Result<(), BoardError> {
    let RecordedAuthorizationRow {
        reservation_id,
        acquisition,
        ..
    } = row;
    for (holder, reason) in holders {
        let consequence = sequence_consequence(constraints, retired_edges, holder.edge_id)?;
        let exact_approved_scopes = overlaps
            .of_holder(holder.blocker)
            .map_err(|_| EdgeReplayError::MissingAuthorizedScopes(holder.blocker))?;
        answers.record(reservation_id, || {
            Ok(RecordedOverlapAnswer::Sequence {
                edge_id: holder.edge_id,
                reservation_id,
                blocker: holder.blocker,
                direction: holder.direction,
                exact_approved_scopes,
                authorization_reason: reason.clone(),
                acquisition: acquisition.clone(),
                consequence,
                replaced: replaced_toward(replaced, holder.blocker),
            })
        })?;
    }
    Ok(())
}

/// Record the pairs of one `ConflictAuthorization::Enrollment` that no `ResolveDefer` in
/// `resolved_pairs` has sequenced; an enrollment whose every pair is sequenced records nothing.
fn append_enrollment_answer(
    answers: &mut AnswerSplit<'_>,
    reservation_id: ReservationId,
    overlaps: &AuthorizedOverlapSet,
    acquisition: AnswerAcquisition,
    resolved_pairs: &HashSet<(ReservationId, ReservationId)>,
    constraints: &IntegrationConstraintProjection,
) -> Result<(), BoardError> {
    let unresolved = overlaps
        .as_slice()
        .iter()
        .filter(|overlap| {
            !resolved_pairs.contains(&(reservation_id, overlap.reservation_id))
                && !resolved_pairs.contains(&(overlap.reservation_id, reservation_id))
        })
        .cloned()
        .collect::<Vec<_>>();
    let Ok(exact_approved_scopes) = AuthorizedOverlapSet::try_from(unresolved) else {
        return Ok(());
    };
    answers.record(reservation_id, || {
        let counterparts = exact_approved_scopes
            .as_slice()
            .iter()
            .map(|overlap| {
                constraints
                    .reservation(overlap.reservation_id)
                    .map(|facts| &facts.lifecycle)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let consequence = DeferralConsequence::with_live_deferred(counterparts);
        Ok(RecordedOverlapAnswer::Enrollment {
            reservation_id,
            exact_approved_scopes,
            acquisition,
            consequence,
        })
    })
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::io;

    use super::AnswerAcquisition;
    use super::OrderingConsequence;
    use super::OverrideConsequence;
    use super::RecordedOverlapAnswer;
    use crate::answer::AuthorizedOverlap;
    use crate::answer::AuthorizedOverlapSet;
    use crate::answer::ConflictAuthorization;
    use crate::answer::OverlapScopeRevision;
    use crate::answer::SequencedHolder;
    use crate::board::rows::BoardModel;
    use crate::board::rows::DeferralConsequence;
    use crate::board::rows::WaitingAction;
    use crate::board::rows::WaitingHold;
    use crate::board::rows::WaitingOrderingConstraint;
    use crate::board::test_support;
    use crate::board::test_support::BoardFixture;
    use crate::board::test_support::FixtureResult;
    use crate::board::test_support::OverlapAnswerFixture;
    use crate::config::Enrollment;
    use crate::ids::EdgeId;
    use crate::ids::ReservationId;
    use crate::ledger::AnswerSubject;
    use crate::ledger::CommittedActionValidation;
    use crate::ledger::JournalOperation;
    use crate::ledger::Ledger;
    use crate::ledger::LedgerCommittedActionOutcome;
    use crate::ledger::OrderingCycleRepair;
    use crate::ledger::OrderingDirection;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeAdditionSet;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ScopeKind;
    use crate::ledger::WidenCause;
    use crate::reconcile::RecoveredBypassReporting;
    use crate::reservation::AbandonmentReason;
    use crate::reservation::EditBlockingStatus;
    use crate::reservation::ReleaseDisposition;

    #[test]
    fn repaired_cycle_keeps_the_cancelled_answer_and_every_reservation_on_the_board()
    -> FixtureResult<()> {
        let fixture = BoardFixture::new()?;
        let actor = fixture.main_actor();
        let first = fixture.claim(&actor, "shared.rs", ConflictAuthorization::NoConflict)?;
        let second = fixture.claim(
            &actor,
            "shared.rs",
            test_support::conflict_authorization(OverlapAnswerFixture::Sequence, &first)?,
        )?;
        let closing_edge = EdgeId::new();
        let ledger = Ledger::open(fixture.repository.path())?;
        let second_claim = ledger
            .read_validated_journal()?
            .into_coordination_events()
            .into_iter()
            .find(|event| {
                matches!(event.operation, JournalOperation::Claim { reservation_id, .. }
                if reservation_id == second.reservation_id)
            })
            .ok_or("second claim must be recorded")?;
        let third = ReservationId::new();
        let mut legacy_claim = second_claim.operation;
        let JournalOperation::Claim {
            reservation_id,
            authorization,
            ..
        } = &mut legacy_claim
        else {
            return Err("fixture must copy a claim".into());
        };
        *reservation_id = third;
        **authorization = ConflictAuthorization::SequencePerHolder {
            overlaps: enrollment_overlaps([first.reservation_id, second.reservation_id])?,
            holders:  vec![
                SequencedHolder {
                    blocker:   second.reservation_id,
                    direction: OrderingDirection::HolderBeforeRequester,
                    edge_id:   EdgeId::new(),
                },
                SequencedHolder {
                    blocker:   first.reservation_id,
                    direction: OrderingDirection::RequesterBeforeHolder,
                    edge_id:   closing_edge,
                },
            ],
            reason:   "pin a cycle for explicit repair".parse()?,
            replaced: Vec::new(),
        };
        ledger.append_legacy_journal_operation(second_claim.actor, legacy_claim)?;
        let before = fixture
            .model()
            .err()
            .ok_or("cyclic board must be unreadable")?;
        assert!(
            before
                .to_string()
                .contains("ordering edges contain a cycle")
        );
        let OrderingCycleRepair::Retired { edge, .. } =
            Ledger::repair_ordering_cycle(fixture.repository.path())?
        else {
            return Err("cyclic board must retire one edge".into());
        };
        assert_eq!(edge.edge_id, closing_edge);
        let model = fixture.model()?;
        for id in [first.reservation_id, second.reservation_id, third] {
            let snapshot = test_support::board_reservation_snapshot(&model, id)?;
            let wire = serde_json::to_value(snapshot)?;
            assert_eq!(
                wire["scopes"],
                serde_json::json!([{"path": "shared.rs", "kind": "file"}])
            );
        }
        let repaired_answer = model.live_overlap_answers.entries.iter().find(|answer| {
            matches!(answer, RecordedOverlapAnswer::Sequence { edge_id, .. } if *edge_id == closing_edge)
        }).ok_or("retired ordering answer must remain auditable")?;
        assert!(matches!(repaired_answer, RecordedOverlapAnswer::Sequence {
            reservation_id,
            blocker,
            consequence: OrderingConsequence::Cancelled,
            ..
        } if *reservation_id == third && *blocker == first.reservation_id));
        Ok(())
    }

    #[test]
    fn unbound_answers_never_become_live_reservation_answers() -> FixtureResult<()> {
        let fixture = BoardFixture::new()?;
        let actor = fixture.main_actor();
        let blocker = fixture.claim(&actor, "shared.rs", ConflictAuthorization::NoConflict)?;
        let operation = JournalOperation::Answer {
            subject:        AnswerSubject::Unbound,
            scopes:         ReservationScopeSet::try_from(vec![ReservationScope {
                path: "shared.rs".parse()?,
                kind: ScopeKind::File,
            }])?,
            authorizations: vec![test_support::conflict_authorization(
                OverlapAnswerFixture::Override,
                &blocker,
            )?],
        };
        assert!(matches!(
            super::reservation_answers(&operation),
            super::ReservationAnswers::Unbound
        ));
        fixture.append_as(&actor, operation)?;
        let model = fixture.model()?;
        assert_eq!(
            model.live_overlap_answers.entries,
            [] as [RecordedOverlapAnswer; 0]
        );
        let Enrollment::Enrolled(report) = crate::reconcile::reconcile(
            fixture.repository.path(),
            RecoveredBypassReporting::Report,
        )?
        else {
            return Err(io::Error::other("fixture is not enrolled").into());
        };
        let selected =
            crate::board::reservation_lifecycle_snapshot(&report, blocker.reservation_id)?;
        assert_eq!(selected.overlap_answers, [] as [RecordedOverlapAnswer; 0]);
        Ok(())
    }

    /// Automatic drift widens onto files no other reservation holds, as a long-lived lane
    /// accumulates them.
    const WIDENS_WITHOUT_FOREIGN_OVERLAP: usize = 25;

    #[test]
    fn enrollment_answers_preserve_each_pending_pair_until_sequence() -> FixtureResult<()> {
        for direction in [
            OrderingDirection::RequesterBeforeHolder,
            OrderingDirection::HolderBeforeRequester,
        ] {
            let fixture = BoardFixture::new()?;
            let actor = fixture.main_actor();
            let first = fixture.claim(&actor, "shared.rs", ConflictAuthorization::NoConflict)?;
            let second = fixture.claim(&actor, "shared.rs", ConflictAuthorization::NoConflict)?;
            let overlaps = enrollment_overlaps([first.reservation_id, second.reservation_id])?;
            let enrolled = fixture.claim(
                &actor,
                "shared.rs",
                ConflictAuthorization::Enrollment {
                    overlaps: overlaps.clone(),
                },
            )?;
            let model = fixture.model()?;
            let answer = recorded_answer(&model, enrolled.reservation_id)?;
            assert_eq!(
                answer,
                &RecordedOverlapAnswer::Enrollment {
                    reservation_id:        enrolled.reservation_id,
                    exact_approved_scopes: overlaps,
                    acquisition:           AnswerAcquisition::Enrollment,
                    consequence:           DeferralConsequence::Both,
                }
            );
            let wire = serde_json::to_value(answer)?;
            assert_eq!(wire["answer"], "enrollment");
            assert_eq!(wire["acquisition"]["origin"], "enrollment");
            assert!(wire.get("authorization_reason").is_none());

            for blocker in [first.reservation_id, second.reservation_id] {
                fixture.append_as(
                    &actor,
                    JournalOperation::ResolveDefer {
                        deferred_reservation_id: enrolled.reservation_id,
                        blocker_reservation_id: blocker,
                        edge_id: EdgeId::new(),
                        direction,
                        reason: "sequence enrolled work".parse()?,
                    },
                )?;
                let model = fixture.model()?;
                let answers = &model.live_overlap_answers.entries;
                assert_resolved_enrollment_answer(&model, blocker)?;
                if blocker == first.reservation_id {
                    let RecordedOverlapAnswer::Enrollment {
                        exact_approved_scopes,
                        ..
                    } = recorded_answer(&model, enrolled.reservation_id)?
                    else {
                        return Err(io::Error::other(
                            "remaining pair should retain enrollment label",
                        )
                        .into());
                    };
                    assert_authorized_overlap(exact_approved_scopes, second.reservation_id);
                } else {
                    assert!(
                        !answers.iter().any(|answer| matches!(
                            answer,
                            RecordedOverlapAnswer::Enrollment { .. }
                        ))
                    );
                }
            }
        }
        Ok(())
    }

    fn enrollment_overlaps(
        reservation_ids: [ReservationId; 2],
    ) -> FixtureResult<AuthorizedOverlapSet> {
        let scopes = ReservationScopeSet::try_from(vec![ReservationScope {
            path: "shared.rs".parse()?,
            kind: ScopeKind::File,
        }])?;
        Ok(AuthorizedOverlapSet::try_from(
            reservation_ids
                .map(|reservation_id| AuthorizedOverlap {
                    reservation_id,
                    scope_revision: OverlapScopeRevision::from(&scopes),
                    scopes: scopes.clone().into(),
                })
                .to_vec(),
        )?)
    }

    fn assert_resolved_enrollment_answer(
        model: &BoardModel,
        blocker: ReservationId,
    ) -> FixtureResult<()> {
        let resolved = model
            .live_overlap_answers
            .entries
            .iter()
            .find(|answer| {
                matches!(answer,
                    RecordedOverlapAnswer::OrderingCreatedFromDeferral { blocker: candidate, .. }
                        if *candidate == blocker
                )
            })
            .ok_or_else(|| io::Error::other("enrollment resolution should have an audit row"))?;
        let RecordedOverlapAnswer::OrderingCreatedFromDeferral {
            exact_approved_scopes,
            deferral_reasons,
            ..
        } = resolved
        else {
            return Err(io::Error::other("expected resolved enrollment audit row").into());
        };
        assert_eq!(exact_approved_scopes.len(), 1);
        assert_eq!(exact_approved_scopes[0].reservation_id, blocker);
        assert_eq!(deferral_reasons.len(), 1);
        assert!(deferral_reasons[0].to_string().contains("Enrollment"));
        Ok(())
    }

    #[test]
    fn sequence_answers_expose_the_edge_identity_the_board_waits_on() -> FixtureResult<()> {
        let sequence = test_support::answered_board(OverlapAnswerFixture::Sequence)?;
        let waiting = sequence
            .model
            .waiting
            .entries
            .first()
            .ok_or_else(|| io::Error::other("sequence should create an integration hold"))?;
        let WaitingHold::OrderingEdge {
            edge: WaitingOrderingConstraint { edge_id, .. },
        } = &waiting.hold
        else {
            return Err(io::Error::other("sequence should hold on its ordering edge").into());
        };
        let answer = recorded_answer(&sequence.model, sequence.requester_id)?;
        let wire = serde_json::to_value(answer)?;
        assert_eq!(wire["edge_id"], serde_json::to_value(edge_id)?);
        Ok(())
    }

    #[test]
    fn overlap_answers_preserve_typed_authorization_variants() -> FixtureResult<()> {
        let sequence = test_support::answered_board(OverlapAnswerFixture::Sequence)?;
        let sequence_answer = recorded_answer(&sequence.model, sequence.requester_id)?;
        let RecordedOverlapAnswer::Sequence {
            reservation_id,
            blocker,
            direction,
            exact_approved_scopes,
            authorization_reason,
            acquisition,
            consequence,
            replaced,
            ..
        } = sequence_answer
        else {
            return Err(
                io::Error::other("sequence fixture should produce a sequence audit row").into(),
            );
        };
        assert_eq!(*reservation_id, sequence.requester_id);
        assert_eq!(*blocker, sequence.blocker_id);
        assert_eq!(*direction, OrderingDirection::HolderBeforeRequester);
        assert_authorized_overlap(exact_approved_scopes, sequence.blocker_id);
        assert_eq!(
            authorization_reason.to_string(),
            "holder must integrate first"
        );
        assert!(matches!(acquisition, AnswerAcquisition::Claim));
        assert_eq!(replaced.as_slice(), []);
        assert!(matches!(
            consequence,
            OrderingConsequence::Holding {
                action: WaitingAction::PredecessorCheckpoint { .. },
            }
        ));

        let defer = test_support::answered_board(OverlapAnswerFixture::Defer)?;
        let defer_answer = recorded_answer(&defer.model, defer.requester_id)?;
        let RecordedOverlapAnswer::Defer {
            reservation_id,
            blocker,
            exact_approved_scopes,
            authorization_reason,
            acquisition,
            consequence,
        } = defer_answer
        else {
            return Err(io::Error::other("defer fixture should produce a defer audit row").into());
        };
        assert_eq!(*reservation_id, defer.requester_id);
        assert_eq!(*blocker, defer.blocker_id);
        assert_authorized_overlap(exact_approved_scopes, defer.blocker_id);
        assert_eq!(
            authorization_reason.to_string(),
            "integration order is deferred"
        );
        assert!(matches!(acquisition, AnswerAcquisition::Claim));
        assert_eq!(*consequence, DeferralConsequence::Both);

        let override_fixture = test_support::answered_board(OverlapAnswerFixture::Override)?;
        let override_answer =
            recorded_answer(&override_fixture.model, override_fixture.requester_id)?;
        let RecordedOverlapAnswer::Override {
            reservation_id,
            blocker,
            exact_approved_scopes,
            authorization_reason,
            acquisition,
            consequence,
        } = override_answer
        else {
            return Err(
                io::Error::other("override fixture should produce an override audit row").into(),
            );
        };
        assert_eq!(*reservation_id, override_fixture.requester_id);
        assert_eq!(*blocker, override_fixture.blocker_id);
        assert_authorized_overlap(exact_approved_scopes, override_fixture.blocker_id);
        assert_eq!(
            authorization_reason.to_string(),
            "overlapping edits are accepted"
        );
        assert!(matches!(acquisition, AnswerAcquisition::Claim));
        assert_eq!(
            *consequence,
            OverrideConsequence::EditingAuthorizedWithoutIntegrationOrder
        );
        Ok(())
    }

    #[test]
    fn scope_growth_without_a_new_answer_leaves_only_the_defer_listed() -> FixtureResult<()> {
        let fixture = BoardFixture::new()?;
        let actor = fixture.main_actor();
        let blocker = fixture.claim(&actor, "shared.rs", ConflictAuthorization::NoConflict)?;
        let defer = test_support::conflict_authorization(OverlapAnswerFixture::Defer, &blocker)?;
        let ConflictAuthorization::Defer { overlaps, .. } = &defer else {
            return Err(
                io::Error::other("defer fixture should build a defer authorization").into(),
            );
        };
        let covered = ConflictAuthorization::ExistingAnswersCoverEveryOverlap {
            overlaps: overlaps.clone(),
        };
        let requester = fixture.claim(&actor, "shared.rs", defer)?;
        let prerequisites = (0..WIDENS_WITHOUT_FOREIGN_OVERLAP)
            .map(|index| {
                drift_widen(
                    requester.reservation_id,
                    &format!("grown_{index}.rs"),
                    ConflictAuthorization::NoConflict,
                )
            })
            .collect::<FixtureResult<Vec<_>>>()?;
        let operation = drift_widen(requester.reservation_id, "covered.rs", covered)?;
        let ledger = Ledger::open(fixture.repository.path())?;
        let author = ledger
            .read_validated_journal()?
            .into_coordination_events()
            .pop()
            .ok_or_else(|| io::Error::other("requester claim should record its actor"))?
            .actor;
        let outcome: LedgerCommittedActionOutcome<Infallible, ()> = ledger
            .transact_with_committed_action(
                author.worktree,
                author.run,
                |_| CommittedActionValidation::AppendWithPrerequisites {
                    prerequisites: prerequisites.clone(),
                    operation:     Box::new(operation.clone()),
                    action:        (),
                },
                |()| Ok::<(), std::convert::Infallible>(()),
            )?;
        match outcome {
            LedgerCommittedActionOutcome::Appended { .. } => {},
            LedgerCommittedActionOutcome::AlreadySatisfied { .. } => {
                return Err(io::Error::other("widening setup must append every event").into());
            },
            LedgerCommittedActionOutcome::Rejected(impossible) => match impossible {},
        }

        let model = fixture.model()?;
        assert!(matches!(
            model.live_overlap_answers.entries.as_slice(),
            [RecordedOverlapAnswer::Defer { reservation_id, .. }]
                if *reservation_id == requester.reservation_id
        ));
        let wire = serde_json::to_value(&model)?;
        let listed = wire["live_overlap_answers"]["entries"]
            .as_array()
            .ok_or_else(|| io::Error::other("live overlap answers should be an array"))?;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["answer"], "defer");
        assert_eq!(wire["released_overlap_answer_count"], 0);
        Ok(())
    }

    #[test]
    fn a_released_reservations_answers_leave_the_live_listing() -> FixtureResult<()> {
        let fixture = BoardFixture::new()?;
        let actor = fixture.main_actor();
        let blocker = fixture.claim(&actor, "shared.rs", ConflictAuthorization::NoConflict)?;
        let released = fixture.claim(
            &actor,
            "shared.rs",
            test_support::conflict_authorization(OverlapAnswerFixture::Override, &blocker)?,
        )?;
        let live = fixture.claim(
            &actor,
            "shared.rs",
            test_support::conflict_authorization(OverlapAnswerFixture::Override, &blocker)?,
        )?;
        fixture.release(
            &actor,
            released.reservation_id,
            ReleaseDisposition::Abandoned(
                "the overlapping work was dropped".parse::<AbandonmentReason>()?,
            ),
        )?;

        let model = fixture.model()?;
        let listed = model
            .live_overlap_answers
            .entries
            .iter()
            .map(|answer| match answer {
                RecordedOverlapAnswer::Override { reservation_id, .. } => Some(*reservation_id),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(listed, [Some(live.reservation_id)]);
        let wire = serde_json::to_value(&model)?;
        assert_eq!(wire["released_overlap_answer_count"], 1);
        Ok(())
    }

    fn drift_widen(
        reservation_id: ReservationId,
        path: &str,
        authorization: ConflictAuthorization,
    ) -> FixtureResult<JournalOperation> {
        Ok(JournalOperation::Widen {
            reservation_id,
            added_scopes: ReservationScopeAdditionSet::try_from(vec![ReservationScope {
                path: path.parse()?,
                kind: ScopeKind::File,
            }])?,
            cause: WidenCause::Drift,
            authorization,
            edit_blocking_status: EditBlockingStatus::Blocking,
        })
    }

    fn recorded_answer(
        model: &BoardModel,
        reservation_id: ReservationId,
    ) -> FixtureResult<&RecordedOverlapAnswer> {
        model
            .live_overlap_answers
            .entries
            .iter()
            .find(|answer| match answer {
                RecordedOverlapAnswer::Enrollment {
                    reservation_id: candidate,
                    ..
                }
                | RecordedOverlapAnswer::Sequence {
                    reservation_id: candidate,
                    ..
                }
                | RecordedOverlapAnswer::Defer {
                    reservation_id: candidate,
                    ..
                }
                | RecordedOverlapAnswer::Override {
                    reservation_id: candidate,
                    ..
                } => *candidate == reservation_id,
                RecordedOverlapAnswer::OrderingCreatedFromDeferral { .. } => false,
            })
            .ok_or_else(|| io::Error::other("recorded answer should exist").into())
    }

    fn assert_authorized_overlap(overlaps: &AuthorizedOverlapSet, blocker_id: ReservationId) {
        assert_eq!(overlaps.as_slice().len(), 1);
        let overlap = &overlaps.as_slice()[0];
        assert_eq!(overlap.reservation_id, blocker_id);
        assert_eq!(overlap.scopes.as_slice().len(), 1);
        assert_eq!(overlap.scopes.as_slice()[0].path.to_string(), "shared.rs");
        assert_eq!(overlap.scopes.as_slice()[0].kind, ScopeKind::File);
    }
}
