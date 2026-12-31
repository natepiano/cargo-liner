use super::ProjectFields;
use super::RootItem;
use super::RustProject;
use super::VendoredPackage;

#[derive(Debug)]
pub(crate) struct CannotVendorWorktreeGroup;

impl TryFrom<&RootItem> for VendoredPackage {
    type Error = CannotVendorWorktreeGroup;

    fn try_from(root_item: &RootItem) -> Result<Self, Self::Error> {
        match root_item {
            RootItem::Rust(RustProject::Package(package)) => Ok(Self {
                path:            package.path.clone(),
                name:            package.name().map(String::from),
                worktree_status: package.worktree_status.clone(),
                project_info:    package.rust.project_info.clone(),
                cargo:           package.rust.cargo.clone(),
                crates_io:       package.rust.crates_io.clone(),
            }),
            RootItem::Rust(RustProject::Workspace(workspace)) => Ok(Self {
                path: workspace.path().clone(),
                name: workspace.name().map(String::from),
                worktree_status: workspace.worktree_status().clone(),
                cargo: workspace.cargo.clone(),
                ..Self::default()
            }),
            RootItem::NonRust(project) => Ok(Self {
                path: project.path().clone(),
                name: project.name().map(String::from),
                ..Self::default()
            }),
            RootItem::Worktrees(_) => Err(CannotVendorWorktreeGroup),
        }
    }
}
