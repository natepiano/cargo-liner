//! Foreign committed work the acting checkout's HEAD already contains.
//!
//! A worktree stacked on another branch carries that branch's commits, so their paths are
//! already part of its history rather than work it could collide with. A foreign holder
//! therefore protects only what its head would still bring to the acting HEAD, plus its
//! uncommitted paths.

use std::cell::Cell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

use super::lifecycle::EditBlockingStatus;
use super::lifecycle::ReservationLifecycle;
use super::merge_extent::MergeExtent;
use super::merge_extent::ReservationProtection;
use super::merge_extent::RetainedMergeEvidence;
use super::record::RecordedTarget;
use super::record::Reservation;
use super::retention::ReservationFacts;
use crate::config::BerthConfig;
use crate::config::Enrollment;
use crate::git::RepositorySnapshot;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ids::WorktreeId;
use crate::ledger;
use crate::ledger::FullRefName;
use crate::ledger::IntegrationTarget;
use crate::ledger::ReservationScope;
use crate::ledger::ReservationScopeSet;
use crate::ledger::ResolvedEditAuthorization;
use crate::ledger::ScopeKind;
use crate::ledger::TargetSelectionRequest;
use crate::ledger::WorktreeContext;
use crate::scope::PathCase;
use crate::verb::claim;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContainmentEvidence {
    Complete,
    Incomplete,
}

/// What each observed foreign holder head would still bring to the acting checkout's HEAD.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ActingHeadContainment {
    acting_worktree: WorktreeId,
    target:          ContainmentTarget,
    holder_heads:    Vec<HolderHeadRemainder>,
    evidence:        ContainmentEvidence,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ContainmentTarget {
    Known {
        acting:           IntegrationTarget,
        repository_trunk: IntegrationTarget,
    },
    Unavailable,
}

/// The committed paths one holder head adds beyond its merge base with the acting HEAD.
#[derive(Clone, Debug, Eq, PartialEq)]
struct HolderHeadRemainder {
    head:            GitObjectId,
    committed_paths: HashSet<ReservationScopePath>,
    outside_target:  CrossTargetRemainder,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum CrossTargetRemainder {
    NotApplicable,
    Unavailable,
    Paths(HashSet<ReservationScopePath>),
}

enum ContainmentPaths<'a> {
    All,
    Dirty(Vec<&'a ReservationScopePath>),
}

struct HolderComparison<'a> {
    head:    &'a GitObjectId,
    targets: Vec<&'a RecordedTarget>,
    paths:   ContainmentPaths<'a>,
}

enum ComparisonScope<'a> {
    All,
    Dirty(&'a ReservationScopeSet, PathCase),
}

struct HolderSelection<'a> {
    holders: &'a [&'a Reservation],
    scope:   ComparisonScope<'a>,
}

impl<'a> HolderSelection<'a> {
    const fn all(holders: &'a [&'a Reservation]) -> Self {
        Self {
            holders,
            scope: ComparisonScope::All,
        }
    }

    fn comparisons(&self, worktree: WorktreeId) -> Vec<HolderComparison<'a>> {
        let mut heads = HashMap::new();
        let mut comparisons: Vec<HolderComparison<'a>> = Vec::new();
        for &holder in self.holders {
            if holder.actor().worktree == worktree {
                continue;
            }
            let (MergeExtent::Protected { key, .. }
            | MergeExtent::Unavailable {
                retained_evidence: RetainedMergeEvidence::Protected { key, .. },
                ..
            }) = holder.merge_extent()
            else {
                continue;
            };
            let tips = std::iter::once(&key.head)
                .chain(key.left_branch.as_ref().map(|left_branch| &left_branch.tip));
            for head in tips {
                let index = heads.entry(head).or_insert_with(|| {
                    comparisons.push(HolderComparison {
                        head,
                        targets: Vec::new(),
                        paths: match self.scope {
                            ComparisonScope::All => ContainmentPaths::All,
                            ComparisonScope::Dirty(..) => ContainmentPaths::Dirty(Vec::new()),
                        },
                    });
                    comparisons.len() - 1
                });
                let comparison = &mut comparisons[*index];
                comparison.targets.push(holder.target());
                if let ComparisonScope::Dirty(requested, path_case) = self.scope
                    && let ContainmentPaths::Dirty(paths) = &mut comparison.paths
                    && let ReservationProtection::Protected(scopes) =
                        holder.protection_in_worktree(worktree)
                {
                    for scope in scopes.as_slice() {
                        if !key.working_tree.tracked_paths.contains(&scope.path)
                            && !key.working_tree.untracked_paths.contains(&scope.path)
                            && requested
                                .as_slice()
                                .iter()
                                .any(|path| scope.overlaps(path, path_case))
                        {
                            paths.push(&scope.path);
                        }
                    }
                }
            }
        }
        comparisons
    }
}

/// The files that one drift comparison names, with the key of each file and of each parent folder.
///
/// One comparison can name thousands of files, and a holder can protect hundreds. The keys answer
/// each protected scope with one lookup and not with one comparison for each file.
struct ChangedFiles {
    files:   HashSet<Vec<String>>,
    folders: HashSet<Vec<String>>,
}

impl ChangedFiles {
    fn new(paths: &[ReservationScopePath], path_case: PathCase) -> Self {
        let mut files = HashSet::new();
        let mut folders = HashSet::new();
        for path in paths {
            let key = ReservationScope {
                path: path.clone(),
                kind: ScopeKind::File,
            }
            .component_keys(path_case);
            for end in 1..key.len() {
                if !folders.contains(&key[..end]) {
                    folders.insert(key[..end].to_vec());
                }
            }
            files.insert(key);
        }
        Self { files, folders }
    }

    fn overlap(&self, held: &ReservationScope, path_case: PathCase) -> bool {
        let key = held.component_keys(path_case);
        self.files.contains(&key)
            || (matches!(held.kind, ScopeKind::Tree) && self.folders.contains(&key))
    }
}

impl ActingHeadContainment {
    pub(crate) const fn evidence(&self) -> ContainmentEvidence { self.evidence }

    /// Only the Bash list can use a partial comparison. Working tree paths always remain.
    pub(crate) fn observe_for_dirty_files(
        reservations: &ReservationFacts,
        repository: &RepositorySnapshot,
        authorization: ResolvedEditAuthorization,
        requested: &ReservationScopeSet,
        path_case: PathCase,
    ) -> Self {
        let worktree = authorization.worktree_id;
        let holders = overlapping_holders(reservations, worktree, |held| {
            overlaps_requested(held, requested, path_case)
        });
        Self::observe_for_actor_holders(
            reservations,
            repository,
            authorization,
            &HolderSelection {
                holders: &holders,
                scope:   ComparisonScope::Dirty(requested, path_case),
            },
        )
    }

    /// Observe only holders whose complete protection touches a file of this drift comparison.
    ///
    /// `changed` holds every file that the caller judges against the result. A holder that is not
    /// observed keeps its complete protection, and that protection touches none of these files.
    pub(crate) fn observe_for_drift(
        reservations: &ReservationFacts,
        repository: &RepositorySnapshot,
        authorization: ResolvedEditAuthorization,
        changed: &[ReservationScopePath],
        path_case: PathCase,
    ) -> Self {
        let changed = ChangedFiles::new(changed, path_case);
        let holders = overlapping_holders(reservations, authorization.worktree_id, |held| {
            changed.overlap(held, path_case)
        });
        Self::observe_for_actor_holders(
            reservations,
            repository,
            authorization,
            &HolderSelection::all(&holders),
        )
    }

    /// Observe only holders whose complete protection touches this edit. Containment can
    /// remove protection, never add it, so disjoint holders cannot affect the answer.
    pub(crate) fn observe_for_edit(
        reservations: &ReservationFacts,
        repository: &RepositorySnapshot,
        authorization: ResolvedEditAuthorization,
        requested: &ReservationScopeSet,
        path_case: PathCase,
    ) -> Self {
        let holders = overlapping_holders(reservations, authorization.worktree_id, |held| {
            overlaps_requested(held, requested, path_case)
        });
        Self::observe_for_actor_holders(
            reservations,
            repository,
            authorization,
            &HolderSelection::all(&holders),
        )
    }

    /// Select the current checkout's recorded target, or its automatic branch target.
    fn observe_for_actor_holders(
        reservations: &ReservationFacts,
        repository: &RepositorySnapshot,
        authorization: ResolvedEditAuthorization,
        holders: &HolderSelection<'_>,
    ) -> Self {
        let context = repository.context();
        let acting_worktree = authorization.worktree_id;
        let Ok(Enrollment::Enrolled(config)) = BerthConfig::read(&context.configuration_lookup())
        else {
            return Self::unavailable(acting_worktree);
        };
        let Ok(repository_trunk) = config.repository_trunk() else {
            return Self::unavailable(acting_worktree);
        };
        let acting_reservation = reservations
            .iter()
            .filter(|reservation| {
                reservation.actor().worktree == acting_worktree
                    && reservation.actor().run == authorization.coordination_run_id
                    && !matches!(
                        reservation.lifecycle(),
                        ReservationLifecycle::Released { .. }
                    )
            })
            .last();
        let target = if let Some(reservation) = acting_reservation {
            reservation.target().or_trunk(&repository_trunk).clone()
        } else {
            let Ok(head) = fs::read_to_string(context.administrative_directory().join("HEAD"))
            else {
                return Self::unavailable(acting_worktree);
            };
            match automatically_selected_target(
                context.common_git_directory(),
                &head,
                &repository_trunk,
            ) {
                ContainmentTarget::Known { acting, .. } => acting,
                ContainmentTarget::Unavailable => return Self::unavailable(acting_worktree),
            }
        };
        Self::observe_holders(
            holders,
            repository,
            acting_worktree,
            &target,
            &repository_trunk,
        )
    }

    const fn unavailable(acting_worktree: WorktreeId) -> Self {
        Self {
            acting_worktree,
            target: ContainmentTarget::Unavailable,
            holder_heads: Vec::new(),
            evidence: ContainmentEvidence::Incomplete,
        }
    }
    /// Apply the same candidate-first rule during locked acquisition validation.
    pub(crate) fn observe_for_claim(
        reservations: &ReservationFacts,
        repository: &RepositorySnapshot,
        acting_worktree: WorktreeId,
        acting_target: &IntegrationTarget,
        repository_trunk: &IntegrationTarget,
        requested: &ReservationScopeSet,
        path_case: PathCase,
    ) -> Self {
        let holders = overlapping_holders(reservations, acting_worktree, |held| {
            overlaps_requested(held, requested, path_case)
        });
        Self::observe_holders(
            &HolderSelection::all(&holders),
            repository,
            acting_worktree,
            acting_target,
            repository_trunk,
        )
    }

    fn observe_holders(
        holders: &HolderSelection<'_>,
        repository: &RepositorySnapshot,
        acting_worktree: WorktreeId,
        acting_target: &IntegrationTarget,
        repository_trunk: &IntegrationTarget,
    ) -> Self {
        let comparisons = holders.comparisons(acting_worktree);
        let holder_heads = Vec::new();
        if comparisons.is_empty() {
            return Self {
                acting_worktree,
                target: ContainmentTarget::Known {
                    acting:           acting_target.clone(),
                    repository_trunk: repository_trunk.clone(),
                },
                holder_heads,
                evidence: ContainmentEvidence::Complete,
            };
        }
        let Ok(acting_head) = repository.head_object_id() else {
            return Self {
                acting_worktree,
                target: ContainmentTarget::Known {
                    acting:           acting_target.clone(),
                    repository_trunk: repository_trunk.clone(),
                },
                holder_heads,
                evidence: ContainmentEvidence::Incomplete,
            };
        };
        Self::observe_holders_at_head(
            comparisons,
            repository,
            repository.context(),
            acting_worktree,
            acting_target,
            repository_trunk,
            acting_head,
        )
    }

    /// Reuse a caller's resolved HEAD when observing foreign committed protection.
    pub(crate) fn observe_at_head(
        reservations: &ReservationFacts,
        repository: &RepositorySnapshot,
        context: &WorktreeContext,
        acting_worktree: WorktreeId,
        acting_target: &IntegrationTarget,
        repository_trunk: &IntegrationTarget,
        acting_head: &GitObjectId,
    ) -> Self {
        Self::observe_holders_at_head(
            HolderSelection::all(&reservations.iter().collect::<Vec<_>>())
                .comparisons(acting_worktree),
            repository,
            context,
            acting_worktree,
            acting_target,
            repository_trunk,
            acting_head,
        )
    }

    fn observe_holders_at_head(
        comparisons: Vec<HolderComparison<'_>>,
        repository: &RepositorySnapshot,
        context: &WorktreeContext,
        acting_worktree: WorktreeId,
        acting_target: &IntegrationTarget,
        repository_trunk: &IntegrationTarget,
        acting_head: &GitObjectId,
    ) -> Self {
        let mut holder_heads: Vec<HolderHeadRemainder> = Vec::new();
        let effective_target = match claim::reference_tip_from_files(
            context.common_git_directory(),
            acting_target.reference().as_str(),
        ) {
            Ok(Some(tip)) => Some((acting_target.clone(), tip)),
            Ok(None) if acting_target != repository_trunk => {
                match claim::reference_tip_from_files(
                    context.common_git_directory(),
                    repository_trunk.reference().as_str(),
                ) {
                    Ok(tip) => tip.map(|tip| (repository_trunk.clone(), tip)),
                    Err(()) => return Self::unavailable(acting_worktree),
                }
            },
            Ok(None) => None,
            Err(()) => return Self::unavailable(acting_worktree),
        };
        let mut evidence = ContainmentEvidence::Complete;
        for HolderComparison {
            head,
            targets,
            paths,
        } in comparisons
        {
            let compare = |base, requested: &[&ReservationScopePath]| match &paths {
                ContainmentPaths::All => {
                    repository.unmerged_branch_paths(context.repository_root(), base, head)
                },
                ContainmentPaths::Dirty(_) => {
                    repository.dirty_file_remainders(base, head, requested)
                },
            };
            let requested = match &paths {
                ContainmentPaths::All => &[][..],
                ContainmentPaths::Dirty(files) => files.as_slice(),
            };
            let Ok((remaining, _)) = compare(acting_head, requested) else {
                evidence = ContainmentEvidence::Incomplete;
                continue;
            };
            let outside_target = match effective_target.as_ref() {
                Some((target, tip))
                    if targets
                        .iter()
                        .any(|recorded| recorded.or_trunk(repository_trunk) != target) =>
                {
                    let result = match paths {
                        ContainmentPaths::All => compare(tip, &[]),
                        ContainmentPaths::Dirty(_) if remaining.is_empty() => Ok((Vec::new(), 0)),
                        ContainmentPaths::Dirty(_) => {
                            compare(tip, &remaining.iter().collect::<Vec<_>>())
                        },
                    };
                    result.map_or_else(
                        |_| {
                            evidence = ContainmentEvidence::Incomplete;
                            CrossTargetRemainder::Unavailable
                        },
                        |(paths, _)| CrossTargetRemainder::Paths(paths.into_iter().collect()),
                    )
                },
                Some(_) | None => CrossTargetRemainder::NotApplicable,
            };
            let committed_paths = remaining.into_iter().collect();
            holder_heads.push(HolderHeadRemainder {
                head: head.clone(),
                committed_paths,
                outside_target,
            });
        }
        Self {
            acting_worktree,
            target: ContainmentTarget::Known {
                acting:           effective_target
                    .map_or_else(|| acting_target.clone(), |(target, _)| target),
                repository_trunk: repository_trunk.clone(),
            },
            holder_heads,
            evidence,
        }
    }

    /// Narrow a foreign holder's extent to paths the acting HEAD does not already contain.
    ///
    /// A holder whose head was not observed, or whose extent has no key, keeps every scope.
    pub(super) fn remaining_protection(
        &self,
        holder: &Reservation,
        acting_worktree: WorktreeId,
        scopes: &ReservationScopeSet,
    ) -> Vec<ReservationScope> {
        if acting_worktree != self.acting_worktree {
            return scopes.as_slice().to_vec();
        }
        let key = match holder.merge_extent() {
            MergeExtent::Protected { key, .. }
            | MergeExtent::Unavailable {
                retained_evidence: RetainedMergeEvidence::Protected { key, .. },
                ..
            } => key,
            MergeExtent::NotDerived { .. }
            | MergeExtent::Empty { .. }
            | MergeExtent::Unavailable { .. } => return scopes.as_slice().to_vec(),
        };
        let observed_at = |tip: &GitObjectId| {
            self.holder_heads
                .iter()
                .find(|observed| observed.head == *tip)
        };
        let Some(observed) = observed_at(&key.head) else {
            return scopes.as_slice().to_vec();
        };
        let left_branch = key
            .left_branch
            .as_ref()
            .map(|left_branch| (&left_branch.scopes, observed_at(&left_branch.tip)));
        let ContainmentTarget::Known {
            acting,
            repository_trunk,
        } = &self.target
        else {
            return scopes.as_slice().to_vec();
        };
        let holder_target_relation = if holder.target().or_trunk(repository_trunk) == acting {
            HolderTargetRelation::SameTarget
        } else {
            HolderTargetRelation::OtherTarget
        };
        scopes
            .as_slice()
            .iter()
            .filter(|scope| {
                committed_path_remains(observed, &scope.path, holder_target_relation)
                    || left_branch.is_some_and(|(left_scopes, observed)| {
                        left_scopes.as_slice().contains(scope)
                            && observed.is_none_or(|observed| {
                                committed_path_remains(
                                    observed,
                                    &scope.path,
                                    holder_target_relation,
                                )
                            })
                    })
                    || key.working_tree.tracked_paths.contains(&scope.path)
                    || key.working_tree.untracked_paths.contains(&scope.path)
            })
            .cloned()
            .collect()
    }
}

fn automatically_selected_target(
    common_git_directory: &Path,
    head: &str,
    repository_trunk: &IntegrationTarget,
) -> ContainmentTarget {
    let attachment = head
        .trim()
        .strip_prefix("ref: ")
        .and_then(|branch| branch.parse::<FullRefName>().ok());
    let read_failed = Cell::new(false);
    let selection = ledger::resolve_claim_target(
        common_git_directory,
        attachment.as_ref(),
        TargetSelectionRequest::AutomaticAcquisition,
        repository_trunk,
        |candidate| match claim::reference_tip_from_files(
            common_git_directory,
            candidate.reference().as_str(),
        ) {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(()) => {
                read_failed.set(true);
                false
            },
        },
    );
    if read_failed.get() {
        return ContainmentTarget::Unavailable;
    }
    match selection {
        Ok(selection) => ContainmentTarget::Known {
            acting:           selection.target,
            repository_trunk: repository_trunk.clone(),
        },
        Err(_) => ContainmentTarget::Unavailable,
    }
}

/// Whether a holder's recorded target is the acting reservation's target.
#[derive(Clone, Copy)]
enum HolderTargetRelation {
    SameTarget,
    OtherTarget,
}

fn committed_path_remains(
    holder_head_remainder: &HolderHeadRemainder,
    path: &ReservationScopePath,
    holder_target_relation: HolderTargetRelation,
) -> bool {
    holder_head_remainder.committed_paths.contains(path)
        && (matches!(holder_target_relation, HolderTargetRelation::SameTarget)
            || match &holder_head_remainder.outside_target {
                CrossTargetRemainder::NotApplicable | CrossTargetRemainder::Unavailable => true,
                CrossTargetRemainder::Paths(paths) => paths.contains(path),
            })
}

fn overlaps_requested(
    held: &ReservationScope,
    requested: &ReservationScopeSet,
    path_case: PathCase,
) -> bool {
    requested
        .as_slice()
        .iter()
        .any(|scope| held.overlaps(scope, path_case))
}

/// Query the complete unnarrowed protection of each foreign checkout. Once a checkout
/// matches, retain all its contributors: containment can change which sibling represents
/// the union in an overlap answer, even when that sibling's own paths are disjoint.
fn overlapping_holders(
    reservations: &ReservationFacts,
    acting_worktree: WorktreeId,
    overlaps: impl Fn(&ReservationScope) -> bool,
) -> Vec<&Reservation> {
    let candidates: HashSet<_> = reservations
        .iter()
        .filter(|holder| {
            holder.actor().worktree != acting_worktree
                && holder.edit_blocking_status() == EditBlockingStatus::Blocking
                && match holder.protection_in_worktree(acting_worktree) {
                    ReservationProtection::Clear => false,
                    ReservationProtection::Protected(scopes) => {
                        scopes.as_slice().iter().any(&overlaps)
                    },
                }
        })
        .map(|holder| holder.actor().worktree)
        .collect();
    reservations
        .iter()
        .filter(|holder| {
            candidates.contains(&holder.actor().worktree)
                && holder.edit_blocking_status() == EditBlockingStatus::Blocking
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;

    use cargo_berth_test_support::CommandDeadlineExt as _;
    use serde_json::Error;
    use serde_json::Value;
    use tempfile::TempDir;
    use tempfile::tempdir;

    use super::ActingHeadContainment;
    use super::ChangedFiles;
    use super::ComparisonScope;
    use super::ContainmentEvidence;
    use super::ContainmentTarget;
    use super::CrossTargetRemainder;
    use super::HolderHeadRemainder;
    use super::HolderSelection;
    use super::HolderTargetRelation;
    use super::automatically_selected_target;
    use super::committed_path_remains;
    use crate::answer::ConflictAuthorization;
    use crate::git::RepositorySnapshot;
    use crate::ids::CoordinationRunId;
    use crate::ids::EventId;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationId;
    use crate::ids::ReservationScopePath;
    use crate::ids::WorktreeId;
    use crate::ledger::EditAuthorization;
    use crate::ledger::IntegrationTarget;
    use crate::ledger::JournalEvent;
    use crate::ledger::ReservationScope;
    use crate::ledger::ReservationScopeAdditionSet;
    use crate::ledger::ReservationScopeSet;
    use crate::ledger::ResolvedEditAuthorization;
    use crate::ledger::ScopeKind;
    use crate::reservation::DriftBlockingCoverage;
    use crate::reservation::DriftCoverageProbe;
    use crate::reservation::MergeExtent;
    use crate::reservation::ReservationConflict;
    use crate::reservation::RetainedReservationSet;
    use crate::reservation::WidenScopeBinding;
    use crate::reservation::record::RecordedTarget;
    use crate::scope::DeclaredReservationScopeSet;
    use crate::scope::PathCase;

    fn paths(values: &[&str]) -> Result<HashSet<ReservationScopePath>, Box<dyn std::error::Error>> {
        values
            .iter()
            .map(|path| path.parse().map_err(Into::into))
            .collect()
    }

    #[derive(Clone, Copy)]
    enum HolderLayout {
        Independent,
        Siblings,
    }

    fn containment_fixture(
        layout: HolderLayout,
    ) -> Result<
        (TempDir, RetainedReservationSet, ResolvedEditAuthorization),
        Box<dyn std::error::Error>,
    > {
        let (seed, acting_base) = match layout {
            HolderLayout::Independent => ("requested-containment", "main"),
            HolderLayout::Siblings => ("requested-sibling-containment", "first"),
        };
        let root = cargo_berth_test_support::copy_git_repository_seed(seed, |root| {
            let git = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
                let output = cargo_berth_test_support::fixture_git_command()
                    .arg("-C")
                    .arg(root)
                    .args(args)
                    .bounded_output()?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
                }
                Ok(())
            };
            git(&["init", "--quiet", "--initial-branch", "main"])?;
            git(&["config", "user.name", "Test"])?;
            git(&["config", "user.email", "test@example.com"])?;
            fs::create_dir_all(root.join("src"))?;
            fs::write(root.join("src/base.rs"), "base")?;
            git(&["add", "."])?;
            git(&["commit", "--quiet", "-m", "base"])?;
            for (branch, path) in [
                ("first", "src/first.rs"),
                ("second", "src/second.rs"),
                ("acting", "src/acting.rs"),
            ] {
                let base = if branch == "acting" {
                    acting_base
                } else {
                    "main"
                };
                git(&["checkout", "--quiet", "-b", branch, base])?;
                fs::write(root.join(path), branch)?;
                git(&["add", "."])?;
                git(&["commit", "--quiet", "-m", branch])?;
            }
            fs::create_dir_all(root.join(".claude/config"))?;
            fs::write(root.join(".claude/config/berth.toml"), "trunk = \"main\"\n")?;
            Ok::<(), Box<dyn std::error::Error>>(())
        });
        let repository = RepositorySnapshot::discover(root.path())?;
        let trunk = repository.object_reader().commit("main")?;
        let sibling_worktree = WorktreeId::new();
        let holders =
            [("first", "src/first.rs"), ("second", "src/second.rs")].map(|(branch, path)| {
                BranchHolder {
                    branch,
                    worktree: match layout {
                        HolderLayout::Independent => WorktreeId::new(),
                        HolderLayout::Siblings => sibling_worktree,
                    },
                    claimed: serde_json::json!([{"path": path, "kind": "file"}]),
                    derived: vec![path],
                }
            });
        let reservations = replay_holders(&repository, &trunk, &holders)?;
        let authorization = ResolvedEditAuthorization::for_edit_authorization(
            WorktreeId::new(),
            EditAuthorization::Unidentified,
        );
        Ok((root, reservations, authorization))
    }

    /// One reservation of another worktree that has a branch checked out.
    struct BranchHolder {
        branch:   &'static str,
        worktree: WorktreeId,
        claimed:  Value,
        /// The files of the derived merge extent. Without files, no merge extent is recorded.
        derived:  Vec<&'static str>,
    }

    fn replay_holders(
        repository: &RepositorySnapshot,
        trunk: &GitObjectId,
        holders: &[BranchHolder],
    ) -> Result<RetainedReservationSet, Box<dyn std::error::Error>> {
        let mut events = Vec::new();
        for BranchHolder {
            branch,
            worktree,
            claimed,
            derived,
        } in holders
        {
            let head = repository.object_reader().commit(branch)?;
            let id = ReservationId::new();
            let actor = serde_json::json!({
                "repository": "01900a1b-2c3d-7e4f-8a5b-6c7d8e9f0a1c",
                "worktree": worktree,
                "run": CoordinationRunId::new(),
            });
            let event = |operation: Value, generation: usize| -> Result<JournalEvent, Error> {
                let mut value = serde_json::json!({
                    "schema_version": 2,
                    "event_id": EventId::new(),
                    "actor": actor,
                    "at": "2026-10-28T17:34:54.123Z",
                    "projection_generation": generation,
                });
                if let (Some(value), Some(operation)) =
                    (value.as_object_mut(), operation.as_object())
                {
                    value.extend(operation.clone());
                }
                serde_json::from_value(value)
            };
            let claim = serde_json::json!({
                "op": "claim", "reservation_id": id,
                "scopes": claimed,
                "source": {"kind": "explicit"}, "purpose": {"kind": "not_provided_by_caller"},
                "trunk_at_claim": trunk,
                "head_snapshot": {"kind": "branch", "full_ref": format!("refs/heads/{branch}"), "head": head},
                "phase_start_head": trunk,
                "worktree_root": repository.repository_root(), "worktree_administrative_locator": ".",
                "authorization": {"kind": "no_conflict"}, "coordination_identity_provenance": "presented",
            });
            events.push(event(claim, events.len() + 1)?);
            if derived.is_empty() {
                continue;
            }
            let scopes = derived
                .iter()
                .map(|path| serde_json::json!({"path": path, "kind": "file"}))
                .collect::<Vec<_>>();
            let observed = serde_json::json!({
                "op": "merge_extent_observed", "reservation_id": id,
                "extent": {"status": "protected", "scopes": scopes,
                    "key": {"head": head, "trunk": trunk, "working_tree": {"tracked_paths": [], "untracked_paths": []}}},
            });
            events.push(event(observed, events.len() + 1)?);
        }
        Ok(RetainedReservationSet::replay(&events)?)
    }

    /// Make one branch for each kind of holder. The acting branch contains `contained`.
    fn drift_repository() -> TempDir {
        cargo_berth_test_support::copy_git_repository_seed("drift-holder-containment", |root| {
            let git = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
                let output = cargo_berth_test_support::fixture_git_command()
                    .arg("-C")
                    .arg(root)
                    .args(args)
                    .bounded_output()?;
                if !output.status.success() {
                    return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
                }
                Ok(())
            };
            git(&["init", "--quiet", "--initial-branch", "main"])?;
            git(&["config", "user.name", "Test"])?;
            git(&["config", "user.email", "test@example.com"])?;
            for folder in ["src", "docs", "area"] {
                fs::create_dir_all(root.join(folder))?;
            }
            fs::write(root.join("docs/old.md"), "one\ntwo\nthree\nfour\n")?;
            git(&["add", "."])?;
            git(&["commit", "--quiet", "-m", "base"])?;
            for (branch, base, path) in [
                ("renamed", "main", None),
                ("folder", "main", Some("area/inside.rs")),
                ("added", "main", Some("src/added.rs")),
                ("contained", "main", Some("src/contained.rs")),
                ("unrelated", "main", Some("src/unrelated.rs")),
                ("acting", "contained", Some("src/acting.rs")),
            ] {
                git(&["checkout", "--quiet", "-b", branch, base])?;
                if let Some(path) = path {
                    fs::create_dir_all(root.join(path).parent().ok_or("the folder of the file")?)?;
                    fs::write(root.join(path), branch)?;
                } else {
                    git(&["mv", "docs/old.md", "docs/new.md"])?;
                }
                git(&["add", "."])?;
                git(&["commit", "--quiet", "-m", branch])?;
            }
            fs::create_dir_all(root.join(".claude/config"))?;
            fs::write(root.join(".claude/config/berth.toml"), "trunk = \"main\"\n")?;
            Ok::<(), Box<dyn std::error::Error>>(())
        })
    }

    /// One holder of each kind, and the reservation of the acting worktree.
    fn drift_holders(acting: WorktreeId) -> [BranchHolder; 6] {
        let file = |path: &str| serde_json::json!([{"path": path, "kind": "file"}]);
        [
            (
                "renamed",
                file("docs/old.md"),
                vec!["docs/new.md", "docs/old.md"],
            ),
            ("added", file("src/added.rs"), vec!["src/added.rs"]),
            (
                "contained",
                file("src/contained.rs"),
                vec!["src/contained.rs"],
            ),
            (
                "unrelated",
                file("src/unrelated.rs"),
                vec!["src/unrelated.rs"],
            ),
            (
                "folder",
                serde_json::json!([{"path": "area", "kind": "tree"}]),
                Vec::new(),
            ),
            ("acting", file("src/acting.rs"), Vec::new()),
        ]
        .map(|(branch, claimed, derived)| BranchHolder {
            branch,
            worktree: if branch == "acting" {
                acting
            } else {
                WorktreeId::new()
            },
            claimed,
            derived,
        })
    }

    /// The holders that each consumer of a drift comparison finds for the changed files.
    #[derive(Debug, PartialEq)]
    struct DriftAnswers {
        edit:          Vec<(ReservationId, ReservationScopeSet)>,
        foreign_files: Vec<Vec<ReservationId>>,
        drift:         Vec<Vec<ReservationId>>,
        widen:         Result<ConflictAuthorization, Vec<ReservationId>>,
    }

    impl DriftAnswers {
        fn read(
            reservations: &RetainedReservationSet,
            containment: ActingHeadContainment,
            authorization: ResolvedEditAuthorization,
            requested: &ReservationScopeSet,
        ) -> Result<Self, Box<dyn std::error::Error>> {
            let foreign_files = holders_by_file(
                &reservations
                    .foreign_file_probe(authorization, &containment, PathCase::Sensitive)
                    .map_err(|_| "a complete comparison")?,
                requested,
            )?;
            let reservations = reservations
                .clone()
                .with_acting_head_containment(containment);
            let subject = reservations
                .iter()
                .find(|reservation| reservation.actor().worktree == authorization.worktree_id)
                .ok_or("the reservation of the acting worktree")?;
            let ids = |conflicts: Vec<ReservationConflict>| {
                conflicts
                    .into_iter()
                    .map(|conflict| conflict.reservation_id)
                    .collect()
            };
            let added = ReservationScopeAdditionSet::try_from(requested.as_slice().to_vec())?;
            Ok(Self {
                edit: reservations
                    .conflicts_for_edit(requested, authorization, PathCase::Sensitive)
                    .into_iter()
                    .map(|conflict| (conflict.reservation_id, conflict.overlapping_scopes))
                    .collect(),
                foreign_files,
                drift: holders_by_file(
                    &reservations.drift_coverage_probe(
                        subject.actor().worktree,
                        subject.actor().run,
                        PathCase::Sensitive,
                    ),
                    requested,
                )?,
                widen: match reservations.bind_widened_scopes(subject, &added, PathCase::Sensitive)
                {
                    WidenScopeBinding::Authorized(authorization) => Ok(authorization),
                    WidenScopeBinding::Blocked(conflicts) => Err(ids(conflicts)),
                },
            })
        }
    }

    /// The foreign holders of each requested file, in the order of the files.
    fn holders_by_file(
        probe: &DriftCoverageProbe<'_>,
        requested: &ReservationScopeSet,
    ) -> Result<Vec<Vec<ReservationId>>, Box<dyn std::error::Error>> {
        requested
            .as_slice()
            .iter()
            .map(|scope| {
                let file = ReservationScopeSet::try_from(vec![scope.clone()])?;
                Ok(match probe.coverage(&file) {
                    DriftBlockingCoverage::Foreign(conflicts) => conflicts
                        .into_iter()
                        .map(|conflict| conflict.reservation_id)
                        .collect(),
                    DriftBlockingCoverage::NoForeignStanding | DriftBlockingCoverage::Unclaimed => {
                        Vec::new()
                    },
                })
            })
            .collect()
    }

    /// Git cannot read the commit of a holder that protects no changed file.
    #[test]
    fn a_failed_comparison_of_an_unrelated_holder_keeps_the_foreign_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = drift_repository();
        let repository = RepositorySnapshot::discover(root.path())?;
        let trunk = repository.object_reader().commit("main")?;
        let unrelated = repository.object_reader().commit("unrelated")?.to_string();
        let acting = WorktreeId::new();
        let reservations = replay_holders(&repository, &trunk, &drift_holders(acting))?;
        let authorization = ResolvedEditAuthorization::for_edit_authorization(
            acting,
            EditAuthorization::Unidentified,
        );
        let (folder, object) = unrelated.split_at(2);
        fs::remove_file(root.path().join(".git/objects").join(folder).join(object))?;

        let changed = ["docs/new.md".parse()?];
        let limited = ActingHeadContainment::observe_for_drift(
            &reservations,
            &RepositorySnapshot::discover(root.path())?,
            authorization,
            &changed,
            PathCase::Sensitive,
        );
        assert_eq!(limited.evidence(), ContainmentEvidence::Complete);
        let requested = DeclaredReservationScopeSet::from_file_paths(changed.to_vec())
            .map_err(|_| "one changed file")?
            .into_exact_file_antichain(PathCase::Sensitive);
        let answers = DriftAnswers::read(&reservations, limited, authorization, &requested)?;
        assert_eq!(answers.foreign_files.concat().len(), 1);

        let all = ActingHeadContainment::observe_for_actor_holders(
            &reservations,
            &RepositorySnapshot::discover(root.path())?,
            authorization,
            &HolderSelection::all(&reservations.iter().collect::<Vec<_>>()),
        );
        assert_eq!(all.evidence(), ContainmentEvidence::Incomplete);
        assert!(
            reservations
                .foreign_file_probe(authorization, &all, PathCase::Sensitive)
                .is_err()
        );
        Ok(())
    }

    /// Compare each answer of a drift check with the answer that reads every holder.
    #[test]
    fn drift_with_only_overlapping_holders_gives_the_answers_of_all_holders()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = drift_repository();
        let repository = RepositorySnapshot::discover(root.path())?;
        let trunk = repository.object_reader().commit("main")?;
        let acting = WorktreeId::new();
        let reservations = replay_holders(&repository, &trunk, &drift_holders(acting))?;
        let authorization = ResolvedEditAuthorization::for_edit_authorization(
            acting,
            EditAuthorization::Unidentified,
        );
        for (changed, held, compared) in [
            (vec!["docs/old.md"], 1, 1),
            (vec!["docs/new.md"], 1, 1),
            (vec!["src/added.rs"], 1, 1),
            (vec!["src/contained.rs"], 0, 1),
            // A claimed folder without a merge extent has no head to compare.
            (vec!["area/inside.rs"], 1, 0),
            (vec!["area/deep/new.rs"], 1, 0),
            (vec!["src/free.rs", "area.rs"], 0, 0),
            (
                vec![
                    "docs/new.md",
                    "area/new.rs",
                    "src/contained.rs",
                    "src/free.rs",
                ],
                2,
                2,
            ),
        ] {
            let changed = changed
                .into_iter()
                .map(str::parse)
                .collect::<Result<Vec<ReservationScopePath>, _>>()?;
            let snapshot = RepositorySnapshot::discover(root.path())?;
            let limited = ActingHeadContainment::observe_for_drift(
                &reservations,
                &snapshot,
                authorization,
                &changed,
                PathCase::Sensitive,
            );
            assert_eq!(limited.holder_heads.len(), compared, "{changed:?}");
            let all = ActingHeadContainment::observe_for_actor_holders(
                &reservations,
                &RepositorySnapshot::discover(root.path())?,
                authorization,
                &HolderSelection::all(&reservations.iter().collect::<Vec<_>>()),
            );
            assert_eq!(all.holder_heads.len(), 4);
            let requested = DeclaredReservationScopeSet::from_file_paths(changed.clone())
                .map_err(|_| "at least one changed file")?
                .into_exact_file_antichain(PathCase::Sensitive);
            let answers = DriftAnswers::read(&reservations, limited, authorization, &requested)?;
            assert_eq!(
                answers,
                DriftAnswers::read(&reservations, all, authorization, &requested)?,
                "{changed:?}"
            );
            assert_eq!(answers.edit.len(), held, "{changed:?}");
            assert_eq!(answers.widen.is_err(), held > 0, "{changed:?}");
        }
        Ok(())
    }

    #[test]
    fn changed_files_overlap_as_the_scopes_do() -> Result<(), Box<dyn std::error::Error>> {
        let changed = ["Src/Main.rs", "docs/a/b.md"]
            .into_iter()
            .map(str::parse)
            .collect::<Result<Vec<ReservationScopePath>, _>>()?;
        for path_case in [PathCase::Sensitive, PathCase::Insensitive] {
            let index = ChangedFiles::new(&changed, path_case);
            for path in [
                "src",
                "Src",
                "src/main.rs",
                "Src/Main.rs",
                "docs/a",
                "docs/a/b.md",
                "doc",
            ] {
                for kind in [ScopeKind::File, ScopeKind::Tree] {
                    let held = ReservationScope {
                        path: path.parse()?,
                        kind,
                    };
                    let expected = changed.iter().any(|file| {
                        held.overlaps(
                            &ReservationScope {
                                path: file.clone(),
                                kind: ScopeKind::File,
                            },
                            path_case,
                        )
                    });
                    assert_eq!(index.overlap(&held, path_case), expected, "{path} {kind:?}");
                }
            }
        }
        Ok(())
    }

    fn requested_scopes(path: &str) -> Result<ReservationScopeSet, Box<dyn std::error::Error>> {
        Ok(ReservationScopeSet::try_from(vec![ReservationScope {
            path: path.parse()?,
            kind: ScopeKind::File,
        }])?)
    }

    #[test]
    fn disjoint_check_does_not_compute_foreign_head_containment()
    -> Result<(), Box<dyn std::error::Error>> {
        let (root, reservations, authorization) = containment_fixture(HolderLayout::Independent)?;
        let repository = RepositorySnapshot::discover(root.path())?;
        let requested = requested_scopes("src/disjoint.rs")?;
        let containment = ActingHeadContainment::observe_for_edit(
            &reservations,
            &repository,
            authorization,
            &requested,
            PathCase::Sensitive,
        );
        assert_eq!(containment.holder_heads, Vec::new());
        let narrowed = reservations
            .clone()
            .with_acting_head_containment(containment);
        assert_eq!(
            narrowed
                .conflicts_for_edit(&requested, authorization, PathCase::Sensitive)
                .len(),
            0
        );
        let mut process_starts = 0;
        for holder in reservations.iter() {
            let MergeExtent::Protected { key, .. } = holder.merge_extent() else {
                return Err("protected fixture".into());
            };
            // A new pair can reuse an existing process; inspect the pair cache separately.
            let queries = u64::from(!repository.merge_pair_was_observed(
                root.path(),
                repository.head_object_id()?,
                &key.head,
            )?);
            let (_, starts) = repository.unmerged_branch_paths(
                root.path(),
                repository.head_object_id()?,
                &key.head,
            )?;
            process_starts += starts;
            assert_eq!(
                queries, 1,
                "disjoint check must leave each merge pair unqueried"
            );
        }
        assert_eq!(process_starts, 1, "unqueried pairs share one process");
        Ok(())
    }

    #[test]
    fn overlapping_check_observes_only_the_protecting_holder_and_preserves_refusal()
    -> Result<(), Box<dyn std::error::Error>> {
        let (root, reservations, authorization) = containment_fixture(HolderLayout::Independent)?;
        let repository = RepositorySnapshot::discover(root.path())?;
        let requested = requested_scopes("src/first.rs")?;
        let containment = ActingHeadContainment::observe_for_edit(
            &reservations,
            &repository,
            authorization,
            &requested,
            PathCase::Sensitive,
        );
        assert_eq!(containment.holder_heads.len(), 1);
        let narrowed = reservations
            .clone()
            .with_acting_head_containment(containment);
        let conflicts = narrowed.conflicts_for_edit(&requested, authorization, PathCase::Sensitive);
        assert_eq!(conflicts.len(), 1);
        let target = crate::ledger::IntegrationTarget::from_branch_argument("main")?;
        let full = ActingHeadContainment::observe_at_head(
            &reservations,
            &RepositorySnapshot::discover(root.path())?,
            repository.context(),
            authorization.worktree_id,
            &target,
            &target,
            repository.head_object_id()?,
        );
        let complete = reservations
            .clone()
            .with_acting_head_containment(full)
            .conflicts_for_edit(&requested, authorization, PathCase::Sensitive);
        assert_eq!(conflicts[0].reservation_id, complete[0].reservation_id);
        assert_eq!(
            conflicts[0].overlapping_scopes,
            complete[0].overlapping_scopes
        );
        for (holder, expected_queries) in reservations.iter().zip(0_u64..) {
            let MergeExtent::Protected { key, .. } = holder.merge_extent() else {
                return Err("protected fixture".into());
            };
            // A new pair can reuse an existing process; inspect the pair cache separately.
            let queries = u64::from(!repository.merge_pair_was_observed(
                root.path(),
                repository.head_object_id()?,
                &key.head,
            )?);
            let (_, starts) = repository.unmerged_branch_paths(
                root.path(),
                repository.head_object_id()?,
                &key.head,
            )?;
            assert_eq!(
                starts, 0,
                "the existing merge session serves every follow-up pair"
            );
            assert_eq!(
                queries, expected_queries,
                "only the overlapping holder's merge pair was observed"
            );
        }
        Ok(())
    }

    #[test]
    fn candidate_checkout_keeps_siblings_needed_to_select_the_overlap_representative()
    -> Result<(), Box<dyn std::error::Error>> {
        let (root, reservations, authorization) = containment_fixture(HolderLayout::Siblings)?;
        let repository = RepositorySnapshot::discover(root.path())?;
        // The acting branch contains first. The second target lacks its file.
        let dirty = requested_scopes("src/first.rs")?;
        let holders = reservations.iter().collect::<Vec<_>>();
        let selection = HolderSelection {
            holders: &holders,
            scope:   ComparisonScope::Dirty(&dirty, PathCase::Sensitive),
        };
        let first = repository.object_reader().commit("first")?;
        let second = repository.object_reader().commit("second")?;
        let observed = ActingHeadContainment::observe_holders(
            &selection,
            &repository,
            authorization.worktree_id,
            &IntegrationTarget::from_branch_argument("second")?,
            &IntegrationTarget::from_branch_argument("main")?,
        );
        let contained = observed
            .holder_heads
            .iter()
            .find(|entry| entry.head == first)
            .ok_or("first head")?;
        assert!(contained.committed_paths.is_empty());
        assert!(!repository.merge_pair_was_observed(root.path(), &second, &first)?);

        let requested = requested_scopes("src/second.rs")?;
        let containment = ActingHeadContainment::observe_for_edit(
            &reservations,
            &repository,
            authorization,
            &requested,
            PathCase::Sensitive,
        );
        assert_eq!(containment.holder_heads.len(), 2);
        let expected = reservations.iter().last().ok_or("second sibling")?.id();
        let narrowed = reservations.with_acting_head_containment(containment);
        let conflicts = narrowed.conflicts_for_edit(&requested, authorization, PathCase::Sensitive);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(
            conflicts[0].reservation_id, expected,
            "the already-contained sibling cannot represent this overlap"
        );
        Ok(())
    }

    #[test]
    fn cross_target_committed_work_requires_a_remainder_from_the_acting_target()
    -> Result<(), Box<dyn std::error::Error>> {
        let path: ReservationScopePath = "Cargo.toml".parse()?;
        let cover_holder_head_remainder = HolderHeadRemainder {
            head:            "1111111111111111111111111111111111111111".parse::<GitObjectId>()?,
            committed_paths: paths(&["Cargo.toml"])?,
            outside_target:  CrossTargetRemainder::Paths(HashSet::new()),
        };
        assert!(!committed_path_remains(
            &cover_holder_head_remainder,
            &path,
            HolderTargetRelation::OtherTarget
        ));
        assert!(committed_path_remains(
            &cover_holder_head_remainder,
            &path,
            HolderTargetRelation::SameTarget
        ));
        let sibling_holder_head_remainder = HolderHeadRemainder {
            outside_target: CrossTargetRemainder::Paths(paths(&["Cargo.toml"])?),
            ..cover_holder_head_remainder
        };
        assert!(committed_path_remains(
            &sibling_holder_head_remainder,
            &path,
            HolderTargetRelation::OtherTarget
        ));
        for remainder in [
            CrossTargetRemainder::NotApplicable,
            CrossTargetRemainder::Unavailable,
        ] {
            let unfiltered_holder_head_remainder = HolderHeadRemainder {
                outside_target: remainder,
                ..sibling_holder_head_remainder.clone()
            };
            assert!(committed_path_remains(
                &unfiltered_holder_head_remainder,
                &path,
                HolderTargetRelation::OtherTarget
            ));
        }
        Ok(())
    }

    #[test]
    fn legacy_holder_uses_repository_trunk_for_cross_target_containment()
    -> Result<(), Box<dyn std::error::Error>> {
        let repository_trunk = IntegrationTarget::from_branch_argument("main")?;
        let acting_target = IntegrationTarget::from_branch_argument("integration")?;
        let path: ReservationScopePath = "integration.txt".parse()?;
        let holder_head_remainder = HolderHeadRemainder {
            head:            "1111111111111111111111111111111111111111".parse()?,
            committed_paths: paths(&["integration.txt"])?,
            outside_target:  CrossTargetRemainder::Paths(HashSet::new()),
        };
        let holder_target = RecordedTarget::Unrecorded.or_trunk(&repository_trunk);
        assert_ne!(holder_target, &acting_target);
        assert!(!committed_path_remains(
            &holder_head_remainder,
            &path,
            if holder_target == &acting_target {
                HolderTargetRelation::SameTarget
            } else {
                HolderTargetRelation::OtherTarget
            }
        ));
        assert!(committed_path_remains(
            &holder_head_remainder,
            &path,
            if holder_target == &repository_trunk {
                HolderTargetRelation::SameTarget
            } else {
                HolderTargetRelation::OtherTarget
            }
        ));
        Ok(())
    }

    #[test]
    fn unreadable_target_ref_is_unavailable_but_absent_ref_uses_trunk()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempdir()?;
        fs::write(
            directory.path().join("config"),
            "[branch \"acting\"]\n cargoBerthTarget = integration\n",
        )?;
        let repository_trunk = IntegrationTarget::from_branch_argument("main")?;
        let head = "ref: refs/heads/acting\n";
        assert_eq!(
            automatically_selected_target(directory.path(), head, &repository_trunk),
            ContainmentTarget::Known {
                acting:           repository_trunk.clone(),
                repository_trunk: repository_trunk.clone(),
            }
        );
        fs::create_dir_all(directory.path().join("refs/heads/integration"))?;
        assert_eq!(
            automatically_selected_target(directory.path(), head, &repository_trunk),
            ContainmentTarget::Unavailable
        );
        Ok(())
    }
}
