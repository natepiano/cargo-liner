//! Commit ownership inferred from recorded phase boundaries.

mod accepted_files;
mod checkpoint;
mod own_line;
mod phase_group;
mod unprotected_files;

pub(crate) use checkpoint::CommitProof;
pub(crate) use checkpoint::LaterCheckpoint;
pub(crate) use checkpoint::LaterCommits;
pub(crate) use checkpoint::ProtectedTipState;
pub(crate) use checkpoint::ProvedCheckpoint;
pub(crate) use checkpoint::RewrittenCheckpoint;
pub(crate) use checkpoint::RewrittenRange;
pub(crate) use checkpoint::UnreservedCheckpointFile;
pub(crate) use checkpoint::commit_proof_on;
pub(crate) use checkpoint::first_checkpoint;
pub(crate) use checkpoint::has_unlanded_commits;
pub(crate) use checkpoint::later_checkpoint;
pub(crate) use checkpoint::later_claim_owns_suffix;
pub(crate) use checkpoint::later_claim_protects_paths;
pub(crate) use checkpoint::later_holder_claims;
#[cfg(test)]
pub(crate) use checkpoint::prove_later_claim_bounds_suffix;
pub(crate) use checkpoint::recorded_claim_tip;
pub(crate) use checkpoint::rewritten_checkpoint;
pub(crate) use checkpoint::target_has_released_work;
pub(crate) use phase_group::reservation_session;
#[cfg(test)]
pub(crate) use unprotected_files::HeldLaterFiles;
pub(crate) use unprotected_files::UnprotectedLaterFiles;
