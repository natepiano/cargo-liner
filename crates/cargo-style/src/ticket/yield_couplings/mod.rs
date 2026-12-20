//! Read why a kept finding can require a freed finding at one commit.

mod hidden;

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::collections::HashSet;
use std::error::Error;
use std::path::Path;
use std::rc::Rc;

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;

use crate::finding_source::CommitResolution;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::TreeBlobs;
use crate::finding_source::TreeFile;
use crate::ledger_read::FindingKind;
use crate::module_scan::CrossingMounts;
use crate::rename_classifiers;
use crate::rename_classifiers::FileRename;
use crate::rename_classifiers::single_file;
use crate::tip_view;
use crate::tip_view::RepositoryTip;
use crate::tokenizer;
use crate::tokenizer::TokenKind;
use crate::word_syntax;

#[derive(Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    YieldCouplings {
        commit: String,
        freed:  Vec<String>,
        kept:   Vec<String>,
    },
}

struct Finding {
    id:    String,
    path:  String,
    kind:  FindingKind,
    after: String,
}

struct Snapshot<'a> {
    tip:   &'a RepositoryTip,
    files: BTreeMap<&'a str, Vec<u8>>,
}

pub(super) fn requested(input: &str) -> Result<bool, serde_json::Error> {
    Ok(serde_json::from_str::<Value>(input)?
        .get("operation")
        .is_some())
}

pub(super) fn read(
    db: &mut Connection,
    repo: &Path,
    input: &str,
) -> Result<Vec<String>, Box<dyn Error>> {
    let Request::YieldCouplings {
        commit,
        freed,
        kept,
    } = serde_json::from_str(input)?;
    let tx = db.transaction()?;
    let freed = findings(&tx, &freed)?;
    let kept = findings(&tx, &kept)?;
    tx.commit()?;
    let mut source = FindingSource::open(repo)?;
    let CommitResolution::Resolved(commit) = source.resolve_commit(&commit)?.clone() else {
        return Err(format!("cannot resolve commit {commit}").into());
    };
    let tip = source.tip(&commit)?;
    let TreeBlobs::Listed(entries) = source.tree(&commit)? else {
        return Err("unreadable repository tree".into());
    };
    let entries = Rc::clone(entries);
    let mut files = BTreeMap::new();
    for (path, entry) in entries.iter() {
        if entry.kind == EntryKind::Blob && tip_view::is_rust_path(path) {
            let TreeFile::Bytes(bytes) = source.raw_file(&commit, path)? else {
                return Err(format!("cannot read {path}").into());
            };
            files.insert(path.as_str(), bytes.to_vec());
        }
    }
    let snapshot = Snapshot { tip: &tip, files };
    Ok(snapshot.couplings(&freed, &kept))
}

fn findings(db: &Connection, ids: &[String]) -> rusqlite::Result<Vec<Finding>> {
    let mut query =
        db.prepare("SELECT path,kind,after FROM main.held_findings WHERE finding_id=?")?;
    ids.iter()
        .map(|id| {
            query.query_row([id], |row| {
                Ok(Finding {
                    id:    id.clone(),
                    path:  row.get(0)?,
                    kind:  row.get::<_, String>(1)?.into(),
                    after: row.get(2)?,
                })
            })
        })
        .collect()
}

impl Snapshot<'_> {
    fn couplings(&self, freed: &[Finding], kept: &[Finding]) -> Vec<String> {
        let home = |finding: &Finding| self.tip.crate_of(&finding.path);
        let released = freed.iter().map(home).collect::<BTreeSet<_>>();
        let shared = kept
            .iter()
            .map(home)
            .filter(|name| released.contains(name))
            .collect::<BTreeSet<_>>();
        let paths = freed
            .iter()
            .chain(kept)
            .map(|finding| finding.path.as_str())
            .collect();
        let rust_files = self.tip.rust_paths().collect::<Vec<_>>();
        let mut mounts = CrossingMounts::default();
        for (&path, bytes) in &self.files {
            mounts.scan(
                path,
                bytes,
                &paths,
                &shared,
                |file| self.tip.crate_of(file),
                &rust_files,
            );
        }
        let mut reasons = mounts.reasons;
        for name in shared {
            let yielded = freed
                .iter()
                .filter(|finding| home(finding) == name)
                .collect::<Vec<_>>();
            let still = kept
                .iter()
                .filter(|finding| home(finding) == name)
                .collect::<Vec<_>>();
            let mounted = mounts.mounted.remove(name).unwrap_or_default();
            reasons.extend(self.crate_couplings(name, &yielded, &still, &mounted));
        }
        let mut seen = HashSet::new();
        reasons.retain(|reason| seen.insert(reason.clone()));
        reasons
    }

    fn words(&self, path: &str) -> Result<Vec<String>, UnreadableCode> {
        let Some(bytes) = self.files.get(path) else {
            return Ok(Vec::new());
        };
        let text = std::str::from_utf8(bytes).map_err(|_| UnreadableCode)?;
        let tokens = tokenizer::tokenize(&text.chars().collect::<Vec<_>>());
        if tokens.iter().any(|token| token.kind == TokenKind::Unknown) {
            return Err(UnreadableCode);
        }
        Ok(word_syntax::plain_words(&tokens))
    }

    fn crate_couplings(
        &self,
        name: &str,
        freed: &[&Finding],
        kept: &[&Finding],
        mounted: &[String],
    ) -> Vec<String> {
        let mut reasons = Vec::new();
        let mut renames = BTreeMap::new();
        for finding in freed.iter().chain(kept) {
            if let Ok(moved) =
                single_file::file_rename(&finding.kind, &finding.path, &finding.after)
            {
                renames.insert(&finding.id, moved);
            } else {
                reasons.push(format!(
                    "{} is not a file rename, and {name} holds a freed and a kept finding",
                    finding.id
                ));
            }
        }
        if !reasons.is_empty() {
            return reasons;
        }
        for finding in freed {
            let path = &finding.path;
            let yielded = &renames[&finding.id];
            let words = self
                .words(path)
                .map(|words| words.into_iter().collect::<HashSet<_>>());
            for other in kept {
                let moved = &renames[&other.id];
                let names = BTreeSet::from(stems(moved));
                if let Ok(words) = &words {
                    for module in &names {
                        if words.contains(*module) {
                            reasons.push(format!(
                                "{path} names {module}, a module that {} renames",
                                other.id
                            ));
                        }
                    }
                } else {
                    reasons.push(format!("{path} does not tokenize"));
                }
                let [old, new] = stems(yielded);
                let mut common = BTreeSet::new();
                if names.contains(new) {
                    common.insert(new);
                }
                if rename_classifiers::stem(&moved.new) == old {
                    common.insert(old);
                }
                for module in common {
                    reasons.push(format!(
                        "{} and {} both rename to or from {module}",
                        finding.id, other.id
                    ));
                }
            }
        }
        let ordered = freed
            .iter()
            .chain(kept)
            .map(|finding| &renames[&finding.id]);
        reasons.extend(hidden::paths(self, name, ordered, mounted));
        reasons
    }
}

struct UnreadableCode;

fn stems(moved: &FileRename) -> [&str; 2] {
    [
        rename_classifiers::stem(&moved.old),
        rename_classifiers::stem(&moved.new),
    ]
}
