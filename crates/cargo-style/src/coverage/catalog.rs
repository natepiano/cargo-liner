//! Read the coverage policy and pin identities from the same catalog.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;
use sha2::Digest as _;
use sha2::Sha256;

use super::CoverageError;
use super::lint::LintTool;
use crate::outside_reads;
use crate::rule_snapshot::CandidateSurface;
use crate::rule_snapshot::Family;
use crate::rule_snapshot::RuleFamily;
use crate::rule_snapshot::RuleSnapshot;
use crate::rule_snapshot::Surface;
use crate::sites::Catalog;
use crate::sites::Reach;
use crate::sites::Rule;
use crate::sites::RulePolicy;
use crate::sites::Tier;
use crate::support::digest_encoding;

#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
pub(super) enum Mechanism {
    Lint(LintTool),
    Manual,
}

#[derive(Deserialize)]
pub(super) struct CoverageRule {
    blob:                 String,
    reach:                Reach,
    #[serde(flatten)]
    pub(super) policy:    RulePolicy,
    pub(super) mechanism: Mechanism,
}

impl CoverageRule {
    pub(super) fn from_native(rule: &Rule) -> Self {
        let mechanism = match rule.mechanism.as_str() {
            "clippy" => Mechanism::Lint(LintTool::Clippy),
            "mend" => Mechanism::Lint(LintTool::Mend),
            "rustfmt" => Mechanism::Lint(LintTool::Rustfmt),
            _ => Mechanism::Manual,
        };
        Self {
            blob: rule.pin.clone(),
            reach: rule.reach.clone(),
            policy: rule.policy,
            mechanism,
        }
    }

    pub(super) fn check_native(&self, id: &str, rule: &Rule) -> Result<(), CoverageError> {
        let same_pin = self.blob == rule.pin;
        if same_pin && self.reach == rule.reach && self.policy == rule.policy {
            Ok(())
        } else {
            Err(CoverageError::InconsistentRule(id.to_owned()))
        }
    }

    pub(super) fn has_uncovered(&self) -> bool {
        self.policy.tier == Tier::B
            && self.policy.surface == CandidateSurface::Declared(Surface::Partial)
    }

    pub(super) const fn family_name(&self) -> Option<&'static str> {
        match self.policy.family {
            RuleFamily::Known(Family::Modules) => Some("modules"),
            RuleFamily::Known(Family::Names) => Some("names"),
            RuleFamily::Known(Family::Types) => Some("types"),
            RuleFamily::Known(Family::Values) => Some("values"),
            RuleFamily::Unspecified => None,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct CoverageCatalog {
    pub(super) rules: BTreeMap<String, CoverageRule>,
}

/// The coverage policy, the pin identities and the digest of the snapshot bytes.
pub(super) struct RuleInputs {
    pub(super) catalog: CoverageCatalog,
    pub(super) pins:    RuleSnapshot,
    pub(super) digest:  String,
}

impl CoverageCatalog {
    pub(super) fn from_native(native: &Catalog) -> Self {
        Self {
            rules: native
                .classified_rules()
                .map(|rule| (rule.id.clone(), CoverageRule::from_native(rule)))
                .collect(),
        }
    }

    pub(super) fn read(path: &Path) -> Result<RuleInputs, CoverageError> {
        let bytes = outside_reads::read(path).map_err(CoverageError::OpenRules)?;
        let snapshot: Value = serde_json::from_slice(&bytes).map_err(CoverageError::DecodeRules)?;
        let catalog =
            serde_json::from_value(snapshot.clone()).map_err(CoverageError::DecodeRules)?;
        let pins = serde_json::from_value(snapshot).map_err(CoverageError::DecodeRules)?;
        Ok(RuleInputs {
            catalog,
            pins,
            digest: digest_encoding::hexadecimal(&Sha256::digest(&bytes)),
        })
    }
}
