//! Incomplete overlap answers and the complete claim a caller can retry.

use std::collections::HashSet;
use std::fmt::Write as _;

use super::recovery_command::ClaimRecoveryCommand;
use crate::answer::DeferAnswerRequest;
use crate::answer::OrderingReplacement;
use crate::answer::PermissiveOverlapAnswer;
use crate::answer::PermissiveOverlapAuthorizationRequest;
use crate::answer::RecordedOrdering;
use crate::answer::RecordedOrderings;
use crate::answer::SuggestedOrdering;
use crate::coordination_identity;
use crate::ids::ReservationId;
use crate::ids::WireOrderedReservationIds;
use crate::reservation::ReservationConflict;

/// The overlap decision one holder receives in the retry command.
#[derive(Clone, Copy, Eq, PartialEq)]
enum ClaimAnswerFlag {
    Ordering(SuggestedOrdering),
    Defer,
    Override,
}

impl ClaimAnswerFlag {
    const fn argument(self) -> &'static str {
        match self {
            Self::Ordering(suggested_ordering) => suggested_ordering.argument(),
            Self::Defer => "--defer",
            Self::Override => "--override",
        }
    }
}

/// An explicit answer whose named holders differ from the locked conflict set.
pub(super) enum IncompleteClaimAnswer {
    Permissive {
        request:            PermissiveOverlapAuthorizationRequest,
        /// The orders between the claimant's worktree and the holders in the journal state that
        /// refused the answer.
        recorded_orderings: RecordedOrderings,
    },
    /// A deferral gives no direction, and one claim cannot mix `--defer` with an order.
    Defer(DeferAnswerRequest),
}

impl IncompleteClaimAnswer {
    fn flags(&self) -> Vec<(ReservationId, ClaimAnswerFlag)> {
        let mut flags = match self {
            Self::Permissive { request, .. } => match &request.answer {
                PermissiveOverlapAnswer::Sequence { blockers, .. } => blockers
                    .iter()
                    .map(|holder| {
                        (
                            holder.blocker,
                            ClaimAnswerFlag::Ordering(holder.direction.into()),
                        )
                    })
                    .collect(),
                PermissiveOverlapAnswer::Override { blocker } => {
                    vec![(*blocker, ClaimAnswerFlag::Override)]
                },
            },
            Self::Defer(request) => request
                .blockers
                .iter()
                .map(|id| (*id, ClaimAnswerFlag::Defer))
                .collect(),
        };
        flags.sort_by_cached_key(|(id, _)| id.wire_ordering_key());
        flags
    }

    /// The flag for a `holder` that the answer does not name.
    ///
    /// A recorded answer decides the flag. Without one, the holder gets the flag that all named
    /// holders share, or a choice when their flags differ. A [`Self::Defer`] answer gives
    /// `--defer` also when an order is recorded, because one claim cannot mix the two.
    fn unnamed_flag(
        &self,
        holder: ReservationId,
        flags: &[(ReservationId, ClaimAnswerFlag)],
    ) -> ClaimAnswerFlag {
        let recorded_ordering = match self {
            Self::Permissive {
                recorded_orderings, ..
            } => recorded_orderings.ordering(holder),
            Self::Defer(_) => return ClaimAnswerFlag::Defer,
        };
        match (recorded_ordering, flags.first()) {
            (RecordedOrdering::Unanswered, Some((_, first)))
                if flags.iter().all(|(_, flag)| flag == first) =>
            {
                *first
            },
            _ => ClaimAnswerFlag::Ordering(recorded_ordering.into()),
        }
    }

    /// Whether one of `flags` contradicts a recorded order, so that `--replace` has an edge to
    /// retire.
    fn contradicts_recorded_ordering(&self, flags: &[(ReservationId, ClaimAnswerFlag)]) -> bool {
        let Self::Permissive {
            recorded_orderings, ..
        } = self
        else {
            return false;
        };
        flags.iter().any(|(holder, flag)| match flag {
            ClaimAnswerFlag::Ordering(suggested_ordering) => recorded_orderings
                .ordering(*holder)
                .is_contradicted_by(*suggested_ordering),
            ClaimAnswerFlag::Defer | ClaimAnswerFlag::Override => false,
        })
    }

    fn reason(&self) -> String {
        match self {
            Self::Permissive { request, .. } => request.reason.to_string(),
            Self::Defer(request) => request.reason.to_string(),
        }
    }
}

/// Locked holder facts and the caller's answer retained without changing the blocked payload.
pub(super) struct IncompleteClaimAnswerRejection {
    pub(super) conflicts:  Vec<ReservationConflict>,
    answer:                IncompleteClaimAnswer,
    unnamed:               WireOrderedReservationIds,
    no_longer_conflicting: WireOrderedReservationIds,
}

impl IncompleteClaimAnswerRejection {
    pub(super) fn new(conflicts: Vec<ReservationConflict>, answer: IncompleteClaimAnswer) -> Self {
        let named = answer
            .flags()
            .into_iter()
            .map(|(id, _)| id)
            .collect::<HashSet<_>>();
        let holders = conflicts
            .iter()
            .map(|conflict| conflict.reservation_id)
            .collect::<HashSet<_>>();
        let unnamed =
            WireOrderedReservationIds::sorted(holders.difference(&named).copied().collect());
        let no_longer_conflicting =
            WireOrderedReservationIds::sorted(named.difference(&holders).copied().collect());
        Self {
            conflicts,
            answer,
            unnamed,
            no_longer_conflicting,
        }
    }

    pub(super) fn message(&self, recovery: &ClaimRecoveryCommand) -> String {
        let named = self
            .answer
            .flags()
            .iter()
            .map(|(id, _)| id.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let unnamed = self
            .unnamed
            .as_slice()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let mut message = if self.unnamed.as_slice().is_empty() {
            format!(
                "The answer names {named}, including reservations that no longer overlap the requested paths; one claim answers every holder."
            )
        } else {
            let hold = if self.unnamed.as_slice().len() == 1 {
                "holds"
            } else {
                "hold"
            };
            format!(
                "The answer names {named} but not {unnamed}, which also {hold} paths that overlap the requested paths; one claim answers every holder."
            )
        };
        for id in self.no_longer_conflicting.as_slice() {
            let _ = write!(
                message,
                " {id} no longer overlaps the requested paths, so the command leaves it out."
            );
        }
        if matches!(
            &self.answer,
            IncompleteClaimAnswer::Permissive {
                request: PermissiveOverlapAuthorizationRequest {
                    answer: PermissiveOverlapAnswer::Override { .. },
                    ..
                },
                ..
            }
        ) && self
            .conflicts
            .iter()
            .map(|conflict| conflict.reservation_id)
            .collect::<HashSet<_>>()
            .len()
            > 1
        {
            message.push_str(" --override settles one holder; narrow the requested scopes until one holder remains, or answer every holder with --before, --after or --defer. Run `cargo-berth board --json` to inspect the holders.");
        } else {
            let _ = write!(message, " Run: `{}`", self.complete_command(recovery));
        }
        message
    }

    fn complete_command(&self, recovery: &ClaimRecoveryCommand) -> String {
        let mut command = recovery.leading_arguments();
        let named_flags = self.answer.flags();
        let holder_flags = named_flags
            .iter()
            .filter(|(id, _)| !self.no_longer_conflicting.as_slice().contains(id))
            .copied()
            .chain(
                self.unnamed
                    .as_slice()
                    .iter()
                    .map(|id| (*id, self.answer.unnamed_flag(*id, &named_flags))),
            )
            .collect::<Vec<_>>();
        for (id, flag) in &holder_flags {
            command.extend([flag.argument().to_owned(), id.to_string()]);
        }
        command.push(format!(
            "--overlap-why={}",
            coordination_identity::shell_quote(&self.answer.reason())
        ));
        let replacement = if self.answer.contradicts_recorded_ordering(&holder_flags) {
            recovery.replacement
        } else {
            OrderingReplacement::Keep
        };
        recovery.finish_arguments(&mut command, replacement);
        command.join(" ")
    }
}
