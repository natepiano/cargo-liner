use std::ops::Deref;
use std::ops::DerefMut;
use std::path::Path;

use super::git;
use super::git::CheckoutDetection;
use super::git::WorktreeHealth;
use super::git::WorktreeStatus;
use super::nodes::ProjectFields;
use super::nodes::ProjectInfo;
use super::nodes::ProjectName;
use super::paths;
use super::paths::AbsolutePath;
use super::paths::DisplayPath;
use super::paths::RootDirectoryName;
use super::visibility::Visibility;

/// A non-Rust project (git repo without `Cargo.toml`).
/// Derefs to `ProjectInfo` for uniform metadata access.
#[derive(Clone)]
pub(crate) struct NonRustProject {
    pub(super) path:            AbsolutePath,
    pub(super) name:            ProjectName<String>,
    pub(super) worktree_status: WorktreeStatus,
    pub(super) project_info:    ProjectInfo,
}

impl NonRustProject {
    pub(crate) fn new(path: AbsolutePath, name: ProjectName<String>) -> Self {
        Self {
            path,
            name,
            worktree_status: WorktreeStatus::default(),
            project_info: ProjectInfo::default(),
        }
    }
}

impl ProjectFields for NonRustProject {
    fn path(&self) -> &AbsolutePath { &self.path }

    fn name(&self) -> ProjectName<&str> {
        match &self.name {
            ProjectName::Unnamed => ProjectName::Unnamed,
            ProjectName::Named(name) => ProjectName::Named(name),
        }
    }

    fn visibility(&self) -> Visibility { self.project_info.visibility }

    fn worktree_health(&self) -> WorktreeHealth { self.project_info.worktree_health }

    fn disk_usage_bytes(&self) -> Option<u64> { self.project_info.disk.total() }

    fn git_info(&self) -> CheckoutDetection<'_> { self.project_info.local_git_state.info() }

    fn info(&self) -> &ProjectInfo { &self.project_info }

    fn display_path(&self) -> DisplayPath { self.path.display_path() }

    fn root_directory_name(&self) -> RootDirectoryName {
        RootDirectoryName(paths::directory_leaf(self.path.as_path()))
    }

    fn worktree_status(&self) -> &WorktreeStatus { &self.worktree_status }
}

impl Deref for NonRustProject {
    type Target = ProjectInfo;

    fn deref(&self) -> &ProjectInfo { &self.project_info }
}

impl DerefMut for NonRustProject {
    fn deref_mut(&mut self) -> &mut ProjectInfo { &mut self.project_info }
}

/// Create a project entry for a non-Rust git repository (no `Cargo.toml`).
pub(crate) fn from_git_dir(project_dir: &Path) -> NonRustProject {
    let name = project_dir.file_name().map_or(ProjectName::Unnamed, |n| {
        ProjectName::Named(n.to_string_lossy().into_owned())
    });

    let mut project = NonRustProject::new(AbsolutePath::from(project_dir), name);
    project.project_info.worktree_health = git::get_worktree_health(project_dir);
    project.worktree_status = git::get_worktree_status(project_dir);
    project
}
