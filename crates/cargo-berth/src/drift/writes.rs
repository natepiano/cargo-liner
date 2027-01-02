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
use crate::git::HeadAttachment;
use crate::git::LocalTargetUpstream;
use crate::git::LogKind;
use crate::git::LogReason;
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

enum WriteHistory {
    FirstParent,
    OutsideTargets(Vec<HashSet<GitObjectId>>),
}

impl CommittedWriteSelection {
    pub(super) fn observe(
        repository: &git::RepositorySnapshot,
        snapshot: &RepositorySnapshot,
        history: &FullPhaseHistoryObservation,
        paths: &[ReservationScopePath],
        reason: LogReason,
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
        let root = repository.repository_root();
        let (plan, range) = if no_new_target_history {
            (WriteHistory::FirstParent, ancestry.path_log_range(&starts))
        } else {
            let history = git::unit_write_history(root, target, &tips, &starts)
                .map_err(DriftFingerprintError::query_at("read commit history", root))?;
            (
                WriteHistory::OutsideTargets(history.ranges),
                history.boundary,
            )
        };
        let invocation = git::incursion_path_log(
            root,
            target,
            &range,
            paths,
            PathLogHistory::Simplified,
            LogKind::UnitWrites,
            reason,
        );
        let output = git_output::completed_git_output(invocation)?;
        let mut commits = git_output::parse_incursion_path_log(&output.output.stdout)
            .map_err(|error| error.output_at(&output.source))?;
        let resolution = include_head_resolution(repository, ancestry, target, paths, &mut commits);
        let mut selection = match plan {
            WriteHistory::FirstParent => Self::writes_from_first_parent_intervals(
                repository,
                ancestry,
                anchor_states,
                &commits,
                target,
                paths,
            ),
            WriteHistory::OutsideTargets(ranges) => Self::writes_outside_targets(
                repository, ancestry, &starts, &ranges, &commits, target,
            ),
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
        starts: &[GitObjectId],
        ranges: &[HashSet<GitObjectId>],
        commits: &[IncursionPathCommit],
        target: &GitObjectId,
    ) -> Self {
        let (targets, phases) = ranges.split_at(ranges.len() - starts.len());
        // Each target range excludes the history of one integration tip.
        let mut authored = targets[0].clone();
        for range in &targets[1..] {
            authored.retain(|commit| range.contains(commit));
        }
        if authored.is_empty() {
            return Self::UnitWrites {
                by_phase_start: starts
                    .iter()
                    .cloned()
                    .map(|anchor| (anchor, Vec::new()))
                    .collect(),
                head_paths:     Vec::new(),
            };
        }
        let by_phase_start = starts
            .iter()
            .cloned()
            .zip(phases)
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
        Self::UnitWrites {
            by_phase_start,
            head_paths,
        }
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

#[cfg(test)]
pub(super) mod tests {
    use std::collections::BTreeMap;
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::error::Error;
    use std::fs;
    use std::io::Write as _;
    use std::path::Path;

    #[cfg(debug_assertions)]
    use serde_json::Value;

    use super::CommittedWriteSelection;
    use super::FullPhaseHistoryObservation;
    use super::IncursionAttributionAnchorState;
    use super::IncursionPathCommit;
    use super::LogKind;
    use super::LogReason;
    use super::PathLogHistory;
    use super::PhaseStartTargetFirstParentHistories;
    use super::RepositorySnapshot;
    use super::ReservationScopePath;
    use super::git_output;
    use crate::edge::CrossTargetPredecessorEvidence;
    use crate::edge::RepositoryReservationSnapshot;
    use crate::edge::TargetObservation;
    use crate::git;
    use crate::git::HistoryCommit;
    use crate::git::PathLogRange;
    use crate::git::slow_log_fixture;
    use crate::ids::GitObjectId;
    use crate::ledger::IntegrationTarget;
    use crate::test_work::WorkCounter;

    pub(in crate::drift) fn integration_snapshot(
        root: &Path,
        base: &GitObjectId,
        reservations: Vec<RepositoryReservationSnapshot>,
    ) -> Result<RepositorySnapshot, Box<dyn Error>> {
        fs::write(
            root.join(".git/refs/heads/integration"),
            format!("{base}\n"),
        )?;
        let integration = IntegrationTarget::from_branch_argument("integration")?;
        Ok(RepositorySnapshot::new(
            integration.clone(),
            BTreeMap::from([(integration, TargetObservation::Resolved(base.clone()))]),
            HashMap::new(),
            reservations,
            Vec::new(),
            CrossTargetPredecessorEvidence::default(),
        ))
    }

    #[test]
    fn sibling_start_limits_unit_writes() -> Result<(), Box<dyn Error>> {
        slow_log_fixture::with_slow_logs("sibling_start_limits_unit_writes", || {
            let history: [HistoryCommit<'_>; 4] = [
                (&[], &[("x", "base")]),
                (&[1], &[("x", "unit")]),
                (&[1], &[("x", "sibling")]),
                (&[2], &[("y", "head")]),
            ];
            let checkout = tempfile::tempdir()?;
            let root = checkout.path();
            let ids = git::import_commits(root, &history)?;
            let [base, inside, sibling, head] = ids.as_slice() else {
                return Err("expected four commits".into());
            };
            let snapshot = integration_snapshot(root, base, Vec::new())?;
            let repository = git::RepositorySnapshot::discover(root)?;
            let starts = [sibling.clone(), inside.clone()];
            let unknown: GitObjectId = "1111111111111111111111111111111111111111".parse()?;
            let paths = ["x".parse()?, "y".parse()?];
            let ancestry = git::head_commit_reachability(&repository, &starts)?.target_histories;
            let history = git::unit_write_history(root, head, std::slice::from_ref(base), &starts)?;
            let range = history.boundary;
            assert_eq!(range.excluded(), std::slice::from_ref(base));
            assert!(matches!(range, PathLogRange::Limited { commits: 2, .. }));
            assert_eq!(
                git::path_log(root, head, range.excluded(), &["x", "y"])?.len(),
                2
            );
            let mut observation = FullPhaseHistoryObservation::Anchored {
                target:        head.clone(),
                ancestry:      Box::new(ancestry),
                anchor_states: HashMap::from([
                    (
                        inside.clone(),
                        IncursionAttributionAnchorState::UsableAncestor,
                    ),
                    (
                        sibling.clone(),
                        IncursionAttributionAnchorState::NotAncestorOfHead,
                    ),
                ]),
            };
            let mut observed = Vec::new();
            for extra in [None, Some(unknown)] {
                if let Some(extra) = extra
                    && let FullPhaseHistoryObservation::Anchored { anchor_states, .. } =
                        &mut observation
                {
                    anchor_states.insert(extra, IncursionAttributionAnchorState::ObjectUnknown);
                }
                let work = WorkCounter::start();
                let selected = CommittedWriteSelection::observe(
                    &repository,
                    &snapshot,
                    &observation,
                    &paths,
                    LogReason::Requested,
                )?;
                assert_eq!(work.finish().history_reads, 1);
                let CommittedWriteSelection::UnitWrites {
                    by_phase_start,
                    head_paths,
                } = selected
                else {
                    return Err("expected unit writes".into());
                };
                observed.push((by_phase_start, head_paths));
            }
            #[cfg(debug_assertions)]
            {
                let record = serde_json::to_value(git::FinishedGit::snapshot())?;
                let log = record["git_logs"]
                    .as_array()
                    .ok_or("missing logs")?
                    .iter()
                    .find(|log| log["commits"] == 2)
                    .ok_or("missing limited log")?;
                assert_eq!(log["starts_in_head"], 1);
                assert_eq!(log["starts_beside_head"], 1);
                assert!(log.get("complete_reason").is_none());
                assert_eq!(record["log_lookups"]["Found"], 1);
            }
            let FullPhaseHistoryObservation::Anchored { ancestry, .. } = &observation else {
                return Err("expected phase starts".into());
            };
            let expected = selected_writes(
                &repository,
                ancestry,
                &starts,
                &history.ranges,
                &read_log(&repository, head, &PathLogRange::default())?,
                head,
            )?;
            for selection in observed {
                assert_eq!(selection, expected);
            }
            Ok(())
        })
    }

    #[test]
    fn a_custom_graft_keeps_the_only_write_at_head() -> Result<(), Box<dyn Error>> {
        slow_log_fixture::with_graft_file("a_custom_graft_keeps_the_only_write_at_head", |file| {
            let checkout = tempfile::tempdir()?;
            let root = checkout.path();
            let ids = git::import_commits(
                root,
                &[
                    (&[], &[]),
                    (&[1], &[]),
                    (&[2], &[]),
                    (&[2], &[("f", "head")]),
                ],
            )?;
            let [main, base, sibling, head] = ids.as_slice() else {
                return Err("expected four commits".into());
            };
            fs::write(
                file,
                format!("{head} {main}\n{base} {head}\n{sibling} {main}\n"),
            )?;
            assert_head_write(root, main, sibling, head)
        })
    }

    #[test]
    fn custom_replacements_keep_the_only_write_at_head() -> Result<(), Box<dyn Error>> {
        slow_log_fixture::with_slow_logs("custom_replacements_keep_the_only_write_at_head", || {
            let checkout = tempfile::tempdir()?;
            let root = checkout.path();
            let ids = git::import_commits(
                root,
                &[
                    (&[], &[]),
                    (&[1], &[("f", "head")]),
                    (&[2], &[]),
                    (&[1], &[]),
                ],
            )?;
            let [main, head, base, sibling] = ids.as_slice() else {
                return Err("expected four commits".into());
            };
            fs::write(root.join(".git/HEAD"), format!("{head}\n"))?;
            let custom = root.join(".git/refs/custom");
            fs::create_dir_all(&custom)?;
            for (original, parent) in [(head, base), (base, main), (sibling, base)] {
                git::run_git(
                    root,
                    &[
                        "replace",
                        "--graft",
                        &original.to_string(),
                        &parent.to_string(),
                    ],
                )?;
                fs::rename(
                    root.join(".git/refs/replace").join(original.to_string()),
                    custom.join(original.to_string()),
                )?;
            }
            let settings = b"\n[core]\n useReplaceRefs = false\n\
                [gitoxide \"objects\"]\n replaceRefBase = refs/custom/\n";
            fs::OpenOptions::new()
                .append(true)
                .open(root.join(".git/config"))?
                .write_all(settings)?;
            assert_head_write(root, main, sibling, head)
        })
    }

    fn assert_head_write(
        root: &Path,
        main: &GitObjectId,
        sibling: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<(), Box<dyn Error>> {
        let snapshot = integration_snapshot(root, main, Vec::new())?;
        let repository = git::RepositorySnapshot::discover(root)?;
        let starts = std::slice::from_ref(sibling);
        let ancestry = git::head_commit_reachability(&repository, starts)?.target_histories;
        let observation = FullPhaseHistoryObservation::Anchored {
            target:        head.clone(),
            ancestry:      Box::new(ancestry),
            anchor_states: HashMap::from([(
                sibling.clone(),
                IncursionAttributionAnchorState::NotAncestorOfHead,
            )]),
        };
        let paths = ["f".parse()?];
        let CommittedWriteSelection::UnitWrites {
            by_phase_start,
            head_paths,
        } = CommittedWriteSelection::observe(
            &repository,
            &snapshot,
            &observation,
            &paths,
            LogReason::Requested,
        )?
        else {
            return Err("expected unit writes".into());
        };
        assert_eq!(by_phase_start[sibling], paths);
        assert_eq!(head_paths, paths);
        assert_history_settings()
    }

    fn assert_history_settings() -> Result<(), Box<dyn Error>> {
        #[cfg(debug_assertions)]
        {
            let record = serde_json::to_value(git::FinishedGit::snapshot())?;
            let log = record["git_logs"]
                .as_array()
                .ok_or("missing logs")?
                .iter()
                .find(|log| log["complete_reason"] == "HistorySettings")
                .ok_or("missing settings refusal")?;
            assert_eq!(log.get("commits"), Some(&Value::Null));
            assert!(log.get("starts_in_head").is_none());
            assert!(log.get("starts_beside_head").is_none());
        }
        Ok(())
    }

    #[test]
    fn the_unit_log_keeps_main_after_a_merge_and_at_a_shallow_root() -> Result<(), Box<dyn Error>> {
        slow_log_fixture::with_slow_logs(
            "the_unit_log_keeps_main_after_a_merge_and_at_a_shallow_root",
            || {
                let checkout = tempfile::tempdir()?;
                let root = checkout.path();
                let ids = git::import_commits(
                    root,
                    &[
                        (&[], &[("x", "old")]),
                        (&[1], &[("x", "base"), ("y", "base")]),
                        (&[2], &[("x", "sibling")]),
                        (&[2], &[("x", "unit")]),
                        (&[2], &[("y", "main")]),
                        (&[4, 5], &[("y", "main")]),
                        (&[6], &[("x", "head")]),
                    ],
                )?;
                let (base, sibling, main, head) = (&ids[1], &ids[2], &ids[4], &ids[6]);
                for start in [base, sibling] {
                    if start == sibling {
                        fs::write(root.join(".git/shallow"), format!("{base}\n"))?;
                    }
                    let repository = git::RepositorySnapshot::discover(root)?;
                    let ancestry =
                        git::head_commit_reachability(&repository, std::slice::from_ref(start))?
                            .target_histories;
                    compare_merge_writes(&repository, &ancestry, base, start, main, head)?;
                }
                assert_history_settings()
            },
        )
    }

    pub(in crate::drift) fn compare_merge_writes(
        repository: &git::RepositorySnapshot,
        ancestry: &PhaseStartTargetFirstParentHistories,
        base: &GitObjectId,
        start: &GitObjectId,
        main: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<(), Box<dyn Error>> {
        let starts = std::slice::from_ref(start);
        let history = git::unit_write_history(
            repository.repository_root(),
            head,
            std::slice::from_ref(main),
            starts,
        )?;
        assert_eq!(history.boundary.excluded(), std::slice::from_ref(base));
        let paths = ["x".parse()?, "y".parse()?];
        let select = |range: &PathLogRange| -> Result<_, Box<dyn Error>> {
            let mut commits = read_log(repository, head, range)?;
            assert!(commits.iter().any(|commit| &commit.commit == main));
            super::include_head_resolution(repository, ancestry, head, &paths, &mut commits);
            selected_writes(
                repository,
                ancestry,
                starts,
                &history.ranges,
                &commits,
                head,
            )
        };
        let selected = select(&history.boundary)?;
        assert_eq!(selected, select(&PathLogRange::default())?);
        assert_eq!(selected.0[start], paths[..1]);
        assert_eq!(selected.1, paths[..1]);
        Ok(())
    }

    type SelectedWrites = (
        HashMap<GitObjectId, Vec<ReservationScopePath>>,
        Vec<ReservationScopePath>,
    );

    fn selected_writes(
        repository: &git::RepositorySnapshot,
        ancestry: &PhaseStartTargetFirstParentHistories,
        starts: &[GitObjectId],
        ranges: &[HashSet<GitObjectId>],
        commits: &[IncursionPathCommit],
        head: &GitObjectId,
    ) -> Result<SelectedWrites, Box<dyn Error>> {
        let CommittedWriteSelection::UnitWrites {
            by_phase_start,
            head_paths,
        } = CommittedWriteSelection::writes_outside_targets(
            repository, ancestry, starts, ranges, commits, head,
        )
        else {
            return Err("expected unit writes".into());
        };
        Ok((by_phase_start, head_paths))
    }

    fn read_log(
        repository: &git::RepositorySnapshot,
        head: &GitObjectId,
        range: &PathLogRange,
    ) -> Result<Vec<IncursionPathCommit>, Box<dyn Error>> {
        let paths = ["x".parse()?, "y".parse()?];
        let output = git_output::completed_git_output(git::incursion_path_log(
            repository.repository_root(),
            head,
            range,
            &paths,
            PathLogHistory::Simplified,
            LogKind::UnitWrites,
            LogReason::Requested,
        ))?;
        Ok(git_output::parse_incursion_path_log(&output.output.stdout)
            .map_err(|error| error.output_at(&output.source))?)
    }
}
