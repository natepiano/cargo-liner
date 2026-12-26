//! The order that a printed command suggests for each holder.

use std::collections::HashMap;

use crate::ids::ReservationId;
use crate::ledger::OrderingDirection;

/// The ordering flag that a printed claim gives one holder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SuggestedOrdering {
    /// The claimed work integrates before the holder.
    Before,
    /// The claimed work integrates after the holder.
    After,
    /// No single direction is known, so the caller must choose one.
    Choose,
}

impl SuggestedOrdering {
    /// The flag as the command prints it.
    ///
    /// `cargo-berth` has no flag `--before-or-after`, so it refuses an unchanged copy of the
    /// command. The flag has no shell characters. A shell reads `<` and `>` as redirections, and an
    /// unchanged copy can then make a file.
    pub(crate) const fn argument(self) -> &'static str {
        match self {
            Self::Before => "--before",
            Self::After => "--after",
            Self::Choose => "--before-or-after",
        }
    }
}

impl From<OrderingDirection> for SuggestedOrdering {
    fn from(ordering_direction: OrderingDirection) -> Self {
        match ordering_direction {
            OrderingDirection::RequesterBeforeHolder => Self::Before,
            OrderingDirection::HolderBeforeRequester => Self::After,
        }
    }
}

impl From<RecordedOrdering> for SuggestedOrdering {
    fn from(recorded_ordering: RecordedOrdering) -> Self {
        match recorded_ordering {
            RecordedOrdering::Directed(ordering_direction) => ordering_direction.into(),
            RecordedOrdering::Unanswered
            | RecordedOrdering::Undirected
            | RecordedOrdering::BothWays => Self::Choose,
        }
    }
}

/// What the recorded answers give for the order between the claimed work and one holder.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecordedOrdering {
    /// No recorded answer of the claimant's worktree names the holder.
    Unanswered,
    /// A recorded answer names the holder but gives the claimed work no direction.
    Undirected,
    /// Each edge between the claimant's own reservations and the holder has this direction.
    Directed(OrderingDirection),
    /// The claimant's own reservations have edges to the holder in both directions.
    BothWays,
}

impl RecordedOrdering {
    /// Whether an order with `suggested_ordering` contradicts an edge that `--replace` retires.
    pub(crate) fn is_contradicted_by(self, suggested_ordering: SuggestedOrdering) -> bool {
        match self {
            Self::Unanswered | Self::Undirected => false,
            Self::Directed(ordering_direction) => {
                suggested_ordering != SuggestedOrdering::from(ordering_direction)
            },
            Self::BothWays => true,
        }
    }
}

/// The [`RecordedOrdering`] of each holder.
///
/// A refused `--before`, `--after` or `--override` answer reads it for each holder that the
/// answer does not name. The refusal also reads it for each holder in the printed command, to
/// decide if the command keeps `--replace`. A refused `--defer` answer does not read it, because
/// one claim cannot mix `--defer` with an order. `OutputEnvelope::answered` reads it for each
/// holder.
#[derive(Debug, Default)]
pub(crate) struct RecordedOrderings(HashMap<ReservationId, RecordedOrdering>);

impl RecordedOrderings {
    /// The [`RecordedOrdering`] of `holder`.
    pub(crate) fn ordering(&self, holder: ReservationId) -> RecordedOrdering {
        self.0
            .get(&holder)
            .copied()
            .unwrap_or(RecordedOrdering::Unanswered)
    }
}

impl FromIterator<(ReservationId, RecordedOrdering)> for RecordedOrderings {
    fn from_iter<Orderings: IntoIterator<Item = (ReservationId, RecordedOrdering)>>(
        orderings: Orderings,
    ) -> Self {
        Self(orderings.into_iter().collect())
    }
}

/// The arguments of a `sequence` command for two reservations without a recorded order, then the
/// instruction to replace `<first>` and `<then>`.
///
/// Do not put the result between code marks, because the instruction is not a part of the
/// command. `quoted_reason` is the complete shell argument of `--why`.
pub(crate) fn unordered_sequence_instruction(
    first: ReservationId,
    second: ReservationId,
    quoted_reason: &str,
) -> String {
    format!(
        "sequence <first> <then> --why {quoted_reason}, naming {first} and {second} in the order they must integrate"
    )
}
