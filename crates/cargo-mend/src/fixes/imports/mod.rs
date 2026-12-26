mod chain_edits;
mod conditional_attributes;
mod gate_tracking;
mod import_block;
mod import_condition;
mod import_scan;
mod module_imports;
mod path;
mod scan;
mod scope_kind;
mod use_binding;

pub(super) use chain_edits::ChainEdits;
pub(super) use conditional_attributes::ConditionalAttributes;
pub(super) use conditional_attributes::expr_attributes;
pub(super) use conditional_attributes::is_conditional;
pub(super) use conditional_attributes::item_attributes;
pub(super) use gate_tracking::GateSource;
pub(super) use gate_tracking::GateTracking;
pub(super) use gate_tracking::foreign_item_attributes;
pub(super) use gate_tracking::gate_tracking_visit;
pub(super) use gate_tracking::impl_item_attributes;
pub(super) use gate_tracking::item_gate_attributes;
pub(super) use gate_tracking::pattern_attributes;
pub(super) use gate_tracking::trait_item_attributes;
pub(super) use gate_tracking::type_attributes;
pub(super) use import_block::ImportBlock;
pub(super) use import_scan::AppliedEdits;
pub(super) use import_scan::FixSetPresence;
pub(super) use import_scan::ImportGroup;
pub(super) use import_scan::ImportScan;
pub(super) use import_scan::OwnedFix;
pub(super) use import_scan::TaggedFix;
pub(super) use import_scan::UseFix;
pub(super) use import_scan::ValidatedFixSet;
pub(super) use import_scan::apply_fixes;
pub(super) use module_imports::ImportMove;
pub(super) use module_imports::ImportPlan;
pub(super) use module_imports::ImportProposal;
pub(super) use module_imports::ImportReservation;
pub(super) use module_imports::ModuleContext;
pub(super) use module_imports::ModuleImports;
pub(super) use module_imports::RewrittenPaths;
pub(super) use module_imports::names_external_crate;
pub(super) use module_imports::plan_module_imports;
pub(super) use path::ImportSource;
pub(super) use scan::scan_selection;
pub(super) use scope_kind::ScopeKind;
use syn::UseTree;
pub(super) use use_binding::BindingSpelling;
pub(super) use use_binding::UseBinding;
pub(super) use use_binding::path_segments;

pub(super) fn collect_use_bindings(tree: &UseTree) -> Vec<UseBinding> {
    use_binding::collect_use_bindings(tree)
}
