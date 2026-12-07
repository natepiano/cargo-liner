use std::ops::Deref;
use std::ops::DerefMut;

use super::Cargo;
use super::crates_io_release::CratesIoReleaseState;
use super::vendored_package::VendoredPackage;
use crate::lint::LintRuns;
use crate::project::ProjectInfo;

/// Rust-specific project data shared by both `Workspace` and `Package`.
/// Derefs to `ProjectInfo` for uniform metadata access.
#[derive(Clone, Default)]
pub(crate) struct RustInfo {
    pub project_info: ProjectInfo,
    pub cargo:        Cargo,
    pub vendored:     Vec<VendoredPackage>,
    pub lint_runs:    LintRuns,
    pub crates_io:    CratesIoReleaseState,
}

impl RustInfo {
    pub(crate) fn vendored(&self) -> &[VendoredPackage] { &self.vendored }

    pub(crate) const fn vendored_mut(&mut self) -> &mut Vec<VendoredPackage> { &mut self.vendored }
}

impl Deref for RustInfo {
    type Target = ProjectInfo;

    fn deref(&self) -> &ProjectInfo { &self.project_info }
}

impl DerefMut for RustInfo {
    fn deref_mut(&mut self) -> &mut ProjectInfo { &mut self.project_info }
}
