//! Partition the approved findings and request only the facts each partition needs.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::Value;
use serde_json::json;

use super::base;
use super::schema;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Decision {
    Population {
        families: Vec<String>,
        rules:    BTreeMap<String, Value>,
        approved: BTreeSet<String>,
        selected: BTreeMap<String, String>,
        opened:   BTreeSet<String>,
        filed:    Vec<Filed>,
    },
    Classify {
        ready:      usize,
        other:      usize,
        candidates: Vec<Candidate>,
        crates:     Vec<String>,
        scope:      Option<BTreeSet<String>>,
        unsynced:   BTreeSet<String>,
        skipped:    BTreeSet<String>,
    },
}

#[derive(Deserialize)]
pub(super) struct Filed {
    id:       String,
    rule:     String,
    proposal: String,
    resolved: String,
    unbuilt:  bool,
}

#[derive(Deserialize)]
pub(super) struct Candidate {
    id:          String,
    proposal:    String,
    path:        String,
    declaration: String,
    facts:       BTreeMap<String, bool>,
}

#[derive(Default)]
struct Partition {
    ready:     usize,
    changed:   usize,
    structure: usize,
    other:     usize,
}

impl Candidate {
    // Each pass requests the next observation for every unresolved finding.
    fn classify(
        &self,
        member: &str,
        scope: &Option<BTreeSet<String>>,
        unsynced: &BTreeSet<String>,
        skipped: &BTreeSet<String>,
        counts: &mut Partition,
    ) -> Result<(), &'static str> {
        let fact = |key: &'static str| self.facts.get(key).copied().ok_or(key);
        let eligible = match self.declaration.as_str() {
            _ if skipped.contains(&self.proposal) => false,
            "DeclarationNotRead" => fact("exists")? && !fact("relocated")?,
            "DeclarationMoved" | "DeclarationInPlace" | "KeptForOpenBuild" => true,
            _ => false,
        };
        if !eligible {
            counts.other += 1;
        } else if fact("ranked")? && !fact("current")? {
            if fact("superseded")? {
                counts.other += 1;
            } else {
                counts.changed += 1;
            }
        } else if unsynced.contains(&self.path) {
            counts.changed += 1;
        } else if scope
            .as_ref()
            .is_some_and(|members| !members.contains(member))
        {
            counts.other += 1;
        } else if fact("waits")? && !fact("exempt")? {
            counts.structure += 1;
        } else if fact("busy")? || fact("uncertain")? || fact("blocked_edit")? {
            counts.other += 1;
        } else {
            counts.ready += 1;
        }
        Ok(())
    }
}

impl Decision {
    pub(super) fn read(self) -> Value {
        match self {
            Self::Population {
                families,
                rules,
                approved,
                selected,
                opened,
                filed,
            } => {
                let mut ready = 0;
                let mut other = 0;
                let mut pending = Vec::new();
                for item in filed {
                    let Some(family) = rules.get(base(&item.rule)).and_then(Value::as_str) else {
                        continue;
                    };
                    if !approved.contains(&item.resolved)
                        || !families.iter().any(|name| name == family)
                    {
                        continue;
                    }
                    if opened.contains(&item.id) {
                        ready += 1;
                    } else if item.unbuilt
                        && selected
                            .get(&item.proposal)
                            .is_some_and(|id| rules.contains_key(base(id)))
                    {
                        pending.push((item.id, family, base(&item.rule).to_owned()));
                    } else {
                        other += 1;
                    }
                }
                json!([ready, other, pending])
            },
            Self::Classify {
                ready,
                other,
                candidates,
                crates,
                scope,
                unsynced,
                skipped,
            } => {
                let mut counts = Partition {
                    ready,
                    other,
                    ..Partition::default()
                };
                let mut requests = BTreeMap::<_, Vec<_>>::new();
                for item in &candidates {
                    let member = schema::owner(&crates, &item.path);
                    if let Err(key) =
                        item.classify(member, &scope, &unsynced, &skipped, &mut counts)
                    {
                        requests.entry(key).or_default().push((&item.id, member));
                    }
                }
                json!([
                    requests,
                    counts.ready,
                    counts.changed,
                    counts.structure,
                    counts.other
                ])
            },
        }
    }
}
