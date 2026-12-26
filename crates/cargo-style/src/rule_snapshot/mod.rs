//! Compare rule identities from a supplied snapshot or the native catalog.

mod identity;

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;
use sha2::Digest as _;
use sha2::Sha256;

pub(crate) use self::identity::judgment_identity;
use crate::constants::UNCOVERED;
use crate::facts;
use crate::outside_reads;
use crate::sites::Catalog;
use crate::sites::CatalogFailure;
use crate::sites::Rule;
use crate::sites::Tier;
use crate::source_lines;
use crate::support::digest_encoding;

#[derive(Clone, Deserialize, Serialize)]
struct RuleDefinition {
    tier:       String,
    family:     RuleFamily,
    surface:    CandidateSurface,
    blob:       String,
    identities: BTreeMap<String, JudgmentIdentity>,
}

/// The rule families in rank order, highest rank first.
#[derive(Clone, Copy, Debug, Deserialize, Hash, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Family {
    Types,
    Values,
    Names,
    Modules,
}

impl Family {
    pub(crate) fn from_pin(text: &str) -> RuleFamily {
        for line in text.split('\n') {
            if let Some(family) = line.strip_prefix("family:") {
                let family = match family.trim_matches([' ', '\t']) {
                    "names" => Self::Names,
                    "values" => Self::Values,
                    "types" => Self::Types,
                    "modules" => Self::Modules,
                    _ => continue,
                };
                return RuleFamily::Known(family);
            }
        }
        RuleFamily::Unspecified
    }

    pub(crate) const fn is_line_local(self) -> bool { matches!(self, Self::Names | Self::Values) }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum RuleFamily {
    Known(Family),
    Unspecified,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub(crate) enum CandidateSurface {
    Declared(Surface),
    #[default]
    NoCandidates,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Surface {
    Partial,
    Whole,
    Unclassified,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum JudgmentIdentity {
    Valid(String),
    Unavailable,
}

#[derive(Clone, Deserialize)]
pub(crate) struct RuleSnapshot {
    rules: HashMap<String, RuleDefinition>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum RuleSnapshotFailure {
    #[error("cannot open the rule snapshot")]
    Open(#[from] std::io::Error),
    #[error("cannot decode the rule snapshot")]
    Decode(#[from] serde_json::Error),
    #[error("rule snapshot lacks blob {blob:?} for rule {rule:?}")]
    MissingIdentity { rule: String, blob: String },
}

pub(crate) enum PinComparison {
    Matches,
    Changed,
    InvalidComponent,
}

impl RuleSnapshot {
    pub(crate) fn read(path: &Path) -> Result<Self, RuleSnapshotFailure> {
        Ok(serde_json::from_slice(&outside_reads::read(path)?)?)
    }

    pub(crate) fn from_catalog(
        catalog: &Catalog,
        historical_pins: &HashMap<String, Vec<String>>,
    ) -> Self {
        let rules = catalog
            .rules()
            .map(|rule| {
                let mut identities = BTreeMap::new();
                for pin in historical_pins.get(&rule.id).into_iter().flatten() {
                    if pin != &rule.pin {
                        let identity = rule.historical_identity(pin);
                        let _ = identities.insert(pin.clone(), JudgmentIdentity::Valid(identity));
                    }
                }
                let _ = identities.insert(
                    rule.pin.clone(),
                    JudgmentIdentity::Valid(rule.identity.clone()),
                );
                let tier = match rule.policy.tier {
                    Tier::A => "A",
                    Tier::B => "B",
                    Tier::C => "C",
                    Tier::D => "D",
                    Tier::E => "E",
                    Tier::Unclassified => "unclassified",
                };
                (
                    rule.id.clone(),
                    RuleDefinition {
                        tier: tier.to_owned(),
                        family: rule.policy.family,
                        surface: rule.policy.surface,
                        blob: rule.pin.clone(),
                        identities,
                    },
                )
            })
            .collect();
        Self { rules }
    }

    /// A digest of every rule definition and pin identity, in a stable order.
    pub(crate) fn digest(&self) -> serde_json::Result<String> {
        let ordered: BTreeMap<&String, &RuleDefinition> = self.rules.iter().collect();
        Ok(digest_encoding::hexadecimal(&Sha256::digest(
            serde_json::to_vec(&ordered)?,
        )))
    }

    pub(crate) fn current_text_matches(
        &self,
        rule: &str,
        pin: &str,
    ) -> Result<bool, RuleSnapshotFailure> {
        let base = base_rule(rule);
        self.rules.get(base).map_or(Ok(false), |definition| {
            definition.matches(base, pin, &definition.blob)
        })
    }

    pub(crate) fn current_family(
        &self,
        rule: &str,
        pin: &str,
    ) -> Result<RuleFamily, RuleSnapshotFailure> {
        let base = base_rule(rule);
        let Some(definition) = self.rules.get(base) else {
            return Ok(RuleFamily::Unspecified);
        };
        Ok(if definition.matches(base, pin, &definition.blob)? {
            definition.family
        } else {
            RuleFamily::Unspecified
        })
    }

    pub(crate) fn compares_pins(
        &self,
        rule: &str,
        pin: &str,
        holder: &str,
    ) -> Result<PinComparison, RuleSnapshotFailure> {
        let base = base_rule(rule);
        let Some(definition) = self.rules.get(base) else {
            return Ok(PinComparison::InvalidComponent);
        };
        if definition.tier == "unclassified"
            || (rule.ends_with(UNCOVERED)
                && (definition.tier != "B"
                    || !matches!(
                        definition.surface,
                        CandidateSurface::Declared(Surface::Partial)
                    )))
        {
            return Ok(PinComparison::InvalidComponent);
        }
        Ok(
            if definition.matches(
                base,
                holder,
                if pin.is_empty() {
                    &definition.blob
                } else {
                    pin
                },
            )? {
                PinComparison::Matches
            } else {
                PinComparison::Changed
            },
        )
    }

    pub(crate) fn same_history(
        &self,
        rule: &str,
        first: &str,
        second: &str,
    ) -> Result<bool, RuleSnapshotFailure> {
        let base = base_rule(rule);
        self.rules.get(base).map_or(Ok(false), |definition| {
            definition.matches(base, first, second)
        })
    }
}

impl RuleDefinition {
    fn matches(&self, rule: &str, old: &str, new: &str) -> Result<bool, RuleSnapshotFailure> {
        let previous = self.identity(rule, old)?;
        let current = self.identity(rule, new)?;
        Ok(matches!((previous, current),
            (JudgmentIdentity::Valid(previous), JudgmentIdentity::Valid(current))
            if !previous.is_empty() && previous == current))
    }

    fn identity(&self, rule: &str, blob: &str) -> Result<&JudgmentIdentity, RuleSnapshotFailure> {
        self.identities
            .get(blob)
            .ok_or_else(|| RuleSnapshotFailure::MissingIdentity {
                rule: rule.to_owned(),
                blob: blob.to_owned(),
            })
    }
}

/// The catalog rule of a ledger or ticket rule. An `#uncovered` rule is the part of a partial
/// tier B rule that its generator misses, and it reads the catalog entry of that rule.
pub(crate) fn base_rule(rule: &str) -> &str { rule.strip_suffix(UNCOVERED).unwrap_or(rule) }

#[derive(Deserialize)]
pub(crate) struct RuleCatalog {
    global_root: PathBuf,
    repository:  Option<PathBuf>,
    #[serde(default)]
    names:       Vec<String>,
}

impl RuleCatalog {
    pub(crate) fn read(&self) -> Value {
        match Catalog::read_matching(&self.global_root, self.repository.as_deref(), &self.names) {
            Ok(catalog) => {
                json!({"rules": catalog.rules().map(Rule::catalog_entry).collect::<Vec<_>>()})
            },
            Err(CatalogFailure::InvalidRule { path, reason }) => {
                json!({"path":path, "invalid":reason})
            },
            Err(error) => json!({"error":error.to_string()}),
        }
    }
}

pub(crate) fn body_identity(text: &str) -> String {
    let mut lines = source_lines::split_lines(text);
    let mut start = 0;
    if let Some(first) = lines.next().filter(|line| line.trim_ascii() == "---") {
        start = first.len();
        for line in lines {
            start += line.len();
            if line.trim_ascii() == "---" {
                break;
            }
        }
    }
    facts::source_digest(&text[start..])
}
