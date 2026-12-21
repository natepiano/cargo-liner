//! Select findings for old issues and match bare renames with qualified renames.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;

use serde::Deserialize;
use serde::Serialize;

use super::proposals;
use crate::ledger_read::FindingEdit;
use crate::ledger_read::FindingKind;
use crate::rename_classifiers::RenameIntent;
use crate::rule_snapshot;

#[derive(Deserialize)]
pub(super) struct Migration {
    directories: Vec<String>,
    resume:      bool,
    issues:      Vec<OldIssue>,
    findings:    HashMap<String, MoveSite>,
    open:        HashSet<String>,
    refile:      HashSet<String>,
}

#[derive(Deserialize)]
struct OldIssue {
    path:    String,
    ids:     Vec<String>,
    moved:   HashSet<String>,
    holding: String,
}

#[derive(Deserialize)]
struct MoveSite {
    rule:  String,
    path:  String,
    blob:  String,
    filed: String,
    build: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Selection<'a> {
    Refused {
        reason: String,
    },
    Accepted {
        taken: BTreeMap<&'a str, Destination<'a>>,
    },
}

#[derive(Serialize)]
pub(super) struct Destination<'a> {
    rule:   &'a str,
    member: &'a str,
    blob:   &'a str,
}

impl Migration {
    pub(super) fn plan(&self) -> BTreeMap<&str, Selection<'_>> {
        self.issues
            .iter()
            .map(|issue| (issue.path.as_str(), self.select(issue)))
            .collect()
    }

    fn select<'a>(&'a self, issue: &'a OldIssue) -> Selection<'a> {
        if !issue.holding.is_empty() {
            return Selection::Refused {
                reason: format!("live build ticket {}", issue.holding),
            };
        }
        let mut taken = BTreeMap::new();
        let mut busy = false;
        for id in &issue.ids {
            let Some(site) = self.findings.get(id) else {
                return Selection::Refused {
                    reason: String::from("unknown findings"),
                };
            };
            let owned =
                issue.moved.contains(id) || self.refile.contains(id) || site.filed == issue.path;
            if (self.resume || owned) && self.open.contains(&site.build) {
                busy = true;
            }
            if owned {
                taken.insert(
                    id.as_str(),
                    Destination {
                        rule:   rule_snapshot::base_rule(&site.rule),
                        member: proposals::member(&self.directories, &site.path),
                        blob:   &site.blob,
                    },
                );
            }
        }
        if busy {
            Selection::Refused {
                reason: String::from("live build ticket"),
            }
        } else {
            Selection::Accepted { taken }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Duplicates {
    candidates: Vec<RenameSite>,
    holders:    Vec<RenameSite>,
}

#[derive(Deserialize)]
struct RenameSite {
    id:     String,
    path:   String,
    rule:   String,
    line:   usize,
    state:  String,
    before: String,
    after:  String,
}

impl RenameSite {
    fn eligible(&self) -> bool { matches!(self.state.as_str(), "filed" | "built") }
}

#[derive(Hash, PartialEq, Eq)]
struct RenameKey<'a> {
    path: &'a str,
    rule: &'a str,
    old:  &'a str,
    new:  &'a str,
}

impl Duplicates {
    pub(super) fn matches(&self) -> BTreeMap<&str, &str> {
        let edits = self
            .holders
            .iter()
            .filter(|site| site.eligible())
            .map(|site| {
                (
                    site,
                    FindingEdit {
                        kind:   FindingKind::Rename,
                        before: site.before.clone(),
                        after:  site.after.clone(),
                    },
                )
            })
            .collect::<Vec<_>>();
        let mut qualified = HashMap::<RenameKey<'_>, Vec<&RenameSite>>::new();
        for (site, edit) in &edits {
            if let RenameIntent::Qualified(pair) = RenameIntent::read(&site.path, edit) {
                let key = RenameKey {
                    path: &site.path,
                    rule: rule_snapshot::base_rule(&site.rule),
                    old:  pair.old,
                    new:  pair.new,
                };
                qualified.entry(key).or_default().push(site);
            }
        }
        let mut matches = BTreeMap::new();
        for site in &self.candidates {
            if !site.eligible() || site.before.contains("::") {
                continue;
            }
            let key = RenameKey {
                path: &site.path,
                rule: rule_snapshot::base_rule(&site.rule),
                old:  &site.before,
                new:  &site.after,
            };
            if let Some(nearest) = qualified.get(&key).and_then(|rows| {
                rows.iter()
                    .min_by_key(|row| (row.line.abs_diff(site.line), &row.id))
            }) {
                matches.insert(site.id.as_str(), nearest.id.as_str());
            }
        }
        matches
    }
}
