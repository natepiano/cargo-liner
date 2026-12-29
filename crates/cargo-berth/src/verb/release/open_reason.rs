//! Why a release leaves a checkpointed reservation open, and the next step.

use super::ReleaseRepositoryContext;
use super::holder_worktree_is_removed;
use crate::git;
use crate::git::GIT_LOCAL_BRANCH_REF_PREFIX;
use crate::git::RemoteBranchCopy;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ledger::ClaimHeadSnapshot;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationJudgingBranch;
use crate::output;
use crate::output::CheckpointDetail;
use crate::output::PendingFiles;
use crate::reservation;
use crate::reservation::IntegrationEvidenceStatus;
use crate::reservation::PriorIntegrationStatus;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::Reservation;
use crate::unconfirmed_merge;

/// Why the reservation is open, and the command that ends it.
///
/// `evidence` says whether the branch that judges the reservation has the protected tip.
pub(super) fn open_reason(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
    evidence: &IntegrationEvidenceStatus,
    pending_files: &PendingFiles,
    checkpoint_detail: &CheckpointDetail,
) -> String {
    let id = reservation.id();
    let target = context.judging_branch.target().short_name();
    match evidence {
        IntegrationEvidenceStatus::ObjectUnknown => {
            missing_copy(context, id).unwrap_or_else(|| match checkpoint_detail {
                CheckpointDetail::Unjudged(cause) => cause.clone(),
                CheckpointDetail::None
                | CheckpointDetail::BusyLedger
                | CheckpointDetail::AcceptedFiles(_) => {
                    format!("Integrate the pending changes. Run `cargo-berth release {id}`.")
                },
            })
        },
        IntegrationEvidenceStatus::Integrated { .. } => {
            saved_commit_step(id, target, protected_tip, pending_files)
        },
        IntegrationEvidenceStatus::NotIntegrated | IntegrationEvidenceStatus::TrunkRewritten => {
            next_step_without_proof(context, reservation, protected_tip)
                .unwrap_or_else(|| merge_step(id, target))
        },
    }
}

/// Name the differences that remain after the saved work reaches `target`.
fn saved_commit_step(
    id: ReservationId,
    target: &str,
    protected_tip: &ProtectedReservationTip,
    pending_files: &PendingFiles,
) -> String {
    let tip = output::short_object_id(protected_tip.as_ref());
    if pending_files.has_own() {
        format!(
            "{target} has the work of the saved commit {tip}, but not the later work. Commit and merge the later work into {target}. Then run `cargo-berth release {id}`."
        )
    } else {
        format!(
            "{target} has the work of the saved commit {tip}. Only files outside this reservation differ, and they keep it open. Run `cargo-berth release {id} --json` to list them in `pending_paths`. When {target} and the holder worktree agree on these files, run `cargo-berth release {id}`."
        )
    }
}

/// Name the fetch when this repository has no copy of the remote branch that judges the
/// reservation.
pub(super) fn missing_copy(
    context: &ReleaseRepositoryContext<'_>,
    id: ReservationId,
) -> Option<String> {
    unconfirmed_merge::missing_copy(
        &context.repository.object_reader(),
        id,
        context.judging_branch.target().short_name(),
    )
}

/// The ref that supplies the proof does not have the protected tip.
/// If the holder worktree still exists with an uncommitted change, ask for a commit.
/// Otherwise name the local target branch, then the trunk.
/// The local target branch comes first, because a push of it needs no change of the target.
pub(super) fn next_step_without_proof(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
) -> Option<String> {
    let branch = context.judging_branch.target().short_name();
    if unconfirmed_merge::has_uncommitted_change(
        &context.repository.object_reader(),
        reservation,
        &reservation.landing_scopes(),
    ) && !holder_worktree_is_removed(context, reservation)
    {
        return Some(format!(
            "Commit the change. {}",
            merge_step(reservation.id(), branch)
        ));
    }
    let judged_commit = context.current_trunk().ok()?;
    local_branch_has_tip(context, protected_tip, branch, &judged_commit)
        .then(|| {
            unconfirmed_merge::local_only_merge(
                &context.repository.object_reader(),
                reservation.id(),
                branch,
            )
        })
        .flatten()
        .or_else(|| landed_on_trunk(context, reservation, protected_tip))
}

/// Name the trunk when it has the protected tip and the recorded target does not.
///
/// The reservation stays open. A recorded target that exists is live, and the proof on the trunk
/// does not show that this target has the work. The units that merge there still need the
/// protection. The holder chooses whether to merge the work into the target or to change the
/// target.
fn landed_on_trunk(
    context: &ReleaseRepositoryContext<'_>,
    reservation: &Reservation,
    protected_tip: &ProtectedReservationTip,
) -> Option<String> {
    let ReservationJudgingBranch::ReservationTarget(target) = context.judging_branch else {
        return None;
    };
    let id = reservation.id();
    let trunk = context.repository_trunk;
    let landing = trunk_landing(context, protected_tip)?;
    let (target_name, trunk_name) = (target.short_name(), trunk.short_name());
    let retarget = retarget_step(id, target_name, trunk_name, &landing);
    let ClaimHeadSnapshot::Branch { full_ref, .. } = reservation.head_snapshot() else {
        return Some(retarget);
    };
    // A reservation cannot have its own claim branch as the target.
    if full_ref == trunk.reference() {
        return Some(trunk_claim_step(id, target_name, trunk_name, &landing));
    }
    Some(
        match claim_target_setting(context, target, full_ref.as_str()) {
            Some(setting) => format!("{retarget} {setting}"),
            None => retarget,
        },
    )
}

/// How the trunk has the protected tip.
enum TrunkLanding {
    /// The ref that supplies the proof has it.
    Proven,
    /// Only the local branch has it. `copy` names the copy of the remote branch.
    LocalOnly { copy: String },
}

fn trunk_landing(
    context: &ReleaseRepositoryContext<'_>,
    protected_tip: &ProtectedReservationTip,
) -> Option<TrunkLanding> {
    let objects = context.repository.object_reader();
    let trunk = context.repository_trunk.short_name();
    let proven = reservation::current_trunk(&objects, trunk).ok()?;
    if has_protected_tip(context, protected_tip, &proven) {
        return Some(TrunkLanding::Proven);
    }
    if !local_branch_has_tip(context, protected_tip, trunk, &proven) {
        return None;
    }
    let copy = RemoteBranchCopy::of(&objects, trunk).ok()??;
    Some(TrunkLanding::LocalOnly { copy: copy.name })
}

/// Whether the local `branch` has the protected work at a commit that is not `judged`.
///
/// `judged` is the commit of the ref that supplies the proof, which does not have the work.
fn local_branch_has_tip(
    context: &ReleaseRepositoryContext<'_>,
    protected_tip: &ProtectedReservationTip,
    branch: &str,
    judged: &GitObjectId,
) -> bool {
    git::branch_object_id(&context.repository.object_reader(), branch)
        .is_ok_and(|local| local != *judged && has_protected_tip(context, protected_tip, &local))
}

/// Whether `commit` has the protected work, by the same proof that ends a reservation.
fn has_protected_tip(
    context: &ReleaseRepositoryContext<'_>,
    protected_tip: &ProtectedReservationTip,
    commit: &GitObjectId,
) -> bool {
    matches!(
        context.check_tip(
            protected_tip,
            commit,
            commit,
            PriorIntegrationStatus::Unproven
        ),
        Ok(IntegrationEvidenceStatus::Integrated { .. })
    )
}

fn retarget_step(id: ReservationId, target: &str, trunk: &str, landing: &TrunkLanding) -> String {
    let (where_landed, retarget_start) = match landing {
        TrunkLanding::Proven => (
            format!(
                "The trunk {trunk} contains this work, but the recorded target {target} does not."
            ),
            "Run".to_owned(),
        ),
        TrunkLanding::LocalOnly { copy } => (
            format!(
                "The local trunk {trunk} contains this work, but {copy} is not confirmed to contain it. The recorded target {target} does not contain it."
            ),
            format!("Push {trunk}. Then run"),
        ),
    };
    format!(
        "{where_landed} Choose one. (1) If units that merge into {target} still need protection, merge the work into {target}. Then run `cargo-berth release {id}`. (2) {retarget_start} `cargo-berth retarget {id} --target {trunk}`. Then run `cargo-berth release {id}`. Choice 2 ends protection of these files for units that merge into {target}."
    )
}

/// Give the step for a claim branch that is the trunk, which cannot be the target.
fn trunk_claim_step(
    id: ReservationId,
    target: &str,
    trunk: &str,
    landing: &TrunkLanding,
) -> String {
    let trunk_kind = match landing {
        TrunkLanding::Proven => "trunk",
        TrunkLanding::LocalOnly { .. } => "local trunk",
    };
    format!(
        "The {trunk_kind} {trunk} contains this work, but the recorded target {target} does not. {}",
        merge_step(id, target)
    )
}

fn merge_step(id: ReservationId, target: &str) -> String {
    format!("Merge the work into {target}. Then run `cargo-berth release {id}`.")
}

/// Say that new claims on the claim branch get the same target, when a Git setting causes it.
fn claim_target_setting(
    context: &ReleaseRepositoryContext<'_>,
    target: &IntegrationTarget,
    claim_reference: &str,
) -> Option<String> {
    let branch = claim_reference.strip_prefix(GIT_LOCAL_BRANCH_REF_PREFIX)?;
    let target_name = target.short_name();
    target
        .is_setting_of(context.repository.context().common_git_directory(), branch)
        .then(|| {
            format!(
                "The setting `branch.{branch}.cargoBerthTarget` is {target_name}, so new claims on this branch also use {target_name}."
            )
        })
}

#[cfg(test)]
mod tests {
    use super::TrunkLanding;
    use super::saved_commit_step;
    use super::trunk_claim_step;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::output::PendingFiles;
    use crate::reservation::ProtectedReservationTip;

    #[test]
    fn a_reservation_with_only_other_files_names_the_list() -> Result<(), Box<dyn std::error::Error>>
    {
        let id = ReservationId::new();
        let tip: GitObjectId = "b".repeat(40).parse()?;
        let pending_files =
            PendingFiles::new("main".to_owned(), vec!["docs/a.md".parse()?], |_| false);

        assert_eq!(
            saved_commit_step(
                id,
                "main",
                &ProtectedReservationTip::from(tip),
                &pending_files
            ),
            format!(
                "main has the work of the saved commit bbbbbbbb. Only files outside this reservation differ, and they keep it open. Run `cargo-berth release {id} --json` to list them in `pending_paths`. When main and the holder worktree agree on these files, run `cargo-berth release {id}`."
            )
        );
        Ok(())
    }

    #[test]
    fn a_claim_on_the_trunk_names_the_merge_into_its_target() {
        let id = ReservationId::new();
        let local_only = TrunkLanding::LocalOnly {
            copy: "origin/main".to_owned(),
        };
        for (landing, trunk) in [(TrunkLanding::Proven, "trunk"), (local_only, "local trunk")] {
            assert_eq!(
                trunk_claim_step(id, "integration", "main", &landing),
                format!(
                    "The {trunk} main contains this work, but the recorded target integration does not. Merge the work into integration. Then run `cargo-berth release {id}`."
                )
            );
        }
    }
}
