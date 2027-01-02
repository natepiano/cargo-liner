//! Ancestry and reachability queries over the commit graph.
//!
//! Every question here takes one target commit and a batch of candidate
//! commits, and returns a typed answer for each candidate. The batching matters — a
//! per-candidate query would spend one git invocation per reservation — so the
//! types in this module carry both the classification and the object availability
//! the same batch proved.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt::Write;
use std::io;
use std::io::BufRead;
use std::io::BufReader;
use std::io::ErrorKind;
use std::io::Write as _;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::mpsc;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Instant;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

use super::ancestor_set::AncestorSet;
use super::child;
use super::child::ChildProcess;
use super::command;
use super::command::GitReply;
use super::constants::GIT_ANCESTOR_RANGE_INFIX;
use super::constants::GIT_BRANCHES_ARG;
use super::constants::GIT_COMMAND_DEADLINE;
use super::constants::GIT_DIFF_COMMAND;
use super::constants::GIT_EXCLUDE_REVISION_PREFIX;
use super::constants::GIT_FIRST_PARENT_ARG;
use super::constants::GIT_HEAD_REVISION;
use super::constants::GIT_IGNORE_MISSING_ARG;
use super::constants::GIT_IS_ANCESTOR_ARG;
use super::constants::GIT_LOCAL_BRANCH_REF_PREFIX;
use super::constants::GIT_MAX_COUNT_ARG_PREFIX;
use super::constants::GIT_MERGE_BASE_COMMAND;
use super::constants::GIT_MERGE_TREE_COMMAND;
use super::constants::GIT_MESSAGES_ARG;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NO_MESSAGES_ARG;
use super::constants::GIT_NO_RENAMES_ARG;
use super::constants::GIT_NOT_ANCESTOR_EXIT_CODE;
use super::constants::GIT_NOT_ARG;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_PARENTS_ARG;
use super::constants::GIT_PATHSPEC_SEPARATOR;
use super::constants::GIT_REV_LIST_COMMAND;
use super::constants::GIT_STDIN_ARG;
use super::constants::GIT_WRITE_TREE_ARG;
use super::constants::MAXIMUM_BOUNDARY_COMMITS;
use super::constants::MAXIMUM_JUDGED_MERGES;
use super::constants::PIPE_EOF_DEADLINE;
use super::error::GitError;
use super::error::GitOutputSource;
use super::history;
use super::history::PhaseTips;
use super::history::RewritePhaseRange;
use super::object::CommitAvailability;
use super::object::CommitObjectResolution;
use super::parent_graph::ParentGraph;
use super::patch::HistoricalIntegrationCandidateDiscovery;
use super::patch::ScopedPatchTargetHistory;
use super::read;
use super::read::CommitRepositoryReader;
use super::read::RepositoryRead;
use super::refs::HeadAttachment;
use super::refs::IntegrationProofRef;
use super::refs::LocalTargetUpstream;
use super::snapshot::MergeCommitOrigin;
use super::snapshot::RepositorySnapshot;
use super::timing;
use super::timing::CompleteLogReason;
use super::timing::LogExtent;
use super::timing::LogStarts;
use super::work;
use crate::ids::GitObjectId;
use crate::ids::RecordedAt;
use crate::ids::ReservationScopePath;
#[cfg(test)]
use crate::test_work;
#[cfg(test)]
use crate::test_work::Work;

/// A worktree's live relationship to the configured trunk.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum AheadBehind {
    /// Both histories share ancestry and have these independent commit counts.
    Counts { ahead: u64, behind: u64 },
    /// Both objects resolve, but their histories have no common ancestor.
    Unrelated,
    /// Git or one required object could not produce a trustworthy comparison.
    Unavailable,
}

/// One candidate commit's typed relation to a resolved target commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CommitCandidateReachability {
    /// The candidate is an ancestor of the target.
    Ancestor,
    /// The candidate resolves as a commit but is not an ancestor of the target.
    NotAncestor,
    /// No object resolves from the submitted expression.
    Missing,
    /// More than one object matches the submitted expression.
    Ambiguous,
    /// The expression resolves, but not to a commit object.
    WrongType { object_type: String },
}

/// One target commit and every candidate classified by the same object-resolution batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CommitTargetReachability {
    /// The target resolves as a commit and every candidate has a typed result.
    Resolved {
        target:     GitObjectId,
        candidates: Vec<CommitCandidateReachability>,
    },
    /// No object resolves from the target expression.
    Missing,
    /// More than one object matches the target expression.
    Ambiguous,
    /// The target expression resolves, but not to a commit object.
    WrongType { object_type: String },
}

/// Candidate commits resolved by one object batch before its graph classification.
#[derive(Clone, Default)]
pub(crate) struct ResolvedBatchCommitCandidates(HashSet<GitObjectId>);

impl ResolvedBatchCommitCandidates {
    /// Report whether the object batch resolved this candidate as a commit.
    pub(super) fn contains(&self, candidate: &GitObjectId) -> bool { self.0.contains(candidate) }

    /// Combine commit availability established by independent target batches.
    pub(crate) fn extend(&mut self, other: Self) { self.0.extend(other.0); }
}

/// One target-reachability answer and the candidate availability proved by its object batch.
pub(crate) struct CommitTargetReachabilityObservation {
    /// The target and every candidate's graph relation when the target resolved.
    pub(crate) reachability:        CommitTargetReachability,
    /// Candidate commits safe to reuse during the same admitted operation.
    pub(crate) resolved_candidates: ResolvedBatchCommitCandidates,
    /// First-parent target intervals for candidate ancestors proved by the same graph walk.
    pub(crate) target_histories:    PhaseStartTargetFirstParentHistories,
}

#[derive(Clone, Copy)]
enum GraphScope {
    HeadOnly,
    AllTips,
}

pub(crate) enum CompleteHistory {
    NoGraph,
    MissingObject,
    Root(LogStarts),
    StartBesideHead(LogStarts),
    TooManyEdges(LogStarts),
    SeparateRoots { starts: LogStarts, commits: usize },
}

pub(crate) enum PathLogRange {
    Limited {
        excluded: Vec<GitObjectId>,
        commits:  usize,
        starts:   LogStarts,
    },
    Complete(CompleteHistory),
}

impl Default for PathLogRange {
    fn default() -> Self { Self::Complete(CompleteHistory::NoGraph) }
}

impl PathLogRange {
    pub(crate) const fn excluded(&self) -> &[GitObjectId] {
        match self {
            Self::Limited { excluded, .. } => excluded.as_slice(),
            Self::Complete(_) => &[],
        }
    }

    pub(super) const fn extent(&self) -> LogExtent {
        let (commits, complete_reason, starts) = match *self {
            Self::Limited {
                commits, starts, ..
            } => (Some(commits), None, starts),
            Self::Complete(CompleteHistory::NoGraph) => (
                None,
                Some(CompleteLogReason::NoBoundary),
                LogStarts::Unknown,
            ),
            Self::Complete(CompleteHistory::MissingObject) => (
                None,
                Some(CompleteLogReason::MissingObject),
                LogStarts::Unknown,
            ),
            Self::Complete(CompleteHistory::Root(starts)) => {
                (None, Some(CompleteLogReason::NoBoundary), starts)
            },
            Self::Complete(CompleteHistory::StartBesideHead(starts)) => {
                (None, Some(CompleteLogReason::StartBesideHead), starts)
            },
            Self::Complete(CompleteHistory::TooManyEdges(starts)) => {
                (None, Some(CompleteLogReason::TooManyEdges), starts)
            },
            Self::Complete(CompleteHistory::SeparateRoots { starts, commits }) => {
                (Some(commits), Some(CompleteLogReason::NoBoundary), starts)
            },
        };
        LogExtent {
            commits,
            complete_reason,
            starts,
        }
    }
}

/// Target intervals and ancestry shared by scoped replay and historical nomination.
#[derive(Default)]
pub(crate) struct PhaseStartTargetFirstParentHistories {
    intervals:         FirstParentIntervals,
    candidate_history: HistoricalCandidateHistory,
    target_merge:      OnceLock<TargetMergeContributions>,
}

/// Each phase interval is a prefix of the same first-parent chain.
#[derive(Default)]
struct FirstParentIntervals {
    chain: Vec<GitObjectId>,
    ends:  HashMap<GitObjectId, usize>,
}

impl FirstParentIntervals {
    fn get(&self, phase_start: &GitObjectId) -> Option<&[GitObjectId]> {
        self.ends.get(phase_start).map(|&end| &self.chain[..end])
    }
}

/// Whether older merges can supply received history inside a phase interval.
pub(crate) enum PhaseMergeHistory {
    /// Every contribution is direct, or enters through the merge being judged now.
    NoEarlierMerge,
    /// A previous merge can contribute paths that this invocation did not write.
    EarlierMerge,
    /// The retained graph cannot establish the interval.
    Unavailable,
}

#[derive(Default)]
enum TargetMergeContributions {
    #[default]
    NotAMerge,
    Entering(HashSet<GitObjectId>),
}

/// Whether the batch retained the complete graph needed to locate historical matches.
#[derive(Default)]
enum HistoricalCandidateHistory {
    /// The target and every reachable parent link came from the shared batch.
    Available(ResolvedTargetCommitHistory),
    /// No matching batch graph is available; admitted discovery may read one.
    #[default]
    NeedsGitQuery,
}

/// A chain is empty when the tip equals the phase start.
pub(crate) enum FirstParentChain {
    Known(HashSet<GitObjectId>),
    Unavailable,
}

impl FirstParentChain {
    pub(crate) fn contains(&self, commit: &GitObjectId) -> bool {
        matches!(self, Self::Known(commits) if commits.contains(commit))
    }

    pub(crate) fn excludes(&self, commit: &GitObjectId) -> bool {
        matches!(self, Self::Known(commits) if !commits.contains(commit))
    }
}

/// How the acting worktree reached the observed HEAD.
pub(crate) enum HeadArrival {
    FastForward,
    Unproven,
}

impl HeadArrival {
    /// Only the newest HEAD entry can prove receipt of this commit.
    pub(crate) fn read(root: &Path, target: &GitObjectId) -> Self {
        let Ok(RepositoryRead::InProcess(repository)) = read::open(root) else {
            return Self::Unproven;
        };
        let Ok(head) = repository.head() else {
            return Self::Unproven;
        };
        let mut log = head.log_iter();
        let Ok(Some(mut entries)) = log.rev() else {
            return Self::Unproven;
        };
        let Some(Ok(entry)) = entries.next() else {
            return Self::Unproven;
        };
        if entry.new_oid == target.to_string()
            && (entry.message.starts_with(b"merge ") || entry.message.starts_with(b"pull"))
            && entry.message.ends_with(b": Fast-forward")
        {
            Self::FastForward
        } else {
            Self::Unproven
        }
    }
}

impl PhaseStartTargetFirstParentHistories {
    /// Use retained parent links to decide whether write selection needs path history.
    pub(crate) fn phase_merge_history(&self, phase_start: &GitObjectId) -> PhaseMergeHistory {
        let HistoricalCandidateHistory::Available(history) = &self.candidate_history else {
            return PhaseMergeHistory::Unavailable;
        };
        let Some(commits) = self.intervals.get(phase_start) else {
            return PhaseMergeHistory::Unavailable;
        };
        if commits.iter().any(|commit| {
            commit != &history.target
                && history
                    .graph
                    .parents_by_commit
                    .get(commit)
                    .is_some_and(|parents| parents.len() > 1)
        }) {
            PhaseMergeHistory::EarlierMerge
        } else {
            PhaseMergeHistory::NoEarlierMerge
        }
    }

    #[cfg(test)]
    fn path_log_boundary(&self, starts: &[GitObjectId]) -> Vec<GitObjectId> {
        self.path_log_range(starts).excluded().to_vec()
    }

    /// The retained graph contains only the history of HEAD.
    pub(crate) fn path_log_range(&self, starts: &[GitObjectId]) -> PathLogRange {
        match &self.candidate_history {
            HistoricalCandidateHistory::Available(history) => {
                history
                    .graph
                    .boundary_after(&history.target, starts, GraphScope::HeadOnly)
            },
            HistoricalCandidateHistory::NeedsGitQuery => PathLogRange::default(),
        }
    }

    pub(crate) fn target_parents(&self) -> &[GitObjectId] {
        match &self.candidate_history {
            HistoricalCandidateHistory::Available(history) => self.known_parents(&history.target),
            HistoricalCandidateHistory::NeedsGitQuery => &[],
        }
    }

    /// The parents of a commit in Git's order. The slice is empty when no retained history
    /// names them.
    pub(crate) fn known_parents(&self, commit: &GitObjectId) -> &[GitObjectId] {
        let HistoricalCandidateHistory::Available(history) = &self.candidate_history else {
            return &[];
        };
        history
            .graph
            .parents_by_commit
            .get(commit)
            .map_or(&[][..], Vec::as_slice)
    }

    /// A completed merge introduces its other-parent work at this observation,
    /// even though later commits must not be charged for that received history again.
    pub(crate) fn entered_with_target_merge(&self, commit: &GitObjectId) -> bool {
        let contribution = self
            .target_merge
            .get_or_init(|| match &self.candidate_history {
                HistoricalCandidateHistory::Available(history) => {
                    history.graph.target_merge_contributions(&history.target)
                },
                HistoricalCandidateHistory::NeedsGitQuery => TargetMergeContributions::NotAMerge,
            });
        match contribution {
            TargetMergeContributions::NotAMerge => false,
            TargetMergeContributions::Entering(commits) => commits.contains(commit),
        }
    }

    fn observed_holder_chain<'a>(
        &self,
        index: usize,
        start: &'a GitObjectId,
        tip: &'a GitObjectId,
        missing: &mut Vec<(usize, &'a GitObjectId, &'a GitObjectId)>,
    ) -> FirstParentChain {
        if let HistoricalCandidateHistory::Available(history) = &self.candidate_history
            && history.graph.contains(tip)
        {
            history.graph.holder_chain(start, tip)
        } else {
            missing.push((index, start, tip));
            FirstParentChain::Unavailable
        }
    }

    /// Use the observed graph first. Read all other holder tips together.
    pub(crate) fn holder_first_parent_chains(
        &self,
        root: &Path,
        intervals: &[(&GitObjectId, &GitObjectId)],
    ) -> Vec<FirstParentChain> {
        let mut missing = Vec::new();
        let mut chains: Vec<_> = intervals
            .iter()
            .enumerate()
            .map(|(index, &(start, tip))| {
                if start == tip {
                    FirstParentChain::Known(HashSet::new())
                } else {
                    self.observed_holder_chain(index, start, tip, &mut missing)
                }
            })
            .collect();
        read_missing_holder_chains(root, &missing, &mut chains);
        chains
    }

    /// Follow the claim branch to the original claim head. A rebase can move the phase start.
    /// Only an amend or a rebase supplies an earlier tip. A reset supplies no proof.
    pub(crate) fn rewritten_holder_chains(
        &self,
        root: &Path,
        branch: &str,
        claimed_at: &RecordedAt,
        start: &GitObjectId,
        head: &GitObjectId,
    ) -> Vec<FirstParentChain> {
        let Ok(RepositoryRead::InProcess(repository)) = read::open(root) else {
            return Vec::new();
        };
        // A detached head or a different branch can point to the same commit.
        let Ok(attachment) = repository.head() else {
            return Vec::new();
        };
        if attachment
            .referent_name()
            .is_none_or(|name| name.as_bstr() != branch)
        {
            return Vec::new();
        }
        let Ok(reference) = repository.find_reference(branch) else {
            return Vec::new();
        };
        let mut log = reference.log_iter();
        let Ok(Some(entries)) = log.rev() else {
            return Vec::new();
        };
        let mut expected = head.clone();
        let mut tips = Vec::new();
        for entry in entries {
            if &expected == start {
                break;
            }
            let Ok(entry) = entry else {
                return Vec::new();
            };
            let Ok(time) = entry.signature.time.seconds.to_string().parse() else {
                return Vec::new();
            };
            if claimed_at.follows(time) {
                break;
            }
            if entry.new_oid != expected.to_string() {
                return Vec::new();
            }
            let Ok(previous) = entry.previous_oid.to_string().parse::<GitObjectId>() else {
                return Vec::new();
            };
            if entry.message.starts_with(b"commit (amend):")
                || entry.message.starts_with(b"rebase (finish):")
            {
                tips.push(previous.clone());
            }
            expected = previous;
        }
        let mut missing = Vec::new();
        let mut chains: Vec<_> = tips
            .iter()
            .enumerate()
            .map(|(index, tip)| self.observed_holder_chain(index, start, tip, &mut missing))
            .collect();
        // Never start Git to recover a former tip.
        if !missing.is_empty()
            && !matches!(
                history::holder_chains(root, &missing, &mut chains),
                Ok(RepositoryRead::InProcess(()))
            )
        {
            return Vec::new();
        }
        chains.retain(|chain| matches!(chain, FirstParentChain::Known(_)));
        chains
    }

    /// The commits of `phase_start..checkpoint` that the merge at the target received.
    ///
    /// There are none when that merge did not receive the checkpoint itself: the finished work is
    /// then not complete. A commit that was already on the first parent is not received.
    pub(crate) fn finished_work_in_target_merge(
        &self,
        phase_start: &GitObjectId,
        checkpoint: &GitObjectId,
    ) -> HashSet<GitObjectId> {
        let HistoricalCandidateHistory::Available(history) = &self.candidate_history else {
            return HashSet::new();
        };
        if !self.entered_with_target_merge(checkpoint) {
            return HashSet::new();
        }
        let mut finished = history.graph.commits_between(phase_start, checkpoint);
        finished.retain(|commit| self.entered_with_target_merge(commit));
        finished
    }

    /// Prove that integration history contributes nothing new to any phase range.
    pub(crate) fn integration_tips_precede_phases(
        &self,
        tips: &[GitObjectId],
        phase_starts: &[GitObjectId],
    ) -> bool {
        let HistoricalCandidateHistory::Available(history) = &self.candidate_history else {
            return false;
        };
        phase_starts.iter().all(|anchor| {
            if !history.graph.contains(anchor) {
                return false;
            }
            let ancestors = history.graph.ancestors_including(anchor);
            tips.iter().all(|tip| ancestors.contains(tip))
        })
    }

    /// Borrow the target interval after one phase start when the graph proved it.
    pub(crate) fn after_phase_start(
        &self,
        phase_start: &GitObjectId,
    ) -> ScopedPatchTargetHistory<'_> {
        self.intervals
            .get(phase_start)
            .map_or(ScopedPatchTargetHistory::NeedsGitQueries, |commits| {
                ScopedPatchTargetHistory::ProvenFirstParentInterval { commits }
            })
    }

    /// Locate every match on the first-parent chain, reusing the batch or reading one graph.
    pub(super) fn earliest_containing_matches(
        &self,
        repository_root: &Path,
        phase_start: &GitObjectId,
        target: &GitObjectId,
        matches: &[GitObjectId],
    ) -> HistoricalIntegrationCandidateDiscovery {
        if let HistoricalCandidateHistory::Available(history) = &self.candidate_history
            && &history.target == target
        {
            return history
                .graph
                .earliest_containing_matches(target, phase_start, matches);
        }
        match target_commit_history(repository_root, &target.to_string()) {
            Ok(history) => history
                .graph
                .earliest_containing_matches(target, phase_start, matches),
            Err(_) => HistoricalIntegrationCandidateDiscovery::Unavailable,
        }
    }
}

/// The parent links needed to compare multiple worktree histories with one revision walk.
#[derive(Default)]
struct CommitAncestryGraph {
    ancestors_by_tip:  Mutex<HashMap<GitObjectId, Arc<AncestorSet>>>,
    parent_graph:      OnceLock<Arc<ParentGraph<GitObjectId>>>,
    parents_by_commit: HashMap<GitObjectId, Vec<GitObjectId>>,
}

struct ResolvedTargetCommitHistory {
    target: GitObjectId,
    graph:  CommitAncestryGraph,
}

/// Which pass of `first_parent_ancestry_boundary` a pending commit is waiting for.
#[derive(Clone, Copy)]
enum BoundaryVisit {
    /// Its parents still have to be pushed and resolved.
    ParentsPending,
    /// Its parents are resolved, so its own boundary is their minimum.
    ParentsVisited,
}

impl CommitAncestryGraph {
    fn target_merge_contributions(&self, target: &GitObjectId) -> TargetMergeContributions {
        let Some(parents) = self.parents_by_commit.get(target) else {
            return TargetMergeContributions::NotAMerge;
        };
        let [first, _, ..] = parents.as_slice() else {
            return TargetMergeContributions::NotAMerge;
        };
        let previous = self.ancestors_including(first);
        TargetMergeContributions::Entering(
            self.ancestors_including(target)
                .difference(&previous)
                .filter(|&commit| commit != target)
                .cloned()
                .collect(),
        )
    }

    /// Walk each ancestor once while advancing from the oldest first-parent commit.
    fn earliest_containing_matches(
        &self,
        target: &GitObjectId,
        phase_start: &GitObjectId,
        matches: &[GitObjectId],
    ) -> HistoricalIntegrationCandidateDiscovery {
        let mut remaining = matches.iter().collect::<HashSet<_>>();
        if remaining.is_empty() {
            return HistoricalIntegrationCandidateDiscovery::NoMatch;
        }
        let mut visited = HashSet::new();
        for commit in self
            .first_parent_commits_after(target, phase_start)
            .into_iter()
            .rev()
        {
            let mut pending = vec![&commit];
            while let Some(ancestor) = pending.pop() {
                if !visited.insert(ancestor.clone()) {
                    continue;
                }
                remaining.remove(ancestor);
                let Some(parents) = self.parents_by_commit.get(ancestor) else {
                    return HistoricalIntegrationCandidateDiscovery::Unavailable;
                };
                pending.extend(parents);
            }
            if remaining.is_empty() {
                return HistoricalIntegrationCandidateDiscovery::Nominated(commit);
            }
        }
        // `matches` contains target ancestors supplied by cherry-mark; failure to locate one means
        // incomplete history.
        HistoricalIntegrationCandidateDiscovery::Unavailable
    }

    fn contains(&self, commit: &GitObjectId) -> bool { self.parents_by_commit.contains_key(commit) }

    /// Locate every exclusion boundary in one target chain and one shared ancestry traversal.
    fn first_parent_intervals_after<'candidates>(
        &self,
        target: &GitObjectId,
        candidates: impl Iterator<Item = &'candidates GitObjectId>,
    ) -> FirstParentIntervals {
        let mut chain = Vec::new();
        let mut current = target;
        loop {
            chain.push(current.clone());
            #[cfg(test)]
            test_work::record(Work::AncestryParents);
            let Some(parent) = self
                .parents_by_commit
                .get(current)
                .and_then(|parents| parents.first())
            else {
                break;
            };
            current = parent;
        }
        // `boundaries` records that an ancestor on `chain` excludes its entire suffix. Other
        // commits inherit the earliest boundary of their parents; chain.len() means none of
        // the chain is excluded.
        let mut boundaries = chain
            .iter()
            .enumerate()
            .map(|(index, commit)| (commit.clone(), index))
            .collect::<HashMap<_, _>>();
        let mut ends = HashMap::new();
        for candidate in candidates {
            if ends.contains_key(candidate) {
                continue;
            }
            let boundary =
                self.first_parent_ancestry_boundary(candidate, chain.len(), &mut boundaries);
            ends.insert(candidate.clone(), boundary);
        }
        chain.truncate(ends.values().copied().max().unwrap_or_default());
        FirstParentIntervals { chain, ends }
    }

    /// Memoize boundaries after visiting parents, stopping whenever the chain is reached.
    fn first_parent_ancestry_boundary(
        &self,
        candidate: &GitObjectId,
        chain_length: usize,
        boundaries: &mut HashMap<GitObjectId, usize>,
    ) -> usize {
        let mut pending = vec![(candidate, BoundaryVisit::ParentsPending)];
        while let Some((commit, boundary_visit)) = pending.pop() {
            if boundaries.contains_key(commit) {
                continue;
            }
            #[cfg(test)]
            test_work::record(Work::AncestryParents);
            let parents = self
                .parents_by_commit
                .get(commit)
                .map_or(&[][..], Vec::as_slice);
            match boundary_visit {
                BoundaryVisit::ParentsVisited => {
                    let boundary = parents
                        .iter()
                        .map(|parent| boundaries[parent])
                        .min()
                        .unwrap_or(chain_length);
                    boundaries.insert(commit.clone(), boundary);
                },
                BoundaryVisit::ParentsPending => {
                    pending.push((commit, BoundaryVisit::ParentsVisited));
                    pending.extend(
                        parents
                            .iter()
                            .map(|parent| (parent, BoundaryVisit::ParentsPending)),
                    );
                },
            }
        }
        boundaries[candidate]
    }

    fn ranges<'a>(
        &self,
        anchors: impl Iterator<Item = &'a GitObjectId>,
        target: &GitObjectId,
    ) -> Vec<HashSet<GitObjectId>> {
        anchors
            .map(|anchor| self.commits_between(anchor, target))
            .collect()
    }

    /// The `start..tip` commits. A start that the graph does not name gives none.
    fn commits_between(&self, start: &GitObjectId, tip: &GitObjectId) -> HashSet<GitObjectId> {
        if !self.contains(start) {
            return HashSet::new();
        }
        self.ancestors_including(tip)
            .difference(&self.ancestors_including(start))
            .cloned()
            .collect()
    }

    /// Every phase excludes the common ancestors of all starts and the first parent of HEAD.
    /// Those ancestors also precede the HEAD merge. Name every crossing parent with `^` so Git
    /// still compares that parent when it simplifies a merge. A start alone can miss an older
    /// parent.
    fn boundary_after(
        &self,
        target: &GitObjectId,
        starts: &[GitObjectId],
        scope: GraphScope,
    ) -> PathLogRange {
        let head = self.ancestors_including(target);
        let inside = starts.iter().filter(|start| head.contains(start)).count();
        let counts = LogStarts::Known {
            starts_in_head:     inside,
            starts_beside_head: starts.len() - inside,
        };
        let missing = PathLogRange::Complete(CompleteHistory::MissingObject);
        let Some(parents) = self.parents_by_commit.get(target) else {
            return missing;
        };
        // A missing link can hide a start even beyond the proposed boundary.
        if inside < starts.len() && head.commits().any(|id| !self.contains(id)) {
            return missing;
        }
        if starts.iter().any(|start| !self.contains(start)) {
            return match scope {
                GraphScope::HeadOnly if inside < starts.len() => {
                    PathLogRange::Complete(CompleteHistory::StartBesideHead(counts))
                },
                GraphScope::HeadOnly | GraphScope::AllTips => missing,
            };
        }
        let Some(first_parent) = parents.first() else {
            return PathLogRange::Complete(CompleteHistory::Root(counts));
        };
        // A missing link on a sibling alone can only reduce the common history we exclude.
        let mut before = self.ancestors_including(first_parent).as_ref().clone();
        for start in starts {
            before.retain_common(&self.ancestors_including(start));
        }
        let mut boundary = HashSet::new();
        let mut commits = 0;
        for commit in head.difference(&before) {
            commits += 1;
            let Some(parents) = self.parents_by_commit.get(commit) else {
                return missing;
            };
            for parent in parents {
                if before.contains(parent) {
                    if !self.contains(parent) {
                        return missing;
                    }
                    boundary.insert(parent.clone());
                }
            }
        }
        if boundary.len() > MAXIMUM_BOUNDARY_COMMITS {
            return PathLogRange::Complete(CompleteHistory::TooManyEdges(counts));
        }
        if boundary.is_empty() {
            return PathLogRange::Complete(CompleteHistory::SeparateRoots {
                starts: counts,
                commits,
            });
        }
        PathLogRange::Limited {
            excluded: boundary.into_iter().collect(),
            commits,
            starts: counts,
        }
    }

    fn ancestors_including(&self, tip: &GitObjectId) -> Arc<AncestorSet> {
        let mut cached = self
            .ancestors_by_tip
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            cached
                .entry(tip.clone())
                .or_insert_with(|| Arc::new(self.compute_ancestors(tip))),
        )
    }

    fn compute_ancestors(&self, tip: &GitObjectId) -> AncestorSet {
        work::record_ancestor_set();
        let parent_graph = self
            .parent_graph
            .get_or_init(|| Arc::new(ParentGraph::new(&self.parents_by_commit)));
        AncestorSet::new(parent_graph, tip)
    }

    /// Require the chain to reach the phase start through first parents.
    fn holder_chain(&self, start: &GitObjectId, tip: &GitObjectId) -> FirstParentChain {
        if !self.contains(start) || !self.contains(tip) {
            return FirstParentChain::Unavailable;
        }
        let commits = self.first_parent_commits_after(tip, start);
        let boundary = commits
            .last()
            .and_then(|oldest| self.parents_by_commit.get(oldest))
            .and_then(|parents| parents.first());
        if boundary == Some(start) {
            FirstParentChain::Known(commits.into_iter().collect())
        } else {
            FirstParentChain::Unavailable
        }
    }

    fn first_parent_commits_after(
        &self,
        tip: &GitObjectId,
        excluded_ancestor: &GitObjectId,
    ) -> Vec<GitObjectId> {
        let excluded_commits = self.ancestors_including(excluded_ancestor);
        let mut commits = Vec::new();
        let mut current = tip;
        while !excluded_commits.contains(current) {
            commits.push(current.clone());
            let Some(first_parent) = self
                .parents_by_commit
                .get(current)
                .and_then(|parents| parents.first())
            else {
                break;
            };
            current = first_parent;
        }
        commits
    }

    fn parse(source: GitOutputSource<'_>, output: &str) -> Result<Self, GitError> {
        let mut parents_by_commit = HashMap::new();
        for line in output.lines() {
            let mut object_ids = line.split_whitespace().map(|id| source.object_id(id));
            let Some(commit) = object_ids.next().transpose()? else {
                continue;
            };
            let parents = object_ids.collect::<Result<Vec<_>, _>>()?;
            parents_by_commit.insert(commit, parents);
        }
        Ok(Self {
            parents_by_commit,
            ..Self::default()
        })
    }
}

/// The two commits recorded by one active-reservation checkpoint.
pub(crate) struct ReservationCheckpointCommits {
    /// The invoking worktree commit protected by the checkpoint.
    pub(crate) protected_tip: GitObjectId,
    /// The configured trunk commit observed by the same object batch.
    pub(crate) trunk:         GitObjectId,
}

/// Resolve the checkpoint's known commit expressions through one object batch.
pub(crate) fn reservation_checkpoint_commits(
    repository_snapshot: &RepositorySnapshot,
    trunk_branch: &str,
) -> Result<ReservationCheckpointCommits, GitError> {
    let proof = super::refs::IntegrationProofRef::resolve(
        &repository_snapshot.object_reader(),
        trunk_branch,
    )?;
    let trunk_expression = proof.reference().as_str().to_owned();
    let expressions = [GIT_HEAD_REVISION.to_owned(), trunk_expression.clone()];
    let [protected_tip, trunk] = repository_snapshot
        .resolve_commit_objects(&expressions)?
        .try_into()
        .map_err(|resolutions: Vec<_>| GitError::InvalidBatchObjectCount {
            root:     repository_snapshot.repository_root().to_owned(),
            expected: expressions.len(),
            actual:   resolutions.len(),
        })?;
    Ok(ReservationCheckpointCommits {
        protected_tip: protected_tip
            .required(repository_snapshot.repository_root(), GIT_HEAD_REVISION)?,
        trunk:         trunk.required(repository_snapshot.repository_root(), &trunk_expression)?,
    })
}

/// Resolve `HEAD` and classify every candidate ancestor through one object batch.
pub(crate) fn head_commit_reachability(
    repository_snapshot: &RepositorySnapshot,
    candidate_ancestors: &[GitObjectId],
) -> Result<CommitTargetReachabilityObservation, GitError> {
    commit_target_reachability(repository_snapshot, GIT_HEAD_REVISION, candidate_ancestors)
}

/// Whether other branches and checkpoints hold the work in each commit of `HEAD`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HeadCommitRecord {
    /// A given branch, its upstream or a given checkpoint contains each commit, except merge
    /// commits that are equal to Git's own merge of their parents.
    Complete,
    /// These commits require a warning.
    Incomplete(UnrecordedCommits),
    /// Berth could not check the commit records or repeat a merge.
    Unknown,
}

/// One extra commit tells Berth when the list exceeds the merge comparison limit.
pub(crate) const HEAD_COMMIT_LIMIT: usize = MAXIMUM_JUDGED_MERGES + 1;

/// A changed file already requires a warning. Only a clean checkout needs a merge comparison.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CheckoutChanges {
    Clean,
    Dirty,
}

/// Whether Git returned every candidate commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommitListExtent {
    Complete,
    AtLimit,
}

/// The newest commit and the other commits of the same kind in Git order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WarningCommits {
    pub(crate) newest: GitObjectId,
    pub(crate) older:  Vec<GitObjectId>,
    pub(crate) extent: CommitListExtent,
}

/// Why Berth left the merge results unknown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SkippedMergeReason {
    TooManyMerges,
    ChangedFiles,
}

/// Commits outside the integration branches, their upstreams and open checkpoints.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UnrecordedCommits {
    /// These commits do not have exactly two parents.
    Ordinary(WarningCommits),
    /// Berth did not compare these merges with Git's results.
    UncheckedMerges(WarningCommits, SkippedMergeReason),
    /// The merge differs from Git's result or needed a conflict resolution.
    ChangedMerge(GitObjectId),
}

/// Look for a commit of `HEAD` with work that no branch in `branches` and no checkpoint contains.
///
/// A merge commit holds no work of its own when Git makes the same files from its two parents.
/// Drift asks the same question about a merge commit, and both use the same saved answer.
///
/// The branch that this checkout has checked out moves with each new commit, so only its upstream
/// can hold a commit of `HEAD`. A branch or a checkpoint that Git does not find holds nothing.
pub(crate) fn head_commit_record<'commits>(
    repository_snapshot: &RepositorySnapshot,
    branches: &BTreeSet<&str>,
    checkpoints: impl IntoIterator<Item = &'commits GitObjectId>,
    changes: CheckoutChanges,
) -> Result<HeadCommitRecord, GitError> {
    let objects = repository_snapshot.object_reader();
    let head_attachment = repository_snapshot.head_attachment()?;
    let mut arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_IGNORE_MISSING_ARG.to_owned(),
        GIT_PARENTS_ARG.to_owned(),
        format!("{GIT_MAX_COUNT_ARG_PREFIX}{HEAD_COMMIT_LIMIT}"),
        repository_snapshot.head_object_id()?.to_string(),
    ];
    let mut names = Vec::new();
    for branch in branches {
        if let IntegrationProofRef::Upstream(upstream) =
            IntegrationProofRef::resolve(&objects, branch)?
        {
            names.push(upstream.to_string());
        }
        let local = format!("{GIT_LOCAL_BRANCH_REF_PREFIX}{branch}");
        if !matches!(head_attachment, HeadAttachment::Branch { full_ref } if full_ref.as_str() == local)
        {
            names.push(local);
        }
    }
    let resolutions = repository_snapshot.resolve_commit_objects(&names)?;
    for (name, resolution) in names.iter().zip(resolutions) {
        if resolution == CommitObjectResolution::Missing {
            continue;
        }
        let commit = resolution.required(repository_snapshot.repository_root(), name)?;
        arguments.push(format!("{GIT_EXCLUDE_REVISION_PREFIX}{commit}"));
    }
    arguments.extend(
        checkpoints
            .into_iter()
            .map(|checkpoint| format!("{GIT_EXCLUDE_REVISION_PREFIX}{checkpoint}")),
    );
    let reply = command::query(repository_snapshot.repository_root(), arguments)?.success()?;
    let source = GitOutputSource::Child(&reply.source);
    let commits = source
        .text(reply.output.stdout)?
        .lines()
        .map(|line| {
            line.split_whitespace()
                .map(|commit| source.object_id(commit))
                .collect::<Result<Vec<_>, _>>()
        })
        .collect::<Result<Vec<_>, _>>()?;
    classify_head_commits(repository_snapshot, &commits, changes)
}

fn classify_head_commits(
    repository: &RepositorySnapshot,
    commits: &[Vec<GitObjectId>],
    changes: CheckoutChanges,
) -> Result<HeadCommitRecord, GitError> {
    let mut ordinary = Vec::new();
    let mut merges = Vec::new();
    for row in commits {
        match row.as_slice() {
            [commit, ours, theirs] => merges.push((commit, [ours, theirs])),
            [commit, ..] => ordinary.push(commit.clone()),
            [] => return Ok(HeadCommitRecord::Unknown),
        }
    }
    let extent = if commits.len() >= HEAD_COMMIT_LIMIT {
        CommitListExtent::AtLimit
    } else {
        CommitListExtent::Complete
    };
    let mut ordinary = ordinary.into_iter();
    if let Some(newest) = ordinary.next() {
        return Ok(HeadCommitRecord::Incomplete(UnrecordedCommits::Ordinary(
            WarningCommits {
                newest,
                older: ordinary.collect(),
                extent,
            },
        )));
    }
    let Some(((newest, _), older)) = merges.split_first() else {
        return Ok(HeadCommitRecord::Complete);
    };
    if changes == CheckoutChanges::Dirty || merges.len() > MAXIMUM_JUDGED_MERGES {
        let reason = if changes == CheckoutChanges::Dirty {
            SkippedMergeReason::ChangedFiles
        } else {
            SkippedMergeReason::TooManyMerges
        };
        let unchecked = WarningCommits {
            newest: (*newest).clone(),
            older: older.iter().map(|(commit, _)| (*commit).clone()).collect(),
            extent,
        };
        return Ok(HeadCommitRecord::Incomplete(
            UnrecordedCommits::UncheckedMerges(unchecked, reason),
        ));
    }
    for (commit, parents) in merges {
        match repository.merge_commit_origin(commit, parents)? {
            MergeCommitOrigin::Git => {},
            MergeCommitOrigin::Hand => {
                return Ok(HeadCommitRecord::Incomplete(
                    UnrecordedCommits::ChangedMerge(commit.clone()),
                ));
            },
            MergeCommitOrigin::Unknown => return Ok(HeadCommitRecord::Unknown),
        }
    }
    Ok(HeadCommitRecord::Complete)
}

/// Classify candidate ancestors against the branch's upstream, or its local-only proof ref.
pub(crate) fn branch_commit_reachability(
    repository_snapshot: &RepositorySnapshot,
    branch: &str,
    candidate_ancestors: &[GitObjectId],
) -> Result<CommitTargetReachabilityObservation, GitError> {
    let objects = repository_snapshot.object_reader();
    let proof = super::refs::IntegrationProofRef::resolve(&objects, branch)?;
    // Reconciliation can use the trunk only when the local target is absent.
    let target = match proof {
        // A missing upstream gives no proof. Pin the observed upstream tip for the history read.
        IntegrationProofRef::Upstream(_) => proof.commit(&objects)?,
        IntegrationProofRef::LocalOnly(reference) => {
            let observation =
                uncontested_commit_target_reachability(repository_snapshot, reference.as_str())?;
            match observation.reachability {
                CommitTargetReachability::Resolved { target, .. }
                    if !candidate_ancestors.is_empty() =>
                {
                    target
                },
                _ => return Ok(observation),
            }
        },
    };
    commit_target_reachability(
        repository_snapshot,
        &target.to_string(),
        candidate_ancestors,
    )
}

/// The merge extent and the subprocess work actually required to obtain it.
pub(super) struct UnmergedBranchPaths {
    pub(super) paths:       Vec<ReservationScopePath>,
    pub(super) git_queries: u64,
}

/// The merge of two commits, and the commit that the result is compared with.
#[derive(Clone, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub(super) struct MergeComparison {
    pub(super) compared: GitObjectId,
    ours:                GitObjectId,
    theirs:              GitObjectId,
}

impl MergeComparison {
    /// The paths that a merge of this branch would change in the trunk.
    pub(super) fn into_trunk(trunk: &GitObjectId, head: &GitObjectId) -> Self {
        Self {
            compared: trunk.clone(),
            ours:     trunk.clone(),
            theirs:   head.clone(),
        }
    }

    /// The paths of a merge commit that differ from Git's own merge of its parents.
    pub(super) fn of_merge_commit(commit: &GitObjectId, [ours, theirs]: [&GitObjectId; 2]) -> Self {
        Self {
            compared: commit.clone(),
            ours:     ours.clone(),
            theirs:   theirs.clone(),
        }
    }
}

/// One checkout supplies all comparisons in a batch. Git checks ancestry during each merge.
pub(crate) struct EnrollmentMerges<'root> {
    root:    &'root Path,
    session: BranchMergeSession,
}

impl<'root> EnrollmentMerges<'root> {
    pub(crate) fn new(root: &'root Path) -> Self {
        Self {
            root,
            session: BranchMergeSession::default(),
        }
    }

    pub(crate) fn paths(
        &mut self,
        trunk: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<Vec<ReservationScopePath>, GitError> {
        if trunk == head {
            return Ok(Vec::new());
        }
        Ok(self
            .session
            .paths(self.root, &MergeComparison::into_trunk(trunk, head))?
            .paths)
    }
}

// Exercise the ancestry shortcut separately from the enrollment merge.
#[cfg(test)]
fn observe_unmerged_branch_paths(
    root: &Path,
    trunk: &GitObjectId,
    head: &GitObjectId,
) -> Result<UnmergedBranchPaths, GitError> {
    if trunk == head {
        return Ok(UnmergedBranchPaths {
            paths:       Vec::new(),
            git_queries: 0,
        });
    }
    let ancestry = ResolvedTrunkAncestry::read(&CommitRepositoryReader::new(root), root, trunk)?;
    if matches!(ancestry, ResolvedTrunkAncestry::Reachable(ancestors) if ancestors.contains(head)) {
        return Ok(UnmergedBranchPaths {
            paths:       Vec::new(),
            git_queries: 0,
        });
    }
    BranchMergeSession::default().paths(root, &MergeComparison::into_trunk(trunk, head))
}

/// Supported ancestry for one resolved trunk; unsupported history keeps Git's merge semantics.
pub(super) enum ResolvedTrunkAncestry {
    Reachable(Arc<HashSet<GitObjectId>>),
    RequiresGit,
}

impl ResolvedTrunkAncestry {
    pub(super) fn read(
        reader: &CommitRepositoryReader<'_>,
        root: &Path,
        trunk: &GitObjectId,
    ) -> Result<Self, GitError> {
        match history::read_with(reader, root, &trunk.to_string())? {
            RepositoryRead::InProcess(history) => {
                let ancestors = history.parents.into_keys().collect();
                Ok(Self::Reachable(Arc::new(ancestors)))
            },
            RepositoryRead::GitRequired(_) => Ok(Self::RequiresGit),
        }
    }
}

fn merge_result_paths(
    repository_root: &Path,
    compared: &GitObjectId,
    result_tree: &GitObjectId,
    mut paths: Vec<ReservationScopePath>,
    mut git_queries: u64,
) -> Result<UnmergedBranchPaths, GitError> {
    let changed =
        read::merge_result_paths(repository_root, compared, result_tree)?.or_git(|| {
            git_queries += 1;
            let diff_arguments = [
                GIT_DIFF_COMMAND.to_owned(),
                GIT_NAME_ONLY_ARG.to_owned(),
                GIT_NUL_TERMINATED_ARG.to_owned(),
                GIT_NO_RENAMES_ARG.to_owned(),
                compared.to_string(),
                result_tree.to_string(),
                GIT_PATHSPEC_SEPARATOR.to_owned(),
            ];
            let reply = command::query(repository_root, diff_arguments)?.success()?;
            let diff_output = reply.output;
            let source = GitOutputSource::Child(&reply.source);
            source
                .text(diff_output.stdout)?
                .split_terminator('\0')
                .map(|path| source.path(path))
                .collect::<Result<Vec<_>, _>>()
        })?;
    paths.extend(changed);
    paths.sort_by_cached_key(ToString::to_string);
    paths.dedup();
    Ok(UnmergedBranchPaths { paths, git_queries })
}

/// Return the paths merging this branch into trunk would change, plus every conflicted path.
///
/// `git merge-tree --write-tree` merges `head` into `trunk` as `git merge` would, including
/// the virtual merge base git builds when criss-cross merges leave several merge bases. A
/// name-only diff from trunk to that result tree excludes trunk-only changes, paths the branch
/// changed and then restored, and changes trunk already carries, so an integrated head returns
/// an empty set even when trunk has moved ahead. A conflicted path can keep trunk's content in
/// the result tree, as a modify/delete conflict does, so the conflicted paths `merge-tree` lists
/// after the tree id join the diff. NUL delimiters preserve whitespace in names, and disabling
/// rename detection in the diff retains both the removed and added paths. Missing objects,
/// unrelated histories, and unreadable output remain failures rather than evidence of an empty
/// merge extent.
///
/// Merging a commit into itself is clean and changes nothing, so the same commit on both sides
/// returns an empty set without starting git.
/// One checkout's ordered merge batch, retained across decision passes. Pair results are
/// requested as the decision discovers them; Git keeps its object and merge machinery open.
/// A fatal Git error ends that batch, so a later independent pair starts a new one.
#[derive(Default)]
pub(super) enum BranchMergeSession {
    #[default]
    NotStarted,
    Running(Box<MergeTreeProcess>),
}

impl BranchMergeSession {
    /// The [`MergeTreeMessages`] that [`BranchMergeSession::paths`] asks for.
    pub(super) const MESSAGES: MergeTreeMessages = MergeTreeMessages::Omit;

    /// Return the paths that differ between the merge result and the compared commit, plus every
    /// conflicted path.
    pub(super) fn paths(
        &mut self,
        root: &Path,
        MergeComparison {
            compared,
            ours,
            theirs,
        }: &MergeComparison,
    ) -> Result<UnmergedBranchPaths, GitError> {
        let merge = |process: &mut MergeTreeProcess| {
            let reply = process.merge(ours, theirs)?;
            let source = GitOutputSource::Child(process.child.command());
            let paths = reply
                .conflict_paths
                .into_iter()
                .map(|field| source.path(&source.text(field)?))
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, GitError>((reply.tree, paths))
        };
        let (result, starts) = match self {
            Self::NotStarted => {
                let mut process = Box::new(MergeTreeProcess::open(root, Self::MESSAGES)?);
                let result = merge(&mut process);
                *self = Self::Running(process);
                (result, 1)
            },
            Self::Running(process) => (merge(process), 0),
        };
        if result.is_err() {
            // A fatal `merge-tree --stdin` error ends the batch. A later pair starts a new batch.
            *self = Self::NotStarted;
        }
        let (tree, paths) = result?;
        merge_result_paths(root, compared, &tree, paths, starts)
    }
}

/// Whether `merge-tree` includes its informational records.
#[derive(Clone, Copy)]
pub(super) enum MergeTreeMessages {
    Omit,
    Include,
}

impl MergeTreeMessages {
    /// The arguments of the `merge-tree` call. `AnswerForm::arguments` puts them in the
    /// `MergeSettings` of a saved answer, so a changed argument starts a new merge.
    pub(super) const fn arguments(self) -> [&'static str; 6] {
        [
            GIT_MERGE_TREE_COMMAND,
            GIT_WRITE_TREE_ARG,
            GIT_NAME_ONLY_ARG,
            match self {
                Self::Omit => GIT_NO_MESSAGES_ARG,
                Self::Include => GIT_MESSAGES_ARG,
            },
            GIT_NUL_TERMINATED_ARG,
            GIT_STDIN_ARG,
        ]
    }
}

/// The result status that `merge-tree --stdin` reports for one pair.
pub(super) enum MergeTreeStatus {
    Clean,
    Conflicted,
}

/// The paths and stable type of one `merge-tree -z` message.
pub(super) struct MergeTreeMessage {
    pub(super) paths: Vec<Vec<u8>>,
    pub(super) kind:  Vec<u8>,
}

/// The tree, status, and conflict evidence for one `merge-tree` request.
pub(super) struct MergeTreeReply {
    pub(super) tree:           GitObjectId,
    pub(super) status:         MergeTreeStatus,
    pub(super) conflict_paths: Vec<Vec<u8>>,
    pub(super) messages:       Vec<MergeTreeMessage>,
}

/// One reply before `MergeTreeProcess::merge` validates its header.
struct MergeTreeRecords {
    status:         Vec<u8>,
    tree:           Vec<u8>,
    conflict_paths: Vec<Vec<u8>>,
    messages:       Vec<MergeTreeMessage>,
}

/// One bounded stdin/stdout protocol with a dedicated worker, serialized by the snapshot.
pub(super) struct MergeTreeProcess {
    child:       ChildProcess,
    requests:    Sender<String>,
    responses:   Receiver<io::Result<MergeTreeRecords>>,
    diagnostics: Receiver<io::Result<Vec<u8>>>,
}

impl MergeTreeProcess {
    pub(super) fn source(&self) -> &str { self.child.command() }

    pub(super) fn open(root: &Path, messages: MergeTreeMessages) -> Result<Self, GitError> {
        let child = command::spawn_with_piped_output(
            command::git_command(root)
                .map_err(GitError::Io)?
                .args(messages.arguments())
                .stdin(Stdio::piped()),
        )
        .map_err(GitError::Io)?;
        Self::start(child, messages)
    }

    fn start(mut child: ChildProcess, messages: MergeTreeMessages) -> Result<Self, GitError> {
        child.start_requests();
        let pipes = child.child_mut();
        let (Some(mut input), Some(output), Some(diagnostics)) =
            (pipes.stdin.take(), pipes.stdout.take(), pipes.stderr.take())
        else {
            return Err(child.git_error(io::Error::other("missing pipe for the batch reader")));
        };
        let (requests, pending) = mpsc::channel::<String>();
        let (completed, responses) = mpsc::channel();
        thread::Builder::new()
            .name("merge-tree-batch".to_owned())
            .spawn(move || {
                let mut output = BufReader::new(output);
                for request in pending {
                    let result = (|| {
                        writeln!(input, "{request}")?;
                        input.flush()?;
                        read_merge_reply(&mut output, messages)
                    })();
                    let ended = result.is_err();
                    if completed.send(result).is_err() || ended {
                        break;
                    }
                }
            })
            .map_err(|error| child.git_error(error))?;
        Ok(Self {
            requests,
            responses,
            diagnostics: child::drain(Some(diagnostics)).map_err(|error| child.git_error(error))?,
            child,
        })
    }

    /// Read the error text of an ended child. It is empty when the read reaches its time limit.
    ///
    /// The time limit is `PIPE_EOF_DEADLINE` if a writer remains or the check for writers fails,
    /// and `GIT_COMMAND_DEADLINE` if no writer remains.
    fn error_text(&self) -> io::Result<Vec<u8>> {
        let duration = if matches!(self.child.output_writers_remain(), Ok(false)) {
            GIT_COMMAND_DEADLINE
        } else {
            PIPE_EOF_DEADLINE
        };
        let deadline = self.child.output_deadline(duration);
        match deadline.receive(&self.diagnostics) {
            Err(error) if error.kind() == ErrorKind::TimedOut => Ok(Vec::new()),
            result => result,
        }
    }

    pub(super) fn merge(
        &mut self,
        trunk: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<MergeTreeReply, GitError> {
        let started = Instant::now();
        let response = self.child.request(
            &self.requests,
            format!("{trunk} {head}"),
            &self.responses,
            "batch reply",
            GIT_COMMAND_DEADLINE,
        );
        let records = match response {
            Ok(records) => records,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe
                ) =>
            {
                let status = self
                    .child
                    .wait(GIT_COMMAND_DEADLINE)
                    .map_err(|error| self.child.git_error(error))?;
                self.child.stop();
                let diagnostics = self
                    .error_text()
                    .map_err(|error| self.child.git_error(error))?;
                let stderr = String::from_utf8_lossy(&diagnostics);
                let stderr = stderr.trim();
                return Err(GitError::CommandFailed {
                    command: self.child.command().to_owned(),
                    stderr:  if stderr.is_empty() {
                        status.to_string()
                    } else {
                        stderr.to_owned()
                    },
                });
            },
            Err(error) => {
                self.child.stop();
                return Err(self.child.git_error(error));
            },
        };
        let status = match records.status.as_slice() {
            b"1" => MergeTreeStatus::Clean,
            b"0" => MergeTreeStatus::Conflicted,
            _ => {
                return Err(self.child.git_error(io::Error::other(format!(
                    "invalid batch status: {}",
                    records.status.escape_ascii()
                ))));
            },
        };
        let source = GitOutputSource::Child(self.child.command());
        let tree = source.object_id(&source.text(records.tree)?)?;
        timing::record_merge(started.elapsed());
        Ok(MergeTreeReply {
            tree,
            status,
            conflict_paths: records.conflict_paths,
            messages: records.messages,
        })
    }
}

/// Read the `merge-tree --stdin` header, path section, and optional message section.
/// Each section ends with an empty NUL record.
fn read_merge_reply(
    output: &mut impl BufRead,
    messages: MergeTreeMessages,
) -> io::Result<MergeTreeRecords> {
    let status = read_merge_field(output)?;
    let tree = read_merge_field(output)?;
    if status.is_empty() || tree.is_empty() {
        return Err(io::Error::other("incomplete batch reply"));
    }

    let mut conflict_paths = Vec::new();
    loop {
        let path = read_merge_field(output)?;
        if path.is_empty() {
            break;
        }
        conflict_paths.push(path);
    }
    let messages = match messages {
        MergeTreeMessages::Omit => Vec::new(),
        MergeTreeMessages::Include => read_merge_messages(output)?,
    };
    Ok(MergeTreeRecords {
        status,
        tree,
        conflict_paths,
        messages,
    })
}

/// Read the path count, paths, type, and message of each `merge-tree -z` record.
fn read_merge_messages(output: &mut impl BufRead) -> io::Result<Vec<MergeTreeMessage>> {
    let mut messages = Vec::new();
    loop {
        let count = read_merge_field(output)?;
        if count.is_empty() {
            return Ok(messages);
        }
        let count: usize = str::from_utf8(&count)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| io::Error::other("invalid message path count"))?;
        let mut paths = Vec::new();
        for _ in 0..count {
            let path = read_merge_field(output)?;
            if path.is_empty() {
                return Err(io::Error::other("invalid empty message path"));
            }
            paths.push(path);
        }
        let kind = read_merge_field(output)?;
        let detail = read_merge_field(output)?;
        if kind.is_empty() || detail.is_empty() {
            return Err(io::Error::other("incomplete message"));
        }
        messages.push(MergeTreeMessage { paths, kind });
    }
}

fn read_merge_field(output: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut field = Vec::new();
    if output.read_until(0, &mut field)? == 0 || field.pop() != Some(0) {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(field)
}

/// Return every commit that would become reachable from `proposed` but not `previous`.
pub(crate) fn newly_reachable_commits(
    repository_root: &Path,
    previous: &GitObjectId,
    proposed: &GitObjectId,
) -> Result<Vec<GitObjectId>, GitError> {
    let arguments = vec![
        GIT_REV_LIST_COMMAND.to_owned(),
        proposed.to_string(),
        format!("{GIT_EXCLUDE_REVISION_PREFIX}{previous}"),
    ];
    let reply = command::query(repository_root, arguments)?.success()?;
    let output = reply.output;
    GitOutputSource::Child(&reply.source).commits(output.stdout)
}

/// Return the commits of `commits` that no local branch and no commit of `worktree_heads` reaches.
///
/// One Git process answers for all commits.
pub(crate) fn commits_without_branch(
    repository_root: &Path,
    commits: Vec<GitObjectId>,
    worktree_heads: &[GitObjectId],
) -> Result<Vec<GitObjectId>, GitError> {
    if commits.is_empty() {
        return Ok(commits);
    }
    // A removed worktree can name a HEAD that Git no longer has.
    let arguments = [
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_IGNORE_MISSING_ARG.to_owned(),
    ]
    .into_iter()
    .chain(commits.iter().map(ToString::to_string))
    .chain([GIT_NOT_ARG.to_owned(), GIT_BRANCHES_ARG.to_owned()])
    .chain(worktree_heads.iter().map(ToString::to_string))
    .collect::<Vec<_>>();
    let reply = command::query(repository_root, arguments)?.success()?;
    let output = reply.output;
    let unreachable = GitOutputSource::Child(&reply.source).commits(output.stdout)?;
    Ok(commits
        .into_iter()
        .filter(|commit| unreachable.contains(commit))
        .collect())
}

/// Return every commit reachable from a proposed initial trunk object.
pub(crate) fn reachable_commits(
    repository_root: &Path,
    proposed: &GitObjectId,
) -> Result<Vec<GitObjectId>, GitError> {
    let arguments = vec![GIT_REV_LIST_COMMAND.to_owned(), proposed.to_string()];
    let reply = command::query(repository_root, arguments)?.success()?;
    let output = reply.output;
    GitOutputSource::Child(&reply.source).commits(output.stdout)
}

/// Compute every worktree head's live relationship to trunk with one parent walk.
pub(crate) fn ahead_behind_for_heads(
    repository_root: &Path,
    trunk: &GitObjectId,
    worktree_heads: &[GitObjectId],
) -> Vec<AheadBehind> {
    if worktree_heads.is_empty() {
        return Vec::new();
    }
    let tips = std::iter::once(trunk)
        .chain(worktree_heads)
        .collect::<Vec<_>>();
    let Ok(commit_ancestry_graph) = tip_ancestry_graph(repository_root, &tips) else {
        return vec![AheadBehind::Unavailable; worktree_heads.len()];
    };
    if !commit_ancestry_graph.contains(trunk) {
        return vec![AheadBehind::Unavailable; worktree_heads.len()];
    }
    let trunk_ancestors = commit_ancestry_graph.ancestors_including(trunk);
    worktree_heads
        .iter()
        .map(|worktree_head| {
            if !commit_ancestry_graph.contains(worktree_head) {
                return AheadBehind::Unavailable;
            }
            let worktree_ancestors = commit_ancestry_graph.ancestors_including(worktree_head);
            if trunk_ancestors.is_disjoint(&worktree_ancestors) {
                return AheadBehind::Unrelated;
            }
            let Ok(ahead) = u64::try_from(worktree_ancestors.difference(&trunk_ancestors).count())
            else {
                return AheadBehind::Unavailable;
            };
            let Ok(behind) = u64::try_from(trunk_ancestors.difference(&worktree_ancestors).count())
            else {
                return AheadBehind::Unavailable;
            };
            AheadBehind::Counts { ahead, behind }
        })
        .collect()
}

/// Determine whether one commit is an ancestor of another.
///
/// Git counts a commit as its own ancestor, so the same commit on both sides answers
/// `Reachability::Ancestor` without starting git.
pub(crate) fn reachability(
    repository_root: &Path,
    ancestor: &GitObjectId,
    descendant: &GitObjectId,
) -> Result<Reachability, GitError> {
    classify_ancestry(repository_root, ancestor, descendant, |_| {
        Ok(Reachability::ObjectUnknown)
    })
}

impl Reachability {
    /// Keep the Git error for the release message.
    pub(crate) fn for_release(
        root: &Path,
        ancestor: &GitObjectId,
        descendant: &GitObjectId,
    ) -> Result<Self, GitError> {
        classify_ancestry(root, ancestor, descendant, |reply| {
            if reply.output.stderr.is_empty() {
                return Err(GitError::CommandFailed {
                    command: reply.source,
                    stderr:  format!("Git returned {}", reply.output.status),
                });
            }
            Err(reply.failure())
        })
    }
}

fn classify_ancestry(
    repository_root: &Path,
    ancestor: &GitObjectId,
    descendant: &GitObjectId,
    unexpected_exit: impl FnOnce(GitReply) -> Result<Reachability, GitError>,
) -> Result<Reachability, GitError> {
    if ancestor == descendant {
        return Ok(Reachability::Ancestor);
    }
    let reply = ancestry_output(
        repository_root,
        &ancestor.to_string(),
        &descendant.to_string(),
    )?;
    if reply.output.status.success() {
        Ok(Reachability::Ancestor)
    } else if reply.output.status.code() == Some(GIT_NOT_ANCESTOR_EXIT_CODE) {
        Ok(Reachability::NotAncestor)
    } else {
        unexpected_exit(reply)
    }
}

pub(super) fn ancestry_output(
    repository_root: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<GitReply, GitError> {
    command::query(
        repository_root,
        [
            GIT_MERGE_BASE_COMMAND,
            GIT_IS_ANCESTOR_ARG,
            ancestor,
            descendant,
        ],
    )
}

/// Why one target expression named no commit for candidates to be classified against.
enum UnusableCommitTarget {
    /// No object resolves from the target expression.
    Missing,
    /// More than one object matches the target expression.
    Ambiguous,
    /// The target expression resolves, but not to a commit object.
    WrongType { object_type: String },
}

impl UnusableCommitTarget {
    /// State the unusable target as the answer every caller reads.
    fn into_reachability(self) -> CommitTargetReachability {
        match self {
            Self::Missing => CommitTargetReachability::Missing,
            Self::Ambiguous => CommitTargetReachability::Ambiguous,
            Self::WrongType { object_type } => CommitTargetReachability::WrongType { object_type },
        }
    }
}

/// One target expression resolved on its own, before any candidate is classified.
enum SoleCommitTarget {
    /// The expression names one commit.
    Resolved(GitObjectId),
    /// The expression names nothing this module can classify candidates against.
    Unusable(UnusableCommitTarget),
}

impl From<CommitObjectResolution> for SoleCommitTarget {
    fn from(commit_object_resolution: CommitObjectResolution) -> Self {
        match commit_object_resolution {
            CommitObjectResolution::Resolved(target) => Self::Resolved(target),
            CommitObjectResolution::Missing => Self::Unusable(UnusableCommitTarget::Missing),
            CommitObjectResolution::Ambiguous => Self::Unusable(UnusableCommitTarget::Ambiguous),
            CommitObjectResolution::WrongType { object_type } => {
                Self::Unusable(UnusableCommitTarget::WrongType { object_type })
            },
        }
    }
}

/// A completed target-history read, before its failure case has been diagnosed.
enum TargetHistoryRead {
    /// The revision walk produced the target commit and its parent links.
    Walked(ResolvedTargetCommitHistory),
    /// The walk failed; only a second look at the target says whether that is an error.
    Failed(GitError),
}

/// Resolve one target expression through an object batch of its own.
fn sole_commit_target(
    repository_snapshot: &RepositorySnapshot,
    target_expression: &str,
) -> Result<SoleCommitTarget, GitError> {
    let [commit_object_resolution] = repository_snapshot
        .resolve_commit_objects(&[target_expression.to_owned()])?
        .try_into()
        .map_err(|resolutions: Vec<_>| GitError::InvalidBatchObjectCount {
            root:     repository_snapshot.repository_root().to_owned(),
            expected: 1,
            actual:   resolutions.len(),
        })?;
    Ok(SoleCommitTarget::from(commit_object_resolution))
}

/// Answer for a target with no candidates, which needs no history walk at all.
fn uncontested_commit_target_reachability(
    repository_snapshot: &RepositorySnapshot,
    target_expression: &str,
) -> Result<CommitTargetReachabilityObservation, GitError> {
    let reachability = match sole_commit_target(repository_snapshot, target_expression)? {
        SoleCommitTarget::Resolved(target) => CommitTargetReachability::Resolved {
            target,
            candidates: Vec::new(),
        },
        SoleCommitTarget::Unusable(unusable) => unusable.into_reachability(),
    };
    Ok(CommitTargetReachabilityObservation {
        reachability,
        resolved_candidates: ResolvedBatchCommitCandidates::default(),
        target_histories: PhaseStartTargetFirstParentHistories::default(),
    })
}

/// Read the target's ancestry graph and the candidate object batch at the same time.
fn read_target_history_and_candidates(
    repository_snapshot: &RepositorySnapshot,
    target_expression: &str,
    candidate_expressions: &[String],
) -> Result<(TargetHistoryRead, Vec<CommitObjectResolution>), GitError> {
    thread::scope(|scope| {
        let target_history_worker = scope.spawn(|| {
            target_commit_history(repository_snapshot.repository_root(), target_expression)
        });
        let candidate_resolution_worker =
            scope.spawn(|| repository_snapshot.resolve_commit_objects(candidate_expressions));
        let target_history =
            target_history_worker
                .join()
                .map_err(|_| GitError::ConcurrentReadWorkerPanicked {
                    root:     repository_snapshot.repository_root().to_owned(),
                    activity: "read target commit history",
                })?;
        let candidate_resolutions = candidate_resolution_worker.join().map_err(|_| {
            GitError::ConcurrentReadWorkerPanicked {
                root:     repository_snapshot.repository_root().to_owned(),
                activity: "resolve candidate commit objects",
            }
        })??;
        let target_history = match target_history {
            Ok(target_history) => TargetHistoryRead::Walked(target_history),
            Err(git_error) => TargetHistoryRead::Failed(git_error),
        };
        Ok::<_, GitError>((target_history, candidate_resolutions))
    })
}

/// Decide whether a failed history walk is an error or an unusable target expression.
fn diagnose_failed_target_history(
    repository_snapshot: &RepositorySnapshot,
    target_expression: &str,
    git_error: GitError,
    resolved_batch_commit_candidates: ResolvedBatchCommitCandidates,
) -> Result<CommitTargetReachabilityObservation, GitError> {
    match sole_commit_target(repository_snapshot, target_expression)? {
        SoleCommitTarget::Resolved(_) => Err(git_error),
        SoleCommitTarget::Unusable(unusable) => Ok(CommitTargetReachabilityObservation {
            reachability:        unusable.into_reachability(),
            resolved_candidates: resolved_batch_commit_candidates,
            target_histories:    PhaseStartTargetFirstParentHistories::default(),
        }),
    }
}

/// Classify every candidate against the target's own line of descent.
fn classify_candidates_against_target(
    target: &GitObjectId,
    target_history: CommitAncestryGraph,
    candidate_resolutions: Vec<CommitObjectResolution>,
) -> (
    PhaseStartTargetFirstParentHistories,
    Vec<CommitCandidateReachability>,
) {
    let intervals = target_history.first_parent_intervals_after(
        target,
        candidate_resolutions
            .iter()
            .filter_map(|commit_object_resolution| match commit_object_resolution {
                CommitObjectResolution::Resolved(candidate)
                    if target_history.contains(candidate) =>
                {
                    Some(candidate)
                },
                CommitObjectResolution::Resolved(_)
                | CommitObjectResolution::Missing
                | CommitObjectResolution::Ambiguous
                | CommitObjectResolution::WrongType { .. } => None,
            }),
    );
    let candidates = candidate_resolutions
        .into_iter()
        .map(|commit_object_resolution| match commit_object_resolution {
            CommitObjectResolution::Resolved(candidate) if target_history.contains(&candidate) => {
                CommitCandidateReachability::Ancestor
            },
            CommitObjectResolution::Resolved(_) => CommitCandidateReachability::NotAncestor,
            CommitObjectResolution::Missing => CommitCandidateReachability::Missing,
            CommitObjectResolution::Ambiguous => CommitCandidateReachability::Ambiguous,
            CommitObjectResolution::WrongType { object_type } => {
                CommitCandidateReachability::WrongType { object_type }
            },
        })
        .collect();
    let phase_start_target_first_parent_histories = PhaseStartTargetFirstParentHistories {
        intervals,
        target_merge: OnceLock::new(),
        candidate_history: HistoricalCandidateHistory::Available(ResolvedTargetCommitHistory {
            target: target.clone(),
            graph:  target_history,
        }),
    };
    (phase_start_target_first_parent_histories, candidates)
}

fn commit_target_reachability(
    repository_snapshot: &RepositorySnapshot,
    target_expression: &str,
    candidate_ancestors: &[GitObjectId],
) -> Result<CommitTargetReachabilityObservation, GitError> {
    let candidate_expressions = candidate_ancestors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    if candidate_expressions.is_empty() {
        return uncontested_commit_target_reachability(repository_snapshot, target_expression);
    }
    let (target_history, candidate_resolutions) = read_target_history_and_candidates(
        repository_snapshot,
        target_expression,
        &candidate_expressions,
    )?;
    let resolved_batch_commit_candidates = ResolvedBatchCommitCandidates(
        candidate_resolutions
            .iter()
            .filter_map(|commit_object_resolution| match commit_object_resolution {
                CommitObjectResolution::Resolved(candidate) => Some(candidate.clone()),
                CommitObjectResolution::Missing
                | CommitObjectResolution::Ambiguous
                | CommitObjectResolution::WrongType { .. } => None,
            })
            .collect(),
    );
    let ResolvedTargetCommitHistory {
        target,
        graph: target_history,
    } = match target_history {
        TargetHistoryRead::Walked(target_history) => target_history,
        TargetHistoryRead::Failed(git_error) => {
            return diagnose_failed_target_history(
                repository_snapshot,
                target_expression,
                git_error,
                resolved_batch_commit_candidates,
            );
        },
    };
    if candidate_resolutions.is_empty() {
        return Ok(CommitTargetReachabilityObservation {
            reachability:        CommitTargetReachability::Resolved {
                target,
                candidates: Vec::new(),
            },
            resolved_candidates: resolved_batch_commit_candidates,
            target_histories:    PhaseStartTargetFirstParentHistories::default(),
        });
    }
    let (phase_start_target_first_parent_histories, candidates) =
        classify_candidates_against_target(&target, target_history, candidate_resolutions);
    Ok(CommitTargetReachabilityObservation {
        reachability:        CommitTargetReachability::Resolved { target, candidates },
        resolved_candidates: resolved_batch_commit_candidates,
        target_histories:    phase_start_target_first_parent_histories,
    })
}

fn target_commit_history(
    repository_root: &Path,
    target_expression: &str,
) -> Result<ResolvedTargetCommitHistory, GitError> {
    match history::read(repository_root, target_expression)? {
        RepositoryRead::InProcess(history) => {
            return Ok(ResolvedTargetCommitHistory {
                target: history.target,
                graph:  CommitAncestryGraph {
                    parents_by_commit: history.parents,
                    ..CommitAncestryGraph::default()
                },
            });
        },
        RepositoryRead::GitRequired(_) => {},
    }
    let arguments = [
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_PARENTS_ARG.to_owned(),
        target_expression.to_owned(),
    ];
    let reply = command::query(repository_root, arguments)?.success()?;
    let output = reply.output;
    let source = GitOutputSource::Child(&reply.source);
    let output_text = source.text(output.stdout)?;
    let target = output_text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .ok_or_else(|| GitError::MissingTargetCommitHistory {
            source: reply.source.clone(),
            target: target_expression.to_owned(),
        })?;
    let target = source.object_id(target)?;
    let graph = CommitAncestryGraph::parse(source, &output_text)?;
    Ok(ResolvedTargetCommitHistory { target, graph })
}

/// Classify every candidate ancestor against one target with a fixed number of git invocations.
pub(crate) fn reachability_to_target(
    repository_snapshot: &RepositorySnapshot,
    candidate_ancestors: &[GitObjectId],
    target: &GitObjectId,
) -> Result<Vec<Reachability>, GitError> {
    if candidate_ancestors.is_empty() {
        return Ok(Vec::new());
    }
    let mut queried_objects = Vec::with_capacity(candidate_ancestors.len() + 1);
    queried_objects.extend(candidate_ancestors.iter().cloned());
    queried_objects.push(target.clone());
    let object_availability = repository_snapshot.commit_availability(&queried_objects)?;
    let Some((target_commit_availability, candidate_availability)) =
        object_availability.split_last()
    else {
        return Err(GitError::InvalidBatchObjectCount {
            root:     repository_snapshot.repository_root().to_owned(),
            expected: queried_objects.len(),
            actual:   0,
        });
    };
    if matches!(
        target_commit_availability,
        CommitAvailability::ObjectUnknown
    ) {
        return Ok(vec![Reachability::ObjectUnknown; candidate_ancestors.len()]);
    }
    // `candidate_ancestors` all equal to `target` need no walk because a resolved commit contains
    // itself. Retried claims commonly ask only about this same head, so they need no ancestry
    // walk after object availability.
    if candidate_ancestors
        .iter()
        .all(|candidate| candidate == target)
    {
        return Ok(vec![Reachability::Ancestor; candidate_ancestors.len()]);
    }
    let target_history =
        target_commit_history(repository_snapshot.repository_root(), &target.to_string())?.graph;
    Ok(candidate_ancestors
        .iter()
        .zip(candidate_availability)
        .map(|(candidate_ancestor, availability)| match availability {
            CommitAvailability::Available if target_history.contains(candidate_ancestor) => {
                Reachability::Ancestor
            },
            CommitAvailability::Available => Reachability::NotAncestor,
            CommitAvailability::ObjectUnknown => Reachability::ObjectUnknown,
        })
        .collect())
}

/// Read each phase start's complete `anchor..target` membership through one graph.
pub(crate) fn incursion_range_commits(
    repository_root: &Path,
    anchors: &[GitObjectId],
    target: &GitObjectId,
) -> Result<Vec<HashSet<GitObjectId>>, GitError> {
    let tips = std::iter::once(target).chain(anchors).collect::<Vec<_>>();
    let graph = tip_ancestry_graph(repository_root, &tips)?;
    Ok(graph.ranges(anchors.iter(), target))
}

pub(crate) struct UnitWriteHistory {
    pub(crate) ranges:   Vec<HashSet<GitObjectId>>,
    pub(crate) boundary: PathLogRange,
}

pub(crate) fn unit_write_history(
    root: &Path,
    target: &GitObjectId,
    integration: &[GitObjectId],
    starts: &[GitObjectId],
) -> Result<UnitWriteHistory, GitError> {
    let anchors = integration.iter().chain(starts);
    let tips = std::iter::once(target)
        .chain(anchors.clone())
        .collect::<Vec<_>>();
    let graph = tip_ancestry_graph(root, &tips)?;
    Ok(UnitWriteHistory {
        ranges:   graph.ranges(anchors, target),
        boundary: graph.boundary_after(target, starts, GraphScope::AllTips),
    })
}

/// Read the commits that one or more `start..tip` intervals contain through one graph.
pub(crate) fn commits_in_intervals(
    repository_root: &Path,
    intervals: &[(&GitObjectId, &GitObjectId)],
) -> Result<HashSet<GitObjectId>, GitError> {
    if intervals.is_empty() {
        return Ok(HashSet::new());
    }
    let tips = intervals
        .iter()
        .flat_map(|&interval| <[_; 2]>::from(interval))
        .collect::<Vec<_>>();
    let commit_ancestry_graph = tip_ancestry_graph(repository_root, &tips)?;
    Ok(intervals
        .iter()
        .flat_map(|&(start, tip)| commit_ancestry_graph.commits_between(start, tip))
        .collect())
}

/// List target commits that are not reachable from the origin-classification basis.
pub(crate) fn commits_outside_origin_basis(
    repository_root: &Path,
    origin_basis: &GitObjectId,
    target: &GitObjectId,
    local_target_upstream: &LocalTargetUpstream,
) -> Result<HashSet<GitObjectId>, GitError> {
    let range = format!("{origin_basis}{GIT_ANCESTOR_RANGE_INFIX}{target}");
    let mut arguments = vec![GIT_REV_LIST_COMMAND.to_owned(), range];
    if let LocalTargetUpstream::Available(upstream) = local_target_upstream {
        arguments.push(format!("{GIT_EXCLUDE_REVISION_PREFIX}{upstream}"));
    }
    let reply = command::query(repository_root, arguments)?;
    let output = &reply.output;
    match (output.status.success(), local_target_upstream) {
        (true, _) => {},
        (false, LocalTargetUpstream::Available(_)) => {
            // `commits_outside_origin_basis` retries with `LocalTargetUpstream::Unavailable` to
            // preserve local evidence: a ref can resolve while an ancestor object is missing.
            return commits_outside_origin_basis(
                repository_root,
                origin_basis,
                target,
                &LocalTargetUpstream::Unavailable,
            );
        },
        (false, LocalTargetUpstream::Unavailable) => {
            return Err(reply.failure());
        },
    }
    let source = GitOutputSource::Child(&reply.source);
    let output_text = source.text(reply.output.stdout)?;
    output_text
        .lines()
        .map(|line| source.object_id(line))
        .collect()
}

/// Classify successor heads against every protected predecessor tip in one revision walk.
pub(crate) fn descendant_commits(
    repository_root: &Path,
    predecessors: &[ProtectedTipSuccessorHeads<'_>],
) -> Result<Vec<ProtectedTipSuccessorHeadClassification>, GitError> {
    if predecessors.is_empty() {
        return Ok(Vec::new());
    }
    let tips = predecessors
        .iter()
        .flat_map(|predecessor| {
            std::iter::once(predecessor.protected_tip).chain(predecessor.successor_heads)
        })
        .collect::<Vec<_>>();
    let commit_ancestry_graph = tip_ancestry_graph(repository_root, &tips)?;
    Ok(predecessors
        .iter()
        .map(|predecessor| {
            if !commit_ancestry_graph.contains(predecessor.protected_tip) {
                return ProtectedTipSuccessorHeadClassification::AncestorObjectUnknown;
            }
            ProtectedTipSuccessorHeadClassification::Classified(
                predecessor
                    .successor_heads
                    .iter()
                    .map(|successor_head| {
                        if !commit_ancestry_graph.contains(successor_head) {
                            return CandidateHeadReachability::ObjectUnknown(
                                successor_head.clone(),
                            );
                        }
                        if commit_ancestry_graph
                            .ancestors_including(successor_head)
                            .contains(predecessor.protected_tip)
                        {
                            CandidateHeadReachability::Descendant {
                                head:                                successor_head.clone(),
                                first_parent_commits_after_ancestor: commit_ancestry_graph
                                    .first_parent_commits_after(
                                        successor_head,
                                        predecessor.protected_tip,
                                    ),
                            }
                        } else {
                            CandidateHeadReachability::NotDescendant(successor_head.clone())
                        }
                    })
                    .collect(),
            )
        })
        .collect())
}

/// The phase of each checkpoint at the start of this pass.
pub(crate) struct RewriteJudgmentHistory(HashMap<(GitObjectId, GitObjectId), RewritePhaseRange>);

impl RewriteJudgmentHistory {
    pub(crate) fn read(root: &Path, ranges: &[(&GitObjectId, &GitObjectId)]) -> Self {
        let phases = ranges
            .iter()
            .map(|(start, tip)| PhaseTips {
                start,
                tips: std::slice::from_ref(tip),
            })
            .collect::<Vec<_>>();
        let checkpoints = ranges
            .iter()
            .map(|&(start, tip)| (start.clone(), tip.clone()));
        Self(
            checkpoints
                .zip(rewrite_phase_ranges(root, &phases))
                .collect(),
        )
    }

    /// An earlier marker can move the checkpoint outside the original ranges.
    pub(crate) fn phase(&self, start: &GitObjectId, tip: &GitObjectId) -> &RewritePhaseRange {
        self.0
            .get(&(start.clone(), tip.clone()))
            .unwrap_or(&RewritePhaseRange::Unavailable)
    }
}

/// The commits that can identify a pending rewrite of one reservation.
///
/// A held HEAD above this phase can include commits from another phase of the same worktree.
/// A new commit of that phase then gets one more ref.
pub(crate) struct RewritePhase<'commit> {
    start:  &'commit GitObjectId,
    unread: Vec<&'commit GitObjectId>,
    known:  HashSet<GitObjectId>,
}

impl<'commit> RewritePhase<'commit> {
    /// Keep each recorded tip even if Git no longer has the commit.
    pub(crate) fn new(
        start: &'commit GitObjectId,
        tips: impl Iterator<Item = &'commit GitObjectId>,
        mut judged: HashSet<GitObjectId>,
    ) -> Self {
        let unread = tips.filter(|tip| judged.insert((*tip).clone())).collect();
        Self {
            start,
            unread,
            known: judged,
        }
    }

    /// Read only tips that the judgments did not cover.
    pub(crate) fn read_all(root: &Path, phases: &mut [Self]) {
        let requests = phases
            .iter()
            .filter(|phase| !phase.unread.is_empty())
            .map(|phase| PhaseTips {
                start: phase.start,
                tips:  &phase.unread,
            })
            .collect::<Vec<_>>();
        let ranges = rewrite_phase_ranges(root, &requests);
        let unread = phases.iter_mut().filter(|phase| !phase.unread.is_empty());
        for (phase, range) in unread.zip(ranges) {
            if let RewritePhaseRange::Known(commits) = range {
                phase.known.extend(commits);
            }
        }
    }

    pub(crate) fn known_commits(self) -> HashSet<GitObjectId> { self.known }
}

/// Git reads all endpoints together. Retry each phase alone only if that Git process fails.
fn rewrite_phase_ranges(root: &Path, phases: &[PhaseTips<'_>]) -> Vec<RewritePhaseRange> {
    if phases.is_empty() {
        return Vec::new();
    }
    match history::rewrite_ranges(root, phases) {
        Ok(RepositoryRead::InProcess(ranges)) => ranges,
        Ok(RepositoryRead::GitRequired(requirement)) => {
            let read = |phases: &[PhaseTips<'_>]| {
                let endpoints = phases
                    .iter()
                    .flat_map(|phase| {
                        std::iter::once(phase.start).chain(phase.tips.iter().copied())
                    })
                    .collect::<Vec<_>>();
                requirement.execute(|| git_tip_ancestry_graph(root, &endpoints))
            };
            let shared = read(phases);
            phases
                .iter()
                .map(|phase| {
                    if let Ok(graph) = &shared {
                        return git_phase_range(graph, phase);
                    }
                    read(std::slice::from_ref(phase))
                        .map_or(RewritePhaseRange::Unavailable, |graph| {
                            git_phase_range(&graph, phase)
                        })
                })
                .collect()
        },
        Err(_) => phases
            .iter()
            .map(|_| RewritePhaseRange::Unavailable)
            .collect(),
    }
}

fn git_phase_range(graph: &CommitAncestryGraph, phase: &PhaseTips<'_>) -> RewritePhaseRange {
    if !graph.contains(phase.start) || !phase.tips.iter().any(|tip| graph.contains(tip)) {
        return RewritePhaseRange::Unavailable;
    }
    RewritePhaseRange::Known(
        phase
            .tips
            .iter()
            .filter(|tip| graph.contains(tip))
            .flat_map(|tip| graph.commits_between(phase.start, tip))
            .collect(),
    )
}

/// Keep `FirstParentChain::Unavailable` for each interval that `history::holder_chains` or
/// `git_holder_chain` cannot prove.
fn read_missing_holder_chains(
    root: &Path,
    missing: &[(usize, &GitObjectId, &GitObjectId)],
    chains: &mut [FirstParentChain],
) {
    if missing.is_empty() {
        return;
    }
    let Ok(RepositoryRead::GitRequired(reason)) = history::holder_chains(root, missing, chains)
    else {
        return;
    };
    // A shared rev-list exclusion could hide part of another holder's interval.
    for &(index, start, tip) in missing {
        chains[index] = reason
            .execute(|| git_holder_chain(root, start, tip))
            .unwrap_or(FirstParentChain::Unavailable);
    }
}

/// Give each interval one deadline. Git excludes the start but prints its parent link.
fn git_holder_chain(
    root: &Path,
    start: &GitObjectId,
    tip: &GitObjectId,
) -> Result<FirstParentChain, GitError> {
    let reply = command::query(
        root,
        [
            GIT_REV_LIST_COMMAND.to_owned(),
            GIT_FIRST_PARENT_ARG.to_owned(),
            GIT_PARENTS_ARG.to_owned(),
            tip.to_string(),
            format!("{GIT_EXCLUDE_REVISION_PREFIX}{start}"),
        ],
    )?
    .success()?;
    let source = GitOutputSource::Child(&reply.source);
    let output = source.text(reply.output.stdout)?;
    let graph = CommitAncestryGraph::parse(source, &output)?;
    let boundary = output
        .lines()
        .next_back()
        .and_then(|line| line.split_whitespace().nth(1))
        .map(|id| source.object_id(id))
        .transpose()?;
    if boundary.as_ref() == Some(start) && graph.contains(tip) {
        Ok(FirstParentChain::Known(
            graph.parents_by_commit.into_keys().collect(),
        ))
    } else {
        Ok(FirstParentChain::Unavailable)
    }
}

/// Read the parent links reachable from exact tips in one walk. Git walks only the
/// histories that the in-process reader leaves to Git.
fn tip_ancestry_graph(
    repository_root: &Path,
    tips: &[&GitObjectId],
) -> Result<CommitAncestryGraph, GitError> {
    match history::read_tips(repository_root, tips)? {
        RepositoryRead::InProcess(parents_by_commit) => Ok(CommitAncestryGraph {
            parents_by_commit,
            ..CommitAncestryGraph::default()
        }),
        RepositoryRead::GitRequired(requirement) => {
            requirement.execute(|| git_tip_ancestry_graph(repository_root, tips))
        },
    }
}

fn git_tip_ancestry_graph(
    repository_root: &Path,
    tips: &[&GitObjectId],
) -> Result<CommitAncestryGraph, GitError> {
    let input = tips.iter().fold(String::new(), |mut input, tip| {
        let _ = writeln!(input, "{tip}");
        input
    });
    let arguments = [
        GIT_REV_LIST_COMMAND.to_owned(),
        GIT_IGNORE_MISSING_ARG.to_owned(),
        GIT_PARENTS_ARG.to_owned(),
        GIT_STDIN_ARG.to_owned(),
    ];
    let reply =
        command::query_with_input(repository_root, &arguments, input.as_bytes())?.success()?;
    let output = reply.output;
    let source = GitOutputSource::Child(&reply.source);
    let output_text = source.text(output.stdout)?;
    CommitAncestryGraph::parse(source, &output_text)
}

/// The three outcomes of `git merge-base --is-ancestor`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Reachability {
    /// The first commit is reachable from the second.
    Ancestor,
    /// Both objects exist, but the first is not reachable from the second.
    NotAncestor,
    /// Git could not read one or both objects.
    ObjectUnknown,
}

/// One candidate head's relation to a protected predecessor tip.
pub(crate) enum CandidateHeadReachability {
    /// The candidate head contains the protected predecessor tip.
    Descendant {
        /// The classified candidate head.
        head:                                GitObjectId,
        /// Its first-parent interval after the queried ancestor.
        first_parent_commits_after_ancestor: Vec<GitObjectId>,
    },
    /// The candidate head resolves but does not contain the predecessor tip.
    NotDescendant(GitObjectId),
    /// This candidate head does not resolve as a commit.
    ObjectUnknown(GitObjectId),
}

/// The successor heads whose ancestry is evaluated against one protected reservation tip.
pub(crate) struct ProtectedTipSuccessorHeads<'commits> {
    protected_tip:   &'commits GitObjectId,
    successor_heads: &'commits [GitObjectId],
}

impl<'commits> ProtectedTipSuccessorHeads<'commits> {
    pub(crate) const fn new(
        protected_tip: &'commits GitObjectId,
        successor_heads: &'commits [GitObjectId],
    ) -> Self {
        Self {
            protected_tip,
            successor_heads,
        }
    }
}

/// The grouped descendant result for one protected predecessor tip.
pub(crate) enum ProtectedTipSuccessorHeadClassification {
    /// Every candidate head received its own typed reachability result.
    Classified(Vec<CandidateHeadReachability>),
    /// The protected predecessor tip does not resolve as a commit.
    AncestorObjectUnknown,
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::collections::HashSet;
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::ExitStatusExt as _;
    use std::path::Path;
    use std::process::Command;
    use std::process::ExitStatus;
    use std::process::Stdio;

    use tempfile::tempdir;

    use super::AheadBehind;
    use super::CandidateHeadReachability;
    use super::CheckoutChanges;
    use super::CommitAncestryGraph;
    use super::CommitListExtent;
    use super::CompleteHistory;
    use super::GraphScope;
    use super::HEAD_COMMIT_LIMIT;
    use super::HeadCommitRecord;
    use super::LogStarts;
    use super::MAXIMUM_BOUNDARY_COMMITS;
    use super::MergeTreeMessages;
    use super::MergeTreeProcess;
    use super::PathLogRange;
    use super::PhaseTips;
    use super::ProtectedTipSuccessorHeadClassification;
    use super::ProtectedTipSuccessorHeads;
    use super::Reachability;
    use super::RewritePhaseRange;
    use super::UnrecordedCommits;
    use super::WarningCommits;
    use super::ahead_behind_for_heads;
    use super::command;
    use super::descendant_commits;
    use super::head_commit_reachability;
    use super::head_commit_record;
    use super::incursion_range_commits;
    use super::reachability;
    use crate::fixtures;
    use crate::git::CommandDeadlineExt as _;
    use crate::git::GitError;
    use crate::git::RepositorySnapshot;
    use crate::git::fixture;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::HistoryCommit;
    use crate::git::fixture::PRIMARY_PATH;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::git::fixture::SECONDARY_PATH;
    use crate::git::fixture::UNAVAILABLE_OBJECT_ID;
    use crate::ids::GitObjectId;
    use crate::ids::ReservationScopePath;

    #[test]
    fn malformed_merge_replies_name_the_command_once() -> FixtureResult {
        let mut command = command::git_command(super::Path::new("/repo"))?;
        command.arg("merge-tree");
        for (mut reply, expected) in [
            (&b"\0tree\0"[..], "incomplete batch reply"),
            (b"1\0tree\0\0bad\0", "invalid message path count"),
            (b"1\0tree\0\x001\0\0", "invalid empty message path"),
            (b"1\0tree\0\x000\0\0message\0", "incomplete message"),
        ] {
            let error = super::read_merge_reply(&mut reply, MergeTreeMessages::Include)
                .err()
                .ok_or("expected a malformed reply")?;
            assert_eq!(
                command::command_error(&command, error).to_string(),
                format!("Cannot run git merge-tree at /repo: {expected}")
            );
        }
        Ok(())
    }

    #[test]
    fn invalid_batch_status_names_the_merge_tree_directory() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        let git = directory.path().join("git");
        std::fs::write(
            &git,
            "#!/bin/sh\nread -r request\nprintf 'bad\\000tree\\000\\000'\n",
        )?;
        std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))?;
        let child = command::spawn_with_piped_output(
            command::git_command(directory.path())?
                .env("PATH", directory.path())
                .args(["merge-tree", "--stdin"])
                .stdin(Stdio::piped()),
        )?;
        let mut process = MergeTreeProcess::start(child, MergeTreeMessages::Omit)?;
        let object = UNAVAILABLE_OBJECT_ID.parse()?;
        let error = process
            .merge(&object, &object)
            .err()
            .ok_or("expected invalid batch status")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot run git merge-tree at {}: invalid batch status: bad",
                directory.path().display()
            )
        );
        Ok(())
    }

    #[test]
    fn partial_merge_tree_reply_reports_the_exit_status() -> FixtureResult {
        let child = command::spawn_with_piped_output(
            Command::new("sh")
                .args(["-c", "read -r request; printf '1\\000tree'; exit 23"])
                .stdin(Stdio::piped()),
        )?;
        let description = child.command().to_owned();
        let mut process = MergeTreeProcess::start(child, MergeTreeMessages::Include)?;
        let object = UNAVAILABLE_OBJECT_ID.parse()?;
        let error = process
            .merge(&object, &object)
            .err()
            .ok_or("expected a partial reply")?;
        let status = ExitStatus::from_raw(23 << 8);
        assert_eq!(error.to_string(), format!("{description} failed: {status}"));
        Ok(())
    }

    #[test]
    fn silent_merge_tree_failure_names_the_exit_status_in_both_modes() -> FixtureResult {
        let object = UNAVAILABLE_OBJECT_ID.parse()?;
        let status = ExitStatus::from_raw(23 << 8);
        for messages in [MergeTreeMessages::Include, MergeTreeMessages::Omit] {
            let child = command::spawn_with_piped_output(
                Command::new("sh")
                    .args(["-c", "read -r request; exit 23"])
                    .stdin(Stdio::piped()),
            )?;
            let description = child.command().to_owned();
            let mut process = MergeTreeProcess::start(child, messages)?;
            let Err(error @ GitError::CommandFailed { .. }) = process.merge(&object, &object)
            else {
                return Err("expected a merge-tree command failure".into());
            };
            assert_eq!(error.to_string(), format!("{description} failed: {status}"));
        }
        Ok(())
    }

    /// The holder ends when its folder is removed. If the merge waits for the holder, the holder
    /// ends after 300 checks at intervals of 10 ms.
    #[test]
    fn a_holder_of_the_error_pipe_outside_the_group_cannot_hold_a_failed_merge() -> FixtureResult {
        let directory = tempfile::tempdir()?;
        std::fs::write(directory.path().join("hold"), "")?;
        let child = command::spawn_with_piped_output(
            Command::new("bash")
                .args([
                    "-c",
                    "read -r request; set -m; (for ((check = 0; check < 300; check++)); do [ -e hold ] || exit; sleep 0.01; done; : > ended) </dev/null >/dev/null & exit 23",
                ])
                .current_dir(directory.path())
                .stdin(Stdio::piped()),
        )?;
        let mut process = MergeTreeProcess::start(child, MergeTreeMessages::Omit)?;
        let object = UNAVAILABLE_OBJECT_ID.parse()?;

        let Err(GitError::CommandFailed { stderr, .. }) = process.merge(&object, &object) else {
            return Err("the merge must report the failed command".into());
        };

        assert_eq!(stderr, ExitStatus::from_raw(23 << 8).to_string());
        assert!(
            !directory.path().join("ended").exists(),
            "the merge waited for the end of the holder"
        );
        Ok(())
    }

    fn unmerged_branch_paths(
        root: &Path,
        trunk: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<Vec<ReservationScopePath>, GitError> {
        super::observe_unmerged_branch_paths(root, trunk, head).map(|observation| observation.paths)
    }

    /// The lane branch whose history criss-crosses with `main`.
    const CRISS_CROSS_LANE: &str = "lane";

    #[test]
    fn request_batches_open_each_worker_once_and_compute_each_distinct_ancestry_once()
    -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = fixture.phase_start_head.clone();
        fixture.write(PRIMARY_PATH, "middle\n")?;
        let middle = fixture.commit("middle")?;
        fixture.write(PRIMARY_PATH, "tip\n")?;
        let tip = fixture.commit("tip")?;
        let candidates = [
            base.clone(),
            middle.clone(),
            tip.clone(),
            middle.clone(),
            tip.clone(),
        ];
        let expressions = candidates
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        let objects = crate::git::OperationObjectReader::new(fixture.root());
        // These are the native history and object-resolution workers of one graph request.
        let (history, resolved) = std::thread::scope(|scope| {
            let history_worker = scope.spawn(|| {
                let before = crate::git::work::counts();
                let result = super::history::read(fixture.root(), &tip.to_string());
                let after = crate::git::work::counts();
                assert_eq!(after.repository_opens - before.repository_opens, 1);
                result
            });
            let object_worker = scope.spawn(|| {
                let before = crate::git::work::counts();
                let result = objects.resolve(&expressions);
                let after = crate::git::work::counts();
                assert_eq!(after.repository_opens - before.repository_opens, 1);
                result
            });
            (history_worker.join(), object_worker.join())
        });
        let history = history.map_err(|_| "history worker panicked")??;
        let resolved = resolved.map_err(|_| "object worker panicked")??;
        assert_eq!(
            resolved,
            candidates
                .iter()
                .cloned()
                .map(super::CommitObjectResolution::Resolved)
                .collect::<Vec<_>>()
        );
        let super::RepositoryRead::InProcess(history) = history else {
            return Err("ordinary commit history should stay native".into());
        };
        assert!(history.parents.contains_key(&base));
        let before = crate::git::work::counts();
        let successors = [tip.clone(), middle.clone(), tip.clone()];
        let classified = descendant_commits(
            fixture.root(),
            &[
                ProtectedTipSuccessorHeads::new(&base, &successors),
                ProtectedTipSuccessorHeads::new(&middle, &successors),
                ProtectedTipSuccessorHeads::new(&base, &successors),
            ],
        )?;
        let after = crate::git::work::counts();
        assert_eq!(after.ancestor_sets - before.ancestor_sets, 3);
        for (classification, predecessor) in classified.iter().zip([&base, &middle, &base]) {
            let ProtectedTipSuccessorHeadClassification::Classified(answers) = classification
            else {
                return Err("existing predecessor should be classified".into());
            };
            for (answer, successor) in answers.iter().zip(&successors) {
                let CandidateHeadReachability::Descendant {
                    head,
                    first_parent_commits_after_ancestor,
                } = answer
                else {
                    return Err("successor should contain its predecessor".into());
                };
                assert_eq!(head, successor);
                let expected = if predecessor == &middle {
                    if successor == &tip {
                        vec![tip.clone()]
                    } else {
                        Vec::new()
                    }
                } else if successor == &tip {
                    vec![tip.clone(), middle.clone()]
                } else {
                    vec![middle.clone()]
                };
                assert_eq!(first_parent_commits_after_ancestor, &expected);
            }
        }
        Ok(())
    }

    #[test]
    fn an_absent_target_branch_has_no_history_for_a_candidate() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.git(&["update-ref", "refs/heads/refs/heads/topic", "HEAD"])?;
        let repository = RepositorySnapshot::discover(fixture.root())?;
        let observation = super::branch_commit_reachability(
            &repository,
            "topic",
            std::slice::from_ref(&fixture.phase_start_head),
        )?;
        assert_eq!(
            observation.reachability,
            super::CommitTargetReachability::Missing
        );
        Ok(())
    }

    #[test]
    fn the_read_limit_counts_merges_and_a_three_parent_merge_counts_as_work() -> FixtureResult {
        let checkout = tempdir()?;
        // Commits 5 and 8 merge two branches. The last commit merges three branches.
        let history: [HistoryCommit<'_>; HEAD_COMMIT_LIMIT] = [
            (&[], &[]),
            (&[1], &[]),
            (&[1], &[]),
            (&[1], &[]),
            (&[2, 3], &[]),
            (&[5], &[]),
            (&[4], &[]),
            (&[6, 7], &[]),
            (&[8, 7, 4], &[]),
        ];
        let commits = fixture::import_commits(checkout.path(), &history)?;
        let repository = RepositorySnapshot::discover(checkout.path())?;
        let newest = commits[HEAD_COMMIT_LIMIT - 1].clone();
        let branches = ["main"].into();
        for changes in [CheckoutChanges::Clean, CheckoutChanges::Dirty] {
            assert_eq!(
                head_commit_record(&repository, &branches, [], changes)?,
                HeadCommitRecord::Incomplete(UnrecordedCommits::Ordinary(WarningCommits {
                    newest: newest.clone(),
                    older:  [7_usize, 6, 4, 3, 2, 1]
                        .into_iter()
                        .map(|mark| commits[mark - 1].clone())
                        .collect(),
                    extent: CommitListExtent::AtLimit,
                }))
            );
        }
        assert_eq!(
            head_commit_record(
                &repository,
                &branches,
                [&commits[7]],
                CheckoutChanges::Clean
            )?,
            HeadCommitRecord::Incomplete(UnrecordedCommits::Ordinary(WarningCommits {
                newest,
                older: Vec::new(),
                extent: CommitListExtent::Complete,
            }))
        );
        Ok(())
    }

    #[test]
    fn an_absent_branch_cannot_hide_work_only_in_this_checkout() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "local work\n")?;
        let local = fixture.commit("local work")?;
        fixture.git(&["update-ref", "refs/heads/refs/heads/topic", "HEAD"])?;
        let repository = RepositorySnapshot::discover(fixture.root())?;
        assert_eq!(
            head_commit_record(
                &repository,
                &["topic"].into(),
                [&fixture.phase_start_head],
                CheckoutChanges::Clean
            )?,
            HeadCommitRecord::Incomplete(UnrecordedCommits::Ordinary(WarningCommits {
                newest: local,
                older:  Vec::new(),
                extent: CommitListExtent::Complete,
            }))
        );
        Ok(())
    }

    #[test]
    fn identical_reachability_candidates_still_require_an_available_target() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let repository_snapshot = crate::git::RepositorySnapshot::discover(fixture.root())?;
        let head = fixture.phase_start_head;
        let missing = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        assert_eq!(
            super::reachability_to_target(
                &repository_snapshot,
                &[head.clone(), head.clone()],
                &head
            )?,
            vec![Reachability::Ancestor, Reachability::Ancestor],
        );
        assert_eq!(
            super::reachability_to_target(
                &repository_snapshot,
                std::slice::from_ref(&missing),
                &missing
            )?,
            vec![Reachability::ObjectUnknown],
        );
        assert_eq!(
            super::reachability_to_target(&repository_snapshot, &[head.clone(), missing], &head)?,
            vec![Reachability::Ancestor, Reachability::ObjectUnknown],
        );
        Ok(())
    }

    /// The commits that an ancestor walk with a set of commit ids finds.
    fn ancestors_by_id(
        graph: &super::CommitAncestryGraph,
        tip: &GitObjectId,
    ) -> HashSet<GitObjectId> {
        let mut ancestors = HashSet::new();
        let mut pending = vec![tip];
        while let Some(commit) = pending.pop() {
            if ancestors.insert(commit.clone()) {
                pending.extend(graph.parents_by_commit.get(commit).into_iter().flatten());
            }
        }
        ancestors
    }

    fn commit_ids(count: usize) -> Result<Vec<GitObjectId>, Box<dyn std::error::Error>> {
        (1..=count)
            .map(|index| Ok(format!("{index:040x}").parse::<GitObjectId>()?))
            .collect()
    }

    /// Two merging side chains, an unrelated history, the edge of a shallow history, and two
    /// commits that the graph does not name.
    #[test]
    fn ancestor_sets_match_sets_of_commit_ids() -> FixtureResult {
        let ids = commit_ids(200)?;
        let mut parents_by_commit = (0..150)
            .map(|index| {
                let parents = match index {
                    0 => Vec::new(),
                    _ if index % 7 == 0 => vec![ids[index - 1].clone(), ids[index / 2].clone()],
                    _ if index % 5 == 0 => vec![ids[index - 3].clone()],
                    _ => vec![ids[index - 1].clone()],
                };
                (ids[index].clone(), parents)
            })
            .collect::<HashMap<_, _>>();
        // The unrelated history starts at 160. The parent of 170 has no links.
        parents_by_commit.insert(ids[160].clone(), Vec::new());
        parents_by_commit.insert(ids[161].clone(), vec![ids[160].clone()]);
        parents_by_commit.insert(ids[170].clone(), vec![ids[171].clone(), ids[20].clone()]);
        let graph = super::CommitAncestryGraph {
            parents_by_commit,
            ..super::CommitAncestryGraph::default()
        };
        let tips = [0, 13, 14, 97, 148, 149, 160, 161, 170, 171, 190, 191].map(|index| &ids[index]);
        for tip in tips {
            let ancestors = graph.ancestors_including(tip);
            let expected = ancestors_by_id(&graph, tip);
            for commit in &ids {
                assert_eq!(ancestors.contains(commit), expected.contains(commit));
            }
            for other_tip in tips {
                let other = graph.ancestors_including(other_tip);
                let other_expected = ancestors_by_id(&graph, other_tip);
                let difference = ancestors.difference(&other).collect::<Vec<_>>();
                let intersection = ancestors.intersection(&other).collect::<Vec<_>>();
                assert_eq!(difference.len() + intersection.len(), expected.len());
                assert_eq!(
                    difference.into_iter().collect::<HashSet<_>>(),
                    expected.difference(&other_expected).collect::<HashSet<_>>()
                );
                assert_eq!(
                    intersection.into_iter().collect::<HashSet<_>>(),
                    expected
                        .intersection(&other_expected)
                        .collect::<HashSet<_>>()
                );
                assert_eq!(
                    ancestors.is_disjoint(&other),
                    expected.is_disjoint(&other_expected)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn missing_parents_and_separate_roots_require_complete_logs() -> FixtureResult {
        let ids = commit_ids(3)?;
        let (head, parent, start) = (&ids[0], &ids[1], &ids[2]);
        let starts = std::slice::from_ref(start);
        let incomplete = CommitAncestryGraph {
            parents_by_commit: HashMap::from([(head.clone(), vec![start.clone()])]),
            ..CommitAncestryGraph::default()
        };
        assert!(matches!(
            incomplete.boundary_after(head, starts, GraphScope::HeadOnly),
            PathLogRange::Complete(CompleteHistory::MissingObject)
        ));
        let mut links = HashMap::from([(head.clone(), Vec::new())]);
        let range = |links| {
            CommitAncestryGraph {
                parents_by_commit: links,
                ..CommitAncestryGraph::default()
            }
            .boundary_after(head, starts, GraphScope::AllTips)
        };
        assert!(matches!(
            range(links.clone()),
            PathLogRange::Complete(CompleteHistory::MissingObject)
        ));
        links.insert(head.clone(), vec![parent.clone()]);
        links.insert(start.clone(), Vec::new());
        assert!(matches!(
            range(links.clone()),
            PathLogRange::Complete(CompleteHistory::MissingObject)
        ));
        links.insert(parent.clone(), Vec::new());
        assert!(matches!(
            range(links),
            PathLogRange::Complete(CompleteHistory::SeparateRoots {
                commits: 2,
                starts:  LogStarts::Known {
                    starts_in_head:     0,
                    starts_beside_head: 1,
                },
            })
        ));
        Ok(())
    }

    /// Each new commit merges one more old commit, so the boundary names every old commit.
    #[test]
    fn a_long_boundary_gives_no_limit() -> FixtureResult {
        for (count, named) in [
            (MAXIMUM_BOUNDARY_COMMITS, MAXIMUM_BOUNDARY_COMMITS),
            (MAXIMUM_BOUNDARY_COMMITS + 1, 0),
        ] {
            let ids = commit_ids(2 * count)?;
            let (old, new) = ids.split_at(count);
            let start = &old[count - 1];
            let mut parents_by_commit = HashMap::from([
                (old[0].clone(), Vec::new()),
                (new[0].clone(), vec![start.clone(), old[0].clone()]),
            ]);
            for index in 1..count {
                parents_by_commit.insert(old[index].clone(), vec![old[index - 1].clone()]);
                parents_by_commit.insert(
                    new[index].clone(),
                    vec![new[index - 1].clone(), old[index].clone()],
                );
            }
            let graph = super::CommitAncestryGraph {
                parents_by_commit,
                ..super::CommitAncestryGraph::default()
            };
            let range = graph.boundary_after(
                &new[count - 1],
                std::slice::from_ref(start),
                GraphScope::AllTips,
            );
            if named == 0 {
                assert!(matches!(
                    range,
                    PathLogRange::Complete(CompleteHistory::TooManyEdges(_))
                ));
            }
            let boundary = range.excluded();
            assert_eq!(boundary.len(), named);
            assert!(boundary.iter().all(|commit| old.contains(commit)));
        }
        Ok(())
    }

    /// Commit 4 is a merge below the limits, and commit 9 starts a branch at an old commit. The
    /// merge 8 keeps its own text of `f`, and the merge 11 takes back the `f` of the old commit 5.
    #[test]
    fn a_limited_path_log_selects_the_commits_of_the_complete_walk() -> FixtureResult {
        let commits: [HistoryCommit<'_>; 14] = [
            (&[], &[("f", "0"), ("g", "0"), ("h", "0")]),
            (&[1], &[("f", "1")]),
            (&[1], &[("g", "1")]),
            (&[2, 3], &[("g", "1")]),
            (&[4], &[("h", "1")]),
            (&[5], &[("f", "2")]),
            (&[5], &[("g", "2")]),
            (&[7, 6], &[]),
            (&[3], &[("f", "9")]),
            (&[8, 9], &[("f", "1 and 9")]),
            (&[10, 5], &[("f", "1")]),
            (&[11], &[("h", "2")]),
            (&[11], &[("g", "3")]),
            (&[12, 13], &[("g", "3")]),
        ];
        let checkout = tempfile::tempdir()?;
        let commits = fixture::import_commits(checkout.path(), &commits)?;
        let root = checkout.path();
        let (target, first_parent) = (&commits[13], &commits[11]);
        let ancestry =
            head_commit_reachability(&RepositorySnapshot::discover(root)?, &commits[..13])?
                .target_histories;
        for paths in [&["f"][..], &["g"], &["h"], &["f", "g"]] {
            let complete = fixture::path_log(root, target, &[], paths)?;
            for start in [2, 5, 7, 8, 10, 11, 12, 14].map(|mark| &commits[mark - 1]) {
                let ranges =
                    incursion_range_commits(root, &[start.clone(), first_parent.clone()], target)?;
                let expected = complete
                    .iter()
                    .filter(|(commit, _)| ranges.iter().any(|range| range.contains(commit)))
                    .cloned()
                    .collect::<Vec<_>>();
                let boundary = ancestry.path_log_boundary(std::slice::from_ref(start));
                let limited = fixture::path_log(root, target, &boundary, paths)?;
                assert_eq!(limited, expected, "{paths:?} after {start}");
            }
        }
        // The merge 11 has the old parent 5. Without its name in the limit, Git ignores it.
        let starts = &commits[5..7];
        assert_ne!(
            fixture::path_log(root, target, starts, &["f"])?,
            fixture::path_log(root, target, &ancestry.path_log_boundary(starts), &["f"])?
        );
        // An unknown start gives no limit.
        let unknown = UNAVAILABLE_OBJECT_ID.parse()?;
        assert_eq!(ancestry.path_log_boundary(&[unknown]), Vec::new());
        Ok(())
    }

    /// A set of commit ids for each of 200 worktrees would hold more than a million ids.
    #[test]
    fn an_ancestor_set_holds_one_bit_for_each_commit() -> FixtureResult {
        let ids = commit_ids(6_000)?;
        let graph = super::CommitAncestryGraph {
            parents_by_commit: ids
                .iter()
                .enumerate()
                .map(|(index, commit)| {
                    let parent = index.checked_sub(1).map(|parent| ids[parent].clone());
                    (commit.clone(), parent.into_iter().collect())
                })
                .collect(),
            ..super::CommitAncestryGraph::default()
        };
        for tip in ids.iter().rev().take(200) {
            let ancestors = graph.ancestors_including(tip);
            assert!(ancestors.contains(&ids[0]));
            assert!(ancestors.capacity_in_bytes() <= 6_000 / 8 + size_of::<u64>());
        }
        Ok(())
    }

    #[test]
    fn batched_first_parent_intervals_match_individual_walks() -> FixtureResult {
        let ids = (1..=12)
            .map(|index| format!("{index:040x}").parse::<GitObjectId>())
            .collect::<Result<Vec<_>, _>>()?;
        // `links` describes two merging side chains with shared ancestry, an unrelated chain and an
        // absent parent.
        let links: &[(usize, &[usize])] = &[
            (0, &[]),
            (1, &[0]),
            (2, &[1]),
            (3, &[0]),
            (4, &[3, 1]),
            (5, &[2, 4]),
            (6, &[5]),
            (7, &[4, 2]),
            (8, &[6, 7]),
            (9, &[]),
            (10, &[11]),
        ];
        let graph = super::CommitAncestryGraph {
            parents_by_commit: links
                .iter()
                .map(|(commit, parents)| {
                    (
                        ids[*commit].clone(),
                        parents.iter().map(|parent| ids[*parent].clone()).collect(),
                    )
                })
                .collect(),
            ..super::CommitAncestryGraph::default()
        };
        for target in [&ids[8], &ids[10], &ids[0]] {
            let mut candidates = ids.clone();
            candidates.extend([ids[4].clone(), target.clone()]);
            let expected = candidates
                .iter()
                .filter(|candidate| graph.contains(candidate))
                .map(|candidate| {
                    (
                        candidate.clone(),
                        graph.first_parent_commits_after(target, candidate),
                    )
                })
                .collect::<HashMap<_, _>>();
            let resolutions = candidates
                .iter()
                .cloned()
                .map(super::CommitObjectResolution::Resolved)
                .chain([
                    super::CommitObjectResolution::Missing,
                    super::CommitObjectResolution::Ambiguous,
                    super::CommitObjectResolution::WrongType {
                        object_type: "tree".to_owned(),
                    },
                ])
                .collect();
            let (phase_start_target_first_parent_histories, classified) =
                super::classify_candidates_against_target(
                    target,
                    super::CommitAncestryGraph {
                        parents_by_commit: graph.parents_by_commit.clone(),
                        ..super::CommitAncestryGraph::default()
                    },
                    resolutions,
                );
            let intervals = phase_start_target_first_parent_histories.intervals;
            assert_eq!(intervals.ends.len(), expected.len());
            for (candidate, commits) in expected {
                assert_eq!(intervals.get(&candidate), Some(commits.as_slice()));
            }
            let mut expected_classes = candidates
                .iter()
                .map(|candidate| {
                    if graph.contains(candidate) {
                        super::CommitCandidateReachability::Ancestor
                    } else {
                        super::CommitCandidateReachability::NotAncestor
                    }
                })
                .collect::<Vec<_>>();
            expected_classes.extend([
                super::CommitCandidateReachability::Missing,
                super::CommitCandidateReachability::Ambiguous,
                super::CommitCandidateReachability::WrongType {
                    object_type: "tree".to_owned(),
                },
            ]);
            assert_eq!(classified, expected_classes);
        }
        Ok(())
    }

    #[test]
    fn batched_first_parent_intervals_share_ancestry_reads_across_candidates() -> FixtureResult {
        let ids = (1..=6000)
            .map(|index| format!("{index:040x}").parse::<GitObjectId>())
            .collect::<Result<Vec<_>, _>>()?;
        let graph = super::CommitAncestryGraph {
            parents_by_commit: ids
                .iter()
                .enumerate()
                .map(|(index, commit)| {
                    let parents = if index == 0 {
                        Vec::new()
                    } else if index % 3 == 0 {
                        vec![ids[index - 3].clone(), ids[index - 1].clone()]
                    } else {
                        vec![ids[index - 1].clone()]
                    };
                    (commit.clone(), parents)
                })
                .collect(),
            ..super::CommitAncestryGraph::default()
        };
        let target_index = 5997;
        let candidates = (0..60)
            .map(|index| super::CommitObjectResolution::Resolved(ids[index * 99 + 1].clone()))
            .collect();
        let work = crate::test_work::WorkCounter::start();
        let (histories, classified) =
            super::classify_candidates_against_target(&ids[target_index], graph, candidates);
        assert_eq!(histories.intervals.ends.len(), 60);
        assert_eq!(histories.intervals.chain.len(), target_index / 3);
        assert!(
            classified
                .iter()
                .all(|answer| *answer == super::CommitCandidateReachability::Ancestor)
        );
        for index in 0..60 {
            let candidate_index = index * 99;
            let expected = (0..((target_index - candidate_index) / 3))
                .map(|offset| ids[target_index - offset * 3].clone())
                .collect::<Vec<_>>();
            assert_eq!(
                histories.intervals.get(&ids[candidate_index + 1]),
                Some(expected.as_slice())
            );
        }
        // All sixty candidates share the target traversal and memoized boundaries.
        let counts = work.finish();
        assert!(counts.ancestry_parents <= 6_000, "{counts:?}");
        Ok(())
    }

    #[test]
    fn historical_candidate_history_survives_a_phase_start_outside_trunk_ancestry() -> FixtureResult
    {
        let mut fixture = PatchEquivalenceFixture::new()?;
        let original_base = fixture.phase_start_head.clone();
        fixture.write(SECONDARY_PATH, "earlier phase\n")?;
        fixture.phase_start_head = fixture.commit("old phase start")?;
        fixture.write(PRIMARY_PATH, "protected later checkpoint\n")?;
        let protected_tip = fixture.commit("protected later checkpoint")?;
        fixture.reset_to(&original_base)?;
        fixture.write("docs/new-base.md", "new trunk base\n")?;
        fixture.commit("advance trunk before rewrite")?;
        fixture.write(SECONDARY_PATH, "earlier phase\n")?;
        fixture.commit("rebased phase start")?;
        fixture.write(PRIMARY_PATH, "protected later checkpoint\n")?;
        let candidate = fixture.commit("rebased later checkpoint")?;
        fixture.write(PRIMARY_PATH, "later trunk hunk rewrite\n")?;
        let trunk = fixture.commit("rewrite protected hunk")?;
        let commit_target_reachability_observation = super::branch_commit_reachability(
            &crate::git::RepositorySnapshot::discover(fixture.root())?,
            "main",
            std::slice::from_ref(&fixture.phase_start_head),
        )?;
        assert!(matches!(
            commit_target_reachability_observation
                .target_histories
                .after_phase_start(&fixture.phase_start_head),
            super::ScopedPatchTargetHistory::NeedsGitQueries
        ));
        // The invalid query directory proves `observation.target_histories` uses the retained
        // batch, including off-trunk starts.
        assert_eq!(
            commit_target_reachability_observation
                .target_histories
                .earliest_containing_matches(
                    &fixture.root().join("absent-directory"),
                    &fixture.phase_start_head,
                    &trunk,
                    std::slice::from_ref(&candidate),
                ),
            super::HistoricalIntegrationCandidateDiscovery::Nominated(candidate.clone())
        );
        assert_eq!(
            crate::git::discover_historical_integration_candidate(
                fixture.root(),
                &fixture.phase_start_head,
                &crate::git::fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &trunk,
                &commit_target_reachability_observation.target_histories,
            ),
            super::HistoricalIntegrationCandidateDiscovery::Nominated(candidate.clone())
        );
        assert_eq!(
            crate::git::discover_historical_integration_candidate(
                fixture.root(),
                &fixture.phase_start_head,
                &crate::git::fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &trunk,
                &super::PhaseStartTargetFirstParentHistories::default(),
            ),
            super::HistoricalIntegrationCandidateDiscovery::Nominated(candidate.clone())
        );
        assert_eq!(
            fixture.equivalence(
                &crate::git::fixture::file_scopes(&[PRIMARY_PATH])?,
                &protected_tip,
                &candidate,
            )?,
            crate::git::ScopedPatchComparison::Equivalent
        );
        Ok(())
    }

    #[test]
    fn historical_candidate_locates_other_parent_matches_at_the_first_parent_merge() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "first phase patch\n")?;
        fixture.commit("original first phase patch")?;
        fixture.write(SECONDARY_PATH, "second phase patch\n")?;
        let protected_tip = fixture.commit("original second phase patch")?;
        fixture.reset_to_phase_start()?;
        fixture.write(PRIMARY_PATH, "first phase patch\n")?;
        let first_match = fixture.commit("trunk first phase patch")?;
        fixture.git(&[
            "checkout",
            "--quiet",
            "-b",
            "side",
            &fixture.phase_start_head.to_string(),
        ])?;
        fixture.write(SECONDARY_PATH, "second phase patch\n")?;
        let other_parent_match = fixture.commit("side second phase patch")?;
        fixture.git(&["checkout", "--quiet", "main"])?;
        fixture.git(&[
            "merge",
            "--quiet",
            "--no-ff",
            "side",
            "-m",
            "merge second phase patch",
        ])?;
        let candidate = crate::git::refs::head_object_id(fixture.root())?;
        fixture.write(PRIMARY_PATH, "later trunk hunk rewrite\n")?;
        let trunk = fixture.commit("rewrite phase after merge")?;
        let commit_target_reachability_observation = super::branch_commit_reachability(
            &crate::git::RepositorySnapshot::discover(fixture.root())?,
            "main",
            std::slice::from_ref(&fixture.phase_start_head),
        )?;
        let super::ScopedPatchTargetHistory::ProvenFirstParentInterval { commits } =
            commit_target_reachability_observation
                .target_histories
                .after_phase_start(&fixture.phase_start_head)
        else {
            return Err("expected retained first-parent interval".into());
        };
        assert!(commits.contains(&candidate));
        assert!(!commits.contains(&other_parent_match));
        let matches = [first_match, other_parent_match];
        assert_eq!(
            commit_target_reachability_observation
                .target_histories
                .earliest_containing_matches(
                    &fixture.root().join("absent-directory"),
                    &fixture.phase_start_head,
                    &trunk,
                    &matches,
                ),
            super::HistoricalIntegrationCandidateDiscovery::Nominated(candidate.clone())
        );
        assert_eq!(
            super::PhaseStartTargetFirstParentHistories::default().earliest_containing_matches(
                fixture.root(),
                &fixture.phase_start_head,
                &trunk,
                &matches,
            ),
            super::HistoricalIntegrationCandidateDiscovery::Nominated(candidate.clone())
        );
        assert_eq!(
            crate::git::discover_historical_integration_candidate(
                fixture.root(),
                &fixture.phase_start_head,
                &crate::git::fixture::file_scopes(&[PRIMARY_PATH, SECONDARY_PATH])?,
                &protected_tip,
                &trunk,
                &commit_target_reachability_observation.target_histories,
            ),
            super::HistoricalIntegrationCandidateDiscovery::Nominated(candidate)
        );
        assert_eq!(
            super::PhaseStartTargetFirstParentHistories::default().earliest_containing_matches(
                &fixture.root().join("absent-directory"),
                &fixture.phase_start_head,
                &trunk,
                &matches,
            ),
            super::HistoricalIntegrationCandidateDiscovery::Unavailable
        );
        Ok(())
    }

    #[test]
    fn same_commit_on_both_sides_answers_without_starting_git() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let head = fixture.phase_start_head.clone();
        // `missing_root` does not exist, so Git cannot start there and an answer proves none ran.
        let missing_root = fixture.root().join("missing");
        assert_eq!(
            unmerged_branch_paths(&missing_root, &head, &head)?,
            [] as [ReservationScopePath; 0]
        );
        assert_eq!(
            super::observe_unmerged_branch_paths(&missing_root, &head, &head)?.git_queries,
            0
        );
        let snapshot = crate::git::RepositorySnapshot::discover(fixture.root())?;
        assert_eq!(
            snapshot.unmerged_branch_paths(&missing_root, &head, &head)?,
            (Vec::new(), 0)
        );
        assert_eq!(
            reachability(&missing_root, &head, &head)?,
            Reachability::Ancestor
        );
        Ok(())
    }

    #[test]
    fn integrated_head_has_no_merge_paths_when_trunk_moves_ahead() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let head = fixture.phase_start_head.clone();
        assert_eq!(
            unmerged_branch_paths(fixture.root(), &head, &head)?,
            [] as [ReservationScopePath; 0]
        );

        fixture.write(SECONDARY_PATH, "trunk-only change\n")?;
        let trunk = fixture.commit("advance trunk")?;
        assert_eq!(
            unmerged_branch_paths(fixture.root(), &trunk, &head)?,
            [] as [ReservationScopePath; 0]
        );
        Ok(())
    }

    #[test]
    fn branch_merge_paths_exclude_trunk_changes_and_reverted_paths() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        fixture.write(PRIMARY_PATH, "branch change\n")?;
        fixture.write("reverted.rs", "temporary branch change\n")?;
        fixture.commit("branch changes")?;
        fixture.remove("reverted.rs")?;
        let head = fixture.commit("revert temporary path")?;

        fixture.reset_to_phase_start()?;
        fixture.write(SECONDARY_PATH, "trunk-only change\n")?;
        let trunk = fixture.commit("diverged trunk")?;
        assert_eq!(
            unmerged_branch_paths(fixture.root(), &trunk, &head)?,
            vec![PRIMARY_PATH.parse()?],
        );
        Ok(())
    }

    #[test]
    fn branch_merge_paths_keep_both_rename_sides_and_verbatim_names() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let trunk = fixture.phase_start_head.clone();
        let renamed_path = "src/name with\ttab and\nnewline.rs";
        fixture.git(&["mv", PRIMARY_PATH, renamed_path])?;
        let head = fixture.commit("rename branch path")?;
        let paths = unmerged_branch_paths(fixture.root(), &trunk, &head)?;
        assert_eq!(paths.len(), 2);
        assert!(paths.contains(&PRIMARY_PATH.parse()?));
        assert!(paths.contains(&renamed_path.parse()?));
        Ok(())
    }

    #[test]
    fn unanswerable_branch_merge_paths_fail_instead_of_appearing_empty() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let trunk = fixture.phase_start_head.clone();
        let unavailable = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        assert!(matches!(
            unmerged_branch_paths(fixture.root(), &trunk, &unavailable),
            Err(GitError::CommandFailed { .. }),
        ));

        fixture.git(&["checkout", "--quiet", "--orphan", "unrelated"])?;
        let unrelated = fixture.commit("unrelated history")?;
        assert!(matches!(
            unmerged_branch_paths(fixture.root(), &trunk, &unrelated),
            Err(GitError::CommandFailed { .. }),
        ));
        Ok(())
    }

    #[test]
    fn criss_cross_branch_merge_paths_are_only_the_branch_work() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        criss_cross_lane(&fixture)?;
        fixture.write(SECONDARY_PATH, "trunk-only change\n")?;
        let trunk = fixture.commit("trunk after the criss-cross")?;
        fixture.git(&["checkout", "--quiet", CRISS_CROSS_LANE])?;
        fixture.write(PRIMARY_PATH, "lane work after the criss-cross\n")?;
        let head = fixture.commit("lane after the criss-cross")?;
        assert_eq!(merge_base_count(&fixture, &trunk, &head)?, 2);

        assert_eq!(
            unmerged_branch_paths(fixture.root(), &trunk, &head)?,
            vec![PRIMARY_PATH.parse()?],
        );
        Ok(())
    }

    #[test]
    fn a_modify_delete_conflict_path_is_a_branch_merge_path() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        criss_cross_lane(&fixture)?;
        fixture.write(SECONDARY_PATH, "trunk keeps and modifies this path\n")?;
        let trunk = fixture.commit("trunk modifies the path the lane deletes")?;
        fixture.git(&["checkout", "--quiet", CRISS_CROSS_LANE])?;
        fixture.remove(SECONDARY_PATH)?;
        fixture.write(PRIMARY_PATH, "lane work beside the deletion\n")?;
        let head = fixture.commit("lane deletes the path trunk modifies")?;

        // `unmerged_branch_paths` must include `SECONDARY_PATH`: the conflicted merge keeps trunk's
        // modified file, so only the conflict record names it.
        assert_eq!(
            unmerged_branch_paths(fixture.root(), &trunk, &head)?,
            vec![PRIMARY_PATH.parse()?, SECONDARY_PATH.parse()?],
        );
        Ok(())
    }

    #[test]
    fn unresolvable_worktree_head_preserves_other_ahead_behind_counts() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let trunk = fixture.phase_start_head.clone();
        fixture.write(PRIMARY_PATH, "resolvable worktree head\n")?;
        let ahead_head = fixture.commit("worktree ahead of trunk")?;
        let unresolvable_head = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;

        assert_eq!(
            ahead_behind_for_heads(
                fixture.root(),
                &trunk,
                &[ahead_head, unresolvable_head, trunk.clone()],
            ),
            vec![
                AheadBehind::Counts {
                    ahead:  1,
                    behind: 0,
                },
                AheadBehind::Unavailable,
                AheadBehind::Counts {
                    ahead:  0,
                    behind: 0,
                },
            ]
        );
        Ok(())
    }

    #[test]
    fn pending_rewrite_history_matches_git_with_grafts() -> FixtureResult {
        let checkout = tempfile::tempdir()?;
        let root = checkout.path();
        let commits = fixture::import_line(root, 4)?;
        let start = &commits[1];
        let middle = &commits[2];
        let tip = &commits[3];
        let missing = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        let phases = [
            PhaseTips {
                start,
                tips: &[tip],
            },
            PhaseTips {
                start: &missing,
                tips:  &[tip],
            },
            PhaseTips {
                start,
                tips: &[&missing, middle],
            },
        ];
        let in_process = super::rewrite_phase_ranges(root, &phases);
        // The graft cuts only history that the phase start already excludes.
        std::fs::create_dir_all(root.join(".git/info"))?;
        std::fs::write(root.join(".git/info/grafts"), format!("{start}\n"))?;
        assert!(matches!(
            super::history::rewrite_ranges(root, &phases)?,
            super::RepositoryRead::GitRequired(_)
        ));
        let git = super::rewrite_phase_ranges(root, &phases);
        for ranges in [in_process, git] {
            let [
                RewritePhaseRange::Known(normal),
                RewritePhaseRange::Unavailable,
                RewritePhaseRange::Known(partial),
            ] = ranges.as_slice()
            else {
                return Err("only the phase with a missing start should be unavailable".into());
            };
            assert_eq!(normal, &HashSet::from([middle.clone(), tip.clone()]));
            assert_eq!(partial, &HashSet::from([middle.clone()]));
        }
        Ok(())
    }

    #[test]
    fn holder_chains_with_grafts_require_a_first_parent_start() -> FixtureResult {
        let checkout = tempfile::tempdir()?;
        let root = checkout.path();
        let commits = fixture::import_commits(
            root,
            &[
                (&[], &[]),
                (&[1], &[]),
                (&[2], &[]),
                (&[2], &[]),
                (&[4, 3], &[]),
            ],
        )?;
        let start = &commits[1];
        let linear = &commits[2];
        let side = &commits[3];
        let merge = &commits[4];
        std::fs::create_dir_all(root.join(".git/info"))?;
        // The graft reverses the parent order. Only Git sees the linear commit first.
        std::fs::write(
            root.join(".git/info/grafts"),
            format!("{merge} {linear} {side}\n"),
        )?;
        let chains = super::PhaseStartTargetFirstParentHistories::default()
            .holder_first_parent_chains(root, &[(start, merge), (side, merge)]);
        assert!(matches!(
            chains.as_slice(),
            [super::FirstParentChain::Known(chain), super::FirstParentChain::Unavailable]
                if *chain == HashSet::from([linear.clone(), merge.clone()])
        ));
        Ok(())
    }

    #[test]
    fn pending_rewrite_history_stops_at_a_missing_start() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let start = &fixture.phase_start_head;
        fixture.write(PRIMARY_PATH, "middle\n")?;
        let middle = fixture.commit("middle")?;
        fixture.write(PRIMARY_PATH, "tip\n")?;
        let tip = fixture.commit("tip")?;
        let missing = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        let mut phases = [
            super::RewritePhase::new(&missing, [&tip].into_iter(), HashSet::from([start.clone()])),
            super::RewritePhase::new(start, [&tip, &missing].into_iter(), HashSet::new()),
        ];
        let work = crate::test_work::WorkCounter::start();
        super::RewritePhase::read_all(fixture.root(), &mut phases);
        assert_eq!(work.finish().history_reads, 1);
        let [unknown, readable] = phases;
        assert_eq!(
            unknown.known_commits(),
            HashSet::from([start.clone(), tip.clone()])
        );
        assert_eq!(
            readable.known_commits(),
            HashSet::from([middle, tip.clone(), missing])
        );

        let mut judged = [super::RewritePhase::new(
            start,
            [&tip].into_iter(),
            HashSet::from([tip.clone()]),
        )];
        let work = crate::test_work::WorkCounter::start();
        super::RewritePhase::read_all(fixture.root(), &mut judged);
        assert_eq!(work.finish().history_reads, 0);
        Ok(())
    }

    #[test]
    fn pending_rewrite_history_retries_each_phase_after_a_shared_git_failure() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let root = fixture.root();
        let start = &fixture.phase_start_head;
        fixture.write(PRIMARY_PATH, "readable\n")?;
        let readable = fixture.commit("readable")?;
        fixture.write(PRIMARY_PATH, "parent\n")?;
        let parent = fixture.commit("parent")?.to_string();
        fixture.write(PRIMARY_PATH, "broken\n")?;
        let broken = fixture.commit("broken")?;

        // The graft requires Git. Only the broken tip needs the missing parent.
        std::fs::create_dir_all(root.join(".git/info"))?;
        std::fs::write(root.join(".git/info/grafts"), format!("{start}\n"))?;
        let objects = root.join(".git/objects");
        std::fs::remove_file(objects.join(&parent[..2]).join(&parent[2..]))?;
        let phases = [
            PhaseTips {
                start,
                tips: &[&broken],
            },
            PhaseTips {
                start,
                tips: &[&readable],
            },
        ];
        assert!(matches!(
            super::history::rewrite_ranges(root, &phases)?,
            super::RepositoryRead::GitRequired(_)
        ));
        let ranges = super::rewrite_phase_ranges(root, &phases);
        let [
            RewritePhaseRange::Unavailable,
            RewritePhaseRange::Known(commits),
        ] = ranges.as_slice()
        else {
            return Err("the retry must recover the readable phase alone".into());
        };
        assert_eq!(commits, &HashSet::from([readable]));
        Ok(())
    }

    #[test]
    fn pending_rewrite_history_isolates_a_broken_parent() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let start = &fixture.phase_start_head;
        fixture.write(PRIMARY_PATH, "middle\n")?;
        let middle = fixture.commit("middle")?;
        fixture.write(PRIMARY_PATH, "tip\n")?;
        let tip = fixture.commit("tip")?;
        fixture.write(PRIMARY_PATH, "parent\n")?;
        let parent = fixture.commit("parent")?.to_string();
        fixture.write(PRIMARY_PATH, "last\n")?;
        let last = fixture.commit("last")?;
        let objects = fixture.root().join(".git/objects");
        std::fs::remove_file(objects.join(&parent[..2]).join(&parent[2..]))?;

        let mut phases = [
            super::RewritePhase::new(start, [&last].into_iter(), HashSet::from([middle.clone()])),
            super::RewritePhase::new(start, [&tip].into_iter(), HashSet::new()),
        ];
        let work = crate::test_work::WorkCounter::start();
        super::RewritePhase::read_all(fixture.root(), &mut phases);
        assert_eq!(work.finish().history_reads, 1);
        let [broken, readable] = phases;
        assert_eq!(
            broken.known_commits(),
            HashSet::from([middle.clone(), last.clone()])
        );
        assert_eq!(readable.known_commits(), HashSet::from([middle, tip]));
        Ok(())
    }

    #[test]
    fn batched_descendant_query_confines_unknown_objects_to_their_subjects() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let ancestor = fixture.phase_start_head.clone();
        fixture.write(PRIMARY_PATH, "descendant worktree head\n")?;
        let descendant = fixture.commit("descendant head")?;
        let unresolvable = UNAVAILABLE_OBJECT_ID.parse::<GitObjectId>()?;
        let mixed_heads = [descendant.clone(), unresolvable.clone()];
        let known_head = [descendant.clone()];
        let unrelated_head = [ancestor.clone()];
        let queries = [
            ProtectedTipSuccessorHeads::new(&ancestor, &mixed_heads),
            ProtectedTipSuccessorHeads::new(&unresolvable, &known_head),
            ProtectedTipSuccessorHeads::new(&descendant, &unrelated_head),
        ];

        let results = descendant_commits(fixture.root(), &queries)?;
        assert!(matches!(
            results.as_slice(),
            [
                ProtectedTipSuccessorHeadClassification::Classified(mixed),
                ProtectedTipSuccessorHeadClassification::AncestorObjectUnknown,
                ProtectedTipSuccessorHeadClassification::Classified(unrelated),
            ] if matches!(
                mixed.as_slice(),
                [
                    CandidateHeadReachability::Descendant {
                        head: classified_descendant,
                        ..
                    },
                    CandidateHeadReachability::ObjectUnknown(classified_unresolvable),
                ] if classified_descendant == &descendant
                    && classified_unresolvable == &unresolvable
            ) && matches!(
                unrelated.as_slice(),
                [CandidateHeadReachability::NotDescendant(classified_ancestor)]
                    if classified_ancestor == &ancestor
            )
        ));
        Ok(())
    }

    /// Merge the lane's first commit into trunk and trunk's first commit into the lane, so any
    /// later trunk and lane tips have two merge bases. Leaves `main` checked out.
    fn criss_cross_lane(fixture: &PatchEquivalenceFixture) -> FixtureResult {
        fixture.git(&["checkout", "--quiet", "-b", CRISS_CROSS_LANE])?;
        fixture.write("lane_first.rs", "lane work trunk merges\n")?;
        let lane_first = fixture.commit("first lane commit")?;
        fixture.git(&["checkout", "--quiet", "main"])?;
        fixture.write("trunk_first.rs", "trunk work the lane merges\n")?;
        let trunk_first = fixture.commit("first trunk commit")?;
        fixture.git(&[
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            &lane_first.to_string(),
        ])?;
        fixture.git(&["checkout", "--quiet", CRISS_CROSS_LANE])?;
        fixture.git(&[
            "merge",
            "--quiet",
            "--no-ff",
            "--no-edit",
            &trunk_first.to_string(),
        ])?;
        fixture.git(&["checkout", "--quiet", "main"])?;
        Ok(())
    }

    fn merge_base_count(
        fixture: &PatchEquivalenceFixture,
        trunk: &GitObjectId,
        head: &GitObjectId,
    ) -> FixtureResult<usize> {
        let output = fixtures::fixture_git_command()
            .args(["merge-base", "--all", &trunk.to_string(), &head.to_string()])
            .current_dir(fixture.root())
            .bounded_output()?;
        assert!(
            output.status.success(),
            "git merge-base --all should succeed"
        );
        Ok(String::from_utf8(output.stdout)?.lines().count())
    }
}
