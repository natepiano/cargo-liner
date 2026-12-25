//! Answers to reservation overlap conflicts, each bound to the holder it names.

mod approver;
mod conflict_authorization;
mod constants;
mod request;
mod scope_binding;
mod suggested_ordering;

pub(crate) use approver::OverlapApprover;
pub(crate) use conflict_authorization::ClaimSequenceBinding;
pub(crate) use conflict_authorization::ConflictAuthorization;
pub(crate) use conflict_authorization::ContradictedOrdering;
pub(crate) use conflict_authorization::CoverageMatch;
pub(crate) use conflict_authorization::OverlapCoverage;
pub(crate) use conflict_authorization::SequencedHolder;
pub(crate) use request::DeferAnswerRequest;
pub(crate) use request::OrderingReplacement;
pub(crate) use request::OverlapAuthorizationReason;
pub(crate) use request::OverlapAuthorizationRequest;
pub(crate) use request::PermissiveOverlapAnswer;
pub(crate) use request::PermissiveOverlapAuthorizationRequest;
pub(crate) use request::SequencedBlocker;
pub(crate) use scope_binding::AuthorizedOverlap;
#[cfg(test)]
pub(crate) use scope_binding::AuthorizedOverlapScopeSet;
pub(crate) use scope_binding::AuthorizedOverlapSet;
pub(crate) use scope_binding::OverlapScopeRevision;
pub(crate) use suggested_ordering::RecordedOrdering;
pub(crate) use suggested_ordering::RecordedOrderings;
pub(crate) use suggested_ordering::SuggestedOrdering;
pub(crate) use suggested_ordering::unordered_sequence_instruction;
