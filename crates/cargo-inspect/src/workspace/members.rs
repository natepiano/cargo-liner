use std::process::Command;

use cargo_metadata::PackageName;
use serde::Deserialize;

use crate::cli::Refusal;

#[derive(Deserialize)]
struct Member {
    name: PackageName,
}

#[derive(Deserialize)]
struct Workspace {
    packages: Vec<Member>,
}

pub(crate) fn members() -> Result<Vec<PackageName>, Refusal> {
    let output = Command::new(crate::constants::CARGO)
        .args(crate::constants::METADATA_ARGS)
        .output()
        .map_err(|error| Refusal::Metadata(error.to_string()))?;
    if !output.status.success() {
        return Err(Refusal::Metadata(
            String::from_utf8_lossy(&output.stderr).trim().into(),
        ));
    }
    // With --no-deps, Cargo returns only the workspace packages.
    let workspace: Workspace = serde_json::from_slice(&output.stdout)
        .map_err(|error| Refusal::Metadata(error.to_string()))?;
    Ok(workspace
        .packages
        .into_iter()
        .map(|member| member.name)
        .collect())
}
