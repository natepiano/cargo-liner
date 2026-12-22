use std::process::Command;

use cargo_metadata::Metadata;
use cargo_metadata::PackageName;

use super::WorkspaceError;
use super::WorkspaceFacts;
use crate::constants::CARGO;
use crate::constants::METADATA_ARGS;

pub(super) fn members() -> Result<Vec<PackageName>, WorkspaceError> {
    let output = Command::new(CARGO)
        .args(METADATA_ARGS)
        .output()
        .map_err(|error| WorkspaceError::Metadata(error.to_string()))?;
    if !output.status.success() {
        return Err(WorkspaceError::Metadata(
            String::from_utf8_lossy(&output.stderr).trim().into(),
        ));
    }
    let metadata: Metadata = serde_json::from_slice(&output.stdout)
        .map_err(|error| WorkspaceError::Metadata(error.to_string()))?;
    let facts = WorkspaceFacts::from(metadata);
    Ok(facts
        .metadata()
        .workspace_packages()
        .into_iter()
        .map(|member| member.name.clone())
        .collect())
}
