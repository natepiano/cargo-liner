use std::path::PathBuf;
use std::process::Command;

use cargo_metadata::PackageName;

use super::DevUse;
use super::WorkspaceError;
use super::manifest;
use super::manifest::ManifestError;
use super::metadata;
use crate::constants::GIT;

pub(crate) fn open(
    usage: DevUse,
) -> Result<impl FnOnce() -> Result<Vec<PackageName>, WorkspaceError>, WorkspaceError> {
    let root = Command::new(GIT)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|path| PathBuf::from(path.trim_end_matches('\n')))
        .map_or_else(std::env::current_dir, Ok)
        .map_err(|error| WorkspaceError::Manifest(error.to_string()))?;
    let path = root.join("Cargo.toml");
    if !path.is_file() {
        return Err(WorkspaceError::MissingManifest(root));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|_| WorkspaceError::Manifest(ManifestError::Features.to_string()))?;
    manifest::DevTable::parse(&text, usage).map_err(|error| {
        WorkspaceError::Manifest(match error {
            ManifestError::Prebuild(reason) => {
                format!("prebuild: {}: {reason}", path.display())
            },
            other => other.to_string(),
        })
    })?;
    Ok(metadata::members)
}
