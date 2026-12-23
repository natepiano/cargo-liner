//! How retained reservations partition into the caller's own work and foreign holds.
//!
//! [`AuthorizedEditingIdentity`] is the proven actor identity an overlap decision is taken
//! against, and its methods answer the two questions every partition rests on: whether a
//! holder is foreign, and whether the caller's own reservations already carry an answer for
//! the overlapping scope. [`DriftBlockingCoverage`] and [`WidenScopeBinding`] are the two
//! partitions callers receive.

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

    pub(super) fn authorizes(
        self,
        retained_reservation_set: &ReservationFacts,
        holder_reservation: &Reservation,
        overlap_scope: &ReservationScope,
        path_case: PathCase,
    ) -> bool {
        let Some(protection) = HolderProtection::of(
            retained_reservation_set,
            holder_reservation,
            self.worktree(),
            path_case,
        ) else {
            return false;
        };
        // An answer record, a `--defer` answer included, binds its worktree and acquires no
        // reservation to identify the caller by, so every caller in that worktree inherits it, an
        // unidentified one included.
        protection.is_answered_in_worktree(
            retained_reservation_set,
            self.worktree(),
            overlap_scope,
            path_case,
        ) || retained_reservation_set
            .iter()
            .filter(|requester_reservation| {
                self.identifies_requester(requester_reservation)
                    && requester_reservation.edit_blocking_status() == EditBlockingStatus::Blocking
            })
            .any(|requester_reservation| {
                // One claim can answer for a path that a sibling reservation holds. The answer
                // names that path, so it needs no declaration.
                protection.is_answered_by(requester_reservation, overlap_scope, path_case)
                    // An answer authorizes the first write while `requester` is still clean.
                    // `requester.declared_race_scopes()` is an entitlement here, never the holder's
                    // refusal extent.
                    || requester_reservation
                        .declared_race_scopes()
                        .as_slice()
                        .iter()
                        .any(|scope| scope.overlaps(overlap_scope, path_case))
                        && protection.answers_requester(
                            retained_reservation_set,
                            requester_reservation,
                            holder_reservation.actor.worktree,
                            overlap_scope,
                            path_case,
                        )
            })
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
    fn is_answered_by(
        &self,
        requester: &Reservation,
        overlap_scope: &ReservationScope,
        path_case: PathCase,
    ) -> bool {
        requester.authorizations.iter().any(|authorization| {
            authorization.covers(
                self.representative.id,
                &self.scope_revision,
                overlap_scope,
                path_case,
            )
        })
    }

    /// Whether the holder's side recorded an answer that covers the scope for `requester`.
    fn answers_requester(
        &self,
        reservations: &ReservationFacts,
        requester: &Reservation,
        holder_worktree: WorktreeId,
        overlap_scope: &ReservationScope,
        path_case: PathCase,
    ) -> bool {
        let Some(requester_protection) =
            HolderProtection::of(reservations, requester, holder_worktree, path_case)
        else {
            return false;
        };
        self.contributors.iter().any(|contributor| {
            requester_protection.is_answered_by(contributor, overlap_scope, path_case)
        }) || requester_protection.is_answered_in_worktree(
            reservations,
            holder_worktree,
            overlap_scope,
            path_case,
        )
    }
}

/// The scopes of one overlap that an answer permits `requester` to edit.
///
/// Answers match the same representative and complete protection the conflict reports.
pub(super) fn answered_scopes(
    reservations: &ReservationFacts,
    requester: &Reservation,
    holder: &Reservation,
    overlap_scopes: &[ReservationScope],
    path_case: PathCase,
) -> Vec<ReservationScope> {
    let requester_worktree = requester.actor.worktree;
    let Some(protection) =
        HolderProtection::of(reservations, holder, requester_worktree, path_case)
    else {
        return Vec::new();
    };
    overlap_scopes
        .iter()
        .filter(|overlap_scope| {
            protection.is_answered_by(requester, overlap_scope, path_case)
                || protection.is_answered_in_worktree(
                    reservations,
                    requester_worktree,
                    overlap_scope,
                    path_case,
                )
                || protection.answers_requester(
                    reservations,
                    requester,
                    holder.actor.worktree,
                    overlap_scope,
                    path_case,
                )
        })
        .cloned()
        .collect()
}
