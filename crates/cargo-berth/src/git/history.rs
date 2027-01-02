//! Read parent links and compare tree entries without a Git process.

use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use gix::ObjectId;
use gix::Repository;
use gix::Tree;
use gix::object::tree::EntryMode;

use super::constants::GIT_REV_LIST_COMMAND;
use super::constants::REWRITE_OBJECT_CACHE_BYTES;
use super::error::GitError;
use super::error::GitOutputSource;
use super::merge_base::SharedHistory;
use super::object::CommitObjectResolution;
use super::reachability::FirstParentChain;
use super::read;
use super::read::CommitRepositoryReader;
use super::read::GitReadRequirement;
use super::read::RepositoryRead;
use crate::ids::CommitterTime;
use crate::ids::GitObjectId;
use crate::ids::ReservationId;
use crate::ids::ReservationScopePath;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

/// Each commit's parents, for every commit reachable from the walked tips.
pub(super) type ParentLinks = HashMap<GitObjectId, Vec<GitObjectId>>;

/// A resolved tip and all of its reachable parent links.
pub(super) struct CommitHistory {
    pub(super) target:  GitObjectId,
    pub(super) parents: ParentLinks,
}

/// Exact objects and ordinary refs use the same compatibility boundary as other reads.
pub(super) fn read(
    root: &Path,
    expression: &str,
) -> Result<RepositoryRead<CommitHistory>, GitError> {
    read_with(&CommitRepositoryReader::new(root), root, expression)
}

/// Keep the repository that passed the checkout's history checks for the walk.
pub(super) fn read_with(
    reader: &CommitRepositoryReader<'_>,
    root: &Path,
    expression: &str,
) -> Result<RepositoryRead<CommitHistory>, GitError> {
    #[cfg(test)]
    test_work::record(Work::HistoryRead);
    let target = match reader.commit(expression)? {
        RepositoryRead::InProcess(CommitObjectResolution::Resolved(target)) => target,
        RepositoryRead::InProcess(_) => {
            return Ok(RepositoryRead::GitRequired(
                GitReadRequirement::RevisionExpression,
            ));
        },
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    Ok(
        match walk_parents(reader, vec![object_id(root, &target)?])? {
            RepositoryRead::InProcess(parents) => {
                RepositoryRead::InProcess(CommitHistory { target, parents })
            },
            RepositoryRead::GitRequired(reason) => RepositoryRead::GitRequired(reason),
        },
    )
}

/// Read the parent links reachable from exact commit tips. A missing tip is skipped, as
/// `rev-list --ignore-missing` skips it.
pub(super) fn read_tips(
    root: &Path,
    tips: &[&GitObjectId],
) -> Result<RepositoryRead<ParentLinks>, GitError> {
    #[cfg(test)]
    test_work::record(Work::HistoryRead);
    let reader = CommitRepositoryReader::new(root);
    let mut object_ids = Vec::with_capacity(tips.len());
    for tip in tips {
        match reader.commit(&tip.to_string())? {
            RepositoryRead::InProcess(CommitObjectResolution::Resolved(commit)) => {
                object_ids.push(object_id(root, &commit)?);
            },
            RepositoryRead::InProcess(CommitObjectResolution::Missing) => {},
            // Git reports a tip that names no commit; keep its error.
            RepositoryRead::InProcess(
                CommitObjectResolution::Ambiguous | CommitObjectResolution::WrongType { .. },
            ) => {
                return Ok(RepositoryRead::GitRequired(
                    GitReadRequirement::RevisionExpression,
                ));
            },
            RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
        }
    }
    walk_parents(&reader, object_ids)
}

fn object_id(root: &Path, commit: &GitObjectId) -> Result<ObjectId, GitError> {
    ObjectId::from_hex(commit.to_string().as_bytes())
        .map_err(|error| read::failure(root, "read history object id", error))
}

pub(super) fn history_repository<'a>(
    reader: &'a CommitRepositoryReader<'_>,
) -> Result<RepositoryRead<&'a Repository>, GitError> {
    let repository = match reader.repository()? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(*reason)),
    };
    if let RepositoryRead::GitRequired(reason) = read::history_overrides(repository)? {
        return Ok(RepositoryRead::GitRequired(reason));
    }
    Ok(RepositoryRead::InProcess(repository))
}

/// Read the fields that the merge comparison normally supplies.
pub(crate) fn merge_details(
    root: &Path,
    head: &GitObjectId,
) -> Result<(CommitterTime, String), GitError> {
    let reader = CommitRepositoryReader::new(root);
    let RepositoryRead::InProcess(repository) = history_repository(&reader)? else {
        return Err(read::failure(root, "read merge details", "Git required"));
    };
    let commit = repository
        .find_commit(object_id(root, head)?)
        .map_err(|error| read::failure(root, "read merge commit", error))?;
    let time = commit
        .time()
        .map_err(|error| read::failure(root, "read merge time", error))?;
    let committed_at = time
        .seconds
        .to_string()
        .parse()
        .map_err(|error| read::failure(root, "parse merge time", error))?;
    let message = commit
        .message()
        .map_err(|error| read::failure(root, "read merge subject", error))?;
    Ok((committed_at, message.summary().to_string()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TreeEntryVersion {
    Absent,
    Present(ObjectId, EntryMode),
}

fn tree_entry_version(
    tree: &Tree<'_>,
    path: &ReservationScopePath,
) -> gix::Result<TreeEntryVersion> {
    tree.lookup_entry_by_path(path.as_str()).map(|file| {
        file.map_or(TreeEntryVersion::Absent, |file| {
            TreeEntryVersion::Present(file.object_id(), file.mode())
        })
    })
}

fn commit_tree<'repo>(
    repository: &'repo Repository,
    root: &Path,
    id: &GitObjectId,
) -> Option<Tree<'repo>> {
    repository
        .find_commit(object_id(root, id).ok()?)
        .ok()?
        .tree()
        .ok()
}

/// One lazy repository reader for all holders in a saved work check.
pub(crate) struct WarningHistory<'root> {
    root:   &'root Path,
    reader: CommitRepositoryReader<'root>,
}

impl<'root> WarningHistory<'root> {
    pub(crate) const fn new(root: &'root Path) -> Self {
        Self {
            root,
            reader: CommitRepositoryReader::new(root),
        }
    }

    /// Only a path of parent links proves that HEAD contains the target.
    /// A missing graph costs a longer walk. Commit dates cannot bound the walk.
    pub(crate) fn contains(&self, head: &GitObjectId, target: &GitObjectId) -> bool {
        #[cfg(test)]
        test_work::record(Work::HistoryRead);
        let Ok(RepositoryRead::InProcess(repository)) = history_repository(&self.reader) else {
            return false;
        };
        let (Ok(tip), Ok(goal)) = (object_id(self.root, head), object_id(self.root, target)) else {
            return false;
        };
        let graph = repository.commit_graph_if_enabled().ok().flatten();
        let minimum = graph
            .as_ref()
            .and_then(|index| index.commit_by_id(goal))
            .map(|commit| commit.generation());
        let Ok(walk) = repository
            .rev_walk([tip])
            .use_commit_graph(graph.is_some())
            .selected(move |id| {
                minimum.is_none_or(|limit| {
                    graph
                        .as_ref()
                        .and_then(|index| index.commit_by_id(id))
                        .is_none_or(|commit| commit.generation() >= limit)
                })
            })
        else {
            return false;
        };
        for entry in walk {
            let Ok(commit) = entry else { return false };
            if commit.id == goal {
                return true;
            }
        }
        false
    }

    /// Remove a file only when both commits have the same object ID and mode at that path.
    /// A rename on main or a damaged tree can make the path appear absent in both commits.
    pub(crate) fn retain_changes_since_start(
        &self,
        start: &GitObjectId,
        target: &GitObjectId,
        files: &mut Vec<ReservationScopePath>,
    ) {
        if files.is_empty() {
            return;
        }
        let root = self.root;
        let Ok(RepositoryRead::InProcess(repository)) = history_repository(&self.reader) else {
            return;
        };
        let Some(first) = commit_tree(repository, root, start) else {
            return;
        };
        if start == target {
            files.retain(|path| {
                !matches!(
                    tree_entry_version(&first, path),
                    Ok(TreeEntryVersion::Present(..))
                )
            });
            return;
        }
        let Some(last) = commit_tree(repository, root, target) else {
            return;
        };
        files.retain(|path| {
            !matches!(
                (tree_entry_version(&first, path), tree_entry_version(&last, path)),
                (Ok(before @ TreeEntryVersion::Present(..)), Ok(after)) if before == after
            )
        });
    }
}

/// `matching_holder_paths` uses the `ReservationId` and the tip as its key.
/// Reservations at the same tip can have different phase starts and first-parent chains.
pub(crate) struct HolderTipPaths<'a> {
    pub(crate) chain: &'a FirstParentChain,
    pub(crate) paths: HashSet<&'a ReservationScopePath>,
}

/// `HolderAuthorship::received_from` checks the commits first.
/// Compare the entry at `head` with the entry at the unique merge base on `HolderTipPaths::chain`.
pub(crate) fn matching_holder_paths<'a>(
    root: &Path,
    head: &GitObjectId,
    paths_by_tip: HashMap<(ReservationId, &'a GitObjectId), HolderTipPaths<'a>>,
) -> HashSet<(ReservationId, &'a GitObjectId, &'a ReservationScopePath)> {
    let mut matching = HashSet::new();
    if paths_by_tip.is_empty() {
        return matching;
    }
    let reader = CommitRepositoryReader::new(root);
    let Ok(RepositoryRead::InProcess(repository)) = history_repository(&reader) else {
        return matching;
    };
    let Ok(head) = object_id(root, head) else {
        return matching;
    };
    let tree = |id| repository.find_commit(id).and_then(|commit| commit.tree());
    let Ok(head_tree) = tree(head) else {
        return matching;
    };
    let mut shared_history = SharedHistory::default();
    for ((holder, tip), HolderTipPaths { chain, paths }) in paths_by_tip {
        if let Ok(id) = object_id(root, tip)
            && let Ok(base) = shared_history.unique_merge_base(repository, head, id)
            && let Ok(commit) = base.to_string().parse::<GitObjectId>()
            && chain.contains(&commit)
            && let Ok(base_tree) = tree(base)
        {
            for path in paths {
                if let Ok(version) = tree_entry_version(&head_tree, path)
                    && tree_entry_version(&base_tree, path).is_ok_and(|entry| entry == version)
                {
                    matching.insert((holder, tip, path));
                }
            }
        }
    }
    matching
}

/// A missing entry agrees only with two other missing entries. A read error proves nothing.
pub(crate) fn kept_holder_paths(
    root: &Path,
    head: &GitObjectId,
    first: &GitObjectId,
    paths: &[ReservationScopePath],
    tips: &[(ReservationId, &GitObjectId)],
) -> HashMap<ReservationId, HashSet<ReservationScopePath>> {
    let mut kept = HashMap::new();
    let reader = CommitRepositoryReader::new(root);
    let Ok(RepositoryRead::InProcess(repository)) = history_repository(&reader) else {
        return kept;
    };
    let tree = |id| commit_tree(repository, root, id);
    let (Some(merge), Some(parent)) = (tree(head), tree(first)) else {
        return kept;
    };
    let unchanged = paths
        .iter()
        .filter_map(|path| {
            let version = tree_entry_version(&merge, path).ok()?;
            (tree_entry_version(&parent, path).ok()? == version).then_some((path, version))
        })
        .collect::<Vec<_>>();
    if unchanged.is_empty() {
        return kept;
    }
    for &(holder, tip) in tips {
        let Some(holder_tree) = tree(tip) else {
            continue;
        };
        for &(path, version) in &unchanged {
            if tree_entry_version(&holder_tree, path).is_ok_and(|current| current == version) {
                kept.entry(holder).or_default().insert(path.clone());
            }
        }
    }
    kept
}

fn parents_can_differ_from_git(repository: &Repository) -> bool {
    // history_repository checks shallow roots and local grafts. Delegate other parent
    // overrides to Git before the walk. Diff order and object directories alone are safe.
    read::check_history_settings(repository).is_err()
        && (repository
            .objects
            .store_ref()
            .replacements()
            .next()
            .is_some()
            || repository.namespace().is_some()
            || ["GIT_GRAFT_FILE", "GIT_SHALLOW_FILE", "GIT_NAMESPACE"]
                .iter()
                .any(|key| std::env::var_os(key).is_some())
            || !repository
                .shallow_file()
                .is_ok_and(|path| path == repository.common_dir().join("shallow")))
}

fn walk_parents(
    reader: &CommitRepositoryReader<'_>,
    object_ids: Vec<ObjectId>,
) -> Result<RepositoryRead<ParentLinks>, GitError> {
    let repository = match history_repository(reader)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    if parents_can_differ_from_git(repository) {
        return Ok(RepositoryRead::GitRequired(
            GitReadRequirement::HistoryOverrides,
        ));
    }
    let walk = repository
        .rev_walk(object_ids)
        .all()
        .map_err(|error| read::failure(repository.git_dir(), "prepare history walk", error))?;
    let mut parents = HashMap::new();
    let source = GitOutputSource::InProcess(GIT_REV_LIST_COMMAND, repository.git_dir());
    for commit in walk {
        let commit = commit
            .map_err(|error| read::failure(repository.git_dir(), "read history parents", error))?;
        #[cfg(test)]
        if commit.generation.is_none() {
            test_work::record(Work::HistoryObjectDecode);
        }
        let id = source.object_id(&commit.id.to_string())?;
        let links = commit
            .parent_ids
            .iter()
            .map(|id| source.object_id(&id.to_string()))
            .collect::<Result<Vec<GitObjectId>, _>>()?;
        parents.insert(id, links);
    }
    Ok(RepositoryRead::InProcess(parents))
}

/// `RewriteJudgmentHistory::read` supplies one checkpoint tip per phase.
/// `RewritePhase::read_all` supplies the unread tips of each phase.
pub(super) struct PhaseTips<'a> {
    pub(super) start: &'a GitObjectId,
    pub(super) tips:  &'a [&'a GitObjectId],
}

/// An empty range rules out a match. Missing history cannot rule one out.
pub(crate) enum RewritePhaseRange {
    Known(HashSet<GitObjectId>),
    Unavailable,
}

enum PhaseEndpoint {
    Resolved(ObjectId),
    Missing,
    Unreadable,
    GitRequired(GitReadRequirement),
}

fn phase_endpoint(
    root: &Path,
    reader: &CommitRepositoryReader<'_>,
    endpoint: &GitObjectId,
) -> Result<PhaseEndpoint, GitError> {
    Ok(match reader.commit(&endpoint.to_string()) {
        Ok(RepositoryRead::InProcess(CommitObjectResolution::Resolved(commit))) => {
            PhaseEndpoint::Resolved(object_id(root, &commit)?)
        },
        Ok(RepositoryRead::InProcess(CommitObjectResolution::Missing)) => PhaseEndpoint::Missing,
        Ok(RepositoryRead::InProcess(_)) => {
            PhaseEndpoint::GitRequired(GitReadRequirement::RevisionExpression)
        },
        Ok(RepositoryRead::GitRequired(reason)) => PhaseEndpoint::GitRequired(reason),
        Err(_) => PhaseEndpoint::Unreadable,
    })
}

/// Accept a chain only when the oldest commit has the phase start as its first parent.
pub(super) fn holder_chains(
    root: &Path,
    missing: &[(usize, &GitObjectId, &GitObjectId)],
    chains: &mut [FirstParentChain],
) -> Result<RepositoryRead<()>, GitError> {
    #[cfg(test)]
    test_work::record(Work::HistoryRead);
    let reader = CommitRepositoryReader::new(root);
    let repository = match history_repository(&reader)? {
        RepositoryRead::InProcess(repository) => repository,
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    let source = GitOutputSource::InProcess(GIT_REV_LIST_COMMAND, root);
    for &(index, start, tip) in missing {
        let start = match phase_endpoint(root, &reader, start)? {
            PhaseEndpoint::Resolved(start) => start,
            PhaseEndpoint::Missing | PhaseEndpoint::Unreadable => continue,
            PhaseEndpoint::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
        };
        let Ok(walk) = repository
            .rev_walk([object_id(root, tip)?])
            .first_parent_only()
            .with_hidden([start])
            .all()
        else {
            continue;
        };
        let mut commits = HashSet::new();
        for entry in walk {
            let Ok(commit) = entry else {
                break;
            };
            #[cfg(test)]
            if commit.generation.is_none() {
                test_work::record(Work::HistoryObjectDecode);
            }
            commits.insert(source.object_id(&commit.id.to_string())?);
            if commit.parent_ids.first() == Some(&start) {
                chains[index] = FirstParentChain::Known(commits);
                break;
            }
        }
    }
    Ok(RepositoryRead::InProcess(()))
}

/// Open the repository once. Hide the start and its ancestors in each phase walk.
///
/// If a parent is not older than its child, gix can include commits that the start reaches.
/// If Git lost an ancestor of the start, a merge from below the gap can also include old history.
/// `PendingRewrite::candidate` then asks Git for the exact range.
/// Extra commits from `RewritePhase::read_all` can cause extra refs. No commit loses its ref.
pub(super) fn rewrite_ranges(
    root: &Path,
    phases: &[PhaseTips<'_>],
) -> Result<RepositoryRead<Vec<RewritePhaseRange>>, GitError> {
    #[cfg(test)]
    test_work::record(Work::HistoryRead);
    let reader = CommitRepositoryReader::new(root);
    let mut repository = match history_repository(&reader)? {
        RepositoryRead::InProcess(repository) => repository.clone(),
        RepositoryRead::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
    };
    repository.object_cache_size_if_unset(REWRITE_OBJECT_CACHE_BYTES);
    // gix takes ownership of each graph. Only reopen it if the repository has one.
    let mut graph = repository.commit_graph_if_enabled().ok().flatten();
    let has_graph = graph.is_some();
    let source = GitOutputSource::InProcess(GIT_REV_LIST_COMMAND, root);
    let mut ranges = Vec::with_capacity(phases.len());
    'phase: for phase in phases {
        let start = match phase_endpoint(root, &reader, phase.start)? {
            PhaseEndpoint::Resolved(start) => start,
            PhaseEndpoint::Missing | PhaseEndpoint::Unreadable => {
                ranges.push(RewritePhaseRange::Unavailable);
                continue;
            },
            PhaseEndpoint::GitRequired(reason) => return Ok(RepositoryRead::GitRequired(reason)),
        };
        let mut tips = Vec::with_capacity(phase.tips.len());
        for tip in phase.tips {
            match phase_endpoint(root, &reader, tip)? {
                PhaseEndpoint::Resolved(tip) => tips.push(tip),
                PhaseEndpoint::Missing => {},
                PhaseEndpoint::Unreadable => {
                    ranges.push(RewritePhaseRange::Unavailable);
                    continue 'phase;
                },
                PhaseEndpoint::GitRequired(reason) => {
                    return Ok(RepositoryRead::GitRequired(reason));
                },
            }
        }
        if tips.is_empty() {
            ranges.push(RewritePhaseRange::Unavailable);
            continue;
        }
        let walk = repository
            .rev_walk(tips)
            .with_hidden([start])
            .use_commit_graph(has_graph && graph.is_none())
            .with_commit_graph(graph.take())
            .all();
        let commits = walk
            .map_err(|error| read::failure(root, "prepare phase walk", error))
            .and_then(|walk| {
                walk.map(|commit| {
                    let commit =
                        commit.map_err(|error| read::failure(root, "read phase", error))?;
                    #[cfg(test)]
                    if commit.generation.is_none() {
                        test_work::record(Work::HistoryObjectDecode);
                    }
                    source.object_id(&commit.id.to_string())
                })
                .collect()
            });
        ranges.push(commits.map_or(RewritePhaseRange::Unavailable, RewritePhaseRange::Known));
    }
    Ok(RepositoryRead::InProcess(ranges))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;

    use tempfile::tempdir;

    use super::ParentLinks;
    use super::PhaseTips;
    use super::RewritePhaseRange;
    use super::WarningHistory;
    use super::read;
    use super::read_tips;
    use super::rewrite_ranges;
    use crate::git::FirstParentChain;
    use crate::git::PhaseStartTargetFirstParentHistories;
    use crate::git::command;
    use crate::git::fixture;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::HistoryCommit;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::git::read::GitReadRequirement;
    use crate::git::read::RepositoryRead;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationScopePath;
    use crate::test_work::WorkCounter;

    #[test]
    fn only_equal_present_entries_leave_the_warning_list() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let start = &fixture.phase_start_head;
        fixture.write("other.rs", "other change")?;
        let moved = fixture.commit("move target")?;
        let absent = "src/new.rs".parse::<ReservationScopePath>()?;
        for target in [start, &moved] {
            let mut files = vec![PRIMARY_PATH.parse()?, absent.clone()];
            WarningHistory::new(fixture.root())
                .retain_changes_since_start(start, target, &mut files);
            assert_eq!(files.as_slice(), std::slice::from_ref(&absent));
        }
        Ok(())
    }

    #[test]
    fn an_unreadable_phase_start_keeps_the_warning_file() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let file = PRIMARY_PATH.parse::<ReservationScopePath>()?;
        let mut files = vec![file.clone()];
        WarningHistory::new(fixture.root()).retain_changes_since_start(
            &UNAVAILABLE_OBJECT_ID.parse()?,
            &fixture.phase_start_head,
            &mut files,
        );
        assert_eq!(files, vec![file]);
        Ok(())
    }

    #[test]
    fn history_walk_uses_existing_commit_graph_parent_links() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("second", "second commit\n")?;
        fixture.commit("second")?;
        fixture.git(&["commit-graph", "write", "--reachable"])?;
        let work = crate::test_work::WorkCounter::start();
        let RepositoryRead::InProcess(history) = read(fixture.root(), "HEAD")? else {
            return Err("ordinary commit history should use the in-process walk".into());
        };
        let counts = work.finish();
        assert!(history.parents.len() >= 2);
        assert_eq!(
            counts.history_object_decodes, 0,
            "a stored commit graph already contains every parent link"
        );
        let tips = [&history.target];
        let phase = PhaseTips {
            start: &fixture.phase_start_head,
            tips:  &tips,
        };
        let work = WorkCounter::start();
        let RepositoryRead::InProcess(ranges) = rewrite_ranges(fixture.root(), &[phase])? else {
            return Err("the phase should use the stored commit graph".into());
        };
        assert_eq!(work.finish().history_object_decodes, 0);
        assert!(matches!(
            ranges.as_slice(),
            [RewritePhaseRange::Known(commits)] if commits.contains(&history.target)
        ));
        assert_git_history(&fixture)?;
        Ok(())
    }

    #[test]
    fn rewrite_ranges_match_git_for_overlapping_phases_and_merges() -> FixtureResult {
        // Merge 6 joins two paths from 3. Merges 8 and 9 add work from 1 in both parent orders.
        let history: [HistoryCommit<'_>; 9] = [
            (&[], &[]),
            (&[1], &[]),
            (&[2], &[]),
            (&[3], &[]),
            (&[3], &[]),
            (&[4, 5], &[]),
            (&[1], &[]),
            (&[6, 7], &[]),
            (&[7, 6], &[]),
        ];
        let checkout = tempdir()?;
        let root = checkout.path();
        let commits = fixture::import_commits(root, &history)?;
        let marks: [(usize, usize); 7] = [(3, 3), (3, 4), (3, 6), (3, 8), (3, 9), (3, 2), (2, 6)];
        let tips = marks.map(|(_, tip)| [&commits[tip - 1]]);
        let phases = marks
            .iter()
            .zip(&tips)
            .map(|(&(start, _), tips)| PhaseTips {
                start: &commits[start - 1],
                tips,
            })
            .collect::<Vec<_>>();
        let RepositoryRead::InProcess(ranges) = rewrite_ranges(root, &phases)? else {
            return Err("ordinary phases should need no Git child".into());
        };
        assert_eq!(ranges.len(), phases.len());
        for (phase, range) in phases.iter().zip(ranges) {
            let revision = format!("{}..{}", phase.start, phase.tips[0]);
            let output = command::git_output(root, ["rev-list", &revision])?;
            assert!(output.status.success(), "{output:?}");
            let expected = String::from_utf8(output.stdout)?
                .lines()
                .map(str::parse)
                .collect::<Result<HashSet<GitObjectId>, _>>()?;
            let RewritePhaseRange::Known(actual) = range else {
                return Err(format!("missing range {revision}").into());
            };
            assert_eq!(actual, expected, "{revision}");
        }
        Ok(())
    }

    #[test]
    fn rewrite_ranges_stop_near_the_start_even_after_a_target_merge() -> FixtureResult {
        for depth in [8, 256] {
            let checkout = tempdir()?;
            let root = checkout.path();
            let mut parents = vec![vec![]];
            parents.extend((1..depth).map(|parent| vec![parent]));
            // The target and the phase start share a parent. Only the second tip merges the target.
            parents.extend([
                vec![depth],
                vec![depth + 1],
                vec![depth],
                vec![depth + 2, depth + 3],
            ]);
            let history = parents
                .iter()
                .map(|links| (links.as_slice(), &[][..]))
                .collect::<Vec<HistoryCommit<'_>>>();
            let commits = fixture::import_commits(root, &history)?;

            // gix skips missing ancestors of the hidden start. Damage the oldest commit
            // so a full search for ancestors fails and returns Unavailable.
            let objects = root.join(".git/objects");
            for entry in fs::read_dir(objects.join("pack"))? {
                let pack = entry?.path();
                if pack
                    .extension()
                    .is_some_and(|extension| extension == "pack")
                {
                    let data = fs::read(&pack)?;
                    fs::remove_file(pack.with_extension("idx"))?;
                    fs::remove_file(pack)?;
                    let output = command::git_output_dynamic_with_input(
                        root,
                        &["unpack-objects".to_owned()],
                        &data,
                    )?;
                    assert!(output.status.success(), "{output:?}");
                }
            }
            let old = commits[0].to_string();
            let oldest = objects.join(&old[..2]).join(&old[2..]);
            fs::remove_file(&oldest)?;
            fs::write(oldest, b"damaged commit")?;
            let start = &commits[depth];
            let linear = &commits[depth + 1];
            let target = &commits[depth + 2];
            let merge = &commits[depth + 3];
            let chains = PhaseStartTargetFirstParentHistories::default()
                .holder_first_parent_chains(root, &[(start, merge)]);
            assert!(matches!(
                chains.as_slice(),
                [FirstParentChain::Known(chain)]
                    if *chain == HashSet::from([linear.clone(), merge.clone()])
            ));
            let work = WorkCounter::start();
            let side = PhaseStartTargetFirstParentHistories::default()
                .holder_first_parent_chains(root, &[(target, merge)]);
            let counts = work.finish();
            assert!(matches!(side.as_slice(), [FirstParentChain::Unavailable]));
            // Only the merge, the linear commit and its parent precede the common ancestor.
            assert_eq!(counts.history_object_decodes, 3);
            let phases = [
                PhaseTips {
                    start,
                    tips: &[linear],
                },
                PhaseTips {
                    start,
                    tips: &[merge],
                },
            ];
            let RepositoryRead::InProcess(ranges) = rewrite_ranges(root, &phases)? else {
                return Err("the phase walks should run in the process".into());
            };
            let expected = [
                HashSet::from([linear.clone()]),
                HashSet::from([linear.clone(), target.clone(), merge.clone()]),
            ];
            assert_eq!(ranges.len(), expected.len());
            for (range, expected) in ranges.into_iter().zip(expected) {
                let RewritePhaseRange::Known(actual) = range else {
                    return Err(format!("failed range at depth {depth}").into());
                };
                assert_eq!(actual, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn object_history_preserves_merge_parent_order_and_replacement_links() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["checkout", "-b", "side"])?;
        fixture.write("side", "side\n")?;
        let side = fixture.commit("side")?;
        fixture.git(&["checkout", "main"])?;
        fixture.write("main", "main\n")?;
        fixture.commit("main")?;
        fixture.git(&["merge", "--no-ff", "--quiet", "-m", "merge", "side"])?;
        assert_git_history(&fixture)?;
        // Replacement objects alter ancestry without changing the ref's object ID.
        fixture.git(&["replace", "--graft", "HEAD", &side.to_string()])?;
        assert!(matches!(
            read(fixture.root(), "HEAD")?,
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        ));
        Ok(())
    }

    fn assert_git_history(fixture: &PatchEquivalenceFixture) -> FixtureResult {
        let RepositoryRead::InProcess(history) = read(fixture.root(), "HEAD")? else {
            return Err("ordinary commit history should need no Git child".into());
        };
        let output = command::git_output(fixture.root(), ["rev-list", "--parents", "HEAD"])?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            history.parents,
            parent_links(&String::from_utf8(output.stdout)?)?
        );
        Ok(())
    }

    /// Parse `rev-list --parents` output into each commit's parents.
    fn parent_links(text: &str) -> FixtureResult<ParentLinks> {
        let mut links = ParentLinks::new();
        for line in text.lines() {
            let mut fields = line.split_whitespace();
            let id = fields.next().ok_or("missing history object")?.parse()?;
            let parents = fields.map(str::parse).collect::<Result<Vec<_>, _>>()?;
            links.insert(id, parents);
        }
        Ok(links)
    }

    #[test]
    fn object_history_delegates_shallow_boundaries_and_legacy_grafts() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write("later", "later\n")?;
        let later = fixture.commit("later")?;
        std::fs::write(fixture.root().join(".git/shallow"), format!("{later}\n"))?;
        assert!(matches!(
            read(fixture.root(), "HEAD")?,
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        ));
        std::fs::remove_file(fixture.root().join(".git/shallow"))?;
        std::fs::write(
            fixture.root().join(".git/info/grafts"),
            format!("{later}\n"),
        )?;
        assert!(matches!(
            read(fixture.root(), "HEAD")?,
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        ));
        Ok(())
    }

    #[test]
    fn tip_history_matches_git_and_skips_a_missing_tip() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = fixture.phase_start_head.clone();
        fixture.git(&["checkout", "--quiet", "-b", "side"])?;
        fixture.write("side", "side\n")?;
        let side = fixture.commit("side")?;
        fixture.git(&["checkout", "--quiet", "main"])?;
        fixture.write("main", "main\n")?;
        let main = fixture.commit("main")?;
        let missing = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        let RepositoryRead::InProcess(parents) =
            read_tips(fixture.root(), &[&side, &missing, &main])?
        else {
            return Err("exact commit tips should use the in-process walk".into());
        };
        let arguments = ["rev-list", "--ignore-missing", "--parents", "--stdin"].map(String::from);
        let output = command::git_output_dynamic_with_input(
            fixture.root(),
            &arguments,
            format!("{side}\n{missing}\n{main}\n").as_bytes(),
        )?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(parents, parent_links(&String::from_utf8(output.stdout)?)?);
        assert!(parents.contains_key(&base));

        std::fs::write(fixture.root().join(".git/info/grafts"), format!("{main}\n"))?;
        assert!(matches!(
            read_tips(fixture.root(), &[&main])?,
            RepositoryRead::GitRequired(GitReadRequirement::HistoryOverrides)
        ));
        Ok(())
    }
}
