//! Content-based retirement of one worktree's coordination-run marker.

use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use super::error::LedgerError;
use crate::ids::CoordinationRunId;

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
