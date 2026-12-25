//! The older open claims that protect the unlanded paths of a refused first checkpoint.

use std::fmt;
use std::fmt::Formatter;
use std::fmt::Write as _;

use super::ReleaseRepositoryContext;
use crate::git::UnownedCheckpointPath;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WorkPlanPhase;
use crate::ledger::ClaimSource;
use crate::ledger::IntegrationTarget;
use crate::reservation::Reservation;

#[derive(Debug)]
struct OlderClaim {
    id:    ReservationId,
    phase: Option<WorkPlanPhase>,
    paths: Vec<ReservationScopePath>,
}

/// Unlanded work on paths that only older open claims of this checkout protect.
///
/// The checkpoint passes when the target contains the commits.
#[derive(Debug)]
pub(super) struct OlderClaimWork {
    claims:  Vec<OlderClaim>,
    commits: Vec<GitObjectId>,
}

impl OlderClaimWork {
    /// Return `None` if a path has no older claim, or if its claim is in the phase group.
    pub(super) fn read(
        context: &ReleaseRepositoryContext<'_>,
        reservation: &Reservation,
        unowned_paths: &[UnownedCheckpointPath],
    ) -> Option<Self> {
        let mut work = Self {
            claims:  Vec::new(),
            commits: Vec::new(),
        };
        for finding in unowned_paths {
            let id = finding.protecting_claim()?;
            let index = if let Some(index) = work.claims.iter().position(|claim| claim.id == id) {
                index
            } else {
                let claim = context.reservations.reservation(id).ok()?;
                if claim.claimed_at() >= reservation.claimed_at()
                    || reservation.shares_checkpoint_group(
                        claim,
                        context.reservations,
                        context.coordination_events,
                    )
                {
                    return None;
                }
                work.claims.push(OlderClaim {
                    id,
                    phase: match claim.source() {
                        ClaimSource::WorkPlan { phase, .. } => Some(phase.clone()),
                        _ => None,
                    },
                    paths: Vec::new(),
                });
                work.claims.len() - 1
            };
            let paths = &mut work.claims[index].paths;
            if !paths.contains(&finding.path) {
                paths.push(finding.path.clone());
            }
            if !work.commits.contains(&finding.commit) {
                work.commits.push(finding.commit.clone());
            }
        }
        (!work.claims.is_empty()).then_some(work)
    }

    /// Name each claim, path and commit one time, then the step that completes the release.
    pub(super) fn fmt_refusal(
        &self,
        formatter: &mut Formatter<'_>,
        id: ReservationId,
        target: &IntegrationTarget,
    ) -> fmt::Result {
        for claim in &self.claims {
            write!(formatter, " Older claim {}", claim.id)?;
            if let Some(phase) = &claim.phase {
                write!(formatter, " (phase {phase})")?;
            }
            for (index, path) in claim.paths.iter().enumerate() {
                let separator = if index == 0 { " protects" } else { "," };
                write!(formatter, "{separator} {:?}", path.as_str())?;
            }
            formatter.write_char('.')?;
        }
        let one_path = matches!(self.claims.as_slice(), [claim] if claim.paths.len() == 1);
        let changed = if one_path { "it" } else { "them" };
        let (noun, when) = if self.commits.len() == 1 {
            (" Commit", "this commit is")
        } else {
            (" Commits", "these commits are")
        };
        for (index, commit) in self.commits.iter().enumerate() {
            let separator = if index == 0 { noun } else { "," };
            write!(formatter, "{separator} {commit}")?;
        }
        write!(
            formatter,
            " changed {changed}. When {when} on `{}`, run `cargo-berth release {id}`.",
            target.short_name()
        )
    }
}
