use std::path::Path;
use std::process::Command;

use cargo_metadata::Metadata;
use cargo_metadata::PackageName;

use super::WorkspaceError;
use super::WorkspaceFacts;
use crate::constants::CARGO;
use crate::constants::METADATA_ARGS;

pub(super) fn members(caller: &Path) -> Result<Vec<PackageName>, WorkspaceError> {
    let output = Command::new(CARGO)
        .current_dir(caller)
        .args(METADATA_ARGS)
        .output()
        .map_err(|source| WorkspaceError::StartMetadata { source })?;
    if !output.status.success() {
        return Err(WorkspaceError::MetadataFailed {
            stderr: String::from_utf8_lossy(&output.stderr).trim().into(),
        });
    }
    let metadata: Metadata = serde_json::from_slice(&output.stdout)
        .map_err(|source| WorkspaceError::InvalidMetadata { source })?;
    let facts = WorkspaceFacts::from(metadata);
    Ok(facts
        .metadata()
        .workspace_packages()
        .into_iter()
        .map(|member| member.name.clone())
        .collect())
}
