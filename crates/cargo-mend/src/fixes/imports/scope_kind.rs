/// Whether a binding scope is a module, where name lookup stops, or a block,
/// which sees the names of the module around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::fixes) enum ScopeKind {
    Module,
    Block,
}
