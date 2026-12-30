//! Read the Git objects and line maps for finding proofs.

use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::hash_map::Entry;
use std::io::Error;
use std::io::Seek as _;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Output;
use std::rc::Rc;
use std::str::Utf8Error;
use std::string::FromUtf8Error;

use rusqlite::Connection;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Error as JsonError;

use crate::blob_reader::BlobReader;
use crate::commit_ancestry::Ancestry;
use crate::constants::DECLARATION_INDEX_BYTE_LIMIT;
use crate::constants::DIFF_DESTINATION_PREFIX;
use crate::constants::DIFF_SOURCE_PREFIX;
use crate::constants::PROOF_SOURCE_BYTES;
use crate::constants::RAW_BLOB_BYTES;
use crate::constants::TREE_BYTES;
use crate::declarations;
use crate::declarations::DeclarationOwner;
use crate::declarations::DeclaredFile;
use crate::declarations::DeclaredItem;
use crate::declarations::ImplMembership;
use crate::error::ReaderError;
use crate::fact_store::BlobCodeIdentity;
use crate::fact_store::CachedCells;
use crate::fact_store::CachedCodeIdentity;
use crate::fact_store::CachedFact;
use crate::fact_store::CellRow;
use crate::fact_store::CellSnapshot;
use crate::fact_store::FactCache;
use crate::fact_store::FollowMemo;
use crate::fact_store::MemoUpdate;
use crate::fact_store::PendingMemos;
use crate::facts;
use crate::facts::BlobSource;
use crate::facts::StoredSyntax;
use crate::git_objects;
use crate::git_objects::ReplacementRefs;
use crate::history_reader::HistoryReader;
use crate::ledger_read::AnchorEvidence;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::HeldSite;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerSnapshot;
use crate::outside_reads;
use crate::outside_reads::ObservedInputs;
use crate::outside_reads::WorkspaceSource;
use crate::retained_reads::RetainedReads;
use crate::source_lines::LineContinuity;
use crate::source_lines::LineMapping;
use crate::source_lines::PatchLineMap;
use crate::source_lines::SiteLine;
use crate::source_lines::SourceLines;
use crate::stage_times;
use crate::stage_times::Miss;
use crate::stage_times::Reuse;
use crate::stage_times::Stage;
use crate::tip_reads;
use crate::tip_view;
use crate::tip_view::RepositoryTip;
use crate::tip_view::TipReading;
use crate::tip_view::WorkspaceMember;
use crate::tip_view::WorkspaceReadFailure;
use crate::tokenizer;
use crate::tokenizer::Token;
use crate::tree_changes::TreeChanges;

enum DeclarationWords {
    Git,
    Indexed(HashMap<Vec<u8>, Rc<Vec<String>>>),
}

struct ReadTree {
    id:    String,
    blobs: TreeBlobs,
    bytes: usize,
}

/// Git reads shared by the finding proofs in one request.
pub(crate) struct FindingSource<'a> {
    repo:              &'a Path,
    blob_reader:       BlobReader,
    fact_cache:        FactCache,
    commits:           HashMap<String, CommitResolution>,
    trees:             RetainedReads<String, ReadTree>,
    sources:           RetainedReads<String, SourceText>,
    syntax:            Option<Rc<DeclarationSyntax>>,
    tips:              RetainedReads<String, Rc<RepositoryTip>>,
    raw_blobs:         RetainedReads<String, Vec<u8>>,
    history:           HistoryReader,
    ancestors:         HashMap<(String, String), bool>,
    patches:           HashMap<(String, String, String), MyersPatch>,
    changes:           HashMap<(String, String), Rc<HashSet<String>>>,
    declaration_words: HashMap<String, DeclarationWords>,
    pending_diffs:     HashMap<(String, String), BTreeSet<String>>,
    names:             HashMap<(String, String, SearchFiles), NamingMatches>,
    /// Cell summaries to store after the ledger snapshot proves consistent.
    pending_cells:     Vec<CellRow>,
    removed_cells:     Vec<(String, Vec<u8>)>,
    pending_code:      HashMap<String, BlobCodeIdentity>,
    follow_memos:      FollowMemoWrites,
    cell_reads:        CellReadRecord,

    pub(crate) observations: Rc<RefCell<ObservedInputs>>,
    observed_tip:            Option<String>,
}

/// The Git reads that a fresh cell calculation must confirm on a later hit.
enum CellReadRecord {
    Idle,
    Recording {
        revisions:        BTreeSet<String>,
        comparison_blobs: BTreeSet<String>,
    },
}

#[derive(Deserialize, Serialize)]
struct CellReads {
    commits:          BTreeMap<String, CommitResolution>,
    comparison_blobs: BTreeSet<String>,
}

enum FollowMemoWrites {
    Inactive,
    Collecting { unit: String, rows: PendingMemos },
}

struct MyersPatch {
    text:     String,
    line_map: PatchLineMap,
}

struct NamingMatches {
    output: Output,
    paths:  OnceCell<Rc<Vec<String>>>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FindingSourceFailure {
    #[error(transparent)]
    Read(#[from] ReaderError),
    #[error(transparent)]
    Workspace(#[from] WorkspaceReadFailure),
    #[error("cannot parse committed ignore file {path:?}")]
    IgnoreConfig {
        path:   String,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("invalid committed ignore pattern {pattern:?}")]
    IgnorePattern {
        pattern: String,
        #[source]
        source:  regex::Error,
    },
    #[error("committed ignore file is not UTF-8: {0:?}")]
    IgnoreEncoding(String),
    #[error("the synced tree at {0} contains a path that is not UTF-8")]
    UndecodableSyncedTree(String),
    #[error("cannot find source blob {0}")]
    MissingBlob(String),
    #[error("cannot write the stored commit revisions for git cat-file")]
    CommitCheck(#[source] Error),
    #[error(transparent)]
    CodeIdentity(#[from] JsonError),
    #[error("source blob {0} is not UTF-8")]
    SourceEncoding(String),
    #[error("cannot read source at {path}")]
    AtPath { path: String, source: Box<Self> },
    #[error("origin exists but pushed branch point {0} cannot be resolved; fetch origin first")]
    MissingBranchPoint(String),
    #[error("cannot read repository tip {0}")]
    UnreadableTip(String),
    #[error("cannot read manifest at {path}")]
    InvalidManifest {
        path:   String,
        #[source]
        source: Box<toml::de::Error>,
    },
    #[error("git ls-tree {commit}: no blob for {path}")]
    MissingPath { commit: String, path: String },
    #[error("git grep returned a path that is not UTF-8")]
    SearchPath(#[from] FromUtf8Error),
    #[error("{0}")]
    History(String),
    #[error("cannot prepare the temporary pipeline snapshot")]
    Snapshot(#[source] Error),
    #[error("cannot run git {command}")]
    GitStart {
        command: &'static str,
        #[source]
        source:  Error,
    },
    #[error("git {command} failed ({status}): {detail}")]
    GitExit {
        command: &'static str,
        status:  ExitStatus,
        detail:  String,
    },
    #[error("git {command} returned text that is not UTF-8")]
    GitText {
        command: &'static str,
        #[source]
        source:  Utf8Error,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum CommitResolution {
    Resolved(String),
    Unresolved,
}

/// Whether every commit resolution that a stored summary read gives the same commit now.
enum RecordedCommits {
    Unchanged,
    Changed,
}

pub(crate) enum TreeBlobs {
    Listed(Rc<TreeEntries>),
    Undecodable(BTreeMap<Vec<u8>, String>),
}

/// The paths whose entries differ between two commits. Each question reads one path.
#[derive(Clone)]
pub(crate) struct ChangedPaths {
    paths: Rc<HashSet<String>>,
    read:  String,
    tip:   String,
}

impl ChangedPaths {
    pub(crate) fn contains(&self, path: &str) -> bool {
        tip_reads::path(&self.read, path);
        tip_reads::path(&self.tip, path);
        self.paths.contains(path)
    }

    /// Every changed path: a read of the whole tip.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &String> {
        tip_reads::whole(&self.read);
        tip_reads::whole(&self.tip);
        self.paths.iter()
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SearchFiles {
    Rust,
    RustAndMarkdown,
}

/// The search scope and diagnostic contract for a finding proof.
#[derive(Clone, Copy)]
pub(crate) enum NamingSearch {
    DeclarationProof,
    Footprint(SearchFiles),
}

pub(crate) type TreeEntries = BTreeMap<String, TreeEntry>;

#[derive(PartialEq, Eq)]
pub(crate) struct TreeEntry {
    pub(crate) mode:   String,
    pub(crate) object: String,
    pub(crate) kind:   EntryKind,
}

impl TreeEntry {
    pub(crate) fn is_regular_file(&self) -> bool {
        matches!(self.mode.as_str(), "100644" | "100755")
    }
}

#[derive(PartialEq, Eq)]
pub(crate) enum EntryKind {
    Blob,
    Submodule,
    Directory,
}

impl<'a> FindingSource<'a> {
    pub(crate) fn open(repo: &'a Path) -> Result<Self, FindingSourceFailure> {
        let blob_reader = BlobReader::open(repo)?;
        let fact_cache = blob_reader.existing_fact_cache();
        let history = blob_reader.history_reader();
        let syntax = blob_reader
            .has_stable_objects()
            .then(|| Rc::new(DeclarationSyntax::new()));
        Ok(Self {
            repo,
            blob_reader,
            history,
            fact_cache,
            observations: Rc::default(),
            observed_tip: None,
            commits: HashMap::new(),
            trees: RetainedReads::new(TREE_BYTES),
            sources: RetainedReads::new(PROOF_SOURCE_BYTES),
            syntax,
            tips: RetainedReads::new(TREE_BYTES),
            raw_blobs: RetainedReads::new(RAW_BLOB_BYTES),
            ancestors: HashMap::new(),
            patches: HashMap::new(),
            changes: HashMap::new(),
            declaration_words: HashMap::new(),
            pending_diffs: HashMap::new(),
            names: HashMap::new(),
            pending_cells: Vec::new(),
            removed_cells: Vec::new(),
            pending_code: HashMap::new(),
            cell_reads: CellReadRecord::Idle,
            follow_memos: FollowMemoWrites::Inactive,
        })
    }

    /// The stored membership summary for `key`, when object ids name their contents and the
    /// cache holds a row for the current program.
    pub(crate) fn cached_membership(&mut self, key: &str) -> Option<String> {
        if !self.blob_reader.has_stable_objects() {
            Reuse::Membership.miss(Miss::UnstableHistory);
            return None;
        }
        match stage_times::during!(Stage::Cache, || self.fact_cache.lookup_membership(key)) {
            CachedFact::Found(membership) => {
                Reuse::Membership.hit();
                return Some(membership);
            },
            CachedFact::Missing => Reuse::Membership.miss(Miss::NoEntry),
            CachedFact::Unavailable => Reuse::Membership.miss(Miss::Unavailable),
        }
        None
    }

    /// Store a membership summary, then reopen the read-only fact cache so that later fact
    /// reads in this request see the new database files.
    pub(crate) fn store_membership(&mut self, key: &str, membership: &str) {
        if !self.blob_reader.has_stable_objects() {
            return;
        }
        stage_times::during!(Stage::Cache, || {
            let mut writer = self.blob_reader.writable_fact_cache();
            writer.store_membership(key, membership);
            writer.finish();
            self.fact_cache = self.blob_reader.existing_fact_cache();
        });
    }

    pub(crate) fn resolve_branch_point(
        &mut self,
        branch: &str,
    ) -> Result<&CommitResolution, FindingSourceFailure> {
        let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        let remotes = successful(
            "remote",
            git_objects::recorded_output(
                Command::new("git").arg("-C").arg(self.repo).arg("remote"),
            )
            .map_err(|source| FindingSourceFailure::GitStart {
                command: "remote",
                source,
            })?,
        )?;
        if git_text("remote", &remotes)?
            .lines()
            .any(|name| name == "origin")
        {
            let reference = format!("refs/remotes/origin/{branch}");
            match self.resolve_commit(&reference)? {
                CommitResolution::Unresolved => {
                    Err(FindingSourceFailure::MissingBranchPoint(reference))
                },
                tip @ CommitResolution::Resolved(_) => Ok(tip),
            }
        } else {
            self.resolve_unit_branch(branch)
        }
    }

    pub(crate) fn resolve_unit_branch(
        &mut self,
        branch: &str,
    ) -> Result<&CommitResolution, FindingSourceFailure> {
        let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        self.resolve_commit(&format!("refs/heads/{branch}"))
    }

    pub(crate) fn resolve_commit(
        &mut self,
        revision: &str,
    ) -> Result<&CommitResolution, FindingSourceFailure> {
        if let CellReadRecord::Recording { revisions, .. } = &mut self.cell_reads {
            let _ = revisions.insert(revision.to_owned());
        }
        let commit = match self.commits.entry(revision.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) if self.blob_reader.is_commit_id(revision) => {
                entry.insert(CommitResolution::Resolved(revision.to_owned()))
            },
            Entry::Vacant(entry) => {
                let peel = format!("{revision}^{{commit}}");
                let output = git(
                    self.repo,
                    "rev-parse",
                    &["--verify", "--quiet", "--end-of-options", &peel],
                )?;
                let commit = if output.status.code() == Some(1) {
                    CommitResolution::Unresolved
                } else {
                    CommitResolution::Resolved(
                        git_text("rev-parse", &successful("rev-parse", output)?)?
                            .trim()
                            .to_owned(),
                    )
                };
                entry.insert(commit)
            },
        };
        // A name other than a full commit id reads the refs, which no tip change can prove.
        if matches!(commit, CommitResolution::Resolved(resolved) if resolved == revision) {
            tip_reads::fixed_commit(revision, commit);
        } else {
            tip_reads::outside();
        }
        Ok(commit)
    }

    pub(crate) fn blob(
        &mut self,
        commit: &str,
        path: &str,
    ) -> Result<Option<&str>, FindingSourceFailure> {
        tip_reads::path(commit, path);
        Ok(match &self.read_tree(commit)?.blobs {
            TreeBlobs::Listed(entries) => entries
                .get(path)
                .filter(|entry| entry.kind == EntryKind::Blob)
                .map(|entry| entry.object.as_str()),
            TreeBlobs::Undecodable(_) => None,
        })
    }

    pub(crate) fn candidate_blob(
        &mut self,
        commit: &str,
        path: &str,
    ) -> Result<String, FindingSourceFailure> {
        let missing_path = || FindingSourceFailure::MissingPath {
            commit: commit.to_owned(),
            path:   path.to_owned(),
        };
        // Python normalizes carriage returns in the module candidate tree listing.
        if path.contains('\r') {
            return Err(missing_path());
        }
        tip_reads::path(commit, path);
        match &self.read_tree(commit)?.blobs {
            TreeBlobs::Listed(entries) => entries
                .get(path)
                .filter(|entry| entry.kind == EntryKind::Blob)
                .map(|entry| entry.object.clone()),
            TreeBlobs::Undecodable(blobs) => blobs.get(path.as_bytes()).cloned(),
        }
        .ok_or_else(missing_path)
    }

    // Check all sizes first. A large commit needs no blob contents or word allocations.
    fn declaration_words(&mut self, commit: &str) -> DeclarationWords {
        if !self.blob_reader.is_commit_id(commit) {
            return DeclarationWords::Git;
        }
        let Ok(ReadTree {
            blobs: TreeBlobs::Listed(entries),
            ..
        }) = self.read_tree(commit)
        else {
            return DeclarationWords::Git;
        };
        let entries = Rc::clone(entries);
        let files = || {
            entries
                .iter()
                .filter(|(path, entry)| entry.is_regular_file() && tip_view::is_rust_path(path))
        };
        let reopened;
        let repository = match &self.history {
            HistoryReader::InProcess { repository, .. } => repository.as_ref(),
            HistoryReader::Git => {
                let Ok(repo) = gix::open(self.repo) else {
                    return DeclarationWords::Git;
                };
                reopened = repo;
                &reopened
            },
        };
        let mut remaining = DECLARATION_INDEX_BYTE_LIMIT;
        for (path, entry) in files() {
            let Ok(id) = gix::ObjectId::from_hex(entry.object.as_bytes()) else {
                return DeclarationWords::Git;
            };
            let Ok(header) = repository.find_header(id) else {
                return DeclarationWords::Git;
            };
            if path.contains('\r') || header.size() > remaining {
                return DeclarationWords::Git;
            }
            remaining -= header.size();
        }
        let mut paths = HashMap::<Vec<u8>, Rc<Vec<String>>>::new();
        for (path, entry) in files() {
            let Ok(Some(bytes)) = self.blob_reader.raw_bytes(&entry.object) else {
                return DeclarationWords::Git;
            };
            for word in facts::ascii_words(&bytes) {
                if let Some(files) = paths.get_mut(word) {
                    if files.last() != Some(path) {
                        Rc::make_mut(files).push(path.clone());
                    }
                } else {
                    let _ = paths.insert(word.to_vec(), Rc::new(vec![path.clone()]));
                }
            }
        }
        DeclarationWords::Indexed(paths)
    }

    pub(crate) fn paths_naming(
        &mut self,
        commit: &str,
        name: &str,
        search: NamingSearch,
    ) -> Result<Rc<Vec<String>>, FindingSourceFailure> {
        let files = match search {
            NamingSearch::DeclarationProof => SearchFiles::Rust,
            NamingSearch::Footprint(files) => files,
        };
        tip_reads::name(commit, name, files);
        if matches!(search, NamingSearch::DeclarationProof)
            && !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            if !self.declaration_words.contains_key(commit) {
                let words = self.declaration_words(commit);
                let _ = self.declaration_words.insert(commit.to_owned(), words);
            }
            if let Some(DeclarationWords::Indexed(paths)) = self.declaration_words.get(commit) {
                return Ok(paths.get(name.as_bytes()).cloned().unwrap_or_default());
            }
        }
        let matches = match self
            .names
            .entry((commit.to_owned(), name.to_owned(), files))
        {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let mut arguments = vec!["-l", "-z", "-w", "-F", "-e", name, commit, "--", "*.rs"];
                if matches!(search, NamingSearch::DeclarationProof) {
                    // Git otherwise starts a worker per CPU for each declaration name.
                    arguments.insert(0, "--threads=1");
                }
                if files == SearchFiles::RustAndMarkdown {
                    arguments.push("*.md");
                }
                entry.insert(NamingMatches {
                    output: git(self.repo, "grep", &arguments)?,
                    paths:  OnceCell::new(),
                })
            },
        };
        matches.paths(commit, search)
    }

    pub(crate) fn raw_file(
        &mut self,
        commit: &str,
        path: &str,
    ) -> Result<TreeFile<'_>, FindingSourceFailure> {
        tip_reads::folder(commit, path);
        let TreeBlobs::Listed(entries) = &self.read_tree(commit)?.blobs else {
            return Err(FindingSourceFailure::UndecodableSyncedTree(
                commit.to_owned(),
            ));
        };
        match entries.get(path) {
            Some(entry) if entry.kind == EntryKind::Blob => {
                let blob = entry.object.clone();
                let bytes = self.raw_blobs.read(blob, |blob| {
                    let bytes = self
                        .blob_reader
                        .raw_bytes(blob)?
                        .ok_or_else(|| FindingSourceFailure::MissingBlob(blob.clone()))?;
                    let size = bytes.capacity();
                    Ok::<_, FindingSourceFailure>((bytes, size))
                })?;
                Ok(TreeFile::Bytes(bytes))
            },
            Some(entry) if entry.kind == EntryKind::Directory => {
                let prefix = format!("{path}/");
                let has_descendant = entries
                    .range(prefix.clone()..)
                    .take_while(|(name, _)| name.starts_with(&prefix))
                    .any(|(_, entry)| entry.kind != EntryKind::Directory);
                Ok(if has_descendant {
                    TreeFile::Folder
                } else {
                    TreeFile::Missing
                })
            },
            _ => Ok(TreeFile::Missing),
        }
    }

    /// Read a summary if its commit resolutions and comparison blobs still hold.
    /// Record Git reads if the caller computes a new summary.
    pub(crate) fn cached_cells(
        &mut self,
        request: &str,
        key: &str,
    ) -> Result<Option<Vec<u8>>, FindingSourceFailure> {
        let saved =
            stage_times::during!(Stage::Cache, || self.fact_cache.lookup_cells(request, key));
        match self.validate_cells(saved)? {
            CachedCells::Found(stored) => Ok(Some(stored.summary)),
            CachedCells::Missing(reason) => {
                Reuse::Cells.miss(reason);
                Ok(None)
            },
        }
    }

    pub(crate) fn rule_cells(&mut self, keys: &BTreeMap<String, String>) -> CellSnapshot {
        stage_times::during!(Stage::Cache, || self.fact_cache.rule_cells(keys))
    }

    pub(crate) fn remove_cells(&mut self, removed: Vec<(String, Vec<u8>)>) {
        self.removed_cells.extend(removed);
    }

    /// Start a separate Git proof for each calculation, including a repair after a failed read.
    pub(crate) fn validate_cells(
        &mut self,
        saved: CachedCells,
    ) -> Result<CachedCells, FindingSourceFailure> {
        self.cell_reads = CellReadRecord::Recording {
            revisions:        BTreeSet::new(),
            comparison_blobs: BTreeSet::new(),
        };
        if !self.can_memo_history() {
            return Ok(CachedCells::Missing(Miss::UnstableHistory));
        }
        let CachedCells::Found(stored) = saved else {
            return Ok(saved);
        };
        let Ok(reads) = serde_json::from_str::<CellReads>(&stored.reads) else {
            return Ok(CachedCells::Missing(Miss::InvalidData));
        };
        if matches!(
            self.confirm_commits(reads.commits)?,
            RecordedCommits::Changed
        ) || !reads
            .comparison_blobs
            .iter()
            .all(|blob| matches!(self.blob_reader.raw_bytes(blob), Ok(Some(_))))
        {
            return Ok(CachedCells::Missing(Miss::GitChanged));
        }
        Ok(CachedCells::Found(stored))
    }

    /// Record one blob that a code comparison needs.
    pub(crate) fn record_comparison_blob(&mut self, blob: &str) {
        if let CellReadRecord::Recording {
            comparison_blobs, ..
        } = &mut self.cell_reads
        {
            let _ = comparison_blobs.insert(blob.to_owned());
        }
    }

    /// Keep the new cell summary with the Git reads since `cached_cells`.
    /// The caller keys every other input.
    /// `read_ledger` stores the summary after it confirms the ledger snapshot.
    pub(crate) fn store_cells(&mut self, request: &str, key: &str, summary: Vec<u8>) {
        let CellReadRecord::Recording {
            revisions,
            comparison_blobs,
        } = std::mem::replace(&mut self.cell_reads, CellReadRecord::Idle)
        else {
            return;
        };
        if !self.can_memo_history() || revisions.iter().any(|revision| !batch_checkable(revision)) {
            return;
        }
        let commits = self
            .commits
            .iter()
            .filter(|(revision, _)| revisions.contains(*revision))
            .map(|(revision, resolution)| (revision.clone(), resolution.clone()))
            .collect();
        let Ok(reads) = serde_json::to_string(&CellReads {
            commits,
            comparison_blobs,
        }) else {
            return;
        };
        self.pending_cells.push(CellRow {
            request: request.to_owned(),
            key: key.to_owned(),
            reads,
            summary,
        });
    }

    fn can_memo_history(&self) -> bool {
        matches!(self.history, HistoryReader::InProcess { .. }) && history_is_stable(self.repo)
    }

    pub(crate) fn start_observations(&mut self, unit: &str) {
        self.observations = Rc::new(RefCell::new(stage_times::during!(Stage::Cache, || {
            outside_reads::ObservedInputs::open(unit, &mut self.fact_cache)
        })));
    }

    /// Read the stored proposal path text from the document's history.
    pub(crate) fn cached_document_history(&mut self, document: &str, refs: &str) -> CachedFact {
        stage_times::during!(Stage::Cache, || {
            self.fact_cache.lookup_history(document, refs)
        })
    }

    /// Store the proposal path text from the document's history.
    pub(crate) fn store_document_history(&mut self, document: &str, refs: &str, paths: &str) {
        stage_times::during!(Stage::Cache, || {
            let mut writer = self.blob_reader.writable_fact_cache();
            writer.store_history(document, refs, paths);
            writer.finish();
            self.fact_cache = self.blob_reader.existing_fact_cache();
        });
    }

    /// Collect the follow memos for this unit until the ledger confirms the read.
    pub(crate) fn start_follow_memos(&mut self, unit: &str) {
        if self.can_memo_history() {
            self.follow_memos = FollowMemoWrites::Collecting {
                unit: unit.to_owned(),
                rows: PendingMemos::default(),
            };
        }
    }

    pub(crate) fn follow_memo(&mut self, finding: &str) -> Result<FollowMemo, Miss> {
        let FollowMemoWrites::Collecting { unit, .. } = &self.follow_memos else {
            return Err(Miss::UnstableHistory);
        };
        if !self.can_memo_history() {
            return Err(Miss::UnstableHistory);
        }
        let memo =
            stage_times::during!(Stage::Cache, || self.fact_cache.lookup_memo(unit, finding));
        memo.ok_or(match self.fact_cache {
            FactCache::Unavailable(_) => Miss::Unavailable,
            _ => Miss::NoEntry,
        })
    }

    pub(crate) fn discard_follow_memo(&mut self, id: &str) {
        if let FollowMemoWrites::Collecting { rows, .. } = &mut self.follow_memos {
            rows.discard(id);
        }
    }

    pub(crate) fn keep_follow_memo(&mut self, memo: MemoUpdate) {
        if let FollowMemoWrites::Collecting { rows, .. } = &mut self.follow_memos
            && rows.keep(memo).is_err()
        {
            self.follow_memos = FollowMemoWrites::Inactive;
        }
    }

    /// Confirm fixed commit resolutions for a follow memo.
    pub(crate) fn confirm_follow_commits(
        &mut self,
        commits: BTreeMap<String, CommitResolution>,
    ) -> bool {
        matches!(
            self.confirm_commits(commits),
            Ok(RecordedCommits::Unchanged)
        )
    }

    pub(crate) fn cached_code_identity(
        &mut self,
        blob: &str,
    ) -> Result<CachedCodeIdentity, FindingSourceFailure> {
        if !self.blob_reader.has_stable_objects() {
            Reuse::CodeIdentities.miss(Miss::UnstableHistory);
            return Ok(CachedCodeIdentity::Unavailable);
        }
        if let Some(identity) = self.pending_code.get(blob) {
            Reuse::CodeIdentities.hit();
            return Ok(CachedCodeIdentity::Found(identity.clone()));
        }
        let identity =
            stage_times::during!(Stage::Cache, || self.fact_cache.lookup_code_identity(blob));
        if matches!(identity, CachedCodeIdentity::Found(_))
            && self.blob_reader.raw_bytes(blob)?.is_none()
        {
            Reuse::CodeIdentities.miss(Miss::GitChanged);
            return Err(FindingSourceFailure::MissingBlob(blob.to_owned()));
        }
        match &identity {
            CachedCodeIdentity::Found(_) => Reuse::CodeIdentities.hit(),
            CachedCodeIdentity::Missing => Reuse::CodeIdentities.miss(Miss::NoEntry),
            CachedCodeIdentity::Unavailable => Reuse::CodeIdentities.miss(Miss::Unavailable),
        }
        Ok(identity)
    }

    pub(crate) fn queue_code_identity(&mut self, blob: &str, identity: &BlobCodeIdentity) {
        if self.blob_reader.has_stable_objects() {
            let _ = self.pending_code.insert(blob.to_owned(), identity.clone());
        }
    }

    /// Store cell summaries after a consistent ledger read. Code identities survive a failed
    /// read because they depend only on the blobs.
    pub(crate) fn read_ledger<R, E: From<LedgerReadFailure>>(
        mut self,
        ledger: &Path,
        mut read: impl FnMut(&mut Self, &Connection) -> Result<R, E>,
    ) -> Result<R, E> {
        let result = stage_times::during!(Stage::Ledger, || {
            LedgerSnapshot::read_projection(ledger, |connection| {
                self.pending_cells.clear();
                self.removed_cells.clear();
                if let FollowMemoWrites::Collecting { rows, .. } = &mut self.follow_memos {
                    *rows = PendingMemos::default();
                }
                read(&mut self, connection)
            })
        });
        let follow_memos = std::mem::replace(&mut self.follow_memos, FollowMemoWrites::Inactive);
        let store_history = result.is_ok() && self.can_memo_history();
        let store_cells =
            store_history && (!self.pending_cells.is_empty() || !self.removed_cells.is_empty());
        let other_writes = store_cells || !self.pending_code.is_empty();
        let store_memos =
            if store_history && let FollowMemoWrites::Collecting { unit, rows } = &follow_memos {
                stage_times::during!(Stage::Cache, || {
                    other_writes
                        || rows.needs_writer(&mut self.fact_cache, unit)
                        || self.fact_cache.has_old_answers()
                })
            } else {
                false
            };
        // Finish all lookups before a save can invalidate the private WAL snapshot.
        if result.is_ok() {
            self.observations.take().save();
        }
        if other_writes || store_memos {
            stage_times::during!(Stage::Cache, || {
                let mut writer = self.blob_reader.writable_fact_cache();
                if store_memos && let FollowMemoWrites::Collecting { unit, rows } = follow_memos {
                    writer.store_memos(&unit, &rows);
                }
                if store_cells {
                    writer.store_cells(&self.pending_cells, &self.removed_cells);
                }
                writer.store_code_identities(&std::mem::take(&mut self.pending_code));
                writer.finish();
            });
        }
        result
    }

    /// Share each resolution across cached and calculated rules, even after a miss.
    fn confirm_commits(
        &mut self,
        mut recorded: BTreeMap<String, CommitResolution>,
    ) -> Result<RecordedCommits, FindingSourceFailure> {
        if recorded.iter().any(|(revision, expected)| {
            self.commits
                .get(revision)
                .is_some_and(|actual| actual != expected)
        }) {
            return Ok(RecordedCommits::Changed);
        }
        recorded.retain(|revision, _| !self.commits.contains_key(revision));
        if recorded.is_empty() {
            return Ok(RecordedCommits::Unchanged);
        }
        if recorded.keys().any(|revision| !batch_checkable(revision)) {
            return Ok(RecordedCommits::Changed);
        }
        let mut input = tempfile::tempfile().map_err(FindingSourceFailure::CommitCheck)?;
        for revision in recorded.keys() {
            writeln!(input, "{revision}^{{commit}}").map_err(FindingSourceFailure::CommitCheck)?;
        }
        input.rewind().map_err(FindingSourceFailure::CommitCheck)?;
        let output = git_objects::output(
            Command::new("git")
                .arg("-C")
                .arg(self.repo)
                .args(["cat-file", "--batch-check=%(objectname)"])
                .stdin(input),
        )
        .map_err(|source| FindingSourceFailure::GitStart {
            command: "cat-file",
            source,
        })?;
        let response = successful("cat-file", output)?;
        let response = git_text("cat-file", &response)?;
        let mut lines = response.lines();
        let mut result = RecordedCommits::Unchanged;
        for (revision, expected) in recorded {
            let Some(line) = lines.next() else {
                return Ok(RecordedCommits::Changed);
            };
            let actual = if line.strip_prefix(&revision) == Some("^{commit} missing") {
                CommitResolution::Unresolved
            } else if matches!(line.len(), 40 | 64)
                && line.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                CommitResolution::Resolved(line.to_owned())
            } else {
                return Ok(RecordedCommits::Changed);
            };
            if actual != expected {
                result = RecordedCommits::Changed;
            }
            let _ = self.commits.insert(revision, actual);
        }
        if lines.next().is_some() {
            return Ok(RecordedCommits::Changed);
        }
        Ok(result)
    }

    pub(crate) fn tree(&mut self, commit: &str) -> Result<&TreeBlobs, FindingSourceFailure> {
        tip_reads::whole(commit);
        Ok(&self.read_tree(commit)?.blobs)
    }

    pub(crate) fn branch_at_checkpoint(&self, branch: &str, commit: &str) -> bool {
        self.blob_reader.branch_at_checkpoint(branch, commit)
    }

    pub(crate) fn tree_id(&mut self, commit: &str) -> Result<&str, FindingSourceFailure> {
        tip_reads::whole(commit);
        Ok(&self.read_tree(commit)?.id)
    }

    fn read_tree(&mut self, commit: &str) -> Result<&ReadTree, FindingSourceFailure> {
        self.trees.read(commit.to_owned(), |commit| {
            let (id, entries) = self.blob_reader.inventory(commit)?.into_entries();
            let size = entries
                .iter()
                .map(|(path, mode, _, object)| {
                    size_of::<(String, TreeEntry)>()
                        + path.capacity()
                        + mode.capacity()
                        + object.capacity()
                })
                .sum::<usize>();
            let undecodable = entries
                .iter()
                .any(|(path, ..)| std::str::from_utf8(path).is_err());
            let blobs = if undecodable {
                TreeBlobs::Undecodable(
                    entries
                        .into_iter()
                        .filter_map(|(path, _, kind, object)| {
                            (kind == "blob").then_some((path, object))
                        })
                        .collect(),
                )
            } else {
                let entries = entries
                    .into_iter()
                    .map(|(path, mode, kind, object)| {
                        let kind = match kind.as_str() {
                            "tree" => EntryKind::Directory,
                            "commit" => EntryKind::Submodule,
                            _ => EntryKind::Blob,
                        };
                        Ok((String::from_utf8(path)?, TreeEntry { mode, object, kind }))
                    })
                    .collect::<Result<TreeEntries, FromUtf8Error>>()?;
                TreeBlobs::Listed(Rc::new(entries))
            };
            Ok((
                ReadTree {
                    id,
                    blobs,
                    bytes: size,
                },
                size,
            ))
        })
    }

    pub(crate) fn line(
        &mut self,
        blob: &str,
        line: usize,
    ) -> Result<SiteLine<'_>, FindingSourceFailure> {
        Ok(match self.source(blob)? {
            SourceText::Utf8(source) => source.lines.line(line),
            SourceText::NotUtf8(_) => SiteLine::Unavailable,
        })
    }

    pub(crate) fn source(&mut self, blob: &str) -> Result<&SourceText, FindingSourceFailure> {
        self.sources.read(blob.to_owned(), |blob| {
            match self.blob_reader.source(blob)? {
                BlobSource::Utf8(text) => {
                    let size = text.len();
                    let mut source = Utf8Source::new(text);
                    source.cached = self.syntax.as_ref().map(|cache| BlobSyntax {
                        blob:  blob.clone(),
                        cache: Rc::clone(cache),
                    });
                    Ok((SourceText::Utf8(Rc::new(source)), size))
                },
                BlobSource::NotUtf8(text) => {
                    let size = text.len();
                    Ok((SourceText::NotUtf8(text), size))
                },
                BlobSource::Missing => Err(FindingSourceFailure::MissingBlob(blob.clone())),
            }
        })
    }

    /// Read a code digest without retaining the source or its tokens.
    pub(crate) fn read_code_identity(
        &self,
        blob: &str,
    ) -> Result<BlobCodeIdentity, FindingSourceFailure> {
        let text = match self.blob_reader.source(blob)? {
            BlobSource::Utf8(text) => text,
            BlobSource::NotUtf8(_) => return Ok(BlobCodeIdentity::NotUtf8),
            BlobSource::Missing => return Err(FindingSourceFailure::MissingBlob(blob.to_owned())),
        };
        stage_times::during!(Stage::Facts, || {
            let characters = text.chars().collect::<Vec<_>>();
            let reading = tokenizer::read_with_comments(&characters);
            Ok(
                match facts::rust_code(&characters, &reading.tokens, &reading.comments)? {
                    facts::CodeIdentity::Digest(digest) => BlobCodeIdentity::Digest(digest),
                    facts::CodeIdentity::UnreadableTokens => BlobCodeIdentity::UnreadableTokens,
                },
            )
        })
    }

    /// Other tips must not replace the synced workspace on each request.
    pub(crate) fn observe_tip(&mut self, commit: &str) {
        self.observed_tip = Some(commit.to_owned());
    }

    pub(crate) fn workspace_members(
        &self,
        commit: &str,
        manifests: &BTreeMap<String, String>,
    ) -> Result<Vec<WorkspaceMember>, WorkspaceReadFailure> {
        if self.observed_tip.as_deref() == Some(commit)
            && self.blob_reader.has_stable_objects()
            && let Some(tree) = self.trees.get(commit)
        {
            return self.observations.borrow_mut().workspace(
                self.repo,
                WorkspaceSource::Committed {
                    commit,
                    tree: &tree.id,
                },
                manifests,
            );
        }
        tip_view::workspace_members(manifests)
    }

    pub(crate) fn tip(&mut self, commit: &str) -> Result<Rc<RepositoryTip>, FindingSourceFailure> {
        if let Some(tip) = self.tips.get(commit) {
            return Ok(Rc::clone(tip));
        }
        // RepositoryTip accessors record their reads of entries, crate layout, and ignore rules.
        let TipReading::Read(tip) = tip_reads::unrecorded(|| RepositoryTip::read(self, commit))?
        else {
            return Err(FindingSourceFailure::UnreadableTip(commit.to_owned()));
        };
        let tip = Rc::new(tip);
        // The tip shares its inventory with the tree cache and can outlive its entry there.
        let size = tip.retained_index_bytes() + self.read_tree(commit)?.bytes;
        let _ = self.tips.keep(commit.to_owned(), Rc::clone(&tip), size);
        Ok(tip)
    }

    pub(crate) fn touched_since(
        &self,
        synced: &str,
        pushed: &str,
    ) -> Result<BTreeSet<String>, FindingSourceFailure> {
        tip_reads::whole(synced);
        tip_reads::whole(pushed);
        self.history_paths(synced, pushed, "--diff-merges=first-parent")
    }

    /// Read the paths changed by any commit in a verified memo interval.
    pub(crate) fn memo_touched_since(
        &self,
        stored: &str,
        tip: &str,
    ) -> Result<BTreeSet<String>, FindingSourceFailure> {
        self.history_paths(stored, tip, "--diff-merges=separate")
    }

    fn history_paths(
        &self,
        synced: &str,
        pushed: &str,
        merge_diffs: &str,
    ) -> Result<BTreeSet<String>, FindingSourceFailure> {
        let range = format!("{synced}..{pushed}");
        let output = git(
            self.repo,
            "log",
            &[
                "--format=",
                "--name-status",
                "-z",
                "--no-ext-diff",
                "--no-textconv",
                "--no-relative",
                "--no-renames",
                merge_diffs,
                &range,
                "--",
            ],
        )?;
        if !output.stderr.is_empty() {
            return Err(FindingSourceFailure::History(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }
        let bytes = successful("log", output)?;
        let fields = bytes.strip_suffix(b"\0").unwrap_or(&bytes);
        if fields.is_empty() {
            return Ok(BTreeSet::new());
        }
        if fields.len() == bytes.len() {
            return Err(FindingSourceFailure::History(
                "unterminated git name-status output".to_owned(),
            ));
        }
        let mut paths = BTreeSet::new();
        let mut fields = fields.split(|&byte| byte == b'\0');
        while let Some(status) = fields.next() {
            let status = status.trim_ascii_start();
            if status.starts_with(b"R") || status.starts_with(b"C") {
                return Err(FindingSourceFailure::History(
                    "rename or copy in main range".to_owned(),
                ));
            }
            let path = fields.next().filter(|path| !path.is_empty());
            let Some(path) = path.filter(|_| matches!(status, b"A" | b"M" | b"D" | b"T")) else {
                return Err(FindingSourceFailure::History(
                    "unrecognized git name-status output".to_owned(),
                ));
            };
            let _ = paths.insert(git_text("log", path)?.to_owned());
        }
        Ok(paths)
    }

    /// Equal trees alone do not prove an empty history range.
    fn same_tip(&self, synced: &str, base: &str) -> bool {
        synced == base
            && self.observed_tip.as_deref() == Some(synced)
            && self.trees.get(synced).is_some()
            && !BlobReader::has_git_overrides()
            && self.can_memo_history()
            && self.blob_reader.is_commit_id(synced)
    }

    pub(crate) fn changes_since(
        &self,
        synced: &str,
        base: &str,
    ) -> Result<HashMap<String, String>, FindingSourceFailure> {
        tip_reads::whole(synced);
        tip_reads::whole(base);
        if self.same_tip(synced, base) {
            return Ok(HashMap::new());
        }
        let range = format!("{synced}..{base}");
        let output = git(
            self.repo,
            "log",
            &[
                "-z",
                "--format=%x01%H",
                "--name-only",
                "--no-renames",
                "--diff-merges=dense-combined",
                &range,
                "--",
            ],
        )?;
        let bytes = successful("log", output)?;
        let mut paths = HashMap::new();
        let mut commit = "";
        let mut first = false;
        for field in git_text("log", &bytes)?.split('\0') {
            if let Some(id) = field.strip_prefix('\x01') {
                commit = id;
                first = true;
            } else if !field.is_empty() {
                let path = if first {
                    field.strip_prefix('\n').unwrap_or(field)
                } else {
                    field
                };
                first = false;
                paths
                    .entry(path.to_owned())
                    .or_insert_with(|| commit.to_owned());
            }
        }
        Ok(paths)
    }

    pub(crate) fn ticket_changed_paths(
        &self,
        base: &str,
        end: &str,
        excluded: &BTreeSet<String>,
    ) -> Result<HashSet<String>, FindingSourceFailure> {
        tip_reads::whole(base);
        tip_reads::whole(end);
        let base = format!("^{base}");
        let excluded: Vec<_> = excluded.iter().map(|commit| format!("^{commit}")).collect();
        let mut arguments = vec![
            "--no-merges",
            "--name-only",
            "--no-renames",
            "-z",
            "--format=",
            end,
            &base,
        ];
        arguments.extend(excluded.iter().map(String::as_str));
        arguments.push("--");
        let bytes = successful("log", git(self.repo, "log", &arguments)?)?;
        if !bytes.is_empty() && !bytes.ends_with(b"\0") {
            return Err(FindingSourceFailure::History(
                "unreadable changed paths".to_owned(),
            ));
        }
        Ok(git_text("log", &bytes)?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect())
    }

    pub(crate) fn worktree_contains(
        worktree: &Path,
        commit: &str,
    ) -> Result<bool, FindingSourceFailure> {
        let status =
            git_objects::recorded_status(Command::new("git").arg("-C").arg(worktree).args([
                "merge-base",
                "--is-ancestor",
                "--",
                commit,
                "HEAD",
            ]))
            .map_err(|source| FindingSourceFailure::GitStart {
                command: "merge-base",
                source,
            })?;
        Ok(status.success())
    }

    pub(crate) fn changed_paths(
        &mut self,
        read: &str,
        tip: &str,
    ) -> Result<ChangedPaths, FindingSourceFailure> {
        let paths = match self.changes.entry((read.to_owned(), tip.to_owned())) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let paths = match self.history.changed_paths(read, tip) {
                    TreeChanges::Listed(paths) => paths,
                    TreeChanges::Unproved => {
                        let output = git(
                            self.repo,
                            "diff",
                            &["--no-renames", "--name-only", "-z", read, tip],
                        )?;
                        let bytes = successful("diff", output)?;
                        git_text("diff", &bytes)?
                            .split('\0')
                            .filter(|path| !path.is_empty())
                            .map(str::to_owned)
                            .collect()
                    },
                };
                entry.insert(Rc::new(paths))
            },
        };
        Ok(ChangedPaths {
            paths: Rc::clone(paths),
            read:  read.to_owned(),
            tip:   tip.to_owned(),
        })
    }

    pub(crate) fn paths_deleted_since(
        &self,
        synced: &str,
        base: &str,
    ) -> Result<HashSet<String>, FindingSourceFailure> {
        tip_reads::whole(synced);
        tip_reads::whole(base);
        if self.same_tip(synced, base) {
            return Ok(HashSet::new());
        }
        let range = format!("{synced}...{base}");
        let output = git(
            self.repo,
            "diff",
            &[
                "-z",
                "--no-renames",
                "--name-only",
                "--diff-filter=D",
                &range,
                "--",
            ],
        )?;
        let bytes = successful("diff", output)?;
        Ok(git_text("diff", &bytes)?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect())
    }

    pub(crate) fn line_count(&mut self, blob: &str) -> Result<usize, FindingSourceFailure> {
        match self.source(blob)? {
            SourceText::Utf8(source) => Ok(source.lines.count()),
            SourceText::NotUtf8(_) => Err(FindingSourceFailure::SourceEncoding(blob.to_owned())),
        }
    }

    pub(crate) fn text(&mut self, blob: &str) -> Result<&str, FindingSourceFailure> {
        Ok(match self.source(blob)? {
            SourceText::Utf8(source) => source.lines.text(),
            SourceText::NotUtf8(text) => text,
        })
    }

    pub(crate) fn is_ancestor(
        &mut self,
        base: &str,
        tip: &str,
    ) -> Result<bool, FindingSourceFailure> {
        let key = (base.to_owned(), tip.to_owned());
        let answer = if let Some(&answer) = self.ancestors.get(&key) {
            answer
        } else {
            let answer = self.read_ancestry(base, tip)?;
            self.ancestors.insert(key, answer);
            answer
        };
        tip_reads::ancestor(base, tip, answer);
        Ok(answer)
    }

    fn read_ancestry(&mut self, base: &str, tip: &str) -> Result<bool, FindingSourceFailure> {
        Ok(match self.history.ancestry(base, tip) {
            Ancestry::Ancestor => true,
            Ancestry::NotAncestor => false,
            Ancestry::Unproved => {
                let output = git(self.repo, "merge-base", &["--is-ancestor", base, tip])?;
                if output.status.code() == Some(1) {
                    false
                } else {
                    let _ = successful("merge-base", output)?;
                    true
                }
            },
        })
    }

    pub(crate) fn line_continuity(
        &mut self,
        base: &str,
        checkpoint: &str,
        path: &str,
        line: usize,
    ) -> Result<LineContinuity, FindingSourceFailure> {
        if !self.is_ancestor(base, checkpoint)? {
            return Ok(LineContinuity::Unproved);
        }
        Ok(match self.mapped_line(base, checkpoint, path, line)? {
            LineMapping::Mapped(mapped) if mapped == line => LineContinuity::Unchanged,
            _ => LineContinuity::Unproved,
        })
    }

    pub(crate) fn mapped_line(
        &mut self,
        base: &str,
        tip: &str,
        path: &str,
        line: usize,
    ) -> Result<LineMapping, FindingSourceFailure> {
        Ok(self.myers_patch(base, tip, path)?.line_map.at(line))
    }

    pub(crate) fn myers_diff(
        &mut self,
        base: &str,
        tip: &str,
        path: &str,
    ) -> Result<&str, FindingSourceFailure> {
        Ok(&self.myers_patch(base, tip, path)?.text)
    }

    /// Collect candidate paths without resolving revisions or recording proof reads.
    pub(crate) fn plan_diffs(&mut self, tip: &str, findings: &[FindingLookup<HeldSite>]) {
        for lookup in findings {
            let FindingLookup::Held(site) = lookup else {
                continue;
            };
            let anchor = &site.finding.anchor;
            let bases = match &anchor.evidence {
                AnchorEvidence::Followed(base) | AnchorEvidence::Recorded(base) => {
                    std::slice::from_ref(base)
                },
                AnchorEvidence::Judging(revisions) => revisions.candidates(),
                AnchorEvidence::NoJudgingTicket => continue,
            };
            for base in bases {
                let _ = self
                    .pending_diffs
                    .entry((base.clone(), tip.to_owned()))
                    .or_default()
                    .insert(anchor.path.clone());
            }
        }
    }

    fn regular_paths(&mut self, commit: &str, paths: &mut BTreeSet<String>) {
        if let Ok(ReadTree {
            blobs: TreeBlobs::Listed(entries),
            ..
        }) = self.read_tree(commit)
        {
            paths.retain(|path| entries.get(path).is_some_and(TreeEntry::is_regular_file));
        } else {
            paths.clear();
        }
    }

    fn combined_diff(&mut self, pair: &(String, String)) {
        let Some(mut paths) = self.pending_diffs.remove(pair) else {
            return;
        };
        let (base, tip) = (pair.0.as_str(), pair.1.as_str());
        paths.retain(|path| !path.starts_with(':') && !path.contains(['*', '?', '[', ']', '\\']));
        for commit in [base, tip] {
            if paths.len() < 2 {
                return;
            }
            self.regular_paths(commit, &mut paths);
        }
        if paths.len() < 2 {
            return;
        }
        let path_names: Vec<&str> = paths.iter().map(String::as_str).collect();
        let Ok(diff) = Self::diff_bytes(self.repo, base, tip, &path_names) else {
            return;
        };
        // diff_bytes fixes both prefixes. Require an exact header and leave quoted paths to Git.
        let mut sections: HashMap<_, _> = paths
            .into_iter()
            .map(|path| {
                (
                    format!(
                        "diff --git {DIFF_SOURCE_PREFIX}{path} {DIFF_DESTINATION_PREFIX}{path}\n"
                    )
                    .into_bytes(),
                    (path, Vec::new()),
                )
            })
            .collect();
        let mut lines = diff.split_inclusive(|&byte| byte == b'\n').peekable();
        while let Some(header) = lines.next() {
            let Some((_, bytes)) = sections.get_mut(header) else {
                return;
            };
            bytes.extend_from_slice(header);
            while let Some(line) = lines.next_if(|line| !line.starts_with(b"diff --git ")) {
                bytes.extend_from_slice(line);
            }
        }
        // Leave an invalid patch for the single call to preserve the original error.
        for (path, bytes) in sections.into_values() {
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            let _ = self.patches.insert(
                (base.to_owned(), tip.to_owned(), path),
                MyersPatch::from(text),
            );
        }
    }

    fn diff_bytes(
        repo: &Path,
        base: &str,
        tip: &str,
        paths: &[&str],
    ) -> Result<Vec<u8>, FindingSourceFailure> {
        let source_prefix = format!("--src-prefix={DIFF_SOURCE_PREFIX}");
        let destination_prefix = format!("--dst-prefix={DIFF_DESTINATION_PREFIX}");
        let mut arguments = vec![
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            &source_prefix,
            &destination_prefix,
            "--diff-algorithm=myers",
            "--no-indent-heuristic",
            "--unified=0",
            base,
            tip,
            "--",
        ];
        arguments.extend(paths);
        successful("diff", git(repo, "diff", &arguments)?)
    }

    fn single_diff(
        repo: &Path,
        base: &str,
        tip: &str,
        path: &str,
    ) -> Result<String, FindingSourceFailure> {
        let bytes = Self::diff_bytes(repo, base, tip, &[path])?;
        Ok(git_text("diff", &bytes)?.to_owned())
    }

    fn myers_patch(
        &mut self,
        base: &str,
        tip: &str,
        path: &str,
    ) -> Result<&MyersPatch, FindingSourceFailure> {
        tip_reads::path(base, path);
        tip_reads::path(tip, path);
        let pair = (base.to_owned(), tip.to_owned());
        self.combined_diff(&pair);
        let key = (pair.0, pair.1, path.to_owned());
        Ok(match self.patches.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let text = Self::single_diff(self.repo, base, tip, path)?;
                entry.insert(MyersPatch::from(text))
            },
        })
    }
}

impl From<String> for MyersPatch {
    fn from(text: String) -> Self {
        let line_map = PatchLineMap::from(text.as_str());
        Self { text, line_map }
    }
}

pub(crate) enum TreeFile<'a> {
    Bytes(&'a [u8]),
    Folder,
    Missing,
}

pub(crate) enum SourceText {
    Utf8(Rc<Utf8Source>),
    NotUtf8(String),
}

pub(crate) struct Utf8Source {
    pub(crate) lines: Rc<SourceLines>,
    syntax:           OnceCell<Rc<StoredSyntax>>,
    cached:           Option<BlobSyntax>,
}

struct BlobSyntax {
    blob:  String,
    cache: Rc<DeclarationSyntax>,
}

/// Keep parsed syntax after `FindingSource::sources` evicts the source text.
struct DeclarationSyntax {
    retained: RefCell<RetainedReads<String, Rc<StoredSyntax>>>,
}

impl DeclarationSyntax {
    const BUDGET_BYTES: usize = 256 * 1024 * 1024;

    fn new() -> Self {
        Self {
            retained: RefCell::new(RetainedReads::new(Self::BUDGET_BYTES)),
        }
    }

    fn read(&self, blob: &str, parse: impl FnOnce() -> StoredSyntax) -> Rc<StoredSyntax> {
        stage_times::during!(Stage::Cache, || {
            let mut retained = self.retained.borrow_mut();
            if let Some(syntax) = retained.get(blob) {
                return Rc::clone(syntax);
            }
            let syntax = Rc::new(parse());
            let bytes = retained_syntax_bytes(&syntax);
            if bytes <= Self::BUDGET_BYTES {
                let _ = retained.keep(blob.to_owned(), Rc::clone(&syntax), bytes);
            }
            syntax
        })
    }
}

impl Utf8Source {
    pub(crate) fn new(text: String) -> Self {
        Self {
            lines:  Rc::new(text.into()),
            syntax: OnceCell::new(),
            cached: None,
        }
    }

    pub(crate) fn parsed_syntax(&self) -> &StoredSyntax {
        self.syntax.get_or_init(|| {
            let parse = || self.parse_syntax();
            self.cached.as_ref().map_or_else(
                || Rc::new(parse()),
                |source| source.cache.read(&source.blob, parse),
            )
        })
    }

    fn parse_syntax(&self) -> StoredSyntax {
        stage_times::during!(Stage::Facts, || {
            let characters = self.lines.text().chars().collect::<Vec<_>>();
            let tokens = tokenizer::read_with_comments(&characters).tokens;
            let declarations = Rc::new(declarations::read_tokens(&tokens));
            StoredSyntax {
                tokens,
                declarations,
            }
        })
    }
}

fn retained_syntax_bytes(syntax: &StoredSyntax) -> usize {
    size_of::<StoredSyntax>()
        + syntax.tokens.capacity() * size_of::<Token>()
        + syntax
            .tokens
            .iter()
            .map(|token| token.value.capacity())
            .sum::<usize>()
        + size_of::<DeclaredFile>()
        + syntax.declarations.span_storage_bytes()
        + syntax.declarations.items.capacity() * size_of::<DeclaredItem>()
        + syntax
            .declarations
            .items
            .iter()
            .map(|item| {
                let owner = match item.owner() {
                    DeclarationOwner::Module => 0,
                    DeclarationOwner::ImplOrTrait(name) => name.capacity(),
                };
                let membership = [item.implemented_type(), item.implemented_trait()]
                    .into_iter()
                    .map(|membership| match membership {
                        ImplMembership::State(_) => 0,
                        ImplMembership::Path(path) => {
                            (path.path.capacity() + path.arguments.capacity()) * size_of::<String>()
                                + path
                                    .path
                                    .iter()
                                    .chain(&path.arguments)
                                    .map(String::capacity)
                                    .sum::<usize>()
                        },
                    })
                    .sum::<usize>();
                item.name.capacity() + item.keyword().len() + owner + membership
            })
            .sum::<usize>()
}

impl NamingMatches {
    fn paths(
        &mut self,
        commit: &str,
        search: NamingSearch,
    ) -> Result<Rc<Vec<String>>, FindingSourceFailure> {
        let output = &self.output;
        if !(output.status.success()
            || output.status.code() == Some(1)
                && !grep_reported_missing_blob(&output.stderr, search))
        {
            return Err(git_exit("grep", output));
        }
        if let Some(paths) = self.paths.get() {
            return Ok(Rc::clone(paths));
        }
        let prefix = format!("{commit}:");
        let paths = output
            .stdout
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| {
                let name = path.strip_prefix(prefix.as_bytes()).unwrap_or(path);
                match search {
                    NamingSearch::DeclarationProof => {
                        let name = git_text("grep", path)?;
                        Ok(name.strip_prefix(&prefix).unwrap_or(name).to_owned())
                    },
                    NamingSearch::Footprint(_) => Ok(String::from_utf8(name.to_vec())?),
                }
            })
            .collect::<Result<_, FindingSourceFailure>>()?;
        self.output.stdout = Vec::new();
        let paths = self.paths.get_or_init(|| Rc::new(paths));
        Ok(Rc::clone(paths))
    }
}

/// Whether Git reads the full history with the original objects.
pub(crate) fn history_is_stable(path: &Path) -> bool {
    if outside_reads::var_os("GIT_SHALLOW_FILE").is_some()
        || outside_reads::var_os("GIT_GRAFT_FILE").is_some()
    {
        return false;
    }
    let Ok(repository) = gix::discover_with_environment_overrides(path) else {
        return false;
    };
    let replacements = ReplacementRefs::read(&repository).can_change_tree();
    matches!(
        HistoryReader::open(repository, replacements),
        HistoryReader::InProcess { .. }
    )
}

/// Whether `git cat-file --batch-check` reads the revision as one input line.
fn batch_checkable(revision: &str) -> bool { !revision.contains(['\n', '\r']) }

pub(crate) fn git(
    repo: &Path,
    command: &'static str,
    arguments: &[&str],
) -> Result<Output, FindingSourceFailure> {
    #[cfg(test)]
    outside_reads::GIT_COMMANDS.with_borrow_mut(|commands| commands.push(command));
    git_objects::output(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .arg(command)
            .args(arguments),
    )
    .map_err(|source| FindingSourceFailure::GitStart { command, source })
}

pub(crate) fn successful(
    command: &'static str,
    output: Output,
) -> Result<Vec<u8>, FindingSourceFailure> {
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(git_exit(command, &output))
}

fn git_exit(command: &'static str, output: &Output) -> FindingSourceFailure {
    FindingSourceFailure::GitExit {
        command,
        status: output.status,
        detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }
}

fn grep_reported_missing_blob(stderr: &[u8], search: NamingSearch) -> bool {
    const UNREADABLE: &[u8] = b": unable to read ";
    stderr.split(|&byte| byte == b'\n').any(|line| {
        let Some(message) = line.strip_prefix(b"error: ") else {
            return false;
        };
        let Some(separator) = message
            .windows(UNREADABLE.len())
            .rposition(|part| part == UNREADABLE)
        else {
            return false;
        };
        match search {
            NamingSearch::Footprint(_) => true,
            NamingSearch::DeclarationProof => {
                let oid = &message[separator + UNREADABLE.len()..];
                let oid = oid.strip_suffix(b"\r").unwrap_or(oid);
                separator > 0
                    && (40..=64).contains(&oid.len())
                    && oid
                        .iter()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
            },
        }
    })
}

pub(crate) fn git_text<'a>(
    command: &'static str,
    bytes: &'a [u8],
) -> Result<&'a str, FindingSourceFailure> {
    std::str::from_utf8(bytes).map_err(|source| FindingSourceFailure::GitText { command, source })
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::error::Error;
    use std::fs;
    use std::ops::Range;

    use super::*;
    use crate::constants::LEDGER_SCHEMA_VERSIONS;
    use crate::fact_store::FollowSpoolFailure;
    use crate::fixed;
    use crate::ledger_read;
    use crate::state_directory::STATE_DIRECTORY;
    use crate::test_process;
    use crate::test_process::TestProcess;

    const INVALID_PATCH: &str = "crates/alpha/src/replacement_source.rs";
    const SINGLE_DIFF_PATHS: [&str; 3] = [
        "crates/out_of_range/src/a[0].rs", // The brackets form a Git pathspec pattern.
        "crates/deleted_source/src/a.rs",  // The tip lacks this file.
        INVALID_PATCH,                     // The patch contains invalid UTF-8.
    ];

    #[test]
    fn outside_words_and_first_diffs_match_git() -> Result<(), Box<dyn Error>> {
        compare_proofs("outside", 0..28)
    }

    #[test]
    fn remaining_outside_diffs_match_git() -> Result<(), Box<dyn Error>> {
        compare_proofs("outside", 28..usize::MAX)
    }

    #[test]
    fn relocation_words_and_first_diffs_match_git() -> Result<(), Box<dyn Error>> {
        compare_proofs("relocation", 0..16)
    }

    #[test]
    fn remaining_relocation_diffs_match_git() -> Result<(), Box<dyn Error>> {
        compare_proofs("relocation", 16..usize::MAX)
    }

    #[test]
    fn rename_words_and_diffs_match_git() -> Result<(), Box<dyn Error>> {
        compare_proofs("renames", 0..usize::MAX)
    }

    fn compare_proofs(fixture: &str, range: Range<usize>) -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-declaration-proofs-");
        let output =
            test_process::output(&mut fixed::command(directory.path(), "oracle/declaration")?)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let root = directory.path().join(fixture);
        let repo = root.join("repo");
        let db = Connection::open(root.join("ledger.sqlite"))?;
        let tip: String = db.query_row("SELECT tip FROM sync", [], |row| row.get(0))?;
        let ids = db
            .prepare("SELECT finding_id FROM held_findings")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        let sites = LedgerSnapshot::read_site_rows_in(&db, &tip, &ids)?;
        let mut source = FindingSource::open(&repo)?;
        source.plan_diffs(&tip, &sites);
        let mut names = BTreeSet::new();
        let mut commits = BTreeSet::from([tip.as_str()]);
        let mut comparisons = BTreeMap::<&str, BTreeSet<&str>>::new();
        for site in &sites {
            let FindingLookup::Held(site) = site else {
                return Err("missing finding".into());
            };
            let finding = &site.finding;
            for text in [
                &finding.anchor.text,
                &finding.edit.before,
                &finding.edit.after,
            ] {
                // Ask Git about words even if a defect in facts::ascii_words omits them.
                names.extend(
                    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .filter(|word| !word.is_empty()),
                );
            }
            let base = finding.history.anchor_commit();
            let _ = comparisons
                .entry(base)
                .or_default()
                .insert(&finding.anchor.path);
            let _ = commits.insert(base);
            if let AnchorEvidence::Followed(commit) = &finding.anchor.evidence {
                let _ = comparisons
                    .entry(commit)
                    .or_default()
                    .insert(&finding.anchor.path);
                let _ = commits.insert(commit.as_str());
            }
            let previous = finding.history.previous_site_commit();
            if !previous.is_empty() {
                let _ = commits.insert(previous);
            }
            commits.extend(finding.history.judging_commits());
        }
        if range.start == 0 {
            for commit in commits {
                if source.blob_reader.is_commit_id(commit) {
                    compare_words(&mut source, commit, &names)?;
                } else {
                    assert!(matches!(
                        source.declaration_words(commit),
                        DeclarationWords::Git
                    ));
                }
            }
        }
        let mut compared = 0;
        let mut cached_paths = 0;
        for (base, paths) in comparisons {
            if !source.blob_reader.is_commit_id(base) {
                continue;
            }
            for (index, &path) in paths.iter().enumerate() {
                if range.contains(&index) {
                    if index == range.start {
                        cached_paths += check_combined_paths(&mut source, base, &tip, &paths);
                    }
                    compare_patch(&mut source, base, &tip, path)?;
                    compared += 1;
                }
            }
        }
        assert!(compared > 0);
        assert!(
            cached_paths > 0,
            "{fixture} did not reuse the combined diff"
        );
        Ok(())
    }

    fn check_combined_paths(
        source: &mut FindingSource<'_>,
        base: &str,
        tip: &str,
        paths: &BTreeSet<&str>,
    ) -> usize {
        // Check the first combined read before a single diff can fill a missing entry.
        source.combined_diff(&(base.to_owned(), tip.to_owned()));
        let mut expected = paths.clone();
        expected.retain(|path| !SINGLE_DIFF_PATHS.contains(path));
        if expected.len() < 2 {
            expected.clear();
        }
        let cached: BTreeSet<_> = source
            .patches
            .keys()
            .filter(|(from, to, _)| from == base && to == tip)
            .map(|(_, _, path)| path.as_str())
            .collect();
        assert_eq!(cached, expected, "{base} {tip}");
        cached.len()
    }

    fn compare_words(
        source: &mut FindingSource<'_>,
        commit: &str,
        names: &BTreeSet<&str>,
    ) -> Result<(), Box<dyn Error>> {
        // Ask Git for the matching words, including those in binary files.
        let mut command = test_process::git_command();
        command.current_dir(source.repo).args([
            "grep",
            "--threads=1",
            "-a",
            "-o",
            "-z",
            "-w",
            "-F",
        ]);
        for name in names {
            command.args(["-e", name]);
        }
        let output = test_process::output(command.args([commit, "--", "*.rs"]))?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let matches = String::from_utf8(output.stdout)?;
        let mut expected = BTreeMap::<_, BTreeSet<_>>::new();
        for line in matches.lines() {
            let (path, name) = line.split_once('\0').ok_or("missing grep path")?;
            let path = path
                .strip_prefix(commit)
                .and_then(|p| p.strip_prefix(':'))
                .ok_or("missing grep revision")?;
            let _ = expected.entry(name).or_default().insert(path);
        }
        for &name in names {
            let paths = source.paths_naming(commit, name, NamingSearch::DeclarationProof)?;
            let files = expected.remove(name).unwrap_or_default();
            assert_eq!(
                paths.as_slice(),
                files.into_iter().collect::<Vec<_>>(),
                "{commit} {name}"
            );
        }
        assert!(matches!(
            source.declaration_words.get(commit),
            Some(DeclarationWords::Indexed(_))
        ));
        Ok(())
    }

    fn compare_patch(
        source: &mut FindingSource<'_>,
        base: &str,
        tip: &str,
        path: &str,
    ) -> Result<(), Box<dyn Error>> {
        let expected = FindingSource::single_diff(source.repo, base, tip, path);
        let actual = source.myers_diff(base, tip, path);
        if path == INVALID_PATCH {
            let Err(error @ FindingSourceFailure::GitText { .. }) = expected else {
                return Err("expected a single diff with invalid UTF-8".into());
            };
            assert_eq!(
                actual.err().ok_or("missing diff error")?.to_string(),
                error.to_string()
            );
        } else {
            assert_eq!(actual?, expected?, "{base} {tip} {path}");
        }
        Ok(())
    }

    #[test]
    fn pathspec_and_type_change_keep_single_diffs() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-single-diff-");
        let repo = directory.path();
        let paths = ["a[0].rs", "link.rs", "a0.rs", "plain.rs"];
        for path in paths {
            fs::write(repo.join(path), "old\n")?;
        }
        let base = initialize_history(repo)?;
        for path in paths {
            fs::write(repo.join(path), "new\n")?;
        }
        fs::remove_file(repo.join("link.rs"))?;
        std::os::unix::fs::symlink("plain.rs", repo.join("link.rs"))?;
        let tip = commit_history(repo)?;
        fs::OpenOptions::new()
            .append(true)
            .open(repo.join(".git/config"))?
            .write_all(b"\n[diff]\n\tsrcPrefix = a/custom/\n\tdstPrefix = b/custom/\n")?;
        let mut source = FindingSource::open(repo)?;
        let _ = source
            .pending_diffs
            .insert((base.clone(), tip.clone()), paths.map(String::from).into());
        compare_patch(&mut source, &base, &tip, "plain.rs")?;
        assert_eq!(source.patches.len(), 2);
        for path in ["a[0].rs", "link.rs"] {
            compare_patch(&mut source, &base, &tip, path)?;
            assert_eq!(
                source
                    .myers_diff(&base, &tip, path)?
                    .matches("diff --git ")
                    .count(),
                2
            );
        }
        Ok(())
    }

    #[test]
    fn failed_spool_append_stops_collection_and_preserves_the_reply() -> Result<(), Box<dyn Error>>
    {
        let directory = test_process::private_directory("cargo-style-memo-failure-");
        let repository = gix::init(directory.path())?;
        let tip = repository.write_blob(b"follow result")?.to_string();
        let ledger = directory.path().join("ledger.sqlite");
        let database = Connection::open(&ledger)?;
        database.execute_batch(
            "CREATE TABLE schema_version(version INTEGER);
             CREATE TABLE sync(id INTEGER, tip TEXT, style_branch TEXT);",
        )?;
        database.execute(
            "INSERT INTO schema_version VALUES(?1)",
            [LEDGER_SCHEMA_VERSIONS[0]],
        )?;
        database.execute("INSERT INTO sync VALUES(1,?1,'main')", [&tip])?;
        drop(database);

        let source = FindingSource::open(directory.path())?;
        let reply = source.read_ledger(&ledger, |source, db| -> Result<_, Box<dyn Error>> {
            let memo = || {
                MemoUpdate::Store(FollowMemo {
                    finding_id: "first".to_owned(),
                    key:        tip.clone(),
                    tip:        tip.clone(),
                    reads:      "[]".to_owned(),
                    result:     tip.as_bytes().to_vec(),
                })
            };
            let file = tempfile::NamedTempFile::new_in(directory.path())?;
            let mut rows = PendingMemos::from(fs::File::open(file.path())?);
            assert!(matches!(
                rows.keep(memo()),
                Err(FollowSpoolFailure::Append(_))
            ));
            source.follow_memos = FollowMemoWrites::Collecting {
                unit: "names".to_owned(),
                rows,
            };
            source.keep_follow_memo(memo());
            assert!(matches!(source.follow_memos, FollowMemoWrites::Inactive));
            Ok(ledger_read::read_synced_tip(db)?)
        })?;
        assert_eq!(reply, tip);
        Ok(())
    }

    #[test]
    fn reuses_parsed_syntax_after_source_eviction() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-retained-syntax-");
        let repository = gix::init(directory.path())?;
        let first = repository.write_blob(b"fn first() {}")?.to_string();
        let second = repository.write_blob(b"fn second() {}")?.to_string();
        let mut source = FindingSource::open(directory.path())?;
        source.sources = RetainedReads::new(0);
        let SourceText::Utf8(original) = source.source(&first)? else {
            return Err("first test blob is not UTF-8".into());
        };
        let original = Rc::clone(original);
        let syntax = original.parsed_syntax();
        let _ = source.source(&second)?;
        let SourceText::Utf8(reloaded) = source.source(&first)? else {
            return Err("reloaded test blob is not UTF-8".into());
        };
        assert!(!Rc::ptr_eq(&original, reloaded));
        assert!(std::ptr::eq(syntax, reloaded.parsed_syntax()));
        Ok(())
    }

    #[test]
    fn line_count_refuses_a_blob_that_is_not_utf8() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-line-count-encoding-");
        let repository = gix::init(directory.path())?;
        let blob = repository.write_blob(b"valid\n\xff\n")?.to_string();
        let mut source = FindingSource::open(directory.path())?;
        assert!(matches!(
            source.line_count(&blob),
            Err(FindingSourceFailure::SourceEncoding(refused)) if refused == blob
        ));
        Ok(())
    }

    #[test]
    fn rules_share_a_branch_resolution_after_a_move() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-rule-branch-");
        let repo = directory.path();
        let first = initialize_history(repo)?;
        fs::write(repo.join("source.rs"), "pub fn changed() {}\n")?;
        let second = commit_history(repo)?;
        let branch = "refs/heads/selection";
        let saved = |id: &str| {
            BTreeMap::from([(branch.to_owned(), CommitResolution::Resolved(id.to_owned()))])
        };
        for (start, end) in [(&first, &second), (&second, &first)] {
            let _ = history_git(repo, ["update-ref", branch, start])?;
            let mut calculated = FindingSource::open(repo)?;
            let mut cached = FindingSource::open(repo)?;
            assert_eq!(
                calculated.resolve_commit(branch)?,
                &CommitResolution::Resolved(start.clone())
            );
            assert!(matches!(
                cached.confirm_commits(saved(start))?,
                RecordedCommits::Unchanged
            ));
            let _ = history_git(repo, ["update-ref", branch, end])?;
            for source in [&mut calculated, &mut cached] {
                assert!(matches!(
                    source.confirm_commits(saved(end))?,
                    RecordedCommits::Changed
                ));
                assert!(matches!(
                    source.confirm_commits(saved(start))?,
                    RecordedCommits::Unchanged
                ));
                assert_eq!(
                    source.resolve_commit(branch)?,
                    &CommitResolution::Resolved(start.clone())
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_missing_commit_has_an_unresolved_state() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-unresolved-commit-");
        let _ = gix::init(directory.path())?;
        let mut source = FindingSource::open(directory.path())?;
        assert_eq!(
            source.resolve_commit("refs/heads/missing")?,
            &CommitResolution::Unresolved
        );
        Ok(())
    }

    #[test]
    fn failed_ledger_read_keeps_only_code_identities() -> Result<(), Box<dyn Error>> {
        const STATE_PROBE: &str = "CARGO_STYLE_TEST_FAILED_SNAPSHOT";
        if let Some(root) = env::var_os(STATE_PROBE) {
            let root = Path::new(&root);
            let repo = root.join("repo");
            fs::create_dir(&repo)?;
            let repository = gix::init(&repo)?;
            let blob = repository
                .write_blob(
                    b"fn source() {}
",
                )?
                .to_string();
            let ledger = root.join("ledger.sqlite");
            Connection::open(&ledger)?.execute_batch(
                "CREATE TABLE schema_version (version INTEGER);
                 INSERT INTO schema_version VALUES (52);",
            )?;

            let source = FindingSource::open(&repo)?;
            let identity = source.read_code_identity(&blob)?;
            assert!(matches!(identity, BlobCodeIdentity::Digest(_)));
            let result = source.read_ledger(&ledger, |source, connection| {
                assert!(source.cached_cells("coverage", "fixture-key")?.is_none());
                source.store_cells("coverage", "fixture-key", br#"{"cells":[]}"#.to_vec());
                source.queue_code_identity(&blob, &identity);
                connection.query_row("SELECT rule FROM absent_judgments", [], |_| Ok(()))?;
                Ok::<_, SnapshotTestFailure>(())
            });
            assert!(matches!(result, Err(SnapshotTestFailure::Query(_))));
            let mut source = FindingSource::open(&repo)?;
            assert_eq!(
                source.cached_code_identity(&blob)?,
                CachedCodeIdentity::Found(identity)
            );
            assert!(source.cached_cells("coverage", "fixture-key")?.is_none());
            return Ok(());
        }

        let fixture = test_process::private_directory("cargo-style-failed-snapshot-");
        let output = test_process::output(
            Command::new(env::current_exe()?)
                .args([
                    "--exact",
                    "finding_source::tests::failed_ledger_read_keeps_only_code_identities",
                ])
                .env(STATE_PROBE, fixture.path())
                .env(STATE_DIRECTORY, fixture.path().join("state")),
        )?;
        assert!(
            output.status.success(),
            "{}
{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        Ok(())
    }

    #[test]
    fn touched_paths_come_from_history_without_reading_the_workspace() -> Result<(), Box<dyn Error>>
    {
        let directory = test_process::private_directory("cargo-style-history-");
        let repo = directory.path();
        let synced = initialize_history(repo)?;
        fs::write(repo.join("README.md"), "Change in main.\n")?;
        let pushed = commit_history(repo)?;
        fs::write(repo.join("Cargo.toml"), "invalid workspace manifest = [\n")?;
        fs::write(repo.join("source.rs"), "fn staged() {}\n")?;
        let _ = history_git(repo, ["add", "source.rs"])?;

        let source = FindingSource::open(repo)?;
        assert_eq!(
            source.touched_since(&synced, &pushed)?,
            BTreeSet::from(["README.md".to_owned()])
        );
        Ok(())
    }

    #[test]
    fn touched_paths_include_only_the_destination_of_a_weak_copy() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-history-copy-");
        let repo = directory.path();
        let synced = initialize_history(repo)?;
        let mut copied = fs::read_to_string(repo.join("source.rs"))?;
        for index in 0..8 {
            use std::fmt::Write as _;
            writeln!(copied, "pub fn added_{index:02}() {{}}")?;
        }
        fs::write(repo.join("copied.rs"), copied)?;
        let pushed = commit_history(repo)?;

        let range = format!("{synced}..{pushed}");
        let detected = history_git(
            repo,
            [
                "log",
                "--format=",
                "--name-status",
                "-C",
                "--find-copies-harder",
                &range,
            ],
        )?;
        let fields: Vec<_> = detected.split('\t').collect();
        assert!(
            matches!(fields.as_slice(), [status, "source.rs", "copied.rs"]
            if status.starts_with('C') && status[1..].parse::<u8>().is_ok_and(|score| (50..70).contains(&score))),
            "{detected}"
        );
        let source = FindingSource::open(repo)?;
        assert_eq!(
            source.touched_since(&synced, &pushed)?,
            BTreeSet::from(["copied.rs".to_owned()])
        );
        Ok(())
    }

    #[test]
    fn touched_paths_include_both_rename_endpoints() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-history-rename-");
        let repo = directory.path();
        let synced = initialize_history(repo)?;
        let _ = history_git(repo, ["mv", "source.rs", "moved.rs"])?;
        let pushed = commit_history(repo)?;

        let source = FindingSource::open(repo)?;
        assert_eq!(
            source.touched_since(&synced, &pushed)?,
            BTreeSet::from(["moved.rs".to_owned(), "source.rs".to_owned()])
        );
        Ok(())
    }

    #[test]
    fn touched_paths_reject_non_utf8_history() -> Result<(), Box<dyn Error>> {
        let directory = test_process::private_directory("cargo-style-history-text-");
        let repo = directory.path();
        let synced = initialize_history(repo)?;
        let blob = history_git_input(
            repo,
            ["hash-object", "-w", "--stdin"],
            b"fn new_file() {}\n",
        )?;
        // Put the byte path directly in Git's index so the filesystem does not have to accept it.
        let mut entry = format!("100644 {blob}\t").into_bytes();
        entry.extend_from_slice(b"non_utf8_\xff.rs\0");
        let _ = history_git_input(repo, ["update-index", "-z", "--index-info"], &entry)?;
        let tree = history_git(repo, ["write-tree"])?;
        let pushed = history_git(
            repo,
            [
                "-c",
                "user.name=History fixture",
                "-c",
                "user.email=history@example.invalid",
                "commit-tree",
                &tree,
                "-p",
                &synced,
                "-m",
                "Add a non-UTF-8 path",
            ],
        )?;

        let source = FindingSource::open(repo)?;
        assert!(matches!(
            source.touched_since(&synced, &pushed),
            Err(FindingSourceFailure::GitText { command: "log", .. })
        ));
        Ok(())
    }

    fn initialize_history(repo: &Path) -> Result<String, Box<dyn Error>> {
        use std::fmt::Write as _;

        let _ = history_git(repo, ["init", "-q", "--initial-branch=main"])?;
        let mut content = String::new();
        for index in 0..10 {
            writeln!(content, "pub fn shared_{index:02}() {{}}")?;
        }
        fs::write(repo.join("source.rs"), content)?;
        commit_history(repo)
    }

    fn commit_history(repo: &Path) -> Result<String, Box<dyn Error>> {
        let _ = history_git(repo, ["add", "--all"])?;
        let _ = history_git(
            repo,
            [
                "-c",
                "user.name=History fixture",
                "-c",
                "user.email=history@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "maintenance.auto=false",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "-qm",
                "Update fixture history",
            ],
        )?;
        history_git(repo, ["rev-parse", "HEAD"])
    }

    fn history_git<const N: usize>(repo: &Path, args: [&str; N]) -> Result<String, Box<dyn Error>> {
        history_git_input(repo, args, &[])
    }

    fn history_git_input<const N: usize>(
        repo: &Path,
        args: [&str; N],
        input: &[u8],
    ) -> Result<String, Box<dyn Error>> {
        let output = TestProcess::start(test_process::git_command().current_dir(repo).args(args))?
            .output_with_input(input)?;
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    #[derive(Debug, thiserror::Error)]
    enum SnapshotTestFailure {
        #[error(transparent)]
        Source(#[from] FindingSourceFailure),
        #[error(transparent)]
        Ledger(#[from] LedgerReadFailure),
        #[error(transparent)]
        Query(#[from] rusqlite::Error),
    }
}
