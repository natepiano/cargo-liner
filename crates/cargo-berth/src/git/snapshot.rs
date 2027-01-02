//! Repository facts owned by one observation pass, shared by its workers.

const RESOLVE_WORKTREE_DIRECTORY: &str = "resolve the worktree directory";

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
use std::fmt::Display;
use std::fmt::Formatter;
use std::hash::Hash;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use rustix::time::ClockId;
use rustix::time::clock_gettime;

use super::child;
use super::command;
use super::command::GitReply;
use super::constants::COMPARE_FILE_NAMES;
use super::constants::GIT_DIFF_TREE_COMMAND;
use super::constants::GIT_HEAD_REVISION;
use super::constants::GIT_LITERAL_TOP_PATHSPEC_PREFIX;
use super::constants::GIT_NAME_ONLY_ARG;
use super::constants::GIT_NO_RENAMES_ARG;
use super::constants::GIT_NO_SHOW_SIGNATURE_ARG;
use super::constants::GIT_NUL_TERMINATED_ARG;
use super::constants::GIT_PORCELAIN_ARG;
use super::constants::GIT_RECURSIVE_ARG;
use super::constants::GIT_STDIN_ARG;
use super::constants::GIT_SYMBOLIC_REF_COMMAND;
use super::constants::GIT_WORKTREE_COMMAND;
use super::constants::GIT_WORKTREE_LIST_ARG;
use super::constants::MAXIMUM_STATUS_PATHSPECS;
use super::error;
use super::error::GitError;
use super::error::GitOutputSource;
use super::failed_merge::FailedMerges;
use super::history;
use super::merge_base::SharedHistory;
use super::merge_settings::MergeSettings;
use super::object::CommitAvailability;
use super::object::CommitObjectResolution;
use super::object::OperationObjectReader;
use super::paths;
use super::reachability::BranchMergeSession;
use super::reachability::MergeComparison;
use super::reachability::ResolvedTrunkAncestry;
use super::reachability::UnmergedBranchPaths;
use super::read;
use super::read::CommitRepositoryReader;
use super::read::RepositoryRead;
use super::refs::HeadAttachment;
use super::refs::ReferenceLookup;
use super::saved_merge::SavedMerges;
use super::timing;
use super::timing::MergePurpose;
use super::worktree;
use super::worktree::ObservedWorktreeHead;
use super::worktree::WorktreeHeadComparison;
use crate::ids::GitObjectId;
use crate::ids::ReservationScopePath;
use crate::ledger::LedgerError;
use crate::ledger::ReservationScope;
use crate::ledger::WorktreeContext;
use crate::scope::PathCase;

pub(crate) static SCOPE_COMPARISONS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SCOPE_COMPARISON_MICROSECONDS: AtomicU64 = AtomicU64::new(0);
pub(crate) static STATUS_READS: AtomicU64 = AtomicU64::new(0);
pub(crate) static STATUS_MICROSECONDS: AtomicU64 = AtomicU64::new(0);
pub(crate) static STATUS_PROCESSOR_MICROSECONDS: AtomicU64 = AtomicU64::new(0);

/// Successful staged, unstaged and untracked path observations in porcelain format.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CheckoutStatus {
    pub(crate) source:    String,
    pub(crate) porcelain: Vec<u8>,
}

/// Whether a scoped read found a change on the requested paths.
pub(crate) enum EditedPathStatus {
    Clean,
    Changed,
}

/// The files that [`RepositorySnapshot::holder_files`] reads in one holder worktree.
pub(crate) struct HolderFilesRequest<'request> {
    /// The folder of the holder worktree.
    pub(crate) root:           &'request Path,
    /// The target commit that the work of the holder is compared with.
    pub(crate) target:         &'request GitObjectId,
    /// The files that the caller wants to change.
    pub(crate) scopes:         &'request [ReservationScope],
    /// The claim branches whose reservations contain a requested file.
    pub(crate) claim_branches: &'request [String],
    pub(crate) path_case:      PathCase,
}

impl HolderFilesRequest<'_> {
    /// Return whether the request contains this file.
    pub(super) fn selects(&self, path: &ReservationScopePath) -> bool {
        self.scopes
            .iter()
            .any(|scope| scope.contains_file_path(path.as_str().as_bytes(), self.path_case))
    }
}

/// The cause of a failed read. A snapshot can report the same cause to several callers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FailedGitRead {
    Command {
        command: String,
        stderr:  String,
    },
    Repository {
        activity:   &'static str,
        diagnostic: String,
    },
    Diagnostic(String),
}

impl From<&GitError> for FailedGitRead {
    fn from(error: &GitError) -> Self {
        match error {
            GitError::SnapshotReadFailed(cause) => Self::from(cause.as_ref()),
            GitError::CommandFailed { command, stderr } => Self::Command {
                command: command.clone(),
                stderr:  stderr.clone(),
            },
            GitError::RepositoryReadFailed {
                activity,
                diagnostic,
            } => Self::Repository {
                activity,
                diagnostic: diagnostic.clone(),
            },
            _ => Self::Diagnostic(error.to_string()),
        }
    }
}

impl Display for FailedGitRead {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command { command, stderr } => error::command_failure(formatter, command, stderr),
            Self::Repository {
                activity,
                diagnostic,
            } => error::repository_read_failure(formatter, activity, diagnostic),
            Self::Diagnostic(text) => formatter.write_str(text),
        }
    }
}

/// The state of the requested files in one holder worktree.
pub(crate) enum HolderFilesRead {
    /// The holder has no work in the requested files.
    Clean,
    /// The folder of the holder does not exist.
    Absent,
    /// The holder has work in a requested file.
    Changed,
    /// The holder changed its HEAD during the read.
    Moved,
    /// The read failed or needs a Git process. `FailedGitRead` gives the reason.
    NotReadable(FailedGitRead),
}

/// Who made the files of a merge commit.
pub(super) enum MergeCommitOrigin {
    /// The files are equal to Git's own merge of the two parents.
    Git,
    /// At least one file is different from Git's own merge, or that merge has a conflict.
    Hand,
    /// Git did not repeat the merge.
    Unknown,
}

#[derive(Eq, Hash, PartialEq)]
struct BranchPathKey {
    checkout: PathBuf,
    trunk:    GitObjectId,
    head:     GitObjectId,
}

#[derive(Eq, Hash, PartialEq)]
struct TrunkAncestryKey {
    checkout: PathBuf,
    trunk:    GitObjectId,
}

type TrunkAncestryFacts = HashMap<TrunkAncestryKey, Arc<RepositoryFact<ResolvedTrunkAncestry>>>;

#[derive(Eq, Hash, PartialEq)]
struct SharedTrunk {
    common:  PathBuf,
    objects: PathBuf,
    trunk:   GitObjectId,
}

impl SharedTrunk {
    fn identify(reader: &CommitRepositoryReader<'_>, trunk: &GitObjectId) -> Option<Self> {
        let RepositoryRead::InProcess(repository) = history::history_repository(reader).ok()?
        else {
            return None;
        };
        let objects = repository.objects.store_ref();
        // The open finds only the standard replacement refs, not a configured prefix.
        if objects.replacements().next().is_some() {
            return None;
        }
        Some(Self {
            common:  repository.common_dir().canonicalize().ok()?,
            objects: objects.path().canonicalize().ok()?,
            trunk:   trunk.clone(),
        })
    }
}

#[derive(Default)]
enum TrunkWalk {
    #[default]
    Unread,
    Shared(Arc<HashSet<GitObjectId>>),
    PerCheckout,
}

type TrunkWalks = HashMap<SharedTrunk, Arc<Mutex<TrunkWalk>>>;

type BranchPathFacts = HashMap<BranchPathKey, Arc<RepositoryFact<Vec<ReservationScopePath>>>>;
type HeadMergeDiffs = HashMap<GitObjectId, Arc<RepositoryFact<Arc<GitReply>>>>;
type HandMergedPathFacts = HashMap<GitObjectId, Arc<RepositoryFact<Vec<ReservationScopePath>>>>;
type CheckoutStatusFacts = HashMap<PathBuf, Arc<RepositoryFact<CheckoutStatus>>>;

/// A fact can be initialized once, including an unsuccessful read. Workers see
/// the same failure instead of retrying Git independently.
struct RepositoryFact<T>(OnceLock<Result<T, Arc<GitError>>>);

impl<T> RepositoryFact<T> {
    const fn unread() -> Self { Self(OnceLock::new()) }

    /// Return the fact of `key` in `facts`. All callers that use the same key share one fact.
    fn shared<Key: Eq + Hash>(facts: &Mutex<HashMap<Key, Arc<Self>>>, key: Key) -> Arc<Self> {
        facts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key)
            .or_insert_with(|| Arc::new(Self::unread()))
            .clone()
    }

    fn read(&self, observe: impl FnOnce() -> Result<T, GitError>) -> Result<&T, GitError> {
        self.0
            .get_or_init(|| observe().map_err(Arc::new))
            .as_ref()
            .map_err(|failure| GitError::SnapshotReadFailed(Arc::clone(failure)))
    }
}

/// The in-process comparison could not identify the committed changes.
pub(crate) struct UndecidedDirtyFiles;

/// One operation's repository paths and first observations. A new pass after a
/// mutation owns a new snapshot; sharing this value never starts a fact twice.
#[derive(Clone)]
pub(crate) struct RepositorySnapshot {
    context:               WorktreeContext,
    worktrees:             Arc<RepositoryFact<Vec<u8>>>,
    status:                Arc<RepositoryFact<CheckoutStatus>>,
    other_checkout_status: Arc<Mutex<CheckoutStatusFacts>>,
    branch_paths:          Arc<Mutex<BranchPathFacts>>,
    hand_merged_paths:     Arc<Mutex<HandMergedPathFacts>>,
    head_merge_diff:       Arc<Mutex<HeadMergeDiffs>>,
    trunk_ancestry:        Arc<Mutex<TrunkAncestryFacts>>,
    trunk_walks:           Arc<Mutex<TrunkWalks>>,
    merge_sessions:        Arc<Mutex<HashMap<PathBuf, Arc<Mutex<BranchMergeSession>>>>>,
    saved_merges:          Arc<SavedMerges>,
    merge_base_history:    Arc<Mutex<SharedHistory>>,
    head:                  Arc<RepositoryFact<GitObjectId>>,
    attachment:            Arc<RepositoryFact<HeadAttachment>>,
    objects:               OperationObjectReader,
}

fn canonical_checkout(checkout: &Path) -> Result<PathBuf, GitError> {
    std::fs::canonicalize(checkout)
        .map_err(|error| GitError::file_io(RESOLVE_WORKTREE_DIRECTORY, checkout, error))
}

impl RepositorySnapshot {
    /// Locate a checkout using its normal or linked administrative layout.
    pub(crate) fn discover(invocation_directory: &Path) -> Result<Self, LedgerError> {
        WorktreeContext::discover(invocation_directory).map(Self::new)
    }

    /// Start a fresh observation from paths the caller already discovered.
    pub(crate) fn new(context: WorktreeContext) -> Self {
        Self {
            objects: OperationObjectReader::new(context.repository_root()),
            saved_merges: Arc::new(SavedMerges::new(&context.ledger_directory())),
            context,
            worktrees: Arc::new(RepositoryFact::unread()),
            status: Arc::new(RepositoryFact::unread()),
            other_checkout_status: Arc::new(Mutex::new(HashMap::new())),
            branch_paths: Arc::new(Mutex::new(HashMap::new())),
            head_merge_diff: Arc::new(Mutex::new(HashMap::new())),
            hand_merged_paths: Arc::new(Mutex::new(HashMap::new())),
            trunk_ancestry: Arc::new(Mutex::new(HashMap::new())),
            trunk_walks: Arc::default(),
            merge_sessions: Arc::new(Mutex::new(HashMap::new())),
            merge_base_history: Arc::new(Mutex::new(SharedHistory::default())),
            head: Arc::new(RepositoryFact::unread()),
            attachment: Arc::new(RepositoryFact::unread()),
        }
    }

    /// Refresh mutable observations after generation invalidation, retaining the same object
    /// reader and immutable object-pair evidence for this operation.
    pub(crate) fn fresh_observation(&self) -> Self {
        Self {
            context:               self.context.clone(),
            worktrees:             Arc::new(RepositoryFact::unread()),
            status:                Arc::new(RepositoryFact::unread()),
            other_checkout_status: Arc::new(Mutex::new(HashMap::new())),
            branch_paths:          Arc::clone(&self.branch_paths),
            head_merge_diff:       Arc::clone(&self.head_merge_diff),
            hand_merged_paths:     Arc::clone(&self.hand_merged_paths),
            trunk_ancestry:        Arc::clone(&self.trunk_ancestry),
            trunk_walks:           Arc::clone(&self.trunk_walks),
            merge_sessions:        Arc::clone(&self.merge_sessions),
            saved_merges:          Arc::clone(&self.saved_merges),
            merge_base_history:    Arc::clone(&self.merge_base_history),
            head:                  Arc::new(RepositoryFact::unread()),
            attachment:            Arc::new(RepositoryFact::unread()),
            objects:               self.objects.clone(),
        }
    }

    pub(crate) const fn context(&self) -> &WorktreeContext { &self.context }

    pub(crate) fn repository_root(&self) -> &Path { self.context.repository_root() }

    pub(crate) fn common_directory(&self) -> &Path { self.context.common_git_directory() }

    /// Read the registry in Git's own format, preserving all supported layouts.
    pub(crate) fn worktree_list_porcelain(&self) -> Result<&[u8], GitError> {
        self.worktrees
            .read(|| {
                worktree::worktrees(self.repository_root())?.or_git(|| {
                    let reply = command::query(
                        self.repository_root(),
                        [
                            GIT_WORKTREE_COMMAND,
                            GIT_WORKTREE_LIST_ARG,
                            GIT_PORCELAIN_ARG,
                            GIT_NUL_TERMINATED_ARG,
                        ],
                    )?
                    .success()?;
                    Ok(reply.output.stdout)
                })
            })
            .map(Vec::as_slice)
    }

    /// Compare the HEAD of each worktree with the registry read. This starts no Git process.
    pub(crate) fn compare_worktree_heads(
        &self,
        observed: &[ObservedWorktreeHead<'_>],
    ) -> Result<WorktreeHeadComparison, GitError> {
        let root = self.repository_root();
        worktree::compare_heads(root, self.common_directory(), observed)?.without_git(root)
    }

    /// Record completed comparisons separately from searches that need Git.
    pub(crate) fn committed_scope_paths(
        &self,
        root: &Path,
        target: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<Vec<ReservationScopePath>, GitError> {
        let started = Instant::now();
        match read::scope_paths(root, target, head, &self.merge_base_history) {
            Ok(paths) => {
                child::add_microseconds(&SCOPE_COMPARISON_MICROSECONDS, started.elapsed());
                SCOPE_COMPARISONS.fetch_add(1, Ordering::Relaxed);
                Ok(paths)
            },
            Err(reason) => {
                let git = Instant::now();
                let result = read::git_scope_paths(root, target, head);
                timing::record_scope_fallback(
                    reason,
                    git.saturating_duration_since(started),
                    git.elapsed(),
                );
                result
            },
        }
    }

    /// Keep one status result for staged, unstaged and untracked paths.
    pub(crate) fn working_tree_status(&self) -> Result<&CheckoutStatus, GitError> {
        self.status
            .read(|| Self::read_checkout_status(self.repository_root(), &[]))
    }

    /// Each holder checkout has one status observation in this operation, even
    /// when several targets or workers ask about it.
    pub(crate) fn working_tree_status_at(
        &self,
        checkout: &Path,
    ) -> Result<CheckoutStatus, GitError> {
        let checkout = canonical_checkout(checkout)?;
        if checkout == self.repository_root() {
            return self.working_tree_status().cloned();
        }
        let fact = RepositoryFact::shared(&self.other_checkout_status, checkout.clone());
        fact.read(|| Self::read_checkout_status(&checkout, &[]))
            .cloned()
    }

    /// Observe one literal path. This result carries no whole-worktree status.
    pub(crate) fn edited_path_status_at(
        checkout: &Path,
        path: &ReservationScopePath,
        path_case: PathCase,
    ) -> Result<EditedPathStatus, GitError> {
        let status = Self::read_checkout_status(checkout, &[literal_pathspec(path, path_case)])?;
        Ok(if status.porcelain.is_empty() {
            EditedPathStatus::Clean
        } else {
            EditedPathStatus::Changed
        })
    }

    fn read_checkout_status(
        checkout: &Path,
        pathspecs: &[String],
    ) -> Result<CheckoutStatus, GitError> {
        measure_status(|| read::status_for_pathspecs(checkout, pathspecs))?
            .or_git(|| Self::query_checkout_status(checkout, pathspecs))
    }

    /// Observe some literal paths of a checkout. The result can also name other changed paths.
    pub(crate) fn file_status_at(
        checkout: &Path,
        files: &[ReservationScopePath],
    ) -> Result<CheckoutStatus, GitError> {
        measure_status(|| read::status_for_files(checkout, files))?.or_git(|| {
            let pathspecs = if files.len() > MAXIMUM_STATUS_PATHSPECS {
                Vec::new()
            } else {
                files
                    .iter()
                    .map(|file| format!("{GIT_LITERAL_TOP_PATHSPEC_PREFIX}{file}"))
                    .collect()
            };
            Self::query_checkout_status(checkout, &pathspecs)
        })
    }

    /// Read the requested files of a holder again after its complete read failed.
    ///
    /// This read never starts a Git process, because the edit hook waits for it.
    pub(crate) fn holder_files(&self, request: &HolderFilesRequest<'_>) -> HolderFilesRead {
        match request.root.try_exists() {
            Ok(true) => self
                .read_holder_files(request)
                .unwrap_or_else(|error| HolderFilesRead::NotReadable(FailedGitRead::from(&error))),
            Ok(false) => HolderFilesRead::Absent,
            Err(error) => {
                HolderFilesRead::NotReadable(FailedGitRead::Diagnostic(error.to_string()))
            },
        }
    }

    fn read_holder_files(
        &self,
        request: &HolderFilesRequest<'_>,
    ) -> Result<HolderFilesRead, GitError> {
        let root = request.root;
        if request.path_case == PathCase::Insensitive
            && request
                .scopes
                .iter()
                .any(|scope| !scope.path.as_str().is_ascii())
        {
            return Err(read::failure(
                root,
                COMPARE_FILE_NAMES,
                "the name of one of the files has letters that are not ASCII",
            ));
        }
        let head = Self::holder_head(root)?;
        for scopes in request.scopes.chunks(MAXIMUM_STATUS_PATHSPECS) {
            let pathspecs = scopes
                .iter()
                .map(|scope| literal_pathspec(&scope.path, request.path_case))
                .collect::<Vec<_>>();
            let status = measure_status(|| read::status_for_pathspecs(root, &pathspecs))?
                .without_git(root)?;
            if !status.porcelain.is_empty() {
                return Ok(HolderFilesRead::Changed);
            }
        }
        let mut commits = vec![head.clone()];
        for branch in request.claim_branches {
            if let ReferenceLookup::Present(tip) =
                read::reference(root, branch)?.without_git(root)?
                && tip != head
            {
                commits.push(tip);
            }
        }
        for commit in &commits {
            if matches!(
                read::committed_files_status(request, commit, &self.merge_base_history)?,
                EditedPathStatus::Changed
            ) {
                return Ok(HolderFilesRead::Changed);
            }
        }
        Ok(if Self::holder_head(root)? == head {
            HolderFilesRead::Clean
        } else {
            HolderFilesRead::Moved
        })
    }

    fn holder_head(root: &Path) -> Result<GitObjectId, GitError> {
        CommitRepositoryReader::new(root)
            .commit(GIT_HEAD_REVISION)?
            .without_git(root)?
            .required(root, GIT_HEAD_REVISION)
    }

    fn query_checkout_status(
        checkout: &Path,
        pathspecs: &[String],
    ) -> Result<CheckoutStatus, GitError> {
        let args = [
            "status",
            "--porcelain",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--",
        ];
        let reply = command::query(
            checkout,
            args.into_iter().chain(pathspecs.iter().map(String::as_str)),
        )?
        .success()?;
        Ok(CheckoutStatus {
            source:    reply.source,
            porcelain: reply.output.stdout,
        })
    }

    /// Commit IDs determine a complete walk. A read failure belongs to one checkout.
    fn trunk_walk(
        &self,
        checkout: &Path,
        trunk: &GitObjectId,
    ) -> Result<ResolvedTrunkAncestry, GitError> {
        let reader = CommitRepositoryReader::new(checkout);
        let read = || ResolvedTrunkAncestry::read(&reader, checkout, trunk);
        let Some(key) = SharedTrunk::identify(&reader, trunk) else {
            return read();
        };
        let walk = self
            .trunk_walks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key)
            .or_default()
            .clone();
        let mut state = walk
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*state {
            TrunkWalk::Shared(ancestors) => {
                Ok(ResolvedTrunkAncestry::Reachable(Arc::clone(ancestors)))
            },
            TrunkWalk::PerCheckout => {
                drop(state);
                read()
            },
            TrunkWalk::Unread => {
                let result = read();
                *state = match &result {
                    Ok(ResolvedTrunkAncestry::Reachable(ancestors)) => {
                        TrunkWalk::Shared(Arc::clone(ancestors))
                    },
                    _ => TrunkWalk::PerCheckout,
                };
                result
            },
        }
    }

    /// Whether the history of `trunk` has `commit`. The read starts no Git process.
    ///
    /// `false` is no proof, because a history that needs Git also gives it.
    pub(crate) fn trunk_history_has(
        &self,
        checkout: &Path,
        trunk: &GitObjectId,
        commit: &GitObjectId,
    ) -> Result<bool, GitError> {
        let key = TrunkAncestryKey {
            checkout: canonical_checkout(checkout)?,
            trunk:    trunk.clone(),
        };
        let fact = RepositoryFact::shared(&self.trunk_ancestry, key);
        let ancestry = fact.read(|| self.trunk_walk(checkout, trunk))?;
        Ok(matches!(
            ancestry,
            ResolvedTrunkAncestry::Reachable(ancestors) if ancestors.contains(commit)
        ))
    }

    /// Check history before reading merge settings for a live checkout.
    /// [`SavedMerges`] keeps only the merge results of these comparisons across calls.
    pub(crate) fn unmerged_branch_paths(
        &self,
        checkout: &Path,
        trunk: &GitObjectId,
        head: &GitObjectId,
        purpose: MergePurpose,
    ) -> Result<(Vec<ReservationScopePath>, u64), GitError> {
        self.branch_paths(checkout, trunk, head, || {
            Self::history_or_merge(self.trunk_history_has(checkout, trunk, head)?, || {
                self.merge_paths(checkout, &MergeComparison::into_trunk(trunk, head), purpose)
            })
        })
    }

    /// All orphans share the root checkout. Check [`SavedMerges`] before reading history there.
    /// The commit IDs fix the history, so saved paths stay valid if a parent becomes unreadable.
    pub(crate) fn unmerged_orphan_paths(
        &self,
        target: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<(Vec<ReservationScopePath>, u64), GitError> {
        let root = self.repository_root();
        self.branch_paths(root, target, head, || {
            let merge_comparison = MergeComparison::into_trunk(target, head);
            self.saved_merges.paths(root, &merge_comparison, || {
                Self::history_or_merge(self.trunk_history_has(root, target, head)?, || {
                    self.run_merge(root, &merge_comparison, MergePurpose::HolderFiles)
                })
            })
        })
    }

    fn history_or_merge(
        contains_tip: bool,
        merge: impl FnOnce() -> Result<UnmergedBranchPaths, GitError>,
    ) -> Result<UnmergedBranchPaths, GitError> {
        if contains_tip {
            return Ok(UnmergedBranchPaths {
                paths:       Vec::new(),
                git_queries: 0,
            });
        }
        merge()
    }

    /// Share paths across retries and holders with the same commits in one checkout.
    /// Count only the Git queries that this caller starts.
    fn branch_paths(
        &self,
        checkout: &Path,
        trunk: &GitObjectId,
        head: &GitObjectId,
        compare: impl FnOnce() -> Result<UnmergedBranchPaths, GitError>,
    ) -> Result<(Vec<ReservationScopePath>, u64), GitError> {
        if trunk == head {
            return Ok((Vec::new(), 0));
        }
        let key = BranchPathKey {
            checkout: canonical_checkout(checkout)?,
            trunk:    trunk.clone(),
            head:     head.clone(),
        };
        let fact = RepositoryFact::shared(&self.branch_paths, key);
        let mut queries = 0;
        let paths = fact.read(|| {
            let observation = compare()?;
            queries = observation.git_queries;
            Ok(observation.paths)
        })?;
        Ok((paths.clone(), queries))
    }

    /// Give diff-tree only the second parent. The output includes the merge time and subject.
    pub(crate) fn head_merge_diff(
        &self,
        head: &GitObjectId,
        received: &GitObjectId,
    ) -> Result<Arc<GitReply>, GitError> {
        let fact = RepositoryFact::shared(&self.head_merge_diff, head.clone());
        fact.read(|| {
            let arguments = [
                GIT_DIFF_TREE_COMMAND.to_owned(),
                GIT_STDIN_ARG.to_owned(),
                GIT_RECURSIVE_ARG.to_owned(),
                GIT_NAME_ONLY_ARG.to_owned(),
                GIT_NUL_TERMINATED_ARG.to_owned(),
                GIT_NO_RENAMES_ARG.to_owned(),
                GIT_NO_SHOW_SIGNATURE_ARG.to_owned(),
                paths::incursion_record_format(),
            ];
            command::query_with_input(
                self.repository_root(),
                &arguments,
                format!("{head} {received}\n").as_bytes(),
            )?
            .success()
            .map(Arc::new)
        })
        .cloned()
    }

    /// Read the paths of a merge commit that differ from Git's own merge of its two parents.
    /// `CommittedWriteSelection` and `IncursionAttributionBatch` share the [`HandMergedPathFacts`]
    /// entry of each commit, so Git merges its parents one time.
    pub(crate) fn hand_merged_paths(
        &self,
        commit: &GitObjectId,
        parents: [&GitObjectId; 2],
    ) -> Result<Vec<ReservationScopePath>, GitError> {
        let fact = RepositoryFact::shared(&self.hand_merged_paths, commit.clone());
        fact.read(|| {
            self.merge_paths(
                self.repository_root(),
                &MergeComparison::of_merge_commit(commit, parents),
                MergePurpose::ManualMerge,
            )
            .map(|observation| observation.paths)
        })
        .cloned()
    }

    /// Judge a merge commit for a caller that can do without the answer.
    ///
    /// A failed merge is not started again for some time, so a slow one costs one wait and not one
    /// wait for each call. [`Self::hand_merged_paths`] always asks Git, because its callers count
    /// every file as a write when they have no answer.
    pub(super) fn merge_commit_origin(
        &self,
        commit: &GitObjectId,
        parents: [&GitObjectId; 2],
    ) -> Result<MergeCommitOrigin, GitError> {
        let merge_comparison = MergeComparison::of_merge_commit(commit, parents);
        let failed_merges = FailedMerges::new(&self.context.ledger_directory());
        // A later merge of another caller can have the answer.
        if failed_merges.contains(&merge_comparison)
            && !self.saved_merges.contains(
                &canonical_checkout(self.repository_root())?,
                &merge_comparison,
            )
        {
            return Ok(MergeCommitOrigin::Unknown);
        }
        Ok(match self.hand_merged_paths(commit, parents) {
            Ok(paths) if paths.is_empty() => MergeCommitOrigin::Git,
            Ok(_) => MergeCommitOrigin::Hand,
            Err(_) => {
                failed_merges.add(merge_comparison);
                MergeCommitOrigin::Unknown
            },
        })
    }

    /// Only warnings can reuse a failure. A successful answer takes priority.
    pub(crate) fn uncovered_paths(
        &self,
        base: &GitObjectId,
        target: &GitObjectId,
        contains_target: impl FnOnce() -> bool,
    ) -> Result<Vec<ReservationScopePath>, String> {
        if base == target {
            return Ok(Vec::new());
        }
        let merge_comparison = MergeComparison::into_trunk(base, target);
        let failed_merges = FailedMerges::new(&self.context.ledger_directory());
        let root = canonical_checkout(self.repository_root()).map_err(|error| error.to_string())?;
        let settings = self.saved_merges.settings(&root, MergeSettings::present);
        if let Ok(settings) = settings
            && let Some(error) = failed_merges.diagnostic(&merge_comparison, settings)
            && !self.saved_merges.contains(&root, &merge_comparison)
        {
            return Err(error);
        }
        self.saved_merges
            .paths(&root, &merge_comparison, || {
                // Without a stable key, a history walk would repeat on every check.
                Self::history_or_merge(settings.is_ok() && contains_target(), || {
                    self.run_merge(&root, &merge_comparison, MergePurpose::UncoveredWork)
                })
            })
            .map(|answer| answer.paths)
            .map_err(|error| {
                let error = error.to_string();
                if let Ok(settings) = settings {
                    failed_merges.record(merge_comparison, Some((settings, error.clone())));
                }
                error
            })
    }

    /// Take the saved answer of an earlier call, or merge in this checkout.
    fn merge_paths(
        &self,
        checkout: &Path,
        merge_comparison: &MergeComparison,
        purpose: MergePurpose,
    ) -> Result<UnmergedBranchPaths, GitError> {
        let checkout = canonical_checkout(checkout)?;
        self.saved_merges.paths(&checkout, merge_comparison, || {
            self.run_merge(&checkout, merge_comparison, purpose)
        })
    }

    fn run_merge(
        &self,
        checkout: &Path,
        merge_comparison: &MergeComparison,
        purpose: MergePurpose,
    ) -> Result<UnmergedBranchPaths, GitError> {
        self.merge_session(checkout.to_owned())
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .paths(checkout, merge_comparison, purpose)
    }

    fn merge_session(&self, checkout: PathBuf) -> Arc<Mutex<BranchMergeSession>> {
        self.merge_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(checkout)
            .or_default()
            .clone()
    }

    /// Return the dirty files with committed changes that the target lacks.
    /// An empty list permits release. A failed read or a need for Git leaves the result undecided.
    pub(crate) fn dirty_files_to_protect(
        &self,
        trunk: &GitObjectId,
        head: &GitObjectId,
        requested: &[&ReservationScopePath],
    ) -> Result<Vec<ReservationScopePath>, UndecidedDirtyFiles> {
        if requested.is_empty() || trunk == head {
            return Ok(Vec::new());
        }
        read::dirty_file_changes(
            self.repository_root(),
            trunk,
            head,
            requested,
            &self.merge_base_history,
        )
        .map_err(|_| UndecidedDirtyFiles)
    }

    /// Return the requested dirty paths that remain after the merge and the Git query count.
    pub(crate) fn dirty_file_remainders(
        &self,
        acting: &GitObjectId,
        holder: &GitObjectId,
        requested: &[&ReservationScopePath],
    ) -> Result<(Vec<ReservationScopePath>, u64), GitError> {
        if let Ok(paths) = self.dirty_files_to_protect(acting, holder, requested) {
            return Ok((paths, 0));
        }
        let (mut paths, queries) = self.unmerged_branch_paths(
            self.repository_root(),
            acting,
            holder,
            MergePurpose::Containment,
        )?;
        paths.retain(|path| requested.contains(&path));
        Ok((paths, queries))
    }

    /// Inspect pair evaluation independently of process reuse in candidate-pruning tests.
    #[cfg(test)]
    pub(crate) fn merge_pair_was_observed(
        &self,
        checkout: &Path,
        trunk: &GitObjectId,
        head: &GitObjectId,
    ) -> Result<bool, GitError> {
        let key = BranchPathKey {
            checkout: canonical_checkout(checkout)?,
            trunk:    trunk.clone(),
            head:     head.clone(),
        };
        Ok(self
            .branch_paths
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .is_some_and(|fact| fact.0.get().is_some()))
    }

    pub(crate) fn head_object_id(&self) -> Result<&GitObjectId, GitError> {
        self.head.read(|| self.objects.commit(GIT_HEAD_REVISION))
    }

    pub(crate) fn head_attachment(&self) -> Result<&HeadAttachment, GitError> {
        self.attachment.read(|| self.read_head_attachment())
    }

    /// Resolve HEAD attachment once with Git's symbolic-ref and backend semantics.
    fn read_head_attachment(&self) -> Result<HeadAttachment, GitError> {
        read::attachment(self.repository_root())?.or_git(|| {
            let reply = command::query(
                self.repository_root(),
                [GIT_SYMBOLIC_REF_COMMAND, "--quiet", GIT_HEAD_REVISION],
            )?;
            Self::decode_attachment(reply)
        })
    }

    pub(super) fn decode_attachment(reply: GitReply) -> Result<HeadAttachment, GitError> {
        if reply.output.status.success() {
            let source = GitOutputSource::Child(&reply.source);
            let reference = source.text(reply.output.stdout)?;
            return source
                .reference(reference.trim())
                .map(|full_ref| HeadAttachment::Branch { full_ref });
        }
        if reply.output.status.code() == Some(1) {
            return Ok(HeadAttachment::Detached);
        }
        Err(reply.failure())
    }

    pub(super) fn resolve_commit_objects(
        &self,
        expressions: &[String],
    ) -> Result<Vec<CommitObjectResolution>, GitError> {
        self.objects.resolve(expressions)
    }

    pub(super) fn commit_availability(
        &self,
        object_ids: &[GitObjectId],
    ) -> Result<Vec<CommitAvailability>, GitError> {
        self.objects.commit_availability(object_ids)
    }

    /// Retain this operation's object child through a prepared journal action.
    pub(crate) fn object_reader(&self) -> OperationObjectReader { self.objects.clone() }
}

/// Count one successful `RepositoryRead::InProcess`.
/// `FinishedGit` includes the time of a Git fallback.
fn measure_status(
    read: impl FnOnce() -> Result<RepositoryRead<CheckoutStatus>, GitError>,
) -> Result<RepositoryRead<CheckoutStatus>, GitError> {
    let started = Instant::now();
    let processor = clock_gettime(ClockId::ThreadCPUTime);
    let result = read()?;
    if matches!(result, RepositoryRead::InProcess(_)) {
        let processor = clock_gettime(ClockId::ThreadCPUTime) - processor;
        child::add_microseconds(&STATUS_MICROSECONDS, started.elapsed());
        if let Ok(time) = Duration::try_from(processor) {
            child::add_microseconds(&STATUS_PROCESSOR_MICROSECONDS, time);
        }
        STATUS_READS.fetch_add(1, Ordering::Relaxed);
    }
    Ok(result)
}

/// Name one path literally from the root of the checkout, under the letter case rule.
fn literal_pathspec(path: &ReservationScopePath, path_case: PathCase) -> String {
    let prefix = match path_case {
        PathCase::Sensitive => GIT_LITERAL_TOP_PATHSPEC_PREFIX,
        PathCase::Insensitive => ":(top,literal,icase)",
    };
    format!("{prefix}{path}")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Error;
    use std::path::PathBuf;
    use std::thread;

    use super::RepositorySnapshot;
    use crate::git::HeadAttachment;
    use crate::git::MergePurpose;
    use crate::git::fixture::FixtureResult;
    use crate::git::fixture::PatchEquivalenceFixture;
    use crate::test_work::ReaderStart;
    use crate::test_work::WorkCounter;

    #[test]
    fn removed_holder_names_the_worktree_directory() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let directory = tempfile::tempdir()?;
        let holder = directory.path().to_owned();
        directory.close()?;
        let error = snapshot
            .working_tree_status_at(&holder)
            .err()
            .ok_or("expected missing holder")?;
        assert_eq!(
            error.to_string(),
            format!(
                "Cannot resolve the worktree directory at {}: {}",
                holder.display(),
                Error::from_raw_os_error(libc::ENOENT),
            )
        );
        Ok(())
    }

    #[test]
    fn dirty_file_remainders_match_the_merge_without_unnecessary_children() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = &fixture.phase_start_head;
        let file = "src/primary.rs";
        fixture.write(file, "holder")?;
        let holder = fixture.commit("holder")?;
        fixture.reset_to(base)?;
        fixture.write("other.txt", "acting")?;
        let unchanged = fixture.commit("unrelated change")?;
        fixture.write(file, "holder")?;
        let same = fixture.commit("same file")?;
        fixture.write(file, "acting")?;
        let different = fixture.commit("different file")?;
        fixture.reset_to(base)?;
        fixture.write("added.rs", "added")?;
        let addition = fixture.commit("added file")?;
        fixture.reset_to(base)?;
        fixture.git(&["mv", file, "renamed.rs"])?;
        let rename = fixture.commit("renamed file")?;
        let mut direct_queries = Vec::new();
        for (acting, tip, name, direct) in [
            (&unchanged, &holder, file, true),
            (&holder, &unchanged, file, true),
            (&same, &holder, file, true),
            (&different, &holder, file, false),
            (&unchanged, &addition, "added.rs", false),
            (&unchanged, &rename, "renamed.rs", false),
        ] {
            let path = name.parse()?;
            let snapshot = RepositorySnapshot::discover(fixture.root())?;
            let (actual, queries) = snapshot.dirty_file_remainders(acting, tip, &[&path])?;
            let (merged, _) = snapshot.unmerged_branch_paths(
                fixture.root(),
                acting,
                tip,
                MergePurpose::Containment,
            )?;
            assert_eq!(
                actual.contains(&path),
                merged.contains(&path),
                "{name} at {acting}"
            );
            if direct {
                direct_queries.push(queries);
            }
        }
        assert_eq!(direct_queries, [0, 0, 0]);
        Ok(())
    }

    #[test]
    fn one_merge_tree_process_answers_distinct_pairs_and_conflicts() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = fixture.phase_start_head.clone();
        fixture.write("branch.txt", "branch")?;
        let first = fixture.commit("first branch")?;
        fixture.reset_to(&base)?;
        fixture.write("other.txt", "other")?;
        let second = fixture.commit("second branch")?;
        fixture.reset_to(&base)?;
        fixture.write("src/primary.rs", "branch version")?;
        let conflict = fixture.commit("conflicting branch")?;
        fixture.reset_to(&base)?;
        fixture.write("src/primary.rs", "trunk version")?;
        let trunk = fixture.commit("trunk")?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let mut starts = 0;
        for (head, expected) in [
            (&first, "branch.txt"),
            (&conflict, "src/primary.rs"),
            (&second, "other.txt"),
        ] {
            let (paths, queries) = snapshot.unmerged_branch_paths(
                fixture.root(),
                &trunk,
                head,
                MergePurpose::HolderFiles,
            )?;
            assert_eq!(paths, vec![expected.parse()?]);
            starts += queries;
        }
        assert_eq!(
            starts, 1,
            "three distinct pairs, including a conflict, share one Git process"
        );
        let fresh = snapshot.fresh_observation();
        let (_, starts) = fresh.unmerged_branch_paths(
            fixture.root(),
            &first,
            &second,
            MergePurpose::HolderFiles,
        )?;
        assert_eq!(
            starts, 0,
            "a new pair after a decision retry uses the same process"
        );
        Ok(())
    }

    #[test]
    fn merge_tree_batch_fatal_pairs_keep_errors_and_later_valid_pairs() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let base = fixture.phase_start_head.clone();
        fixture.write("branch.txt", "branch")?;
        let head = fixture.commit("branch")?;
        fixture.write("second.txt", "second")?;
        let second = fixture.commit("second branch")?;
        fixture.git(&["checkout", "--orphan", "unrelated"])?;
        let unrelated = fixture.commit("unrelated")?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        for (invalid, valid, expected) in [
            (
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".parse()?,
                &head,
                vec!["branch.txt".parse()?],
            ),
            (
                unrelated,
                &second,
                vec!["branch.txt".parse()?, "second.txt".parse()?],
            ),
        ] {
            let error = snapshot
                .unmerged_branch_paths(fixture.root(), &base, &invalid, MergePurpose::HolderFiles)
                .err()
                .ok_or("invalid pair must fail")?;
            assert!(error.to_string().contains("merge-tree"), "{error}");
            // A fatal Git error must not become an empty extent or poison an independent pair.
            let (paths, _) = snapshot.unmerged_branch_paths(
                fixture.root(),
                &base,
                valid,
                MergePurpose::HolderFiles,
            )?;
            assert_eq!(paths, expected);
        }
        let (_, starts) = snapshot.unmerged_branch_paths(
            fixture.root(),
            &head,
            &base,
            MergePurpose::HolderFiles,
        )?;
        assert_eq!(
            starts, 0,
            "an already integrated head needs no merge process"
        );
        Ok(())
    }

    #[test]
    fn disjoint_enrollments_leave_no_merge_sessions_or_pair_history() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let directory = tempfile::tempdir()?;
        let linked = directory.path().join("linked");
        fixture.git(&[
            "worktree",
            "add",
            "-b",
            "lane",
            linked.to_str().ok_or("linked path is not UTF-8")?,
        ])?;
        fixture.git(&["switch", "-c", "topic"])?;
        fixture.write("topic.txt", "topic")?;
        fixture.commit("topic")?;
        std::fs::write(linked.join("lane.txt"), "lane")?;
        crate::ledger::Ledger::initialize(fixture.root())?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let trunk = crate::ledger::IntegrationTarget::from_branch_argument("main")?;
        let work = crate::test_work::WorkCounter::start();
        let report = crate::worktree::enroll_worktrees(
            &snapshot,
            &trunk,
            crate::config::BerthConfig::default().maximum_reservations,
        )?;
        let reads = work.finish().history_reads;
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        assert_eq!(report.enrolled.len(), 2);
        assert_eq!(report.overlaps, Vec::new());
        assert!(
            snapshot
                .merge_sessions
                .lock()
                .map_err(|_| "merge sessions")?
                .is_empty()
        );
        assert!(
            snapshot
                .trunk_ancestry
                .lock()
                .map_err(|_| "ancestry")?
                .is_empty()
        );
        assert_eq!(reads, 0, "the merge base already establishes ancestry");
        Ok(())
    }

    #[test]
    fn check_trunk_ancestry_is_read_once_for_distinct_heads() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let first = fixture.phase_start_head.clone();
        fixture.write("second.txt", "second")?;
        let second = fixture.commit("empty observation")?;
        fixture.write("trunk.txt", "trunk")?;
        let trunk = fixture.commit("empty observation")?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let work = crate::test_work::WorkCounter::start();
        for head in [&first, &second] {
            let (paths, queries) = snapshot.unmerged_branch_paths(
                fixture.root(),
                &trunk,
                head,
                MergePurpose::HolderFiles,
            )?;
            assert_eq!(paths, Vec::new());
            assert_eq!(queries, 0);
        }
        assert_eq!(
            work.finish().history_reads,
            1,
            "one walk per resolved trunk tip"
        );
        Ok(())
    }

    fn linked_checkout(fixture: &PatchEquivalenceFixture, path: PathBuf) -> FixtureResult<PathBuf> {
        fixture.git(&[
            "worktree",
            "add",
            "--detach",
            "--no-checkout",
            path.to_str().ok_or("linked path is not UTF-8")?,
        ])?;
        Ok(path)
    }

    #[test]
    fn linked_checkouts_share_one_trunk_walk_for_two_heads() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let directory = tempfile::tempdir()?;
        let linked = linked_checkout(&fixture, directory.path().join("linked"))?;
        fixture.write("second", "second")?;
        let second = fixture.commit("second")?;
        fixture.write("trunk", "trunk")?;
        let trunk = fixture.commit("trunk")?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let work = WorkCounter::start();
        assert!(snapshot.trunk_history_has(fixture.root(), &trunk, &fixture.phase_start_head)?);
        assert!(snapshot.trunk_history_has(&linked, &trunk, &second)?);
        assert_eq!(work.finish().history_reads, 1);
        Ok(())
    }

    #[test]
    fn linked_checkouts_share_a_separate_walk_for_each_trunk() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let directory = tempfile::tempdir()?;
        let linked = linked_checkout(&fixture, directory.path().join("linked"))?;
        let first = &fixture.phase_start_head;
        fixture.write("middle", "middle")?;
        let middle = fixture.commit("middle")?;
        fixture.write("last", "last")?;
        let last = fixture.commit("last")?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let work = WorkCounter::start();
        for checkout in [fixture.root(), linked.as_path()] {
            assert!(!snapshot.trunk_history_has(checkout, first, &middle)?);
            assert!(snapshot.trunk_history_has(checkout, &last, &middle)?);
        }
        assert_eq!(work.finish().history_reads, 2);
        Ok(())
    }

    #[test]
    fn four_parallel_checkouts_share_one_trunk_walk() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let directory = tempfile::tempdir()?;
        let mut checkouts = vec![fixture.root().to_owned()];
        for name in ["one", "two", "three"] {
            checkouts.push(linked_checkout(&fixture, directory.path().join(name))?);
        }
        let snapshot = &RepositorySnapshot::discover(fixture.root())?;
        let trunk = &fixture.phase_start_head;
        let start = &ReaderStart::new(checkouts.len());
        thread::scope(|scope| -> FixtureResult {
            let mut readers = Vec::new();
            for checkout in &checkouts {
                readers.push(scope.spawn(move || {
                    let work = WorkCounter::start();
                    start.wait();
                    let answer = snapshot.trunk_history_has(checkout, trunk, trunk);
                    (answer, work.finish().history_reads)
                }));
            }
            let mut reads = 0;
            for reader in readers {
                let (answer, count) = reader.join().map_err(|_| "history worker panicked")?;
                assert!(answer?);
                reads += count;
            }
            assert_eq!(reads, 1);
            Ok(())
        })
    }

    #[test]
    fn separate_repositories_read_the_same_trunk_twice() -> FixtureResult {
        let first = PatchEquivalenceFixture::new()?;
        let second = PatchEquivalenceFixture::new()?;
        let trunk = &first.phase_start_head;
        assert_eq!(trunk, &second.phase_start_head);
        let snapshot = RepositorySnapshot::discover(first.root())?;
        let work = WorkCounter::start();
        for checkout in [first.root(), second.root()] {
            assert!(snapshot.trunk_history_has(checkout, trunk, trunk)?);
        }
        assert_eq!(work.finish().history_reads, 2);
        Ok(())
    }

    #[test]
    fn a_failed_trunk_walk_does_not_decide_for_another_checkout() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let directory = tempfile::tempdir()?;
        let linked = linked_checkout(&fixture, directory.path().join("linked"))?;
        fixture.write("trunk", "trunk")?;
        let trunk = fixture.commit("trunk")?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let parent = &fixture.phase_start_head;
        let name = parent.to_string();
        let object = fixture
            .root()
            .join(".git/objects")
            .join(&name[..2])
            .join(&name[2..]);
        let hidden = object.with_extension("hidden");
        fs::rename(&object, &hidden)?;
        assert!(
            snapshot
                .trunk_history_has(fixture.root(), &trunk, parent)
                .is_err()
        );
        fs::rename(hidden, object)?;
        assert!(snapshot.trunk_history_has(&linked, &trunk, parent)?);
        assert!(
            snapshot
                .trunk_history_has(fixture.root(), &trunk, parent)
                .is_err()
        );
        Ok(())
    }

    fn check_override_after_shared_walk(
        install: impl FnOnce(&PatchEquivalenceFixture, &str) -> std::io::Result<()>,
    ) -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let directory = tempfile::tempdir()?;
        let linked = linked_checkout(&fixture, directory.path().join("linked"))?;
        let parent = &fixture.phase_start_head;
        fixture.write("trunk", "trunk")?;
        let trunk = fixture.commit("trunk")?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let work = WorkCounter::start();
        assert!(snapshot.trunk_history_has(fixture.root(), &trunk, parent)?);
        install(&fixture, &trunk.to_string())?;
        assert!(!snapshot.trunk_history_has(&linked, &trunk, parent)?);
        assert_eq!(work.finish().history_reads, 2);
        Ok(())
    }

    #[test]
    fn a_new_graft_prevents_reuse_of_a_shared_walk() -> FixtureResult {
        check_override_after_shared_walk(|fixture, trunk| {
            fixture.write(".git/info/grafts", &format!("{trunk}\n"))
        })
    }

    #[test]
    fn a_new_replacement_prevents_reuse_of_a_shared_walk() -> FixtureResult {
        check_override_after_shared_walk(|fixture, trunk| {
            fixture.git(&["replace", "--graft", trunk])
        })
    }

    #[test]
    fn a_configured_replacement_prefix_prevents_reuse_of_a_shared_walk() -> FixtureResult {
        check_override_after_shared_walk(|fixture, trunk| {
            let standard = format!("refs/replace/{trunk}");
            fixture.git(&["replace", "--graft", trunk])?;
            fixture.git(&["update-ref", &format!("refs/custom/{trunk}"), &standard])?;
            fixture.git(&["update-ref", "-d", &standard])?;
            // gix 0.89 loads replacement refs when this setting is false.
            fixture.git(&["config", "core.useReplaceRefs", "false"])?;
            fixture.git(&["config", "gitoxide.objects.replaceRefBase", "refs/custom/"])
        })
    }

    #[test]
    fn a_new_shallow_boundary_prevents_reuse_of_a_shared_walk() -> FixtureResult {
        check_override_after_shared_walk(|fixture, trunk| {
            fixture.write(".git/shallow", &format!("{trunk}\n"))
        })
    }

    #[test]
    fn grafts_keep_trunk_reads_local_to_each_checkout() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let directory = tempfile::tempdir()?;
        let linked = linked_checkout(&fixture, directory.path().join("linked"))?;
        let trunk = &fixture.phase_start_head;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        fs::create_dir_all(fixture.root().join(".git/info"))?;
        fs::write(
            fixture.root().join(".git/info/grafts"),
            format!("{trunk}\n"),
        )?;
        let work = WorkCounter::start();
        for checkout in [fixture.root(), linked.as_path()] {
            assert!(!snapshot.trunk_history_has(checkout, trunk, trunk)?);
        }
        assert_eq!(work.finish().history_reads, 2);
        Ok(())
    }

    #[test]
    fn repository_snapshot_shares_holder_status_between_workers_and_path_aliases() -> FixtureResult
    {
        let fixture = PatchEquivalenceFixture::new()?;
        let directories = tempfile::tempdir()?;
        let linked = directories.path().join("linked checkout");
        fixture.git(&[
            "worktree",
            "add",
            "-b",
            "holder-status",
            linked.to_str().ok_or("linked path is not UTF-8")?,
        ])?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let original = snapshot.working_tree_status_at(&linked)?.porcelain;
        std::fs::write(linked.join("pending.txt"), "holder work")?;
        let alias = linked.join("..").join("linked checkout");
        std::thread::scope(|scope| -> FixtureResult {
            let readers = (0..4)
                .map(|_| scope.spawn(|| snapshot.working_tree_status_at(&alias)))
                .collect::<Vec<_>>();
            for reader in readers {
                let output = reader.join().map_err(|_| "status worker panicked")??;
                assert_eq!(output.porcelain, original);
            }
            Ok(())
        })?;
        let fresh = RepositorySnapshot::new(snapshot.context().clone());
        assert_ne!(fresh.working_tree_status_at(&linked)?.porcelain, original);
        assert_eq!(
            snapshot.working_tree_status_at(fixture.root())?.porcelain,
            snapshot.working_tree_status()?.porcelain
        );
        Ok(())
    }

    #[test]
    fn repository_snapshot_keeps_facts_until_a_fresh_pass_observes_changes() -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let snapshot = RepositorySnapshot::discover(fixture.root())?;
        let head = snapshot.head_object_id()?.clone();
        let status = snapshot.working_tree_status()?.porcelain.clone();
        let worktrees = snapshot.worktree_list_porcelain()?.to_vec();
        assert!(matches!(
            snapshot.head_attachment()?,
            HeadAttachment::Branch { .. }
        ));

        fixture.git(&["commit", "--allow-empty", "-m", "new observation"])?;
        fixture.git(&["checkout", "--detach"])?;
        std::fs::write(fixture.root().join("new-untracked.txt"), "pending work")?;

        assert_eq!(snapshot.head_object_id()?, &head);
        assert_eq!(snapshot.working_tree_status()?.porcelain, status);
        assert_eq!(snapshot.worktree_list_porcelain()?, worktrees);
        assert!(matches!(
            snapshot.head_attachment()?,
            HeadAttachment::Branch { .. }
        ));

        let fresh = RepositorySnapshot::new(snapshot.context().clone());
        assert_ne!(fresh.head_object_id()?, &head);
        assert_ne!(fresh.working_tree_status()?.porcelain, status);
        assert_ne!(fresh.worktree_list_porcelain()?, worktrees);
        assert!(matches!(fresh.head_attachment()?, HeadAttachment::Detached));
        assert_eq!(fresh.common_directory(), snapshot.common_directory());
        let current_head = fresh.head_object_id()?;
        std::thread::scope(|scope| -> FixtureResult {
            let readers = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        snapshot.unmerged_branch_paths(
                            fixture.root(),
                            &head,
                            current_head,
                            MergePurpose::HolderFiles,
                        )
                    })
                })
                .collect::<Vec<_>>();
            let mut queries = 0;
            for reader in readers {
                let (paths, started) = reader.join().map_err(|_| "path worker panicked")??;
                assert!(paths.is_empty(), "the new commit changes no tree paths");
                queries += started;
            }
            assert_eq!(
                queries, 1,
                "all workers share one merge-tree read; tree comparison starts no child"
            );
            Ok(())
        })?;
        let (_, queries) = fresh.unmerged_branch_paths(
            fixture.root(),
            &head,
            current_head,
            MergePurpose::HolderFiles,
        )?;
        assert_eq!(
            queries, 1,
            "a fresh pass reads its own branch-path evidence"
        );
        Ok(())
    }

    #[test]
    fn repository_snapshot_locates_linked_and_separate_git_directories_from_nested_paths()
    -> FixtureResult {
        let fixture = PatchEquivalenceFixture::new()?;
        let directories = tempfile::tempdir()?;
        let linked = directories.path().join("linked checkout");
        fixture.git(&[
            "worktree",
            "add",
            "-b",
            "snapshot-linked",
            linked.to_str().ok_or("linked checkout path is not UTF-8")?,
        ])?;
        let nested = linked.join("nested/directory");
        std::fs::create_dir_all(&nested)?;
        let snapshot = RepositorySnapshot::discover(&nested)?;
        assert_eq!(snapshot.repository_root(), std::fs::canonicalize(&linked)?);
        assert_eq!(
            snapshot.common_directory(),
            std::fs::canonicalize(fixture.root().join(".git"))?
        );
        assert_eq!(snapshot.head_object_id()?, &fixture.phase_start_head);

        let separate = directories.path().join("separate checkout");
        let administrative = directories.path().join("administrative directory");
        fixture.git(&[
            "init",
            "--separate-git-dir",
            administrative
                .to_str()
                .ok_or("administrative path is not UTF-8")?,
            separate
                .to_str()
                .ok_or("separate checkout path is not UTF-8")?,
        ])?;
        let nested = separate.join("nested/directory");
        std::fs::create_dir_all(&nested)?;
        let snapshot = RepositorySnapshot::discover(&nested)?;
        assert_eq!(
            snapshot.repository_root(),
            std::fs::canonicalize(&separate)?
        );
        assert_eq!(
            snapshot.common_directory(),
            std::fs::canonicalize(&administrative)?
        );
        Ok(())
    }
}
