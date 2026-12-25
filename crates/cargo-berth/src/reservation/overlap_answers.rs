//! Which scopes of one overlap a recorded answer permits a requester to edit.
//!
//! [`OverlapAnswers`] sorts the scopes for an edit check, a claim and a widening. An answer must
//! bind to the current [`HolderProtection`] of its counterpart.

use std::cell::OnceCell;
use std::iter;

use super::lifecycle::EditBlockingStatus;
use super::record::ConflictProtection;
use super::record::Reservation;
use super::retention::ReservationFacts;
use crate::answer::ConflictAuthorization;
use crate::answer::OverlapScopeRevision;
use crate::ids::WorktreeId;
use crate::ledger::ReservationScope;
use crate::scope::PathCase;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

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
    pub(super) fn of<'reservations>(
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
pub(super) enum HolderAnswerExtent {
    /// The scopes that the requester declares. An answer authorizes the first write while the
    /// requester is still clean, so the declared scopes are an entitlement here, never the
    /// holder's refusal extent.
    DeclaredScopes,
    /// Each scope of the overlap, because a widening is adding the scopes it does not declare.
    AnyScope,
}

/// A reservation that asks to edit.
pub(super) struct Requester<'reservations> {
    reservation:          &'reservations Reservation,
    holder_answer_extent: HolderAnswerExtent,
}

impl<'reservations> Requester<'reservations> {
    pub(super) const fn new(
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
