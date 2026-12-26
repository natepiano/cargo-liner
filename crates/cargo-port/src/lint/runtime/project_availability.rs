use super::CARGO_TOML;
use super::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProjectAvailability {
    Runnable,
    Unavailable,
}

pub(super) fn project_availability(project_root: &Path) -> ProjectAvailability {
    if project_root.is_dir() && project_root.join(CARGO_TOML).is_file() {
        ProjectAvailability::Runnable
    } else {
        ProjectAvailability::Unavailable
    }
}
