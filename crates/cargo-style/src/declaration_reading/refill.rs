//! Record the dependencies of one maintained declaration proof.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde_json::Value;
use serde_json::json;

use super::DeclarationAnswer;
use super::DeclarationOutcome;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::CommitResolution;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::ledger_read::AnchorEvidence;
use crate::ledger_read::FindingFollow;
use crate::ledger_read::HeldSite;
use crate::site_ledger::InputScope;
use crate::site_ledger::ReadScope;
use super::built::BuiltScope;
use super::built::BuiltRename;
use crate::trait_identity::SitePosition;
use crate::declarations::ImportPosition;

#[derive(Default)]
pub(crate) struct Dependencies {
    objects:       BTreeSet<String>,
    trees:         BTreeSet<String>,
    metadata:      BTreeMap<String, String>,
    searches:      BTreeSet<(String, String)>,
    ancestry:      BTreeMap<String, bool>,
    approvals:     Vec<(String, bool)>,
    explicit:      BTreeSet<String>,
    scope:         Value,
    complex_trait: bool,
}

struct Recording {
    tip:   String,
    reads: Dependencies,
}

thread_local! {
    static CURRENT: RefCell<Option<Recording>> = const { RefCell::new(None) };
}

fn record(add: impl FnOnce(&mut Dependencies, &str)) {
    CURRENT.with_borrow_mut(|current| {
        if let Some(recording) = current {
            add(&mut recording.reads, &recording.tip);
        }
    });
}

pub(crate) fn capture<T>(tip: &str, read: impl FnOnce() -> T) -> (T, Dependencies) {
    let previous = CURRENT.replace(Some(Recording {
        tip:   tip.to_owned(),
        reads: Dependencies::default(),
    }));
    let result = read();
    let reads = CURRENT
        .replace(previous)
        .map(|run| run.reads)
        .unwrap_or_default();
    (result, reads)
}

pub(super) fn separate<T>(read: impl FnOnce() -> T) -> T {
    let previous = CURRENT.take();
    let result = read();
    CURRENT.set(previous);
    result
}

pub(crate) fn declaration(commit: &str, path: &str, blob: &str) {
    record(|reads, tip| {
        reads.trees.insert(commit.to_owned());
        reads.objects.insert(blob.to_owned());
        if commit == tip {
            reads.metadata.insert(path.to_owned(), blob.to_owned());
        }
    });
}

pub(crate) fn search(commit: &str, name: &str) {
    record(|reads, _| {
        reads.trees.insert(commit.to_owned());
        reads.searches.insert((commit.to_owned(), name.to_owned()));
    });
}

pub(crate) fn ancestor(base: &str, end: &str, answer: bool) {
    record(|reads, tip| {
        reads.objects.extend([base.to_owned(), end.to_owned()]);
        if end == tip {
            reads.ancestry.insert(base.to_owned(), answer);
        }
    });
}

pub(super) fn approval(path: &str, answer: bool) {
    record(|reads, _| {
        if !reads.approvals.iter().any(|(seen, _)| seen == path) {
            reads.approvals.push((path.to_owned(), answer));
        }
    });
}

pub(crate) fn context(commit: &str, path: &str, scope: InputScope, files: &ReadScope) {
    record(|reads, _| {
        reads.trees.insert(commit.to_owned());
        match files {
            ReadScope::Explicit(paths) => {
                reads.explicit.extend(paths.iter().cloned());
                reads.explicit.insert(path.to_owned());
            },
            ReadScope::Inferred => reads.scope = json!([scope, path]),
        }
    });
}

pub(crate) fn complex_trait() { record(|reads, _| reads.complex_trait = true); }

// The site proof precedes relocation in the reader. Only a site outcome uses its inputs.
pub(crate) fn site<T>(read: impl FnOnce() -> T) -> (T, Dependencies) {
    let before =
        CURRENT.with_borrow_mut(|run| run.as_mut().map(|run| std::mem::take(&mut run.reads)));
    let result = read();
    let mut site = Dependencies::default();
    if let Some(previous) = before {
        record(|reads, _| site = std::mem::replace(reads, previous));
    }
    (result, site)
}

pub(crate) fn include_site(site: Dependencies) {
    record(|reads, _| {
        reads.objects.extend(site.objects);
        reads.trees.extend(site.trees);
        reads.ancestry.extend(site.ancestry);
        reads.explicit = site.explicit;
        reads.scope = site.scope;
    });
}

impl Dependencies {
    pub(crate) fn reply(
        mut self,
        source: &mut FindingSource<'_>,
        held: &HeldSite,
        tip: &str,
        anchor: &FindingAnchor,
        answer: &DeclarationAnswer,
        summary: bool,
    ) -> Result<Value, FindingSourceFailure> {
        let finding = &held.finding;
        let history = &finding.history;
        let mut revisions = vec![history.anchor_commit()];
        revisions.extend(history.judging_commits());
        if let FindingFollow::Followed { commit, .. } = &finding.follow {
            revisions.push(commit);
        }
        let fixed = revisions.iter().filter(|s| !s.is_empty()).all(|s| {
            s.len() == 40
                && s.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        });
        if summary && fixed {
            self.objects.extend(
                revisions
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            );
        }
        let candidates = match &finding.anchor.evidence {
            AnchorEvidence::Recorded(commit) | AnchorEvidence::Followed(commit) => {
                std::slice::from_ref(commit)
            },
            AnchorEvidence::Judging(judging) => judging.candidates(),
            AnchorEvidence::NoJudgingTicket => &[],
        };
        let mut coordinates = BTreeSet::from([tip.to_owned()]);
        for revision in candidates {
            self.objects.insert(revision.clone());
            if let CommitResolution::Resolved(commit) = source.resolve_commit(revision)? {
                coordinates.insert(commit.clone());
            }
        }
        for commit in coordinates {
            if let Some(blob) = source.tip(&commit)?.blob(&finding.anchor.path) {
                self.objects.insert(blob.to_owned());
            }
            self.trees.insert(commit);
        }
        let mut changed = BTreeSet::new();
        let mut unchanged = false;
        if let FindingAnchor::Anchored(at) = anchor
            && self.ancestry.get(&at.commit) == Some(&true)
        {
            let paths = source.changed_paths(&at.commit, tip)?;
            changed.extend(paths.iter().cloned());
            unchanged = matches!(answer.declaration, DeclarationOutcome::InPlace)
                && !changed.contains(&finding.anchor.path);
        }
        let quiet = matches!(
            answer.declaration,
            DeclarationOutcome::InPlace | DeclarationOutcome::NotRead
        );
        Ok(json!({
            "objects":self.objects, "trees":self.trees, "metadata":self.metadata,
            "searches":self.searches, "changed":changed, "unchanged":unchanged,
            "approvals":self.approvals, "ancestry":self.ancestry, "explicit":self.explicit,
            "scope":self.scope, "portable":summary && fixed && !self.complex_trait && quiet && !unchanged,
            "save_synced":!summary || !quiet, "save_quiet":quiet && (summary || unchanged)
        }))
    }
}

pub(super) fn revision(commit: &str) {
    record(|reads, _| {
        reads.objects.insert(commit.to_owned());
    });
}

pub(super) fn endpoints(reads: Dependencies, renames: &[BuiltRename]) -> Value {

    fn position(site: &SitePosition) -> Value {
        match site {
            SitePosition::Proved(ImportPosition::BlockScoped(index)) => json!(index),
            SitePosition::Proved(ImportPosition::FileLevel) => json!("file"),
            SitePosition::Unproved => json!("unproved"),
        }
    }

    let endpoints = renames.iter().map(|rename| {
        let scope = match &rename.scope {
            BuiltScope::Unqualified => json!({}),
            BuiltScope::TypeQualified(name) => json!({"type":name}),
            BuiltScope::ModuleQualified(name) => json!({"module":name}),
        };
        json!({"old":rename.old,"new":rename.new,"scope":scope,"path":rename.path,
            "commit":rename.commit,"before_path":rename.before_path,
            "before_commit":rename.before_commit,"proposal":rename.proposal,
            "before_position":position(&rename.before_position),"position":position(&rename.position)})
    }).collect::<Vec<_>>();
    json!({"endpoints":endpoints,"objects":reads.objects,"trees":reads.trees})
}
