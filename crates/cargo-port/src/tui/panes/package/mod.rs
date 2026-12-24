#[cfg(test)]
mod ci_count_tests;
mod constants;
#[cfg(test)]
mod disk_loading_tests;
mod pane;
#[cfg(test)]
mod readability_tests;

pub use pane::PackageContent;
pub use pane::PackagePane;
pub(super) use pane::manifest_error_lines;
pub(super) use pane::package_content_height;
pub(super) use pane::package_lower_metadata_height;
