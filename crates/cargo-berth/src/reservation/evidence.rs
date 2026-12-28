//! Protected commit roles and git-backed integration evidence.

use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::path::Path;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::lifecycle::IntegrationEvidenceStatus;
use super::lifecycle::IntegrationProof;
use super::lifecycle::IntegrationWitness;
use super::merge_extent::MergeExtent;
use crate::git;
use crate::git::GitError;
use crate::git::OperationObjectReader;
use crate::git::Reachability;
use crate::git::ScopedPatchComparison;
use crate::git::ScopedPatchComparisonError;
use crate::git::ScopedPatchTargetHistory;
use crate::ids::GitObjectId;
use crate::ids::InvalidGitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ledger::ProtectedPhaseStartHead;
use crate::ledger::ReservationScopeSet;
use crate::scope::PathCase;

/// The fixed checkpoint commit used for ordinary integration evidence.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[schemars(rename = "protected_reservation_tip")]
#[schemars(transparent)]
#[serde(transparent)]
pub(crate) struct ProtectedReservationTip(
    #[schemars(with = "String")]
    #[schemars(length(min = 1))]
    GitObjectId,
);

impl ProtectedReservationTip {
    /// Whether this tip can hold work of a reservation that starts at `phase_start_head`.
    ///
    /// A release without a commit of the reservation protects the start itself.
    pub(super) fn holds_work_after(&self, phase_start_head: &GitObjectId) -> bool {
        self.0 != *phase_start_head
    }
}

impl Display for ProtectedReservationTip {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result { self.0.fmt(formatter) }
}

impl From<GitObjectId> for ProtectedReservationTip {
    fn from(git_object_id: GitObjectId) -> Self { Self(git_object_id) }
}

impl AsRef<GitObjectId> for ProtectedReservationTip {
    fn as_ref(&self) -> &GitObjectId { &self.0 }
}

impl FromStr for ProtectedReservationTip {
    type Err = InvalidGitObjectId;

    fn from_str(value: &str) -> Result<Self, Self::Err> { value.parse::<GitObjectId>().map(Self) }
}

/// Whether this reservation previously had verified integration evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PriorIntegrationStatus {
    /// No earlier stateful check proved integration.
    Unproven,
    /// An earlier stateful check proved integration.
    Proven,
}

/// Whether reconciliation observed the integration status without or through a scoped comparison.
pub(crate) enum IntegrationEvidenceObservation {
    /// Reachability alone produced the status.
    Reachability(IntegrationEvidenceStatus),
    /// A scoped patch comparison contributed to the status.
    ScopedPatchComparison {
        /// Status evaluated against the observed trunk.
        status:     IntegrationEvidenceStatus,
        /// Certified witness and whether a negative remains retryable.
        evaluation: ScopedPatchIntegrationEvaluation,
    },
    /// The bounded comparison did not run, so nothing this pass judged the materialized status.
    ///
    /// Reaching here means reachability answered `NotAncestor` for the protected tip, which is not
    /// a verdict on the reservation's content -- only the comparison that was skipped could reach
    /// one. The materialized status therefore stands untouched, and the reservation waits for a
    /// pass whose budget admits its comparison.
    ScopedPatchComparisonDeferred,
}

/// The semantic result of one admitted scoped integration evaluation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ScopedPatchIntegrationEvaluation {
    /// The comparison certifies the entire phase at this witness, as a whole or in parts.
    Equivalent(IntegrationWitness),
    /// Discovery and replay definitively reject integration.
    Different,
    /// Current-trunk replay differs, but unavailable historical evidence needs a retry.
    HistoricalEvidenceUnavailable,
    /// Scoped replay could not be completed.
    Unavailable,
}

impl From<ScopedPatchComparison> for ScopedPatchIntegrationEvaluation {
    fn from(comparison: ScopedPatchComparison) -> Self {
        match comparison {
            ScopedPatchComparison::Equivalent => {
                Self::Equivalent(IntegrationWitness::EvaluatedTrunk)
            },
            ScopedPatchComparison::Different => Self::Different,
            ScopedPatchComparison::Unavailable => Self::Unavailable,
        }
    }
}

/// Whether the bounded reconciliation slot supplied a scoped patch comparison.
pub(crate) enum ScopedPatchComparisonObservation {
    /// Git produced this comparison during the current reconciliation.
    Observed(ScopedPatchIntegrationEvaluation),
    /// Another proof subject received the target's comparison slot.
    Deferred,
}

/// Read the configured branch's integration proof: upstream when configured, local otherwise.
pub(crate) fn current_trunk(
    objects: &OperationObjectReader,
    trunk_branch: &str,
) -> Result<GitObjectId, GitError> {
    git::IntegrationProofRef::resolve(objects, trunk_branch)?.commit(objects)
}

/// Integration of the complete reservation, including its current uncommitted work.
pub(crate) enum ReservationIntegrationJudgment {
    /// A fresh empty extent and committed-work proof permit settlement.
    Integrated {
        trunk_oid: GitObjectId,
        proof:     IntegrationProof,
        witness:   IntegrationWitness,
    },
    /// These paths still need to reach the integration target.
    Outstanding {
        pending_paths: Vec<ReservationScopePath>,
        evidence:      PendingIntegrationEvidence,
    },
    /// The committed-work proof does not establish integration.
    NotIntegrated,
    /// The integration target no longer contains previously proven work.
    TrunkRewritten,
    /// The current holder observation or committed-work proof is unavailable.
    ObjectUnknown,
}

/// A committed-work verdict that cannot authorize release of pending paths.
pub(crate) enum PendingIntegrationEvidence {
    Unproven,
    TrunkRewritten,
    ObjectUnknown,
}

impl ReservationIntegrationJudgment {
    /// Record the complete judgment using the journal's existing evidence vocabulary.
    pub(crate) fn evidence_status(&self) -> IntegrationEvidenceStatus {
        match self {
            Self::Integrated {
                trunk_oid,
                proof,
                witness,
            } => IntegrationEvidenceStatus::Integrated {
                trunk_oid: trunk_oid.clone(),
                proof:     *proof,
                witness:   witness.clone(),
            },
            Self::Outstanding {
                evidence: PendingIntegrationEvidence::Unproven,
                ..
            }
            | Self::NotIntegrated => IntegrationEvidenceStatus::NotIntegrated,
            Self::Outstanding {
                evidence: PendingIntegrationEvidence::TrunkRewritten,
                ..
            }
            | Self::TrunkRewritten => IntegrationEvidenceStatus::TrunkRewritten,
            Self::Outstanding {
                evidence: PendingIntegrationEvidence::ObjectUnknown,
                ..
            }
            | Self::ObjectUnknown => IntegrationEvidenceStatus::ObjectUnknown,
        }
    }
}

/// Judge an outstanding checkpoint against its target and current merge extent.
pub(crate) fn judge_checkpoint_integration(
    evidence: &IntegrationEvidenceStatus,
    extent: &MergeExtent,
    protected_tip: &ProtectedReservationTip,
    declared_scopes: &ReservationScopeSet,
    observed_target_path_case: Option<PathCase>,
) -> ReservationIntegrationJudgment {
    // An unavailable checkout cannot erase a known negative result for the protected tip.
    if matches!(evidence, IntegrationEvidenceStatus::NotIntegrated)
        && matches!(extent, MergeExtent::Unavailable { .. })
        && extent.observed_unmerged_work()
    {
        return ReservationIntegrationJudgment::NotIntegrated;
    }
    if let (
        IntegrationEvidenceStatus::Integrated {
            trunk_oid,
            proof: IntegrationProof::ProtectedTipAncestor,
            witness,
        },
        MergeExtent::Protected { key, scopes },
        Some(path_case),
    ) = (evidence, extent, observed_target_path_case)
        && &key.trunk == trunk_oid
        && key.head != *protected_tip.as_ref()
        && key.working_tree.tracked_paths.is_empty()
        && key.working_tree.untracked_paths.is_empty()
        && !scopes.as_slice().iter().any(|pending| {
            declared_scopes
                .as_slice()
                .iter()
                .any(|declared| declared.overlaps(pending, path_case))
        })
    {
        return ReservationIntegrationJudgment::Integrated {
            trunk_oid: trunk_oid.clone(),
            proof:     IntegrationProof::ProtectedTipAncestor,
            witness:   witness.clone(),
        };
    }
    judge_integration(evidence, extent)
}

/// Judge integration when the current merge extent must be empty.
pub(crate) fn judge_integration(
    evidence: &IntegrationEvidenceStatus,
    extent: &MergeExtent,
) -> ReservationIntegrationJudgment {
    if let MergeExtent::Protected { scopes, .. } = extent {
        let pending_evidence = match evidence {
            IntegrationEvidenceStatus::TrunkRewritten => PendingIntegrationEvidence::TrunkRewritten,
            IntegrationEvidenceStatus::ObjectUnknown => PendingIntegrationEvidence::ObjectUnknown,
            IntegrationEvidenceStatus::Integrated { .. }
            | IntegrationEvidenceStatus::NotIntegrated => PendingIntegrationEvidence::Unproven,
        };
        return ReservationIntegrationJudgment::Outstanding {
            pending_paths: scopes
                .as_slice()
                .iter()
                .map(|scope| scope.path.clone())
                .collect(),
            evidence:      pending_evidence,
        };
    }
    match evidence {
        IntegrationEvidenceStatus::TrunkRewritten => {
            return ReservationIntegrationJudgment::TrunkRewritten;
        },
        IntegrationEvidenceStatus::ObjectUnknown => {
            return ReservationIntegrationJudgment::ObjectUnknown;
        },
        _ => {},
    }
    if !matches!(extent, MergeExtent::Empty { .. }) {
        return ReservationIntegrationJudgment::ObjectUnknown;
    }
    match evidence {
        IntegrationEvidenceStatus::Integrated {
            trunk_oid,
            proof,
            witness,
        } => ReservationIntegrationJudgment::Integrated {
            trunk_oid: trunk_oid.clone(),
            proof:     *proof,
            witness:   witness.clone(),
        },
        IntegrationEvidenceStatus::NotIntegrated => ReservationIntegrationJudgment::NotIntegrated,
        IntegrationEvidenceStatus::TrunkRewritten => ReservationIntegrationJudgment::TrunkRewritten,
        IntegrationEvidenceStatus::ObjectUnknown => ReservationIntegrationJudgment::ObjectUnknown,
    }
}

/// Revalidate a protected tip against current trunk.
pub(crate) fn integration_status(
    repository_root: &Path,
    phase_start_head: &ProtectedPhaseStartHead,
    scopes: &ReservationScopeSet,
    protected_tip: &ProtectedReservationTip,
    trunk_oid: &GitObjectId,
    prior_integration_status: PriorIntegrationStatus,
) -> Result<IntegrationEvidenceStatus, GitError> {
    let ancestry = git::reachability(repository_root, protected_tip.as_ref(), trunk_oid)?;
    integration_from_ancestry(trunk_oid, prior_integration_status, ancestry, || {
        git::scoped_patch_equivalence(
            repository_root,
            phase_start_head.as_ref(),
            scopes,
            protected_tip.as_ref(),
            trunk_oid,
        )
    })
}

fn integration_from_ancestry<E>(
    trunk_oid: &GitObjectId,
    prior_integration_status: PriorIntegrationStatus,
    ancestry: Reachability,
    compare: impl FnOnce() -> Result<ScopedPatchComparison, E>,
) -> Result<IntegrationEvidenceStatus, E> {
    match ancestry {
        Reachability::Ancestor => Ok(IntegrationEvidenceStatus::Integrated {
            trunk_oid: trunk_oid.clone(),
            proof:     IntegrationProof::ProtectedTipAncestor,
            witness:   IntegrationWitness::EvaluatedTrunk,
        }),
        Reachability::NotAncestor => match compare()? {
            ScopedPatchComparison::Equivalent => Ok(IntegrationEvidenceStatus::Integrated {
                trunk_oid: trunk_oid.clone(),
                proof:     IntegrationProof::ScopedPatchEquivalent,
                witness:   IntegrationWitness::EvaluatedTrunk,
            }),
            ScopedPatchComparison::Different => match prior_integration_status {
                PriorIntegrationStatus::Unproven => Ok(IntegrationEvidenceStatus::NotIntegrated),
                PriorIntegrationStatus::Proven => Ok(IntegrationEvidenceStatus::TrunkRewritten),
            },
            ScopedPatchComparison::Unavailable => Ok(IntegrationEvidenceStatus::ObjectUnknown),
        },
        Reachability::ObjectUnknown => Ok(IntegrationEvidenceStatus::ObjectUnknown),
    }
}

/// Revalidate an outstanding tip and distinguish trunk replacement from ordinary non-integration.
pub(crate) fn outstanding_integration_status<'a>(
    repository_root: &Path,
    phase_start_head: &'a ProtectedPhaseStartHead,
    scopes: &ReservationScopeSet,
    protected_tip: &'a ProtectedReservationTip,
    previous_trunk_oid: &'a GitObjectId,
    current_trunk_oid: &GitObjectId,
    prior: PriorIntegrationStatus,
) -> Result<IntegrationEvidenceStatus, (ScopedPatchComparisonError, &'a GitObjectId)> {
    let ancestry =
        Reachability::for_release(repository_root, protected_tip.as_ref(), current_trunk_oid)
            .map_err(|error| {
                (
                    ScopedPatchComparisonError::Git(error),
                    protected_tip.as_ref(),
                )
            })?;
    let status = integration_from_ancestry(current_trunk_oid, prior, ancestry, || {
        git::compare_scoped_patch(
            repository_root,
            phase_start_head.as_ref(),
            scopes,
            protected_tip.as_ref(),
            current_trunk_oid,
            ScopedPatchTargetHistory::NeedsGitQueries,
        )
    })
    .map_err(|error| {
        let error = match error {
            ScopedPatchComparisonError::Git(GitError::Io(_)) => {
                ScopedPatchComparisonError::CoverageUnavailable
            },
            other => other,
        };
        (error, phase_start_head.as_ref())
    })?;
    if !matches!(status, IntegrationEvidenceStatus::NotIntegrated) {
        return Ok(status);
    }
    let previous =
        Reachability::for_release(repository_root, previous_trunk_oid, current_trunk_oid)
            .map_err(|error| (ScopedPatchComparisonError::Git(error), previous_trunk_oid))?;
    match previous {
        Reachability::Ancestor => Ok(IntegrationEvidenceStatus::NotIntegrated),
        Reachability::NotAncestor => Ok(IntegrationEvidenceStatus::TrunkRewritten),
        Reachability::ObjectUnknown => Ok(IntegrationEvidenceStatus::ObjectUnknown),
    }
}

/// Observe integration while allowing reconciliation to defer only the scoped comparison.
fn observe_integration_status(
    protected_tip_reachability: Reachability,
    trunk_oid: &GitObjectId,
    prior_integration_status: PriorIntegrationStatus,
    observe_scoped_patch_comparison: impl FnOnce() -> ScopedPatchComparisonObservation,
) -> IntegrationEvidenceObservation {
    match protected_tip_reachability {
        Reachability::Ancestor => {
            IntegrationEvidenceObservation::Reachability(IntegrationEvidenceStatus::Integrated {
                trunk_oid: trunk_oid.clone(),
                proof:     IntegrationProof::ProtectedTipAncestor,
                witness:   IntegrationWitness::EvaluatedTrunk,
            })
        },
        Reachability::NotAncestor => match observe_scoped_patch_comparison() {
            ScopedPatchComparisonObservation::Observed(scoped_patch_comparison) => {
                IntegrationEvidenceObservation::ScopedPatchComparison {
                    status:     status_from_scoped_patch_evaluation(
                        &scoped_patch_comparison,
                        trunk_oid,
                        prior_integration_status,
                    ),
                    evaluation: scoped_patch_comparison,
                }
            },
            ScopedPatchComparisonObservation::Deferred => {
                IntegrationEvidenceObservation::ScopedPatchComparisonDeferred
            },
        },
        Reachability::ObjectUnknown => {
            IntegrationEvidenceObservation::Reachability(IntegrationEvidenceStatus::ObjectUnknown)
        },
    }
}

/// Observe outstanding integration while deferring only its scoped comparison when bounded.
pub(crate) fn observe_outstanding_integration_status(
    protected_tip_reachability: Reachability,
    previous_trunk_reachability: Reachability,
    current_trunk_oid: &GitObjectId,
    observe_scoped_patch_comparison: impl FnOnce() -> ScopedPatchComparisonObservation,
) -> IntegrationEvidenceObservation {
    let observation = observe_integration_status(
        protected_tip_reachability,
        current_trunk_oid,
        PriorIntegrationStatus::Unproven,
        observe_scoped_patch_comparison,
    );
    let IntegrationEvidenceObservation::ScopedPatchComparison {
        status: IntegrationEvidenceStatus::NotIntegrated,
        evaluation,
    } = observation
    else {
        return observation;
    };
    let status = match previous_trunk_reachability {
        Reachability::Ancestor => IntegrationEvidenceStatus::NotIntegrated,
        Reachability::NotAncestor => IntegrationEvidenceStatus::TrunkRewritten,
        Reachability::ObjectUnknown => IntegrationEvidenceStatus::ObjectUnknown,
    };
    IntegrationEvidenceObservation::ScopedPatchComparison { status, evaluation }
}

fn status_from_scoped_patch_evaluation(
    evaluation: &ScopedPatchIntegrationEvaluation,
    trunk_oid: &GitObjectId,
    prior_integration_status: PriorIntegrationStatus,
) -> IntegrationEvidenceStatus {
    match evaluation {
        ScopedPatchIntegrationEvaluation::Equivalent(witness) => {
            IntegrationEvidenceStatus::Integrated {
                trunk_oid: trunk_oid.clone(),
                proof:     IntegrationProof::ScopedPatchEquivalent,
                witness:   witness.clone(),
            }
        },
        ScopedPatchIntegrationEvaluation::Different
        | ScopedPatchIntegrationEvaluation::HistoricalEvidenceUnavailable => {
            match prior_integration_status {
                PriorIntegrationStatus::Unproven => IntegrationEvidenceStatus::NotIntegrated,
                PriorIntegrationStatus::Proven => IntegrationEvidenceStatus::TrunkRewritten,
            }
        },
        ScopedPatchIntegrationEvaluation::Unavailable => IntegrationEvidenceStatus::ObjectUnknown,
    }
}

/// Create or update the ref that keeps a protected tip reachable.
pub(crate) fn retain_protected_tip(
    repository_root: &Path,
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
) -> Result<(), GitError> {
    git::write_reservation_retention_ref(repository_root, reservation_id, protected_tip.as_ref())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn unobserved_and_unavailable_extents_do_not_report_pending_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let declaration = json!({
            "status": "not_derived",
            "protection": [{"kind": "file", "path": "pending.rs"}],
        });
        let previously_observed = json!({
            "status": "protected",
            "scopes": [{"kind": "file", "path": "pending.rs"}],
            "key": {
                "trunk": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "head": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                "working_tree": {"tracked_paths": [], "untracked_paths": []},
            },
        });
        let extents = [
            declaration.clone(),
            json!({
                "status": "unavailable",
                "retained_evidence": declaration,
                "failure": "holder unavailable",
            }),
            json!({
                "status": "unavailable",
                "retained_evidence": previously_observed,
                "failure": "trunk unavailable",
            }),
        ];
        let evidence_statuses = [
            IntegrationEvidenceStatus::NotIntegrated,
            IntegrationEvidenceStatus::ObjectUnknown,
            IntegrationEvidenceStatus::TrunkRewritten,
            IntegrationEvidenceStatus::Integrated {
                trunk_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse()?,
                proof:     IntegrationProof::ProtectedTipAncestor,
                witness:   IntegrationWitness::EvaluatedTrunk,
            },
        ];
        for extent in extents {
            let extent: MergeExtent = serde_json::from_value(extent)?;
            for evidence in &evidence_statuses {
                let judgment = judge_integration(evidence, &extent);
                if matches!(evidence, IntegrationEvidenceStatus::TrunkRewritten) {
                    assert!(matches!(
                        judgment,
                        ReservationIntegrationJudgment::TrunkRewritten
                    ));
                } else {
                    assert!(matches!(
                        judgment,
                        ReservationIntegrationJudgment::ObjectUnknown
                    ));
                }
            }
        }
        Ok(())
    }
}
