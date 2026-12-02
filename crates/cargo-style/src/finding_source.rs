//! Read the Git objects and line maps for finding proofs.

use std::cell::OnceCell;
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
use crate::declarations;
use crate::error::ReaderError;
use crate::fact_store::AnswerRow;
use crate::fact_store::CachedAnswer;
use crate::fact_store::CachedCells;
use crate::fact_store::CachedFact;
use crate::fact_store::CellRow;
use crate::fact_store::FactCache;
use crate::facts;
use crate::facts::BlobSource;
use crate::facts::CodeIdentity;
use crate::facts::StoredSyntax;
use crate::history_reader::HistoryReader;
use crate::ledger_read::LedgerReadFailure;
use crate::ledger_read::LedgerSnapshot;
use crate::outside_reads;
use crate::outside_reads::OutsideRead;
use crate::outside_reads::ReadCheck;
use crate::source_lines::LineContinuity;
use crate::source_lines::LineMapping;
use crate::source_lines::PatchLineMap;
use crate::source_lines::SiteLine;
use crate::source_lines::SourceLines;
use crate::tip_view::RepositoryTip;
use crate::tip_view::TipReading;
use crate::tip_view::WorkspaceReadFailure;
use crate::tokenizer;
use crate::tokenizer::CommentSpan;
use crate::tokenizer::TokenReading;
use crate::tree_changes::TreeChanges;

struct ReadTree {
    id:    String,
    blobs: TreeBlobs,
}

/// Git reads shared by the finding proofs in one request.
pub(crate) struct FindingSource<'a> {
    repo:          &'a Path,
    blob_reader:   BlobReader<'a>,
    fact_cache:    FactCache,
    commits:       HashMap<String, CommitResolution>,
    trees:         HashMap<String, ReadTree>,
    sources:       HashMap<String, SourceText>,
    tips:          HashMap<String, Rc<RepositoryTip>>,
    raw_blobs:     HashMap<String, Vec<u8>>,
    history:       HistoryReader,
    ancestors:     HashMap<(String, String), bool>,
    patches:       HashMap<(String, String, String), MyersPatch>,
    changes:       HashMap<(String, String), Rc<HashSet<String>>>,
    names:         HashMap<(String, String, SearchFiles), NamingMatches>,
    /// Cell summaries to store after the ledger snapshot proves consistent.
    pending_cells: Vec<PendingCells>,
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

/// A cell summary that waits for its ledger snapshot to prove consistent.
struct PendingCells {
    request: String,
    key:     String,
    commits: String,
    summary: Vec<u8>,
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

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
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
        Ok(Self {
            repo,
            blob_reader,
            history,
            fact_cache,
            commits: HashMap::new(),
            trees: HashMap::new(),
            sources: HashMap::new(),
            tips: HashMap::new(),
            raw_blobs: HashMap::new(),
            ancestors: HashMap::new(),
            patches: HashMap::new(),
            changes: HashMap::new(),
            names: HashMap::new(),
            pending_cells: Vec::new(),
        })
    }

    /// The stored membership summary for `key`, when object ids name their contents and the
    /// cache holds a row for the current program.
    pub(crate) fn cached_membership(&mut self, key: &str) -> Option<String> {
        if !self.blob_reader.has_stable_objects() {
            return None;
        }
        match self.fact_cache.lookup_membership(key) {
            CachedFact::Found(membership) => Some(membership),
            CachedFact::Missing | CachedFact::Unavailable => None,
        }
    }

    /// Store a membership summary, then reopen the read-only fact cache so that later fact
    /// reads in this request see the new database files.
    pub(crate) fn store_membership(&mut self, key: &str, membership: &str) {
        if !self.blob_reader.has_stable_objects() {
            return;
        }
        let mut writer = self.blob_reader.writable_fact_cache();
        writer.store_membership(key, membership);
        writer.finish();
        self.fact_cache = self.blob_reader.existing_fact_cache();
    }

    pub(crate) fn resolve_branch_point(
        &mut self,
        branch: &str,
    ) -> Result<&CommitResolution, FindingSourceFailure> {
        let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        let remotes = successful(
            "remote",
            outside_reads::output(Command::new("git").arg("-C").arg(self.repo).arg("remote"))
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
        let commit = match self.commits.entry(revision.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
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
        Ok(commit)
    }

    pub(crate) fn blob(
        &mut self,
        commit: &str,
        path: &str,
    ) -> Result<Option<&str>, FindingSourceFailure> {
        Ok(match self.tree(commit)? {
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
        match self.tree(commit)? {
            TreeBlobs::Listed(entries) => entries
                .get(path)
                .filter(|entry| entry.kind == EntryKind::Blob)
                .map(|entry| entry.object.clone()),
            TreeBlobs::Undecodable(blobs) => blobs.get(path.as_bytes()).cloned(),
        }
        .ok_or_else(missing_path)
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
        let matches = match self
            .names
            .entry((commit.to_owned(), name.to_owned(), files))
        {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let mut arguments = vec!["-l", "-z", "-w", "-F", "-e", name, commit, "--", "*.rs"];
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
        let TreeBlobs::Listed(entries) = self.tree(commit)? else {
            return Err(FindingSourceFailure::UndecodableSyncedTree(
                commit.to_owned(),
            ));
        };
        match entries.get(path) {
            Some(entry) if entry.kind == EntryKind::Blob => {
                let blob = entry.object.clone();
                let bytes = match self.raw_blobs.entry(blob) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let bytes = self.blob_reader.raw_bytes(entry.key())?.ok_or_else(|| {
                            FindingSourceFailure::MissingBlob(entry.key().clone())
                        })?;
                        entry.insert(bytes)
                    },
                };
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

    /// The stored cell summary for `request` under `key`, when object ids name their contents
    /// and each commit resolution that the summary read still gives the same commit.
    pub(crate) fn cached_cells(
        &mut self,
        request: &str,
        key: &str,
    ) -> Result<Option<Vec<u8>>, FindingSourceFailure> {
        if !self.blob_reader.has_stable_objects() {
            return Ok(None);
        }
        let CachedCells::Found(stored) = self.fact_cache.lookup_cells(request, key) else {
            return Ok(None);
        };
        let Ok(recorded) = serde_json::from_str(&stored.commits) else {
            return Ok(None);
        };
        Ok(match self.confirm_commits(recorded)? {
            RecordedCommits::Unchanged => Some(stored.summary),
            RecordedCommits::Changed => None,
        })
    }

    /// Keep a cell summary with every commit resolution of this request so far. `read_ledger`
    /// stores it after the ledger snapshot proves consistent.
    pub(crate) fn store_cells(&mut self, request: &str, key: &str, summary: Vec<u8>) {
        if !self.blob_reader.has_stable_objects()
            || self
                .commits
                .keys()
                .any(|revision| !batch_checkable(revision))
        {
            return;
        }
        let recorded: BTreeMap<_, _> = self.commits.iter().collect();
        let Ok(commits) = serde_json::to_string(&recorded) else {
            return;
        };
        self.pending_cells.push(PendingCells {
            request: request.to_owned(),
            key: key.to_owned(),
            commits,
            summary,
        });
    }

    /// The stored `next` reply of `unit` under `key`, when object ids name their contents, each
    /// commit resolution that the answer read gives the same commit, and each outside read gives
    /// the same result.
    pub(crate) fn cached_answer(
        &mut self,
        unit: &str,
        key: &str,
    ) -> Result<Option<Vec<u8>>, FindingSourceFailure> {
        if !self.blob_reader.has_stable_objects() {
            return Ok(None);
        }
        let CachedAnswer::Found(stored) = self.fact_cache.lookup_answer(unit, key) else {
            return Ok(None);
        };
        let (Ok(commits), Ok(reads)) = (
            serde_json::from_str(&stored.commits),
            serde_json::from_str::<Vec<OutsideRead>>(&stored.reads),
        ) else {
            return Ok(None);
        };
        if matches!(self.confirm_commits(commits)?, RecordedCommits::Changed) {
            return Ok(None);
        }
        Ok(match outside_reads::check(&reads) {
            ReadCheck::Unchanged => Some(stored.reply),
            ReadCheck::Changed => None,
        })
    }

    /// Store a `next` reply of `unit` with every commit resolution of this request and the
    /// outside reads it made. The caller stores only a reply from a consistent ledger snapshot.
    pub(crate) fn store_answer(
        &mut self,
        unit: &str,
        key: &str,
        reads: &[OutsideRead],
        reply: &[u8],
    ) {
        if !self.blob_reader.has_stable_objects()
            || self
                .commits
                .keys()
                .any(|revision| !batch_checkable(revision))
        {
            return;
        }
        let recorded: BTreeMap<_, _> = self.commits.iter().collect();
        let (Ok(commits), Ok(reads)) = (
            serde_json::to_string(&recorded),
            serde_json::to_string(reads),
        ) else {
            return;
        };
        let mut writer = self.blob_reader.writable_fact_cache();
        writer.store_answer(&AnswerRow {
            unit,
            key,
            commits: &commits,
            reads: &reads,
            reply,
        });
        writer.finish();
        self.fact_cache = self.blob_reader.existing_fact_cache();
    }

    /// Read one consistent ledger snapshot, then store the cell summaries that the read made.
    /// A read that the snapshot discards stores no summary, because its rows can mix two
    /// ledger states under one revision.
    pub(crate) fn read_ledger<R, E: From<LedgerReadFailure>>(
        &mut self,
        ledger: &Path,
        mut read: impl FnMut(&mut Self, &Connection) -> Result<R, E>,
    ) -> Result<R, E> {
        let result = LedgerSnapshot::read_projection(ledger, |connection| {
            self.pending_cells.clear();
            read(self, connection)
        })?;
        if !self.pending_cells.is_empty() {
            let mut writer = self.blob_reader.writable_fact_cache();
            for pending in self.pending_cells.drain(..) {
                writer.store_cells(&CellRow {
                    request: &pending.request,
                    key:     &pending.key,
                    commits: &pending.commits,
                    summary: &pending.summary,
                });
            }
            writer.finish();
            self.fact_cache = self.blob_reader.existing_fact_cache();
        }
        Ok(result)
    }

    /// Resolve each recorded revision again with one batch read, and keep the resolutions
    /// when all of them still hold.
    fn confirm_commits(
        &mut self,
        recorded: BTreeMap<String, CommitResolution>,
    ) -> Result<RecordedCommits, FindingSourceFailure> {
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
        let output = Command::new("git")
            .arg("-C")
            .arg(self.repo)
            .args(["cat-file", "--batch-check=%(objectname)"])
            .stdin(input)
            .output()
            .map_err(|source| FindingSourceFailure::GitStart {
                command: "cat-file",
                source,
            })?;
        let response = successful("cat-file", output)?;
        let response = git_text("cat-file", &response)?;
        let mut lines = response.lines();
        for (revision, resolution) in &recorded {
            let Some(line) = lines.next() else {
                return Ok(RecordedCommits::Changed);
            };
            let holds = match resolution {
                CommitResolution::Resolved(commit) => line == commit,
                CommitResolution::Unresolved => line
                    .strip_prefix(revision.as_str())
                    .is_some_and(|rest| rest == "^{commit} missing"),
            };
            if !holds {
                return Ok(RecordedCommits::Changed);
            }
        }
        if lines.next().is_some() {
            return Ok(RecordedCommits::Changed);
        }
        for (revision, resolution) in recorded {
            let _ = self.commits.entry(revision).or_insert(resolution);
        }
        Ok(RecordedCommits::Unchanged)
    }

    pub(crate) fn tree(&mut self, commit: &str) -> Result<&TreeBlobs, FindingSourceFailure> {
        Ok(&self.read_tree(commit)?.blobs)
    }

    pub(crate) fn tree_id(&mut self, commit: &str) -> Result<&str, FindingSourceFailure> {
        Ok(&self.read_tree(commit)?.id)
    }

    fn read_tree(&mut self, commit: &str) -> Result<&ReadTree, FindingSourceFailure> {
        Ok(match self.trees.entry(commit.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let (id, entries) = self.blob_reader.inventory(commit)?.into_entries();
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
                entry.insert(ReadTree { id, blobs })
            },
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
        Ok(match self.sources.entry(blob.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let source = match self.blob_reader.source(blob)? {
                    BlobSource::Utf8(text) => SourceText::Utf8(Rc::new(Utf8Source::new(text))),
                    BlobSource::NotUtf8(text) => SourceText::NotUtf8(text),
                    BlobSource::Missing => {
                        return Err(FindingSourceFailure::MissingBlob(blob.to_owned()));
                    },
                };
                entry.insert(source)
            },
        })
    }

    pub(crate) fn tip(&mut self, commit: &str) -> Result<Rc<RepositoryTip>, FindingSourceFailure> {
        if let Some(tip) = self.tips.get(commit) {
            return Ok(Rc::clone(tip));
        }
        let TipReading::Read(tip) = RepositoryTip::read(self, commit)? else {
            return Err(FindingSourceFailure::UnreadableTip(commit.to_owned()));
        };
        let tip = Rc::new(tip);
        self.tips.insert(commit.to_owned(), Rc::clone(&tip));
        Ok(tip)
    }

    pub(crate) fn touched_since(
        &self,
        synced: &str,
        pushed: &str,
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
                "--diff-merges=first-parent",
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

    pub(crate) fn changes_since(
        &self,
        synced: &str,
        base: &str,
    ) -> Result<HashMap<String, String>, FindingSourceFailure> {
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
        let status = outside_reads::status(Command::new("git").arg("-C").arg(worktree).args([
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
    ) -> Result<Rc<HashSet<String>>, FindingSourceFailure> {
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
        Ok(Rc::clone(paths))
    }

    pub(crate) fn paths_deleted_since(
        &self,
        synced: &str,
        base: &str,
    ) -> Result<HashSet<String>, FindingSourceFailure> {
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
        if let Some(&answer) = self.ancestors.get(&key) {
            return Ok(answer);
        }
        let answer = match self.history.ancestry(base, tip) {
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
        };
        self.ancestors.insert(key, answer);
        Ok(answer)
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

    fn myers_patch(
        &mut self,
        base: &str,
        tip: &str,
        path: &str,
    ) -> Result<&MyersPatch, FindingSourceFailure> {
        let key = (base.to_owned(), tip.to_owned(), path.to_owned());
        Ok(match self.patches.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let diff = git(
                    self.repo,
                    "diff",
                    &[
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-color",
                        "--no-renames",
                        "--diff-algorithm=myers",
                        "--no-indent-heuristic",
                        "--unified=0",
                        base,
                        tip,
                        "--",
                        path,
                    ],
                )?;
                let diff = successful("diff", diff)?;
                let text = git_text("diff", &diff)?.to_owned();
                let line_map = PatchLineMap::from(text.as_str());
                entry.insert(MyersPatch { text, line_map })
            },
        })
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
    pub(crate) lines: SourceLines,
    parsed:           OnceCell<ParsedSyntax>,
    code_identity:    OnceCell<CodeIdentity>,
}

/// The syntax of a source, with the comments its code identity reads.
struct ParsedSyntax {
    syntax:   StoredSyntax,
    comments: Vec<CommentSpan>,
}

impl Utf8Source {
    pub(crate) fn new(text: String) -> Self {
        Self {
            lines:         text.into(),
            parsed:        OnceCell::new(),
            code_identity: OnceCell::new(),
        }
    }

    pub(crate) fn parsed_syntax(&self) -> &StoredSyntax { &self.parse().syntax }

    /// The Rust code identity, from the one lexical reading of the text.
    pub(crate) fn code_identity(&self) -> Result<&CodeIdentity, JsonError> {
        if let Some(code_identity) = self.code_identity.get() {
            return Ok(code_identity);
        }
        let parsed = self.parse();
        let chars: Vec<_> = self.lines.text().chars().collect();
        let code_identity = facts::rust_code(&chars, &parsed.syntax.tokens, &parsed.comments)?;
        Ok(self.code_identity.get_or_init(|| code_identity))
    }

    fn parse(&self) -> &ParsedSyntax {
        self.parsed.get_or_init(|| {
            let chars: Vec<_> = self.lines.text().chars().collect();
            let TokenReading { tokens, comments } = tokenizer::read_with_comments(&chars);
            let declarations = Rc::new(declarations::read_tokens(&tokens));
            ParsedSyntax {
                syntax: StoredSyntax {
                    tokens,
                    declarations,
                },
                comments,
            }
        })
    }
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

/// Whether `git cat-file --batch-check` reads the revision as one input line.
fn batch_checkable(revision: &str) -> bool { !revision.contains(['\n', '\r']) }

pub(crate) fn git(
    repo: &Path,
    command: &'static str,
    arguments: &[&str],
) -> Result<Output, FindingSourceFailure> {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .arg(command)
        .args(arguments)
        .output()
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
    use std::error::Error;

    use cargo_berth_test_support::fixture_tempdir;

    use super::*;

    #[test]
    fn a_missing_commit_has_an_unresolved_state() -> Result<(), Box<dyn Error>> {
        let directory = fixture_tempdir("cargo-style-unresolved-commit-");
        let _ = gix::init(directory.path())?;
        let mut source = FindingSource::open(directory.path())?;
        assert_eq!(
            source.resolve_commit("refs/heads/missing")?,
            &CommitResolution::Unresolved
        );
        Ok(())
    }
}
