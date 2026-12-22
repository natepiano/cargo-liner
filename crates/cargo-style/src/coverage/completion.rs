//! Use the same rule for each row and the summary, including rules with no sites.

pub(super) const fn complete(stale: usize, open: usize, awaiting_merge: usize) -> bool {
    stale == 0 && open == 0 && awaiting_merge == 0
}
