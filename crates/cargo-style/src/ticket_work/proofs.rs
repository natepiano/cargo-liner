//! Evaluate proposal evidence before the ticket owner records the gate result.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use serde::Deserialize;
use serde::Serialize;

use super::RequestError;
use crate::applied_tickets::BuildComparison;
use crate::applied_tickets::TicketComparison;
use crate::applied_tickets::TicketRename;
use crate::binding;
use crate::binding::Pair;
use crate::finding_anchor::FindingAnchor;
use crate::finding_source::FindingSource;
use crate::ledger_read::FindingLookup;
use crate::ledger_read::HeldRename;
use crate::ledger_read::LedgerRevision;
use crate::ledger_read::LedgerSnapshot;
use crate::ledger_read::RenameProofTarget;
use crate::rename_admission;
use crate::rename_admission::OwnedRename;
use crate::rename_admission::PolicyInput;
use crate::rename_admission::RenameAdmission;
use crate::rename_applied;
use crate::rename_applied::AppliedReader;
use crate::rename_applied::RenameApplied;
use crate::rename_classifiers::RenameIntent;

#[derive(Deserialize)]
pub(super) struct RenameRequest {
    repo:       PathBuf,
    ledger:     PathBuf,
    snapshot:   String,
    policy:     PathBuf,
    ids:        Vec<String>,
    #[serde(default)]
    comparison: Comparison,
    moves:      BTreeMap<String, String>,
}

/// The gate compares all selected bindings against one base, even before a ticket saves it.
#[derive(Default, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Comparison {
    #[default]
    Ledger,
    Gate {
        base:   String,
        ticket: String,
    },
}

impl Comparison {
    fn select(&self, rows: &mut [FindingLookup<HeldRename>]) {
        let Self::Gate { base, ticket } = self else {
            return;
        };
        let mut files = BTreeMap::<String, Vec<TicketRename>>::new();
        for row in rows.iter() {
            if let FindingLookup::Held(finding) = row {
                files
                    .entry(finding.anchor.path.clone())
                    .or_default()
                    .push(TicketRename {
                        kind:   finding.edit.kind.as_str().to_owned(),
                        before: finding.edit.before.clone(),
                        after:  finding.edit.after.clone(),
                        line:   finding.anchor.line,
                        text:   finding.anchor.text.clone(),
                    });
            }
        }
        let groups: BTreeMap<_, _> = files
            .into_iter()
            .map(|(path, members)| {
                (
                    path,
                    Rc::new(TicketComparison {
                        id: ticket.clone(),
                        base: base.clone(),
                        members,
                    }),
                )
            })
            .collect();
        for row in rows {
            if let FindingLookup::Held(finding) = row
                && let Pair::Local(rename) = binding::read_pair(
                    finding.edit.kind.as_str(),
                    &finding.edit.before,
                    &finding.edit.after,
                    finding.anchor.line,
                    &finding.anchor.text,
                )
            {
                finding.comparison = BuildComparison::Ticket {
                    ticket: Rc::clone(&groups[&finding.anchor.path]),
                    rename: OwnedRename::from(&rename),
                };
            }
        }
    }
}

#[derive(Serialize)]
pub(super) struct RenameResults {
    revision: LedgerRevision,
    findings: BTreeMap<String, FindingProof>,
}

#[derive(Serialize)]
struct FindingProof {
    admission: RenameAdmission,
    applied:   RenameApplied,
}

impl RenameRequest {
    pub(super) fn prove(&self) -> Result<RenameResults, RequestError> {
        let target = RenameProofTarget::Commit(self.snapshot.clone());
        let mut rows = LedgerSnapshot::read_renames(&self.ledger, &self.ids, &target)?;
        self.comparison.select(&mut rows.findings);
        let mut source = FindingSource::open(&self.repo)?;
        let mut reader = AppliedReader::default();
        let policy = PolicyInput::from(self.policy.clone());
        let mut findings = BTreeMap::new();
        for (id, row) in self.ids.iter().zip(rows.findings) {
            let FindingLookup::Held(finding) = row else {
                return Err(RequestError::MissingFinding(id.clone()));
            };
            let anchor = FindingAnchor::prove(&finding.anchor, &mut source)?;
            let reading = reader.check(&finding, &self.snapshot, &mut source, &policy)?;
            let admission = rename_admission::admit(
                id,
                &finding,
                &anchor,
                &self.snapshot,
                &mut source,
                &policy,
                &reading.companions,
            )?;
            let path = &finding.anchor.path;
            let applied = if let Some(destination) = self.moves.get(path)
                && let RenameIntent::Qualified(rename) = RenameIntent::read(path, &finding.edit)
            {
                rename_applied::applied_in_renamed_file(
                    &rename,
                    path,
                    destination,
                    &self.snapshot,
                    &mut source,
                )?
            } else {
                reading.outcome
            };
            let _ = findings.insert(id.clone(), FindingProof { admission, applied });
        }
        Ok(RenameResults {
            revision: rows.ledger_revision,
            findings,
        })
    }
}

/// Each footprint reader supplies evidence for its class. The ticket rules select the classes.
#[derive(Deserialize, Default)]
pub(super) struct MechanicalEvidence {
    rules:   BTreeSet<String>,
    classes: Vec<MechanicalClass>,
    changes: Vec<Change>,
}

#[derive(Deserialize)]
struct MechanicalClass {
    rules: BTreeSet<String>,
    proof: Proof,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Proof {
    ItemMove,
    LintRemoval,
    BindingRename,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Change {
    ItemMove {
        path:         String,
        before_spans: usize,
        after_spans:  usize,
    },
    LintRemoval {
        path:         String,
        unread_crate: bool,
        stale_only:   bool,
    },
    BindingRename {
        path:      String,
        explained: bool,
        applied:   usize,
    },
}

impl MechanicalEvidence {
    pub(super) fn explained(&self) -> BTreeSet<&str> {
        let mut result = BTreeSet::new();
        for class in &self.classes {
            if class.rules.is_disjoint(&self.rules) {
                continue;
            }
            for change in &self.changes {
                let path = match (&class.proof, change) {
                    (
                        Proof::ItemMove,
                        Change::ItemMove {
                            path,
                            before_spans,
                            after_spans,
                        },
                    ) if *before_spans > 0 || *after_spans > 0 => path,
                    (
                        Proof::LintRemoval,
                        Change::LintRemoval {
                            path,
                            unread_crate: false,
                            stale_only: true,
                        },
                    ) => path,
                    (
                        Proof::BindingRename,
                        Change::BindingRename {
                            path,
                            explained: true,
                            applied: 1..,
                        },
                    ) if Path::new(path).extension().is_some_and(|ext| ext == "rs") => path,
                    _ => continue,
                };
                let _ = result.insert(path.as_str());
            }
        }
        result
    }
}

/// Each item contains all normalized tokens, including its body.
type Items = BTreeMap<Vec<String>, usize>;

#[derive(Deserialize)]
pub(super) struct Extraction {
    old:      String,
    imports:  BTreeSet<(String, String)>,
    original: Vec<Vec<String>>,
    targets:  Vec<Export>,
}

#[derive(Deserialize)]
struct Export {
    path:    String,
    library: String,
    name:    String,
    before:  Vec<Vec<String>>,
    after:   Vec<Vec<String>>,
}

fn counts(items: &[Vec<String>]) -> Items {
    let mut counts = Items::new();
    for item in items {
        *counts.entry(item.clone()).or_default() += 1;
    }
    counts
}

impl Extraction {
    pub(super) fn proved(
        &self,
        repo: &Path,
        moves: &[(String, String)],
        edits: &BTreeSet<String>,
    ) -> Option<String> {
        let (_, new) = moves.iter().find(|(old, _)| old == &self.old)?;
        if self.imports.len() != 1
            || self.original.is_empty()
            || [&self.old, new].iter().any(|path| {
                repo.join(path).symlink_metadata().is_ok()
                    || repo
                        .join(path.strip_suffix(".rs").unwrap_or(path))
                        .symlink_metadata()
                        .is_ok()
            })
        {
            return None;
        }
        let original = counts(&self.original);
        self.targets
            .iter()
            .any(|target| {
                if !edits.contains(&target.path)
                    || !self
                        .imports
                        .contains(&(target.library.clone(), target.name.clone()))
                {
                    return false;
                }
                let before = counts(&target.before);
                let after = counts(&target.after);
                original.iter().all(|(item, needed)| {
                    after
                        .get(item)
                        .copied()
                        .unwrap_or_default()
                        .saturating_sub(before.get(item).copied().unwrap_or_default())
                        >= *needed
                })
            })
            .then(|| self.old.clone())
    }
}
