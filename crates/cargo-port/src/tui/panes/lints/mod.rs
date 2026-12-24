pub(in crate::tui) mod constants;
mod data;

pub use data::LintsData;
#[cfg(test)]
pub use data::LintsProjectKind;
pub use data::build_lints_data;
