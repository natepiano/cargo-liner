//! The notices of a second release that keeps its protected tip.

use std::path::Path;

use crate::constants::KEEP_HEAD_STEP;
use crate::coordination_identity;
use crate::git::CheckpointEvidenceStep;
use crate::git::CheckpointRefusal;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::kept_work;
use crate::output;
use crate::reconcile::WaitingRewrite;
use crate::reservation::ProtectedReservationTip;
use crate::reservation::phase_boundary::ProtectedTipState;
use crate::reservation::phase_boundary::UnprotectedLaterFiles;

/// Name each file whose later changes have no protection, and the command that protects them.
pub(super) fn unprotected_file_notices(
    unprotected_files: &UnprotectedLaterFiles,
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
    tip_state: ProtectedTipState,
) -> Vec<String> {
    let UnprotectedLaterFiles {
        active_siblings,
        other_worktrees,
        unheld,
    } = unprotected_files;
    let cause = match tip_state {
        ProtectedTipState::Movable => format!(
            "cargo-berth cannot prove that each commit after {protected_tip} is work of this reservation."
        ),
        ProtectedTipState::Landed => format!(
            "The integration target already has the work of protected tip {protected_tip}, so this tip does not move to later commits."
        ),
    };
    let unprotected = |files: &[ReservationScopePath]| {
        format!(
            "Reservation {reservation_id} does not protect the later changes of these files: {}. {cause}",
            output::joined_paths(files)
        )
    };
    let active_siblings = active_siblings.iter().map(|held| {
        let sibling = held.reservation_id;
        format!(
            "{} Reservation {sibling} holds these files. To protect the changes, run `cargo-berth release {sibling}`.",
            unprotected(&held.files)
        )
    });
    let other_worktrees = other_worktrees.iter().map(|held| {
        format!(
            "{} Reservation {} of another worktree holds these files. To protect the changes, run `{}`. If this claim needs an answer, cargo-berth prints the command.",
            unprotected(&held.files),
            held.reservation_id,
            claim_command(protected_tip, &held.files)
        )
    });
    let unheld = (!unheld.is_empty()).then(|| {
        format!(
            "{} No other open reservation protects all these changes. To protect them, run `{}`.",
            unprotected(unheld),
            claim_command(protected_tip, unheld)
        )
    });
    active_siblings
        .chain(other_worktrees)
        .chain(unheld)
        .collect()
}

/// Tell the user that `head` has commits which the reservation does not protect.
pub(super) fn separate_head_notice(
    head: &GitObjectId,
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
) -> String {
    format!(
        "HEAD {head} does not contain protected tip {protected_tip}, so reservation {reservation_id} does not protect the commits of HEAD. If they are work of this reservation, do these steps. {KEEP_HEAD_STEP} Then put them directly on {protected_tip}. Run `cargo-berth release {reservation_id}`."
    )
}

/// Name the cause that keeps the protected tip, and the next command.
pub(super) fn refusal_notice(
    refusal: &CheckpointRefusal,
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
) -> String {
    format!(
        "cargo-berth kept protected tip {protected_tip} for reservation {reservation_id}. {} Then run `cargo-berth release {reservation_id}`.",
        refusal_cause(refusal, reservation_id, protected_tip)
    )
}

/// Name the cause that keeps the protected tip on the commits before a rewrite, and the command
/// that ends the wait. A rewrite that cannot move also has the ref that keeps its new commits.
pub(super) fn waiting_rewrite_notice(
    repository_root: &Path,
    waiting: &WaitingRewrite,
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
) -> String {
    let next_step = match waiting {
        WaitingRewrite::NextPass => {
            format!(
                "To move it, run `cargo-berth release {reservation_id}` again. If the next release gives this message with the same protected tip {protected_tip}, Git cannot compare the commits. {}",
                keep_work_step(reservation_id)
            )
        },
        WaitingRewrite::Refused { refusal, new_tip } => {
            let next_step = match refusal {
                CheckpointRefusal::UnavailableEvidence(evidence)
                    if matches!(
                        evidence.step,
                        Some(
                            CheckpointEvidenceStep::PathEncoding
                                | CheckpointEvidenceStep::PathScope
                        )
                    ) =>
                {
                    format!(
                        "{evidence}. {KEEP_HEAD_STEP} Then put your commits directly on {protected_tip} with a different name for the file. Then run `cargo-berth release {reservation_id}`. {}",
                        keep_work_step(reservation_id)
                    )
                },
                _ => refusal_cause(refusal, reservation_id, protected_tip),
            };
            match kept_work::commit_location(repository_root, reservation_id, new_tip) {
                Some(location) => format!("{next_step} {location}."),
                None => next_step,
            }
        },
    };
    format!(
        "cargo-berth did not move reservation {reservation_id} to its rewritten commits. {next_step}"
    )
}

/// Give the command that ends the reservation and keeps the work.
pub(super) fn keep_work_step(reservation_id: ReservationId) -> String {
    format!(
        "Alternatively, run `cargo-berth release {reservation_id} --keep-work --why <why>`. This ends the reservation and keeps the work."
    )
}

fn refusal_cause(
    refusal: &CheckpointRefusal,
    reservation_id: ReservationId,
    protected_tip: &ProtectedReservationTip,
) -> String {
    match refusal {
        CheckpointRefusal::UnavailableEvidence(evidence)
            if matches!(
                evidence.step,
                Some(CheckpointEvidenceStep::MissingTargetBranch)
            ) =>
        {
            format!("{evidence}. {}", super::missing_target_step(reservation_id))
        },
        CheckpointRefusal::UnavailableEvidence(evidence) => {
            format!("{evidence}. Correct the cause.")
        },
        CheckpointRefusal::UnsupportedGit { version } => {
            format!("Git {version} cannot replay merges. Install Git with merge replay support.")
        },
        CheckpointRefusal::Ownership { .. } => format!(
            "The commits after {protected_tip} can have work of another reservation. {KEEP_HEAD_STEP} Then put your own commits directly on {protected_tip}."
        ),
    }
}

fn claim_command(
    protected_tip: &ProtectedReservationTip,
    files: &[ReservationScopePath],
) -> String {
    let paths = files
        .iter()
        .map(|file| {
            format!(
                "--path {}",
                coordination_identity::shell_quote(file.as_str())
            )
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("cargo-berth claim --head {protected_tip} {paths}")
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::refusal_notice;
    use super::unprotected_file_notices;
    use crate::constants::KEEP_HEAD_STEP;
    use crate::git::CheckpointEvidenceStep;
    use crate::git::CheckpointRefusal;
    use crate::ids::ReservationId;
    use crate::reservation::ProtectedReservationTip;
    use crate::reservation::phase_boundary::HeldLaterFiles;
    use crate::reservation::phase_boundary::ProtectedTipState;
    use crate::reservation::phase_boundary::UnprotectedLaterFiles;

    const RESERVATION: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f";
    const OTHER_RESERVATION: &str = "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a2f";
    const PROTECTED_TIP: &str = "2222222222222222222222222222222222222222";

    #[test]
    fn each_unprotected_file_has_a_command_for_its_holder() -> Result<(), Box<dyn Error>> {
        let reservation: ReservationId = RESERVATION.parse()?;
        let tip: ProtectedReservationTip = PROTECTED_TIP.parse()?;
        assert_eq!(
            unprotected_file_notices(
                &UnprotectedLaterFiles::default(),
                reservation,
                &tip,
                ProtectedTipState::Movable
            ),
            Vec::<String>::new()
        );
        let held = |file: &str| -> Result<_, Box<dyn Error>> {
            Ok(vec![HeldLaterFiles {
                reservation_id: OTHER_RESERVATION.parse()?,
                files:          vec![file.parse()?],
            }])
        };
        let files = UnprotectedLaterFiles {
            active_siblings: held("sibling.rs")?,
            other_worktrees: held("foreign.rs")?,
            unheld:          vec!["own.rs".parse()?, "later file.rs".parse()?],
        };
        let opening = |names: &str| {
            format!(
                "Reservation {RESERVATION} does not protect the later changes of these files: {names}. cargo-berth cannot prove that each commit after {PROTECTED_TIP} is work of this reservation."
            )
        };
        assert_eq!(
            unprotected_file_notices(&files, reservation, &tip, ProtectedTipState::Movable),
            [
                format!(
                    "{} Reservation {OTHER_RESERVATION} holds these files. To protect the changes, run `cargo-berth release {OTHER_RESERVATION}`.",
                    opening("sibling.rs")
                ),
                format!(
                    "{} Reservation {OTHER_RESERVATION} of another worktree holds these files. To protect the changes, run `cargo-berth claim --head {PROTECTED_TIP} --path foreign.rs`. If this claim needs an answer, cargo-berth prints the command.",
                    opening("foreign.rs")
                ),
                format!(
                    "{} No other open reservation protects all these changes. To protect them, run `cargo-berth claim --head {PROTECTED_TIP} --path own.rs --path 'later file.rs'`.",
                    opening("own.rs, later file.rs")
                ),
            ]
        );
        let later = UnprotectedLaterFiles {
            unheld: vec!["later.rs".parse()?],
            ..UnprotectedLaterFiles::default()
        };
        assert_eq!(
            unprotected_file_notices(&later, reservation, &tip, ProtectedTipState::Landed),
            [format!(
                "Reservation {RESERVATION} does not protect the later changes of these files: later.rs. The integration target already has the work of protected tip {PROTECTED_TIP}, so this tip does not move to later commits. No other open reservation protects all these changes. To protect them, run `cargo-berth claim --head {PROTECTED_TIP} --path later.rs`."
            )]
        );
        Ok(())
    }

    #[test]
    fn a_refusal_notice_names_the_cause_and_the_next_command() -> Result<(), Box<dyn Error>> {
        let reservation: ReservationId = RESERVATION.parse()?;
        let tip: ProtectedReservationTip = PROTECTED_TIP.parse()?;
        let foreign_work = format!(
            "The commits after {PROTECTED_TIP} can have work of another reservation. {KEEP_HEAD_STEP} Then put your own commits directly on {PROTECTED_TIP}."
        );
        for (refusal, cause) in [
            (
                CheckpointEvidenceStep::PathEncoding.refusal(
                    r#""bad\xff.rs""#,
                    "invalid utf-8 sequence of 1 bytes from index 3",
                ),
                r#"Cannot read the reservation scope for path "bad\xff.rs": invalid utf-8 sequence of 1 bytes from index 3. Correct the cause."#,
            ),
            (
                CheckpointRefusal::UnsupportedGit {
                    version: "2.30.0".to_owned(),
                },
                "Git 2.30.0 cannot replay merges. Install Git with merge replay support.",
            ),
            (
                CheckpointRefusal::Ownership {
                    unowned_paths:   Vec::new(),
                    foreign_work:    Vec::new(),
                    blocking_claims: Vec::new(),
                },
                foreign_work.as_str(),
            ),
            (
                CheckpointEvidenceStep::MissingTargetBranch.refusal(
                    "refs/heads/integration",
                    "the branch is missing and the checkpoint ends at tip before HEAD",
                ),
                "Cannot verify the checkpoint against target branch refs/heads/integration: the branch is missing and the checkpoint ends at tip before HEAD. Restore the branch, or set a different target with `cargo-berth retarget 01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1f --target <branch>`.",
            ),
        ] {
            assert_eq!(
                refusal_notice(&refusal, reservation, &tip),
                format!(
                    "cargo-berth kept protected tip {PROTECTED_TIP} for reservation {RESERVATION}. {cause} Then run `cargo-berth release {RESERVATION}`."
                )
            );
        }
        Ok(())
    }
}
