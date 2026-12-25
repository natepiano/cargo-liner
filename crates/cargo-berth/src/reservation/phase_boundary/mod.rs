//! Commit ownership inferred from recorded phase boundaries.

mod checkpoint;
mod own_line;
mod phase_group;

pub(crate) use checkpoint::FirstCheckpoint;
pub(crate) use checkpoint::UnreservedCheckpointFile;
pub(crate) use checkpoint::file_scope;
pub(crate) use checkpoint::first_checkpoint;
pub(crate) use checkpoint::foreign_ranges_are_disjoint;
pub(crate) use checkpoint::later_claim_owns_suffix;
pub(crate) use checkpoint::later_claim_protects_paths;
pub(crate) use checkpoint::later_holder_claims;
#[cfg(test)]
pub(crate) use checkpoint::prove_later_claim_bounds_suffix;
pub(crate) use checkpoint::recorded_claim_tip;
