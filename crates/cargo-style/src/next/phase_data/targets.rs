//! Read which Cargo targets the ticket's crate builds at its base.

use serde::Serialize;
use toml::Value;

use super::PhaseDataFailure;
use super::base_tree::BaseTree;
use crate::finding_source::FindingSource;
use crate::sites;
use crate::tip_view;

/// The Cargo targets of a crate, as the phase names them.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum CrateTargets {
    /// The manifest has no `[package]` table: a workspace root.
    NoPackage,
    /// The manifest has a `[lib]` table, or `src/lib.rs` exists.
    Library,
    /// The package builds binaries only.
    BinaryOnly,
}

impl CrateTargets {
    pub(super) fn read(
        source: &mut FindingSource<'_>,
        base: &BaseTree<'_>,
        member: &str,
    ) -> Result<Self, PhaseDataFailure> {
        let path = tip_view::join_repo(member, "Cargo.toml");
        let text = base.text(source, &path)?;
        let manifest = sites::read_toml_1_0(&text)
            .map_err(|error| PhaseDataFailure::Manifest { path, error })?;
        Ok(
            if !matches!(manifest.get("package"), Some(Value::Table(_))) {
                Self::NoPackage
            } else if matches!(manifest.get("lib"), Some(Value::Table(_)))
                || base.has_entry(&tip_view::join_repo(member, "src/lib.rs"))
            {
                Self::Library
            } else {
                Self::BinaryOnly
            },
        )
    }
}
