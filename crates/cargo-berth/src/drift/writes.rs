//! Select unit-authored committed paths before any post-write consequence.

use std::collections::HashMap;
use std::collections::HashSet;

use super::git_output;
use super::git_output::DriftFingerprintError;
use super::git_output::IncursionAttributionAnchorState;
use super::git_output::IncursionPathCommit;
use super::observation::FullPhaseHistoryObservation;
use super::ordering;
use super::selection::CommittedWriteSelection;
use crate::edge::RepositorySnapshot;
use crate::git;
use crate::git::FullCheck;
use crate::git::HeadAttachment;
use crate::git::LocalTargetUpstream;
use crate::git::LogKind;
use crate::git::PathLogHistory;
use crate::git::PhaseMergeHistory;
use crate::git::PhaseStartTargetFirstParentHistories;
use crate::git::ScopedPatchTargetHistory;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;

/// A commit's contribution to one unit phase, separate from integration-target membership.
pub(super) enum PhaseCommitOrigin {
    /// A direct commit or work introduced by the merge being judged now.
    UnitWritten,
    /// The commit entered through an earlier merge, rather than this invocation.
    ReceivedFromMergeBranch,
    /// No retained ancestry proves which side supplied the commit.
    Unclassified,
}

/// One owner for side-history attribution, shared by write selection and incursion evidence.
pub(super) fn phase_commit_origin(
    ancestry: &PhaseStartTargetFirstParentHistories,
    phase_start: &GitObjectId,
    commit: &GitObjectId,
) -> PhaseCommitOrigin {
    match ancestry.after_phase_start(phase_start) {
        ScopedPatchTargetHistory::ProvenFirstParentInterval { commits } => {
            if commits.contains(commit) || ancestry.entered_with_target_merge(commit) {
                PhaseCommitOrigin::UnitWritten
            } else {
                PhaseCommitOrigin::ReceivedFromMergeBranch
            }
        },
        ScopedPatchTargetHistory::NeedsGitQueries
        | ScopedPatchTargetHistory::MappedDestinations { .. } => PhaseCommitOrigin::Unclassified,
    }
}

pub(super) enum HeadResolution<'a> {
    NoMerge,
    Compared {
        head:  &'a GitObjectId,
        first: &'a GitObjectId,
    },
    DiffUnavailable {
        head:          &'a GitObjectId,
        unnamed_paths: Vec<ReservationScopePath>,
    },
}

/// Git's combined diff omits a file that matches either parent.
/// If `RepositorySnapshot::hand_merged_paths` lists an omitted file, compare it with the second
/// parent. If a comparison fails, keep the file: the merge may have dropped a change.
pub(super) fn include_head_resolution<'a>(
    repository: &git::RepositorySnapshot,
    ancestry: &'a PhaseStartTargetFirstParentHistories,
    head: &'a GitObjectId,
    paths: &[ReservationScopePath],
    commits: &mut Vec<IncursionPathCommit>,
) -> HeadResolution<'a> {
    let [ours, theirs] = ancestry.known_parents(head) else {
        return HeadResolution::NoMerge;
    };
    let compared = HeadResolution::Compared { head, first: ours };
    let listed = commits.iter_mut().find(|commit| &commit.commit == head);
    let mut missing = paths
        .iter()
        .filter(|path| {
            listed
                .as_ref()
                .is_none_or(|commit| !commit.paths.contains(path))
        })
        .collect::<HashSet<_>>();
    if missing.is_empty() {
        return compared;
    }
    if let Ok(manual) = repository.hand_merged_paths(head, [ours, theirs]) {
        missing.retain(|path| manual.contains(path));
    }
    if missing.is_empty() {
        return compared;
    }
    let names = missing
        .iter()
        .map(|path| path.as_str().as_bytes())
        .collect::<HashSet<_>>();
    let records = repository
        .head_merge_diff(head, theirs)
        .ok()
        .and_then(|reply| {
            git_output::parse_selected_path_log(&reply.output.stdout, |path| names.contains(path))
                .ok()
        });
    if let Some(mut records) = records {
        if let Some(merge) = records.pop() {
            if let Some(commit) = listed {
                commit.paths.extend(merge.paths);
            } else if !merge.paths.is_empty() {
                commits.insert(0, merge);
            }
        }
        return compared;
    }
    let mut paths = missing.into_iter().cloned().collect::<Vec<_>>();
    ordering::normalize_paths(&mut paths);
    if let Some(commit) = listed {
        commit.paths.extend(paths);
    } else {
        let Ok((committed_at, subject)) = git::merge_details(repository.repository_root(), head)
        else {
            return HeadResolution::DiffUnavailable {
                head,
                unnamed_paths: paths,
            };
        };
        commits.insert(
            0,
            IncursionPathCommit {
                commit: head.clone(),
                committed_at,
                subject,
                paths,
            },
        );
    }
    HeadResolution::DiffUnavailable {
        head,
        unnamed_paths: Vec::new(),
    }
}

/// The paths that count as writes in one commit.
///
/// In a merge of two commits, a file equal to Git's own merge of the parents is not a write.
/// If the parents or that merge cannot be read, every path counts.
pub(super) fn written_paths(
    repository: &git::RepositorySnapshot,
    ancestry: &PhaseStartTargetFirstParentHistories,
    commit: &IncursionPathCommit,
) -> Vec<ReservationScopePath> {
    let mut paths = commit.paths.clone();
    if !paths.is_empty()
        && let [ours, theirs] = ancestry.known_parents(&commit.commit)
        && let Ok(by_hand) = repository.hand_merged_paths(&commit.commit, [ours, theirs])
    {
        paths.retain(|path| by_hand.contains(path));
    }
    paths
}

impl CommittedWriteSelection {
    pub(super) fn observe(
        repository: &git::RepositorySnapshot,
        snapshot: &RepositorySnapshot,
        history: &FullPhaseHistoryObservation,
        paths: &[ReservationScopePath],
        full_check: FullCheck,
    ) -> Result<Self, DriftFingerprintError> {
        let FullPhaseHistoryObservation::Anchored {
            target,
            anchor_states,
            ancestry,
        } = history
        else {
            return Ok(Self::Unclassified);
        };
        if paths.is_empty() {
            return Ok(Self::Unclassified);
        }
        let tips = integration_authorship_tips(repository, snapshot);
        if tips.is_empty() {
            return Ok(Self::Unclassified);
        }
        let no_new_target_history = ancestry.integration_tips_precede_phases(
            &tips,
            &anchor_states.keys().cloned().collect::<Vec<_>>(),
        );
        if no_new_target_history
            && anchor_states.keys().all(|anchor| {
                matches!(
                    ancestry.phase_merge_history(anchor),
                    PhaseMergeHistory::NoEarlierMerge
                )
            })
        {
            // Linear intervals need no path log. A merge at HEAD is judged at its
            // own post-commit boundary; only earlier merges are received history.
            return Ok(Self::Unclassified);
        }
        let starts = anchor_states
            .iter()
            .filter(|(_, state)| **state != IncursionAttributionAnchorState::ObjectUnknown)
            .map(|(anchor, _)| anchor.clone())
            .collect::<Vec<_>>();
        let invocation = git::incursion_path_log(
            repository.repository_root(),
            target,
            &ancestry.path_log_range(&starts),
            paths,
            PathLogHistory::Simplified,
            LogKind::UnitWrites,
            full_check,
        );
        let output = git_output::completed_git_output(invocation)?;
        let mut commits = git_output::parse_incursion_path_log(&output.output.stdout)
            .map_err(|error| error.output_at(&output.source))?;
        let resolution = include_head_resolution(repository, ancestry, target, paths, &mut commits);
        let mut selection = if no_new_target_history {
            Self::writes_from_first_parent_intervals(
                repository,
                ancestry,
                anchor_states,
                &commits,
                target,
                paths,
            )
        } else {
            Self::writes_outside_targets(
                repository,
                ancestry,
                anchor_states,
                &tips,
                &commits,
                target,
            )?
        };
        if let HeadResolution::DiffUnavailable { unnamed_paths, .. } = resolution
            && let Self::UnitWrites {
                by_phase_start,
                head_paths,
            } = &mut selection
        {
            for selected in by_phase_start.values_mut() {
                selected.extend(unnamed_paths.iter().cloned());
            }
            head_paths.extend(unnamed_paths);
        }
        Ok(selection)
    }

    fn writes_outside_targets(
        repository: &git::RepositorySnapshot,
        ancestry: &PhaseStartTargetFirstParentHistories,
        anchor_states: &HashMap<GitObjectId, IncursionAttributionAnchorState>,
        tips: &[GitObjectId],
        commits: &[IncursionPathCommit],
        target: &GitObjectId,
    ) -> Result<Self, DriftFingerprintError> {
        let mut anchors = tips.to_vec();
        anchors.extend(anchor_states.iter().filter_map(|(anchor, state)| {
            (*state != IncursionAttributionAnchorState::ObjectUnknown).then_some(anchor.clone())
        }));
        let ranges = git::incursion_range_commits(repository.repository_root(), &anchors, target)
            .map_err(DriftFingerprintError::query_at(
            "read commit history",
            repository.repository_root(),
        ))?;
        // Intersecting HEAD-minus-each-target excludes the union of integrated history.
        let mut authored = ranges[0].clone();
        for range in &ranges[1..tips.len()] {
            authored.retain(|commit| range.contains(commit));
        }
        if authored.is_empty() {
            return Ok(Self::UnitWrites {
                by_phase_start: anchors[tips.len()..]
                    .iter()
                    .cloned()
                    .map(|anchor| (anchor, Vec::new()))
                    .collect(),
                head_paths:     Vec::new(),
            });
        }
        let by_phase_start = anchors
            .into_iter()
            .zip(ranges)
            .skip(tips.len())
            .map(|(anchor, range)| {
                let mut selected = commits
                    .iter()
                    .filter(|commit| {
                        authored.contains(&commit.commit)
                            && range.contains(&commit.commit)
                            && match phase_commit_origin(ancestry, &anchor, &commit.commit) {
                                PhaseCommitOrigin::UnitWritten
                                | PhaseCommitOrigin::Unclassified => true,
                                PhaseCommitOrigin::ReceivedFromMergeBranch => false,
                            }
                    })
                    .flat_map(|commit| written_paths(repository, ancestry, commit))
                    .collect::<Vec<_>>();
                ordering::normalize_paths(&mut selected);
                (anchor, selected)
            })
            .collect::<HashMap<_, _>>();
        let head_paths = commits
            .iter()
            .filter(|commit| {
                (&commit.commit == target || ancestry.entered_with_target_merge(&commit.commit))
                    && authored.contains(&commit.commit)
            })
            .flat_map(|commit| written_paths(repository, ancestry, commit))
            .collect();
        Ok(Self::UnitWrites {
            by_phase_start,
            head_paths,
        })
    }

    fn writes_from_first_parent_intervals(
        repository: &git::RepositorySnapshot,
        ancestry: &PhaseStartTargetFirstParentHistories,
        anchor_states: &HashMap<GitObjectId, IncursionAttributionAnchorState>,
        commits: &[IncursionPathCommit],
        target: &GitObjectId,
        paths: &[ReservationScopePath],
    ) -> Self {
        // The recorded targets contribute no new commits, but an unrecorded merge
        // branch can. Reuse the observed first-parent intervals instead of reading
        // another complete revision graph just to exclude its side history.
        let by_phase_start = anchor_states
            .iter()
            .filter_map(|(anchor, state)| {
                if *state == IncursionAttributionAnchorState::ObjectUnknown {
                    return None;
                }
                let selected = match ancestry.after_phase_start(anchor) {
                    ScopedPatchTargetHistory::ProvenFirstParentInterval { .. } => commits
                        .iter()
                        .filter(|commit| {
                            match phase_commit_origin(ancestry, anchor, &commit.commit) {
                                PhaseCommitOrigin::UnitWritten => true,
                                PhaseCommitOrigin::ReceivedFromMergeBranch
                                | PhaseCommitOrigin::Unclassified => false,
                            }
                        })
                        .flat_map(|commit| written_paths(repository, ancestry, commit))
                        .collect(),
                    ScopedPatchTargetHistory::NeedsGitQueries
                    | ScopedPatchTargetHistory::MappedDestinations { .. } => paths.to_vec(),
                };
                Some((anchor.clone(), selected))
            })
            .collect();
        let head_paths = commits
            .iter()
            .filter(|commit| {
                &commit.commit == target || ancestry.entered_with_target_merge(&commit.commit)
            })
            .flat_map(|commit| written_paths(repository, ancestry, commit))
            .collect();
        Self::UnitWrites {
            by_phase_start,
            head_paths,
        }
    }
}

/// Authorship uses local integration branches and available upstreams. Integration
/// checkouts retain the existing per-holder cover checks: a cover cannot exempt
/// a contribution that entered an unrelated holder's scope.
fn integration_authorship_tips(
    repository: &git::RepositorySnapshot,
    snapshot: &RepositorySnapshot,
) -> Vec<GitObjectId> {
    let objects = repository.object_reader();
    let Ok(attachment) = repository.head_attachment() else {
        return Vec::new();
    };
    if snapshot.targets().keys().any(|target| {
        matches!(&attachment, HeadAttachment::Branch { full_ref } if full_ref == target.reference())
    }) {
        return Vec::new();
    }
    let mut tips = HashSet::new();
    for target in snapshot.targets().keys() {
        if let Ok(tip) = objects.commit(target.reference().as_str()) {
            tips.insert(tip);
        }
        if let Ok(LocalTargetUpstream::Available(tip)) = target.local_upstream(&objects) {
            tips.insert(tip);
        }
    }
    tips.into_iter().collect()
}
