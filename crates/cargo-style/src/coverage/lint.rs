//! Read the saved workspace lint that matches the committed configuration.

use std::collections::BTreeMap;
use std::path::PathBuf;

use rusqlite::Connection;
use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use serde::Serialize;
use sha2::Digest as _;
use sha2::Sha256;
use toml::Table;

use super::CoverageError;
use super::constants::MEND_GLOBAL_CONFIG;
use super::constants::MEND_REPO_CONFIG;
use crate::facts;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::SourceText;
use crate::finding_source::TreeEntries;
use crate::outside_reads;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LintTool {
    Clippy,
    Rustfmt,
    Mend,
}

impl LintTool {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Clippy => "clippy",
            Self::Rustfmt => "rustfmt",
            Self::Mend => "mend",
        }
    }

    fn covers_config(self, path: &str, name: &str) -> bool {
        let names = match self {
            Self::Clippy => ["clippy.toml", ".clippy.toml"],
            Self::Rustfmt => ["rustfmt.toml", ".rustfmt.toml"],
            Self::Mend => ["mend.toml", ".mend.toml"],
        };
        names.contains(&name) || self == Self::Mend && path == MEND_REPO_CONFIG
    }
}

pub(super) enum LintCoverage {
    NeverRun,
    Stale,
    Failed(i64),
    Passed {
        run:         i64,
        diagnostics: BTreeMap<String, usize>,
        pins:        BTreeMap<String, String>,
    },
}

impl LintCoverage {
    pub(super) const fn run(&self) -> Option<i64> {
        match self {
            Self::NeverRun | Self::Stale => None,
            Self::Failed(run) | Self::Passed { run, .. } => Some(*run),
        }
    }

    pub(super) fn read(
        connection: &Connection,
        tool: LintTool,
        tree: &str,
        config: &str,
    ) -> Result<Self, CoverageError> {
        let matching = connection.query_row(
            "SELECT passed,diagnostics_json,rule_blobs_json,id FROM lint_runs
             WHERE tool=?1 AND scope='workspace' AND tree=?2 AND config_hash=?3 ORDER BY id DESC LIMIT 1",
            [tool.name(), tree, config],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,row.get::<_,i64>(3)?)),
        ).optional()?;
        if let Some((passed, diagnostics, pins, run)) = matching {
            let diagnostics =
                serde_json::from_str(&diagnostics).map_err(|source| CoverageError::LintJson {
                    column: "diagnostics_json",
                    source,
                })?;
            let pins = serde_json::from_str(&pins).map_err(|source| CoverageError::LintJson {
                column: "rule_blobs_json",
                source,
            })?;
            return Ok(if passed {
                Self::Passed {
                    diagnostics,
                    pins,
                    run,
                }
            } else {
                Self::Failed(run)
            });
        }
        let has_runs: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM lint_runs WHERE tool=?1 AND scope='workspace')",
            [tool.name()],
            |row| row.get(0),
        )?;
        Ok(if has_runs {
            Self::Stale
        } else {
            Self::NeverRun
        })
    }
}

pub(crate) fn config_digest(
    source: &mut FindingSource<'_>,
    tree: &TreeEntries,
    tool: LintTool,
) -> Result<String, CoverageError> {
    let mut inputs = Vec::new();
    for (path, entry) in tree {
        if entry.kind != EntryKind::Blob {
            continue;
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        if tool.covers_config(path, name) {
            inputs.push((path.as_str(), entry.object.clone()));
        }
        if name == "Cargo.toml" && tool != LintTool::Rustfmt {
            let SourceText::Utf8(text) = source.source(&entry.object)? else {
                return Err(CoverageError::UnreadableLintManifest(path.clone()));
            };
            let manifest: Table = toml::from_str(text.lines.text()).map_err(|source| {
                CoverageError::LintManifest {
                    path:   path.clone(),
                    source: Box::new(source),
                }
            })?;
            let lints = manifest.get("workspace").and_then(|item| item.get("lints"));
            let mend = if tool == LintTool::Mend {
                manifest
                    .get("package")
                    .and_then(|item| item.get("metadata"))
                    .and_then(|item| item.get("mend"))
            } else {
                None
            };
            let mut configuration = serde_json::json!({ "lints": lints, "mend": mend });
            configuration.sort_all_objects();
            inputs.push((path.as_str(), facts::spaced_python_json(&configuration)?));
        }
    }
    if tool == LintTool::Mend
        && let Some(path) = mend_global_config()
        && outside_reads::is_file(&path)
    {
        let bytes = outside_reads::read(&path)
            .map_err(|source| CoverageError::GlobalLintConfig { path, source })?;
        let digest = facts::hexadecimal(&Sha256::digest(bytes));
        inputs.push(("global:cargo-mend/config.toml", digest));
    }
    Ok(facts::python_json_digest(&inputs)?)
}

/// The path of the global cargo-mend configuration, which may not exist.
pub(super) fn mend_global_config() -> Option<PathBuf> {
    outside_reads::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| outside_reads::home_dir().map(|home| home.join(".config")))
        .map(|root| root.join(MEND_GLOBAL_CONFIG))
}
