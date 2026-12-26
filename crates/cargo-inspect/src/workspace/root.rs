use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

use cargo_metadata::PackageName;

use super::DevUse;
use super::WorkspaceError;
use super::manifest::DevTable;
use super::manifest::ManifestError;
use super::metadata;
use crate::constants::FLAG_SHOW_TOPLEVEL;
use crate::constants::GIT;

pub(crate) struct OpenedWorkspace {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "Phase 8 passes the dev table to the command planner"
        )
    )]
    pub(super) dev: DevTable,
    caller:         PathBuf,
}

impl OpenedWorkspace {
    pub(super) fn read(
        root: &Path,
        caller: PathBuf,
        usage: DevUse,
    ) -> Result<Self, WorkspaceError> {
        let path = root.join("Cargo.toml");
        if !path.is_file() {
            return Err(WorkspaceError::MissingManifest(root.to_owned()));
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|source| WorkspaceError::ReadManifest { source })?;
        let dev = DevTable::parse(&text, usage).map_err(|source| match source {
            ManifestError::Prebuild(_) => WorkspaceError::Prebuild { path, source },
            _ => WorkspaceError::InvalidManifest { source },
        })?;
        Ok(Self { dev, caller })
    }

    pub(crate) fn members(&self) -> Result<Vec<PackageName>, WorkspaceError> {
        metadata::members(&self.caller)
    }
}

pub(crate) fn open(usage: DevUse) -> Result<OpenedWorkspace, WorkspaceError> {
    let caller =
        std::env::current_dir().map_err(|source| WorkspaceError::CurrentDirectory { source })?;
    let root = Command::new(GIT)
        .args(["rev-parse", FLAG_SHOW_TOPLEVEL])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|mut output| {
            if output.stdout.last() == Some(&b'\n') {
                output.stdout.pop();
            }
            PathBuf::from(OsString::from_vec(output.stdout))
        });
    OpenedWorkspace::read(root.as_deref().unwrap_or(&caller), caller.clone(), usage)
}
