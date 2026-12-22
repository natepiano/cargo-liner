use std::path::PathBuf;

use crate::constants::PREFIX;

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkspaceError {
    #[error("{PREFIX} {0} has no Cargo.toml; verify.sh checks Cargo repositories only")]
    MissingManifest(PathBuf),
    #[error("{0}")]
    Manifest(String),
    #[error("{PREFIX} cargo metadata: {0}")]
    Metadata(String),
}
