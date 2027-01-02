//! Work of one reservation that its holder has after a saved commit.

use super::IntegrationEvidenceStatus;
use super::PriorIntegrationStatus;
use super::ProtectedReservationTip;
use super::Reservation;
use super::integration_status;
use crate::git;
use crate::git::MergePurpose;
use crate::git::Reachability;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::ProtectedPhaseStartHead;
use crate::scope::PathCase;

impl Reservation {
    /// List the files of `landing_scopes` that `tip` changes after `saved` and that `target` does
    /// not have.
    ///
    /// The error is the text of the Git failure.
    pub(crate) fn paths_after_saved_commit(
        &self,
        repository: &RepositorySnapshot,
        saved: &GitObjectId,
        target: &GitObjectId,
        tip: &GitObjectId,
        purpose: MergePurpose,
    ) -> Result<Vec<ReservationScopePath>, String> {
        let repository_root = repository.repository_root();
        match git::reachability(repository_root, tip, saved).map_err(|error| error.to_string())? {
            Reachability::Ancestor => return Ok(Vec::new()),
            Reachability::NotAncestor => {},
            Reachability::ObjectUnknown => {
                return Err(format!("Git could not compare {tip} with {saved}"));
            },
        }
        let (unmerged, _) = repository
            .unmerged_branch_paths(repository_root, target, tip, purpose)
            .map_err(|error| error.to_string())?;
        let path_case = PathCase::read(repository.context().common_git_directory())
            .map_err(|error| error.to_string())?;
        let landing_scopes = self.landing_scopes();
        let mut paths = Vec::new();
        for path in unmerged {
            let name = path.as_str().as_bytes();
            let reserved = landing_scopes
                .as_slice()
                .iter()
                .any(|scope| scope.contains_file_path(name, path_case));
            if reserved
                && !git::commit_range_touches_only(repository_root, saved, tip, |changed| {
                    Ok(changed != name)
                })
                .map_err(|_| format!("Git could not list the commits {saved}..{tip}"))?
            {
                paths.push(path);
            }
        }
        if paths.is_empty() {
            return Ok(paths);
        }
        // A later edit on the target can hide a squash or a rebase of this work from the merge.
        let status = integration_status(
            repository_root,
            &ProtectedPhaseStartHead::from(saved.clone()),
            &landing_scopes,
            &ProtectedReservationTip::from(tip.clone()),
            target,
            PriorIntegrationStatus::Unproven,
        )
        .map_err(|error| error.to_string())?;
        if matches!(status, IntegrationEvidenceStatus::Integrated { .. }) {
            paths.clear();
        }
        Ok(paths)
    }
}
