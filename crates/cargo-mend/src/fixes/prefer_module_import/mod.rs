mod bare_reference;
mod descendant_imports;
mod function_imports;
mod inline_calls;
mod item_search;
mod name_lookup;
mod preserved_imports;
mod references;
mod scan;
mod support;

pub(super) use item_search::can_supply_value;
pub(super) use item_search::foreign_value_ident;
pub(super) use item_search::globs_reach_module;
pub(super) use item_search::value_ident;
pub(crate) use scan::PreferModuleImportScan;
pub(crate) use scan::scan_selection;
pub(super) use support::CrateSources;
