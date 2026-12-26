use std::path::PathBuf;

use super::manifest::ManifestError;
use crate::constants::PREFIX;

#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkspaceError {
    #[error("{PREFIX} {0} has no Cargo.toml; verify.sh checks Cargo repositories only")]
    MissingManifest(PathBuf),
    #[error(transparent)]
    CurrentDirectory { source: std::io::Error },
    #[error("{}", ManifestError::Features)]
    ReadManifest { source: std::io::Error },
    #[error(transparent)]
    InvalidManifest { source: ManifestError },
    #[error("prebuild: {path}: {source}")]
    Prebuild {
        path:   PathBuf,
        source: ManifestError,
    },
    #[error("{PREFIX} cargo metadata: {source}")]
    StartMetadata { source: std::io::Error },
    #[error("{PREFIX} cargo metadata: {stderr}")]
    MetadataFailed { stderr: String },
    #[error("{PREFIX} cargo metadata: {source}")]
    InvalidMetadata { source: serde_json::Error },
}

#[cfg(test)]
#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
#[error("unknown package: {0}")]
pub(crate) struct UnknownPackage(pub(crate) String);
