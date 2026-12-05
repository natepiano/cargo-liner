//! Keep the follow result of each finding with the tip reads that made it. A later run uses the
//! result again when each of those reads gives the same answer at its own tip.
//!
//! The memo key holds every input at a fixed commit or in the ledger: the rule pins, the
//! approval answers, the built rows and the held row of the finding. The program version is part
//! of the stored row. So a result can differ only through a tip read, and the check below proves
//! from the paths that changed between the two tips that no tip read changed.

use std::collections::BTreeSet;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::Hash;
use std::hash::Hasher;

use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;

use super::reply::FollowOutsideRefusal;
use super::reply::FollowedFinding;
use crate::constants::IGNORE_FILES;
use crate::declaration_reading::ApprovalSnapshot;
use crate::declaration_reading::DeclarationAnswer;
use crate::fact_store::StoredMemo;
use crate::facts;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::FindingSource;
use crate::finding_source::SearchFiles;
use crate::finding_source::TreeFile;
use crate::ledger_read::BuiltRow;
use crate::ledger_read::HeldSite;
use crate::module_sites;
use crate::rule_snapshot::RuleSnapshot;
use crate::tip_reads::ScopedReads;
use crate::tip_reads::TipRead;
use crate::tip_reads::TipReads;
use crate::tip_view;

/// The inputs that every finding of this run shares.
enum RunInputs {
    Digest(String),
    /// The rule pins cannot be encoded, so no memo is read or kept.
    Unreadable,
}

/// The memo key of one finding.
pub(super) enum MemoKey {
    Digest(String),
    Unkeyed,
}

/// The paths that differ between the tip a memo was read at and the run tip.
enum TipChange {
    Paths {
        from:  String,
        to:    String,
        paths: BTreeSet<String>,
        names: HashMap<(String, SearchFiles), NameCheck>,
    },
    /// A manifest or tip input file changed: crate membership or rule inputs can differ.
    Manifest,
    /// Git cannot prove the history interval.
    Unproved,
}

#[derive(Clone, Copy)]
enum NameCheck {
    Unchanged,
    Changed,
}

/// The follow memos of one run.
pub(super) struct FollowMemos {
    inputs:  RunInputs,
    stored:  HashMap<String, StoredMemo>,
    changes: HashMap<String, TipChange>,
    kept:    Vec<StoredMemo>,
}

impl FollowMemos {
    pub(super) fn load(
        source: &mut FindingSource<'_>,
        pins: &RuleSnapshot,
        approvals: &ApprovalSnapshot,
        built: &[BuiltRow],
    ) -> Self {
        let inputs = pins.digest().map_or(RunInputs::Unreadable, |pins| {
            RunInputs::Digest(digest(&(pins, approvals, built)))
        });
        let stored = match inputs {
            RunInputs::Digest(_) => source
                .follow_memos()
                .into_iter()
                .map(|memo| (memo.finding_id.clone(), memo))
                .collect(),
            RunInputs::Unreadable => HashMap::new(),
        };
        Self {
            inputs,
            stored,
            changes: HashMap::new(),
            kept: Vec::new(),
        }
    }

    pub(super) fn key(&self, site: &HeldSite) -> MemoKey {
        match &self.inputs {
            RunInputs::Digest(inputs) => MemoKey::Digest(digest(&(inputs, site))),
            RunInputs::Unreadable => MemoKey::Unkeyed,
        }
    }

    /// The kept result of `finding_id`, when its key is `key` and each of its tip reads gives the
    /// same answer at `tip`. A result read at an older tip is kept again at `tip`.
    pub(super) fn recall(
        &mut self,
        source: &mut FindingSource<'_>,
        finding_id: &str,
        key: &MemoKey,
        tip: &str,
    ) -> MemoRecall {
        let MemoKey::Digest(key) = key else {
            return MemoRecall::Miss;
        };
        let Some(stored) = self.stored.remove(finding_id) else {
            return MemoRecall::Miss;
        };
        let (true, Ok(reads), Ok(result)) = (
            stored.key == *key,
            serde_json::from_str::<ScopedReads>(&stored.reads),
            serde_json::from_slice::<FollowResult>(&stored.result),
        ) else {
            return MemoRecall::Miss;
        };
        if (stored.tip != tip
            && !self
                .change(source, &stored.tip, tip)
                .keeps(source, &reads.tip))
            || !reads.tip.iter().all(|read| match read {
                TipRead::Ancestor { commit, ancestor } => {
                    matches!(source.is_ancestor(commit, tip), Ok(current) if current == *ancestor)
                },
                _ => true,
            })
            || !source.confirm_follow_commits(reads.fixed)
        {
            return MemoRecall::Miss;
        }
        self.kept.push(StoredMemo {
            tip: tip.to_owned(),
            ..stored
        });
        MemoRecall::Hit(Box::new(FollowedFinding {
            finding_id:      finding_id.to_owned(),
            anchor:          result.anchor,
            answer:          result.answer,
            outside_refusal: result.outside_refusal,
        }))
    }

    /// Keep the result of one follow with the tip reads that made it.
    pub(super) fn keep(
        &mut self,
        key: MemoKey,
        tip: &str,
        reads: TipReads,
        followed: &FollowedFinding,
    ) {
        let (MemoKey::Digest(key), TipReads::Scoped(reads)) = (key, reads) else {
            return;
        };
        let result = FollowResult {
            anchor:          followed.anchor.clone(),
            answer:          followed.answer.clone(),
            outside_refusal: followed.outside_refusal.clone(),
        };
        let (Ok(reads), Ok(result)) = (serde_json::to_string(&reads), serde_json::to_vec(&result))
        else {
            return;
        };
        self.kept.push(StoredMemo {
            finding_id: followed.finding_id.clone(),
            key,
            tip: tip.to_owned(),
            reads,
            result,
        });
    }

    /// Store every memo this run made or moved to a new tip.
    pub(super) fn store(self, source: &mut FindingSource<'_>) {
        source.keep_follow_memos(self.kept);
    }

    fn change(&mut self, source: &mut FindingSource<'_>, from: &str, to: &str) -> &mut TipChange {
        match self.changes.entry(from.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(TipChange::read(source, from, to)),
        }
    }
}

/// The follow result of one finding, as a memo keeps it.
#[derive(Serialize, Deserialize)]
struct FollowResult {
    anchor:          FindingAnchor,
    answer:          DeclarationAnswer,
    outside_refusal: FollowOutsideRefusal,
}

pub(super) enum MemoRecall {
    Hit(Box<FollowedFinding>),
    Miss,
}

impl TipChange {
    fn read(source: &mut FindingSource<'_>, from: &str, to: &str) -> Self {
        if gix::ObjectId::from_hex(from.as_bytes()).is_err()
            || !matches!(source.is_ancestor(from, to), Ok(true))
        {
            return Self::Unproved;
        }
        let Ok(paths) = source.memo_touched_since(from, to) else {
            return Self::Unproved;
        };
        if paths.iter().any(|path| changes_inputs(path)) {
            return Self::Manifest;
        }
        Self::Paths {
            from: from.to_owned(),
            to: to.to_owned(),
            paths,
            names: HashMap::new(),
        }
    }

    fn keeps(&mut self, source: &mut FindingSource<'_>, reads: &BTreeSet<TipRead>) -> bool {
        let Self::Paths {
            from,
            to,
            paths,
            names,
        } = self
        else {
            return false;
        };
        for read in reads {
            let kept = match read {
                TipRead::Path { path } => !touches(paths, path),
                TipRead::Folder { folder } => !touches(paths, folder),
                TipRead::Name { name, files } => {
                    let key = (name.clone(), *files);
                    let check = names.get(&key).copied().unwrap_or_else(|| {
                        let check = name_check(source, paths, from, to, name, *files);
                        let _ = names.insert(key, check);
                        check
                    });
                    matches!(check, NameCheck::Unchanged)
                },
                TipRead::Ancestor { .. } => true,
            };
            if !kept {
                return false;
            }
        }
        true
    }
}

/// Whether a changed path can change crate membership or a tip input of every rule. Any file with
/// the name of a tip input counts, wherever it is.
fn changes_inputs(path: &str) -> bool {
    let file = module_sites::file_name(path);
    file == "Cargo.toml"
        || IGNORE_FILES
            .iter()
            .any(|input| module_sites::file_name(input) == file)
}

/// Whether a changed path is `read` or lies under it.
fn touches(paths: &BTreeSet<String>, read: &str) -> bool {
    if paths.contains(read) {
        return true;
    }
    let folder = format!("{read}/");
    paths
        .range(folder.clone()..)
        .next()
        .is_some_and(|path| path.starts_with(&folder))
}

/// Whether no changed file of the searched kind holds `name` at either tip, so the search gives
/// the same files at both tips. A byte match is enough to refuse: it covers each word match.
fn name_check(
    source: &mut FindingSource<'_>,
    paths: &BTreeSet<String>,
    from: &str,
    to: &str,
    name: &str,
    files: SearchFiles,
) -> NameCheck {
    if name.is_empty() {
        return NameCheck::Changed;
    }
    let searched = |path: &str| {
        tip_view::is_rust_path(path)
            || (files == SearchFiles::RustAndMarkdown && tip_view::is_markdown_path(path))
    };
    for path in paths.iter().filter(|path| searched(path)) {
        for commit in [from, to] {
            let holds = match source.raw_file(commit, path) {
                Ok(TreeFile::Bytes(bytes)) => bytes
                    .windows(name.len())
                    .any(|window| window == name.as_bytes()),
                Ok(TreeFile::Folder) | Err(_) => true,
                Ok(TreeFile::Missing) => false,
            };
            if holds {
                return NameCheck::Changed;
            }
        }
    }
    NameCheck::Unchanged
}

/// A SHA-256 digest of a hashed value.
fn digest(value: &impl Hash) -> String {
    let mut hasher = DigestHasher(Sha256::new());
    value.hash(&mut hasher);
    facts::hexadecimal(&hasher.0.finalize())
}

/// A `Hasher` that feeds each written byte to SHA-256, so that a derived `Hash` gives a digest.
struct DigestHasher(Sha256);

impl Hasher for DigestHasher {
    fn finish(&self) -> u64 {
        self.0
            .clone()
            .finalize()
            .iter()
            .take(8)
            .fold(0, |value, byte| (value << 8) | u64::from(*byte))
    }

    fn write(&mut self, bytes: &[u8]) { self.0.update(bytes); }
}
