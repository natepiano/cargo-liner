//! Files and holders for the Bash hook.

use std::collections::HashSet;

use serde::Deserialize;
use serde::Serialize;

use super::observation::HolderPaths;
use crate::board;
use crate::board::HolderBranch;
use crate::ids::RecordedAt;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
use crate::ids::WireOrderedReservationIds;
use crate::ids::WorktreeId;
use crate::ledger::CanonicalWorktreeRoot;
use crate::reservation::ReservationFacts;
use crate::reservation::ReservationLifecycle;
use crate::reservation::RetainedReservationSet;
use crate::scope::PathCase;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum ForeignFileCheck {
    #[default]
    Deferred,
    Checked(Vec<ReservationScopePath>),
}

impl ForeignFileCheck {
    const fn is_deferred(&self) -> bool { matches!(self, Self::Deferred) }
}

/// During a merge, drift defers the foreign file check. The hook can still report holders.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CheckedBashFiles {
    #[serde(default, skip_serializing_if = "ForeignFileCheck::is_deferred")]
    pub(super) foreign_held_files:   ForeignFileCheck,
    #[serde(default, skip_serializing_if = "HolderReport::is_unknown")]
    pub(super) changed_file_holders: HolderReport,
}

impl Default for CheckedBashFiles {
    fn default() -> Self {
        Self {
            foreign_held_files:   ForeignFileCheck::Checked(Vec::new()),
            changed_file_holders: HolderReport::Known(ChangedFileHolders::default()),
        }
    }
}

impl CheckedBashFiles {
    pub(crate) const fn can_reuse(&self) -> bool {
        matches!(self.foreign_held_files, ForeignFileCheck::Checked(_))
            && !self.changed_file_holders.is_unknown()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum HolderReport {
    Known(ChangedFileHolders),
    #[default]
    Unknown,
}

impl HolderReport {
    const fn is_unknown(&self) -> bool { matches!(self, Self::Unknown) }

    pub(super) fn collect(
        reservations: &RetainedReservationSet,
        worktree: WorktreeId,
        paths: &HolderPaths,
        path_case: PathCase,
    ) -> Self {
        if !reservations.has_settled_history(worktree)
            || reservations.has_failed_holder_read_outside(worktree)
        {
            return Self::Unknown;
        }
        Self::Known(ChangedFileHolders::collect(
            reservations.checkpoint(),
            worktree,
            paths,
            path_case,
        ))
    }
}

enum LocalCoverage<'a> {
    None,
    Active,
    Ended(&'a RecordedAt),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct HeldFile {
    path:            ReservationScopePath,
    reservation_ids: WireOrderedReservationIds,
    held_here:       bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct HolderLocation {
    worktree_root: CanonicalWorktreeRoot,
    branch:        HolderBranch,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct FileHolder {
    reservation_id: ReservationId,
    holder:         HolderLocation,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ReleasedFile {
    path:             ReservationScopePath,
    last_activity_at: RecordedAt,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct ChangedFileHolders {
    files:         Vec<HeldFile>,
    holders:       Vec<FileHolder>,
    released_here: Vec<ReleasedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    from_target:   Vec<ReservationScopePath>,
}

impl ChangedFileHolders {
    /// Use the repository case rule even when HEAD contains the foreign work.
    /// Report target files separately so the script checks them after a local edit.
    fn collect(
        facts: &ReservationFacts,
        worktree: WorktreeId,
        paths: &HolderPaths,
        path_case: PathCase,
    ) -> Self {
        let mut result = Self::default();
        let mut named = HashSet::new();
        for path in &paths.dirty {
            let imported = paths.from_target.contains(path);
            let bytes = path.as_str().as_bytes();
            let mut foreign = Vec::new();
            let mut local = LocalCoverage::None;
            for reservation in facts.iter() {
                if reservation.actor().worktree == worktree {
                    if reservation
                        .declared_race_scopes()
                        .as_slice()
                        .iter()
                        .any(|scope| scope.contains_file_path(bytes, path_case))
                    {
                        local = match (local, reservation.lifecycle()) {
                            (LocalCoverage::Active, _) | (_, ReservationLifecycle::Active) => {
                                LocalCoverage::Active
                            },
                            (LocalCoverage::Ended(latest), _) => {
                                LocalCoverage::Ended(latest.max(reservation.last_activity_at()))
                            },
                            (LocalCoverage::None, _) => {
                                LocalCoverage::Ended(reservation.last_activity_at())
                            },
                        };
                    }
                } else if reservation.protects_path_in_worktree(worktree, bytes, path_case) {
                    foreign.push(reservation.id());
                    if !imported && named.insert(reservation.id()) {
                        result.holders.push(FileHolder {
                            reservation_id: reservation.id(),
                            holder:         HolderLocation {
                                worktree_root: reservation.worktree_root().clone(),
                                branch:        board::holder_branch(reservation.head_snapshot()),
                            },
                        });
                    }
                }
            }
            if imported {
                if !foreign.is_empty() || matches!(local, LocalCoverage::Ended(_)) {
                    result.from_target.push(path.clone());
                }
                continue;
            }
            if !foreign.is_empty() {
                result.files.push(HeldFile {
                    path:            path.clone(),
                    reservation_ids: WireOrderedReservationIds::sorted(foreign),
                    held_here:       matches!(local, LocalCoverage::Active),
                });
            } else if let LocalCoverage::Ended(last_activity_at) = local {
                result.released_here.push(ReleasedFile {
                    path:             path.clone(),
                    last_activity_at: last_activity_at.clone(),
                });
            }
        }
        result
            .holders
            .sort_by_cached_key(|entry| entry.reservation_id.wire_ordering_key());
        result
    }
}
