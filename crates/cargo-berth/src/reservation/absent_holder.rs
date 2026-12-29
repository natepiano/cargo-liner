//! Verified integration of work without a checkpoint.

use std::path::Path;

use serde::Deserialize;
use serde::Serialize;

use super::HolderScopeChanges;
use super::MergeExtent;
use super::Reservation;
use super::ReservationReplayError;
use super::RewrittenIntegrationTrunkCommit;
use super::ScopeChangeEvidence;
use crate::git;
use crate::git::GitError;
use crate::git::Reachability;
use crate::git::ReferenceLookup;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::ClaimHeadSnapshot;
use crate::scope::PathCase;
use crate::worktree::HolderIdentityPresence;
use crate::worktree::WorktreeHead;
use crate::worktree::WorktreeLiveness;
use crate::worktree::WorktreeRegistry;
use crate::worktree::WorktreeRelocation;
use crate::worktree::liveness::WorktreeLivenessObservation;

/// The facts that permit integration without a checkpoint.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum HolderIntegrationReason {
    /// The registry proves absence and the trunk commit contains the recorded work head.
    HolderAbsentAndHeadIntegrated,
    /// The trunk commit contains the live holder's clean head.
    HolderHeadIntegrated,
}

/// The recorded facts that permit an integration without a checkpoint.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct HolderIntegration {
    /// The clean head from the holder checkout or the last successful merge extent observation.
    pub(crate) work_head: GitObjectId,
    /// The trunk commit verified to contain that head.
    pub(crate) target:    RewrittenIntegrationTrunkCommit,
    /// The reason this recovery can omit the holder's checkpoint.
    reason:               HolderIntegrationReason,
}

/// The journaled integration retained independently of later merge observations.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum HolderIntegrationRecord {
    /// No checkpoint-free integration was recorded.
    #[default]
    NotRecorded,
    /// The journal verified that the named integration commit contains the work head.
    Verified(HolderIntegration),
}

/// The commit relationships required for integration without a checkpoint.
pub(crate) struct HolderIntegrationChecks {
    /// Whether the named integration commit contains the work head.
    pub(crate) work_head_at_target:    Reachability,
    /// Whether the named integration commit contains any remaining claim branch tip.
    pub(crate) claim_branch_at_target: Reachability,
    /// Whether the repository trunk contains the named integration commit.
    pub(crate) target_at_trunk:        Reachability,
}

/// A head with no pending changes that prevent integration.
pub(crate) struct CleanHolderHead {
    id:     GitObjectId,
    origin: CleanHolderHeadOrigin,
}

enum CleanHolderHeadOrigin {
    LiveCheckout,
    JournalObservation,
}

impl CleanHolderHead {
    pub(crate) const fn id(&self) -> &GitObjectId { &self.id }

    /// Whether `target` contains the claim branch that this head leaves unproven.
    pub(crate) fn claim_branch_at_target(
        &self,
        reservation: &Reservation,
        repository_root: &Path,
        target: &GitObjectId,
    ) -> Result<Reachability, GitError> {
        match self.origin {
            CleanHolderHeadOrigin::LiveCheckout => {
                reservation.claim_branch_at_target(repository_root, target)
            },
            CleanHolderHeadOrigin::JournalObservation => {
                reservation.absent_holder_branch_at_target(repository_root, target)
            },
        }
    }
}

/// The reason a checkpoint-free integration could not proceed.
pub(crate) enum HolderIntegrationRefusal {
    CheckpointRequired,
    Git(GitError),
}

impl From<GitError> for HolderIntegrationRefusal {
    fn from(error: GitError) -> Self { Self::Git(error) }
}

impl HolderIntegration {
    /// Read the clean work head from the validated holder or its recorded observation.
    pub(crate) fn observe_work_head(
        repository: &RepositorySnapshot,
        registry: &WorktreeRegistry,
        reservation: &Reservation,
    ) -> Result<CleanHolderHead, HolderIntegrationRefusal> {
        match registry.holder_identity_presence(reservation.actor().worktree) {
            HolderIdentityPresence::Live => Ok(CleanHolderHead {
                id:     scoped_clean_live_head(repository, registry, reservation)?,
                origin: CleanHolderHeadOrigin::LiveCheckout,
            }),
            HolderIdentityPresence::Absent => {
                let RecordedWorkHead::Clean(head) = reservation.recorded_work_head() else {
                    return Err(HolderIntegrationRefusal::CheckpointRequired);
                };
                Ok(CleanHolderHead {
                    id:     head.clone(),
                    origin: CleanHolderHeadOrigin::JournalObservation,
                })
            },
            HolderIdentityPresence::Unverifiable => {
                Err(HolderIntegrationRefusal::CheckpointRequired)
            },
        }
    }

    /// Construct evidence when every required ancestry check succeeds.
    pub(crate) fn verify(
        work_head: CleanHolderHead,
        target: RewrittenIntegrationTrunkCommit,
        checks: &HolderIntegrationChecks,
    ) -> Result<Self, HolderIntegrationRefusal> {
        if !matches!(checks.work_head_at_target, Reachability::Ancestor)
            || !matches!(checks.claim_branch_at_target, Reachability::Ancestor)
            || !matches!(checks.target_at_trunk, Reachability::Ancestor)
        {
            return Err(HolderIntegrationRefusal::CheckpointRequired);
        }
        let reason = match work_head.origin {
            CleanHolderHeadOrigin::LiveCheckout => HolderIntegrationReason::HolderHeadIntegrated,
            CleanHolderHeadOrigin::JournalObservation => {
                HolderIntegrationReason::HolderAbsentAndHeadIntegrated
            },
        };
        Ok(Self {
            work_head: work_head.id,
            target,
            reason,
        })
    }

    /// Check the preceding journal observation when the holder was absent.
    pub(crate) fn validate_replayed_head(
        &self,
        reservation: &Reservation,
    ) -> Result<(), ReservationReplayError> {
        match self.reason {
            HolderIntegrationReason::HolderHeadIntegrated => Ok(()),
            HolderIntegrationReason::HolderAbsentAndHeadIntegrated => {
                // Older programs ignored `kept` when they recorded integration of a clean HEAD.
                match reservation.last_observed_clean_head() {
                    RecordedWorkHead::Clean(head) if *head == self.work_head => Ok(()),
                    RecordedWorkHead::Clean(_) | RecordedWorkHead::Unverified => Err(
                        ReservationReplayError::IntegratedReleaseWithoutEvidence(reservation.id()),
                    ),
                }
            },
        }
    }
}

/// Read the validated live head if no working tree change is in the reservation's scopes.
fn scoped_clean_live_head(
    repository: &RepositorySnapshot,
    registry: &WorktreeRegistry,
    reservation: &Reservation,
) -> Result<GitObjectId, HolderIntegrationRefusal> {
    let WorktreeLivenessObservation {
        liveness: WorktreeLiveness::Live,
        relocation,
        head: WorktreeHead::Resolved(head),
    } = registry.classify(
        reservation.actor().repository,
        repository.common_directory(),
        reservation,
    )
    else {
        return Err(HolderIntegrationRefusal::CheckpointRequired);
    };
    let root: &Path = match &relocation {
        WorktreeRelocation::Unchanged => reservation.worktree_root().as_ref(),
        WorktreeRelocation::Relocated { current_root } => current_root.as_ref(),
    };
    let status = repository.working_tree_status_at(root)?;
    if git::head_object_id(root)? != head {
        return Err(HolderIntegrationRefusal::CheckpointRequired);
    }
    let changes = HolderScopeChanges::from_working_tree(&status, &head)?;
    let path_case = PathCase::read(repository.common_directory()).map_err(GitError::PathCase)?;
    if matches!(
        changes.for_scopes(reservation.scopes(), path_case),
        ScopeChangeEvidence::Changed
    ) {
        return Err(HolderIntegrationRefusal::CheckpointRequired);
    }
    Ok(head)
}

/// Whether the journal identifies a clean work head after the claim.
pub(crate) enum RecordedWorkHead<'reservation> {
    /// A successful merge extent observation recorded this clean head.
    Clean(&'reservation GitObjectId),
    /// Berth has no observation, or the last observation includes uncommitted work or leaves
    /// earlier scopes unexplained.
    Unverified,
}

impl Reservation {
    /// A surviving branch can contain work after the last holder observation.
    fn claim_branch_at_target(
        &self,
        repository_root: &Path,
        target: &GitObjectId,
    ) -> Result<Reachability, GitError> {
        self.claim_branch_tip(repository_root)?
            .map_or(Ok(Reachability::Ancestor), |branch_tip| {
                git::reachability(repository_root, &branch_tip, target)
            })
    }

    /// Whether `target` contains the claim branch of an absent holder.
    ///
    /// The recorded tip of a left claim branch also counts, because the branch can be gone.
    pub(crate) fn absent_holder_branch_at_target(
        &self,
        repository_root: &Path,
        target: &GitObjectId,
    ) -> Result<Reachability, GitError> {
        let recorded = self
            .merge_extent()
            .last_observed_key()
            .and_then(|key| key.left_branch.as_ref());
        if let Some(left_branch) = recorded {
            let reachability = git::reachability(repository_root, &left_branch.tip, target)?;
            if !matches!(reachability, Reachability::Ancestor) {
                return Ok(reachability);
            }
        }
        self.claim_branch_at_target(repository_root, target)
    }

    /// The current tip of the claim branch. A detached claim or a removed branch has none.
    pub(crate) fn claim_branch_tip(
        &self,
        repository_root: &Path,
    ) -> Result<Option<GitObjectId>, GitError> {
        let ClaimHeadSnapshot::Branch { full_ref, .. } = self.head_snapshot() else {
            return Ok(None);
        };
        match git::reference_lookup(repository_root, &full_ref.to_string())? {
            ReferenceLookup::Present(branch_tip) => Ok(Some(branch_tip)),
            ReferenceLookup::Missing => Ok(None),
        }
    }

    /// The tip of a claim branch that the holder left with all its unmerged committed work.
    pub(crate) fn left_branch_tip(
        &self,
        extent: &MergeExtent,
        repository_root: &Path,
    ) -> Result<Option<GitObjectId>, GitError> {
        let MergeExtent::Protected { key, .. } = extent else {
            return Ok(None);
        };
        let Some(left_branch) = &key.left_branch else {
            return Ok(None);
        };
        if extent.work_tip() != Some(&left_branch.tip) {
            return Ok(None);
        }
        Ok(self
            .claim_branch_tip(repository_root)?
            .filter(|tip| *tip == left_branch.tip))
    }

    /// Give recovery steps when the absent holder lacks a clean recorded HEAD.
    pub(crate) fn absent_holder_checkpoint_refusal(&self) -> String {
        let id = self.id();
        let root = self.worktree_root();
        let mut observation = self.merge_extent().last_observed_key().map_or_else(
            || "Berth has no record of the pending path count.".to_owned(),
            |key| {
                let count =
                    key.working_tree.tracked_paths.len() + key.working_tree.untracked_paths.len();
                let noun = if count == 1 { "path" } else { "paths" };
                format!("The last observation recorded {count} pending {noun}.")
            },
        );
        if self.merge_extent().has_kept_scopes() {
            let paths = self.merge_extent().kept_path_list();
            observation.push(' ');
            observation.push_str(&MergeExtent::kept_work_detail(&paths));
        }
        let steps = Self::absent_holder_recovery_steps(id);
        format!(
            "Cannot checkpoint reservation {id}. No record confirms a clean HEAD for the holder at {root}. {observation} {steps}"
        )
    }

    /// Give the recovery and retirement commands for an absent holder.
    pub(crate) fn absent_holder_recovery_steps(id: ReservationId) -> String {
        format!(
            "Recover surviving work with `cargo-berth resolve {id} --recovered` from a replacement worktree that contains this work. \
             If the owner confirms the work landed or is not needed, run `cargo-berth resolve {id} --retire-orphan --why <reason>`."
        )
    }

    /// Read HEAD from the last successful observation. The immutable claim head can lack later
    /// work.
    ///
    /// The journal records this commit. Each program version reads it again from `head`.
    /// [`Self::absent_holder_branch_at_target`] checks a second commit on a claim branch that
    /// the holder left. A clean HEAD cannot prove the work in scopes that only an earlier
    /// comparison observed.
    pub(crate) const fn recorded_work_head(&self) -> RecordedWorkHead<'_> {
        if self.merge_extent().has_kept_scopes() {
            return RecordedWorkHead::Unverified;
        }
        self.last_observed_clean_head()
    }

    /// Read the clean HEAD of the last observation and ignore `kept`.
    /// Only `HolderIntegration::validate_replayed_head` uses this result directly.
    /// Live decisions use [`Self::recorded_work_head`].
    const fn last_observed_clean_head(&self) -> RecordedWorkHead<'_> {
        let Some(key) = self.merge_extent().last_observed_key() else {
            return RecordedWorkHead::Unverified;
        };
        if key.working_tree.tracked_paths.is_empty() && key.working_tree.untracked_paths.is_empty()
        {
            RecordedWorkHead::Clean(&key.head)
        } else {
            RecordedWorkHead::Unverified
        }
    }
}
