//! How retained reservations partition into the caller's own work and foreign holds.
//!
//! [`AuthorizedEditingIdentity`] is the proven actor identity an overlap decision is taken
//! against, and its methods answer the two questions every partition rests on: whether a
//! holder is foreign, and whether the caller's own reservations already carry an answer for
//! the overlapping scope. [`DriftBlockingCoverage`] and [`WidenScopeBinding`] are the two
//! partitions callers receive.

use std::cell::OnceCell;
use std::iter;

use super::conflict::ReservationConflict;
use super::lifecycle::EditBlockingStatus;
use super::record::ConflictProtection;
use super::record::Reservation;
use super::retention::ReservationFacts;
use crate::answer::ConflictAuthorization;
use crate::answer::OverlapScopeRevision;
use crate::ids::CoordinationRunId;
use crate::ids::ReservationId;
use crate::ids::WorktreeId;
use crate::ledger::ReservationScope;
use crate::scope::PathCase;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

/// How current edit-blocking reservations cover one drift path.
pub(crate) enum DriftBlockingCoverage {
    /// Every holder of the path has no foreign standing against the subject.
    ///
    /// The subject's own reservation in this worktree qualifies, and so does a same-worktree
    /// holder of another run that no longer occupies it — one that has left `Active`, or one
    /// claimed under an identity the engine created for itself rather than one a caller
    /// presented. The probe is the exact inverse of the foreignness the conflict pass applies,
    /// so both read [`Reservation::is_foreign_to_coordination_run_in_worktree`] and cannot
    /// disagree. Drift classification also files a path here when every foreign holder of it
    /// claimed after the commit that wrote it, in `drift/classification.rs`.
    NoForeignStanding,
    /// Reservations from another run or worktree currently block the path.
    Foreign(Vec<ReservationConflict>),
    /// No edit-blocking reservation claims the path.
    Unclaimed,
}

/// The result of re-binding every overlapping scope against existing answers for a proposed
/// widening.
pub(crate) enum WidenScopeBinding {
    /// The complete widened scope set is covered by this durable authorization result.
    Authorized(ConflictAuthorization),
    /// One or more foreign overlaps have no existing answer for their exact scopes.
    Blocked(Vec<ReservationConflict>),
}

/// The actor identity permitted to receive its reservation-specific overlap answers.
///
/// Every variant names the invoking checkout; identified variants also name the run acting
/// in it. One run occupies a checkout at a time, so both terms are needed: recorded overlap
/// answers bind the worktree, while active work belongs to the run that acquired it.
#[derive(Clone, Copy)]
pub(crate) enum AuthorizedEditingIdentity {
    /// A live session mapping identifies one exact reservation.
    SessionReservation {
        coordination_run_id: CoordinationRunId,
        reservation_id:      ReservationId,
        worktree_id:         WorktreeId,
    },
    /// The environment, a validated marker, or a locked first-touch transaction
    /// identifies this coordination run in this worktree.
    Run {
        coordination_run_id: CoordinationRunId,
        worktree_id:         WorktreeId,
    },
    /// The invocation identifies its checkout, but no coordination run can be proven.
    Unidentified {
        /// Select race protection here and merge protection in every other checkout.
        worktree_id: WorktreeId,
    },
}

impl AuthorizedEditingIdentity {
    /// Carry the acting checkout into scope selection as well as foreignness.
    pub(super) const fn worktree(self) -> WorktreeId {
        match self {
            Self::SessionReservation { worktree_id, .. }
            | Self::Run { worktree_id, .. }
            | Self::Unidentified { worktree_id } => worktree_id,
        }
    }

    /// Whether this holder is foreign to the caller: another worktree, or another run
    /// still occupying this one.
    ///
    /// A holder in the caller's own worktree is foreign only while it is `Active` for a
    /// different coordination run, because one run occupies a worktree at a time. The
    /// `Active` term is what keeps a worktree from blocking itself: once a holder reaches
    /// `Outstanding` it has released and is only awaiting integration, and a later session
    /// in the same checkout must be free to edit the paths its predecessor left behind.
    /// Deciding foreignness on the run alone, with no lifecycle term, once did exactly
    /// that.
    ///
    /// The same-worktree case narrows once more on the holder's own identity provenance:
    /// occupancy is a rule between two coordination identities a caller presented, so a
    /// holder claimed under an identity the engine created for itself is never foreign
    /// inside its own worktree. The pre-edit hook therefore lets a run edit over the
    /// reservation post-commit drift first-touched in that same checkout, while a holder in
    /// any other worktree stays foreign exactly as before.
    pub(super) fn is_foreign(self, holder_reservation: &Reservation) -> bool {
        match self {
            Self::SessionReservation {
                coordination_run_id,
                worktree_id,
                ..
            }
            | Self::Run {
                coordination_run_id,
                worktree_id,
            } => holder_reservation
                .is_foreign_to_coordination_run_in_worktree(coordination_run_id, worktree_id),
            Self::Unidentified { .. } => true,
        }
    }

    /// Sort the scopes of one overlap by whether a recorded answer permits this caller to edit
    /// them.
    pub(super) fn answers_for(
        self,
        reservations: &ReservationFacts,
        holder: &Reservation,
        overlap_scopes: &[ReservationScope],
        path_case: PathCase,
    ) -> OverlapAnswers {
        OverlapAnswers::of(
            reservations,
            holder,
            self.worktree(),
            reservations
                .iter()
                .filter(|requester| {
                    self.identifies_requester(requester)
                        && requester.edit_blocking_status() == EditBlockingStatus::Blocking
                })
                .map(|requester| Requester::new(requester, HolderAnswerExtent::DeclaredScopes))
                .collect(),
            overlap_scopes,
            path_case,
        )
    }

    /// Whether this reservation is one the caller's own worktree holds.
    ///
    /// Overlap answers bind the worktree that recorded them, so a later run in the same
    /// worktree inherits them along with the reservations they were recorded against.
    pub(super) fn identifies_requester(self, requester_reservation: &Reservation) -> bool {
        match self {
            Self::SessionReservation { worktree_id, .. } | Self::Run { worktree_id, .. } => {
                requester_reservation.actor.worktree == worktree_id
            },
            Self::Unidentified { .. } => false,
        }
    }
}

/// The scopes of one overlap, sorted by whether a recorded answer permits the edit.
pub(super) struct OverlapAnswers {
    pub(super) answered:   Vec<ReservationScope>,
    pub(super) unanswered: Vec<ReservationScope>,
}

impl OverlapAnswers {
    /// Sort the scopes of an overlap for a widening of `subject`.
    ///
    /// An answer of a blocking sibling reservation of the worktree permits the path, as in an edit
    /// check. An answer of the holder's side also permits a scope that `subject` does not declare.
    pub(super) fn for_widening(
        reservations: &ReservationFacts,
        subject: &Reservation,
        holder: &Reservation,
        overlap_scopes: &[ReservationScope],
        path_case: PathCase,
    ) -> Self {
        Self::of(
            reservations,
            holder,
            subject.actor.worktree,
            iter::once(Requester::new(subject, HolderAnswerExtent::AnyScope))
                .chain(
                    reservations
                        .iter()
                        .filter(|sibling| {
                            sibling.id != subject.id
                                && sibling.actor.worktree == subject.actor.worktree
                                && sibling.edit_blocking_status() == EditBlockingStatus::Blocking
                        })
                        .map(|sibling| Requester::new(sibling, HolderAnswerExtent::DeclaredScopes)),
                )
                .collect(),
            overlap_scopes,
            path_case,
        )
    }

    /// Compare each scope with the answers. Each protection is computed one time for all scopes.
    fn of<'reservations>(
        reservations: &'reservations ReservationFacts,
        holder: &Reservation,
        requester_worktree: WorktreeId,
        requesters: Vec<Requester<'reservations>>,
        overlap_scopes: &[ReservationScope],
        path_case: PathCase,
    ) -> Self {
        let Some(protection) =
            HolderProtection::of(reservations, holder, requester_worktree, path_case)
        else {
            return Self {
                answered:   Vec::new(),
                unanswered: overlap_scopes.to_vec(),
            };
        };
        let requester_groups =
            RequesterGroup::by_protection(requesters, holder.actor.worktree, requester_worktree);
        let (answered, unanswered) = overlap_scopes.iter().cloned().partition(|overlap_scope| {
            // An answer record, a `--defer` answer included, binds its worktree and acquires no
            // reservation to identify the caller by, so every caller in that worktree inherits
            // it, an unidentified one included.
            protection.is_answered_in_worktree(
                reservations,
                requester_worktree,
                overlap_scope,
                path_case,
            ) || requester_groups.iter().any(|group| {
                // One claim can answer for a path that a sibling reservation holds. The answer
                // names that path, so it needs no declaration.
                group.requesters.iter().any(|requester| {
                    protection.is_answered_by(requester.reservation, overlap_scope, path_case)
                }) || protection.answers_requesters(
                    reservations,
                    group,
                    holder.actor.worktree,
                    overlap_scope,
                    path_case,
                )
            })
        });
        Self {
            answered,
            unanswered,
        }
    }
}

/// The scopes for which a requester can use an answer that the holder's side recorded.
#[derive(Clone, Copy)]
enum HolderAnswerExtent {
    /// The scopes that the requester declares. An answer authorizes the first write while the
    /// requester is still clean, so the declared scopes are an entitlement here, never the
    /// holder's refusal extent.
    DeclaredScopes,
    /// Each scope of the overlap, because a widening is adding the scopes it does not declare.
    AnyScope,
}

/// A reservation that asks to edit.
struct Requester<'reservations> {
    reservation:          &'reservations Reservation,
    holder_answer_extent: HolderAnswerExtent,
}

impl<'reservations> Requester<'reservations> {
    const fn new(
        reservation: &'reservations Reservation,
        holder_answer_extent: HolderAnswerExtent,
    ) -> Self {
        Self {
            reservation,
            holder_answer_extent,
        }
    }

    fn can_use_holder_answer(&self, overlap_scope: &ReservationScope, path_case: PathCase) -> bool {
        match self.holder_answer_extent {
            HolderAnswerExtent::AnyScope => true,
            HolderAnswerExtent::DeclaredScopes => self
                .reservation
                .declared_race_scopes()
                .as_slice()
                .iter()
                .any(|scope| scope.overlaps(overlap_scope, path_case)),
        }
    }
}

/// The requesters that have one protection against the holder.
struct RequesterGroup<'reservations> {
    requesters: Vec<Requester<'reservations>>,
    /// Computed at the first scope that needs it, then used for each other scope.
    protection: OnceCell<Option<HolderProtection<'reservations>>>,
}

impl<'reservations> RequesterGroup<'reservations> {
    /// Against a holder of another worktree, one protection covers the complete worktree of the
    /// requesters. In one worktree, each reservation has its own protection.
    fn by_protection(
        requesters: Vec<Requester<'reservations>>,
        holder_worktree: WorktreeId,
        requester_worktree: WorktreeId,
    ) -> Vec<Self> {
        if holder_worktree == requester_worktree {
            requesters
                .into_iter()
                .map(|requester| Self::new(vec![requester]))
                .collect()
        } else {
            vec![Self::new(requesters)]
        }
    }

    const fn new(requesters: Vec<Requester<'reservations>>) -> Self {
        Self {
            requesters,
            protection: OnceCell::new(),
        }
    }
}

/// The current protection of one holder in the requester's worktree. An answer must bind to it.
struct HolderProtection<'reservations> {
    representative: &'reservations Reservation,
    contributors:   Vec<&'reservations Reservation>,
    scope_revision: OverlapScopeRevision,
}

impl<'reservations> HolderProtection<'reservations> {
    /// The protection the conflict reports, or none when the holder protects nothing.
    fn of(
        reservations: &'reservations ReservationFacts,
        holder: &'reservations Reservation,
        requester_worktree: WorktreeId,
        path_case: PathCase,
    ) -> Option<Self> {
        #[cfg(test)]
        test_work::record(Work::HolderProtection);
        match reservations.protection_for_conflict(holder, requester_worktree, path_case) {
            ConflictProtection::Clear => None,
            ConflictProtection::Protected {
                representative,
                contributors,
                scopes,
            } => Some(Self {
                representative,
                contributors,
                scope_revision: OverlapScopeRevision::from(&scopes),
            }),
        }
    }

    /// Whether an answer record of `requester_worktree` covers the scope.
    fn is_answered_in_worktree(
        &self,
        reservations: &ReservationFacts,
        requester_worktree: WorktreeId,
        overlap_scope: &ReservationScope,
        path_case: PathCase,
    ) -> bool {
        reservations.answer_records_cover(
            requester_worktree,
            self.representative.id,
            &self.scope_revision,
            overlap_scope,
            path_case,
        )
    }

    /// Whether an answer recorded in `requester` covers the scope.
    ///
    /// The binding of a widening or of a claim without an answer is only a record of the answers
    /// that existed then. It gives no permission, so no copy continues after the release of the
    /// reservation that got the answer. An older version also bound overlaps without an answer.
    fn is_answered_by(
        &self,
        requester: &Reservation,
        overlap_scope: &ReservationScope,
        path_case: PathCase,
    ) -> bool {
        requester.authorizations.iter().any(|authorization| {
            !matches!(
                authorization,
                ConflictAuthorization::ExistingAnswersCoverEveryOverlap { .. }
            ) && authorization.covers(
                self.representative.id,
                &self.scope_revision,
                overlap_scope,
                path_case,
            )
        })
    }

    /// Whether the holder's side recorded an answer that covers the scope for a requester.
    ///
    /// The declared scopes are read only for a scope that has such an answer.
    fn answers_requesters<'requester>(
        &self,
        reservations: &'requester ReservationFacts,
        group: &RequesterGroup<'requester>,
        holder_worktree: WorktreeId,
        overlap_scope: &ReservationScope,
        path_case: PathCase,
    ) -> bool {
        let Some(requester_protection) = group.protection.get_or_init(|| {
            let requester = group.requesters.first()?;
            HolderProtection::of(
                reservations,
                requester.reservation,
                holder_worktree,
                path_case,
            )
        }) else {
            return false;
        };
        let is_answered = self.contributors.iter().any(|contributor| {
            requester_protection.is_answered_by(contributor, overlap_scope, path_case)
        }) || requester_protection.is_answered_in_worktree(
            reservations,
            holder_worktree,
            overlap_scope,
            path_case,
        );
        is_answered
            && group
                .requesters
                .iter()
                .any(|requester| requester.can_use_holder_answer(overlap_scope, path_case))
    }
}
