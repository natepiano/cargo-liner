//! Run marker selection for covers and retirement of run markers.

use std::fs;
use std::io;
use std::io::ErrorKind;
use std::ops::ControlFlow;
use std::path::Path;
use std::path::PathBuf;

use super::error::LedgerError;
use super::worktree_context::ExistingCoordinationRun;
use super::worktree_context::MarkerSource;
use super::worktree_context::WorktreeContext;
use crate::ids::CoordinationRunId;
use crate::ids::WorktreeId;
use crate::reservation::RetainedReservationSet;

impl WorktreeContext {
    /// Only Git can supply a run that has no retained history.
    pub(crate) fn cover_coordination_run(
        &self,
        worktree: WorktreeId,
        reservations: &RetainedReservationSet,
    ) -> Result<ExistingCoordinationRun, LedgerError> {
        self.probe_cover(worktree, reservations, |path| fs::read_to_string(path))
    }

    fn probe_cover(
        &self,
        worktree: WorktreeId,
        reservations: &RetainedReservationSet,
        mut read: impl FnMut(&Path) -> io::Result<String>,
    ) -> Result<ExistingCoordinationRun, LedgerError> {
        // A transfer changes the worktree of a reservation. The cover needs released
        // reservations from all worktrees or it can mistake an ended run for an unused run.
        reservations.require_complete_history();
        self.probe_marker_sources(worktree, ExistingCoordinationRun::Absent, |source, path| {
            let text = read(path)?;
            let Ok(run) = text.trim().parse() else {
                return Ok(ControlFlow::Break(ExistingCoordinationRun::Absent));
            };
            let mut history = reservations
                .iter()
                .filter(|record| record.actor().run == run)
                .peekable();
            let known = history.peek().is_some();
            if history
                .any(|record| record.is_active_for_coordination_run_and_worktree(run, worktree))
            {
                return Ok(ControlFlow::Break(ExistingCoordinationRun::Present(run)));
            }
            Ok(match source {
                MarkerSource::Git if !known => {
                    ControlFlow::Break(ExistingCoordinationRun::Present(run))
                },
                MarkerSource::Git => ControlFlow::Continue(()),
                MarkerSource::Entry => ControlFlow::Break(ExistingCoordinationRun::Absent),
            })
        })
    }
}

/// A coordination-run marker atomically detached for content-based retirement.
pub(super) struct DetachedCoordinationRunMarker {
    pub(super) marker_directory: PathBuf,
    pub(super) marker_path:      PathBuf,
    pub(super) retirement_path:  PathBuf,
}

/// Whether a marker was present when retirement atomically detached its pathname.
pub(super) enum CoordinationRunMarkerAtRetirement {
    /// No marker existed at the retirement point.
    AlreadyAbsent,
    /// The exact marker present at the retirement point has a private pathname.
    Detached(DetachedCoordinationRunMarker),
}

/// The marker contents determine whether retirement can remove the file.
pub(super) enum MarkerDisposition {
    Remove,
    PreserveDifferentRun,
    PreserveMalformed,
}

impl MarkerDisposition {
    pub(super) fn for_run(marker: &str, released_run_id: CoordinationRunId) -> Self {
        match marker.trim().parse::<CoordinationRunId>() {
            Ok(run) if run == released_run_id => Self::Remove,
            Ok(_) => Self::PreserveDifferentRun,
            Err(_) => Self::PreserveMalformed,
        }
    }
}

/// The result of retirement at one or both marker paths.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CoordinationRunMarkerRemoval {
    /// The marker named the released run and was removed.
    Removed,
    /// No marker existed when release checked it.
    AlreadyAbsent,
    /// The marker named another run and remains untouched.
    PreservedDifferentRun,
    /// The marker was not a UUID-v7 run id and remains for reconciliation.
    PreservedMalformed,
}

impl CoordinationRunMarkerRemoval {
    /// A marker that Git keeps takes priority over one that the entry keeps.
    /// Removal takes priority over absence when neither path keeps a marker.
    pub(super) const fn combined(git: Self, entry: Self) -> Self {
        match (git, entry) {
            (Self::PreservedDifferentRun | Self::PreservedMalformed, _) => git,
            (_, Self::PreservedDifferentRun | Self::PreservedMalformed) => entry,
            (Self::Removed, _) | (_, Self::Removed) => Self::Removed,
            (Self::AlreadyAbsent, Self::AlreadyAbsent) => Self::AlreadyAbsent,
        }
    }
}

impl DetachedCoordinationRunMarker {
    pub(super) fn retire(
        self,
        released_run_id: CoordinationRunId,
    ) -> Result<CoordinationRunMarkerRemoval, LedgerError> {
        let marker = match fs::read_to_string(&self.retirement_path) {
            Ok(marker) => marker,
            Err(error) => {
                self.restore()?;
                return Err(LedgerError::io(
                    "read the detached coordination-run marker",
                    &self.retirement_path,
                    error,
                ));
            },
        };
        match MarkerDisposition::for_run(&marker, released_run_id) {
            MarkerDisposition::Remove => {
                self.remove()?;
                Ok(CoordinationRunMarkerRemoval::Removed)
            },
            MarkerDisposition::PreserveDifferentRun => {
                self.restore()?;
                Ok(CoordinationRunMarkerRemoval::PreservedDifferentRun)
            },
            MarkerDisposition::PreserveMalformed => {
                self.restore()?;
                Ok(CoordinationRunMarkerRemoval::PreservedMalformed)
            },
        }
    }

    fn remove(&self) -> Result<(), LedgerError> {
        if fs::metadata(&self.retirement_path)
            .map_err(LedgerError::io_at(
                "inspect the detached coordination-run marker",
                &self.retirement_path,
            ))?
            .is_dir()
        {
            fs::remove_dir(&self.retirement_path).map_err(LedgerError::io_at(
                "remove the detached coordination-run marker directory",
                &self.retirement_path,
            ))?;
        } else {
            fs::remove_file(&self.retirement_path).map_err(LedgerError::io_at(
                "remove the detached coordination-run marker",
                &self.retirement_path,
            ))?;
        }
        fs::File::open(&self.marker_directory)
            .and_then(|directory| directory.sync_all())
            .map_err(LedgerError::io_at(
                "sync the marker directory",
                &self.marker_directory,
            ))?;
        Ok(())
    }

    pub(super) fn sweep(
        self,
        active_run_matches: impl Fn(CoordinationRunId) -> bool,
    ) -> Result<(), LedgerError> {
        let retirement_metadata = match fs::metadata(&self.retirement_path) {
            Ok(retirement_metadata) => retirement_metadata,
            Err(error) => {
                self.restore()?;
                return Err(LedgerError::io(
                    "inspect the detached coordination-run marker",
                    &self.retirement_path,
                    error,
                ));
            },
        };
        if retirement_metadata.is_dir() {
            return self.remove();
        }
        let marker = match fs::read_to_string(&self.retirement_path) {
            Ok(marker) => marker,
            Err(error) => {
                self.restore()?;
                return Err(LedgerError::io(
                    "read the detached coordination-run marker",
                    &self.retirement_path,
                    error,
                ));
            },
        };
        match marker.trim().parse::<CoordinationRunId>() {
            Ok(coordination_run_id) if active_run_matches(coordination_run_id) => self.restore(),
            Ok(_) | Err(_) => self.remove(),
        }
    }

    fn restore(&self) -> Result<(), LedgerError> {
        match fs::hard_link(&self.retirement_path, &self.marker_path) {
            Ok(()) => {},
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {},
            Err(error) => {
                return Err(LedgerError::io(
                    "restore the coordination-run marker",
                    &self.marker_path,
                    error,
                ));
            },
        }
        self.remove()
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;

    use tempfile::TempDir;

    use super::ExistingCoordinationRun;
    use super::WorktreeContext;
    use crate::ids::CoordinationRunId;
    use crate::reconcile;
    use crate::reservation::RetainedReservationSet;

    #[test]
    fn a_cover_retries_git_after_publication_over_a_stale_marker() -> Result<(), Box<dyn Error>> {
        let root = TempDir::new()?;
        let [claim, checkpoint, mut sibling] = reconcile::cover_events()?;
        let worktree = claim.actor.worktree;
        let (context, git, entry) = WorktreeContext::for_cover_test(root.path(), worktree)?;
        let active = CoordinationRunId::new();
        sibling.actor.run = active;
        fs::write(&git, claim.actor.run.to_string())?;
        fs::write(&entry, active.to_string())?;
        let reservations = RetainedReservationSet::replay(&[claim, checkpoint, sibling])?;
        let mut probes = Vec::new();
        let found = context.probe_cover(worktree, &reservations, |path| {
            probes.push(path.to_owned());
            let text = fs::read_to_string(path);
            if probes.len() == 1 {
                fs::write(&git, active.to_string())?;
                fs::remove_file(&entry)?;
            }
            text
        })?;
        assert!(
            matches!(found, ExistingCoordinationRun::Present(run) if run == active),
            "the cover must keep the published run"
        );
        assert_eq!(probes, [git.clone(), entry, git]);
        Ok(())
    }
}
