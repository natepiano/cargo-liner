//! Select verification stages and packages from the source snapshot.

use std::collections::BTreeSet;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use serde::Deserialize;
use serde::Serialize;
use toml::Table;

use super::RequestError;
use crate::finding_source::EntryKind;
use crate::finding_source::FindingSource;
use crate::finding_source::FindingSourceFailure;
use crate::finding_source::TreeBlobs;
use crate::finding_source::TreeEntries;

const MANIFEST: &str = "Cargo.toml";
const BUILD_PATHS: [&str; 3] = [".rs", MANIFEST, "Cargo.lock"];

#[derive(Deserialize)]
pub(super) struct VerifyInput {
    pub(super) repo:     PathBuf,
    pub(super) snapshot: String,
    /// Item 1691 supplies the assigned ticket's crate and its changed paths.
    #[serde(rename = "crate")]
    krate:               String,
    changed:             Vec<String>,
}

#[derive(Serialize)]
pub(super) struct VerifyPlan {
    pub(super) tree:  String,
    pub(super) steps: Vec<VerifyStep>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    Check,
    Lint,
    Test,
}

#[derive(Deserialize, PartialEq, Eq, Serialize)]
pub(super) struct VerifyStep {
    stage:   Stage,
    /// An empty package name selects workspace verification.
    package: String,
}

impl VerifyPlan {
    pub(super) fn read(input: &VerifyInput) -> Result<Self, RequestError> {
        let mut source = FindingSource::open(&input.repo)?;
        let tree = source.tree_id(&input.snapshot)?.to_owned();
        let TreeBlobs::Listed(entries) = source.tree(&input.snapshot)? else {
            return Err(FindingSourceFailure::UndecodableSyncedTree(input.snapshot.clone()).into());
        };
        let entries = Rc::clone(entries);
        let mut manifests = BTreeSet::from([Path::new(&input.krate).join(MANIFEST)]);
        manifests.extend(
            input
                .changed
                .iter()
                .filter(|path| BUILD_PATHS.iter().any(|suffix| path.ends_with(suffix)))
                .map(|path| manifest_for_path(&entries, Path::new(path))),
        );
        let mut packages = manifests
            .iter()
            .map(|path| package_name(&mut source, &entries, path))
            .collect::<Result<BTreeSet<_>, _>>()?;
        if packages.contains("") {
            packages = BTreeSet::from([String::new()]);
        }
        let steps = [Stage::Check, Stage::Lint, Stage::Test]
            .into_iter()
            .flat_map(|stage| {
                packages
                    .iter()
                    .cloned()
                    .map(move |package| VerifyStep { stage, package })
            })
            .collect();
        Ok(Self { tree, steps })
    }
}

fn manifest_for_path(entries: &TreeEntries, path: &Path) -> PathBuf {
    path.ancestors()
        .skip(1)
        .map(|directory| directory.join(MANIFEST))
        .find(|candidate| manifest_blob(entries, candidate).is_some())
        .unwrap_or_else(|| PathBuf::from(MANIFEST))
}

fn manifest_blob<'a>(entries: &'a TreeEntries, path: &Path) -> Option<&'a str> {
    let path = path.strip_prefix(".").unwrap_or(path).to_str()?;
    entries
        .get(path)
        .filter(|entry| entry.kind != EntryKind::Directory)
        .map(|entry| entry.object.as_str())
}

fn package_name(
    source: &mut FindingSource<'_>,
    entries: &TreeEntries,
    path: &Path,
) -> Result<String, RequestError> {
    let Some(blob) = manifest_blob(entries, path) else {
        return Ok(String::new());
    };
    let manifest: Table =
        toml::from_str(source.text(blob)?).map_err(|source| RequestError::Manifest {
            path:   path.display().to_string(),
            source: Box::new(source),
        })?;
    Ok(manifest
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .to_owned())
}
