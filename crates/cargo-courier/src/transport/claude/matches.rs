//! The number of matches that a search needs.

/// Delivery needs all matches to check uniqueness. A new send needs only one.
#[derive(Clone, Copy)]
pub(super) enum Matches {
    First,
    All,
}
