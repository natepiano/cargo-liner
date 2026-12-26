use std::collections::BTreeMap;
use std::collections::BTreeSet;

use proc_macro2::LineColumn;

use crate::fixes::imports::ConditionalAttributes;
use crate::fixes::imports::ScopeKind;

/// The namespace that a lookup reads. A call uses the value namespace, and the module name in
/// front of `::` uses the type namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Namespace {
    Value,
    Type,
}

/// What one declaration of a name binds. An item that binds both namespaces has two
/// declarations.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NameBinding {
    /// A function, another value item, a parameter or a pattern binding.
    Local,
    /// The start of the `use` item of a function.
    FunctionImport(LineColumn),
    /// The crate path of a module that an item or an import binds.
    Module(Vec<String>),
    /// The crate path of the module whose name the rewrite of a function import binds in the
    /// scope of the import.
    WrittenModule(Vec<String>),
    /// The names of the variants, which a glob of the enum brings in.
    Enum(Vec<String>),
    Type,
    /// An import or a glob that can bind the name in each namespace.
    Unresolved,
}

struct Declaration {
    binding: NameBinding,
    gates:   ConditionalAttributes,
}

impl Declaration {
    /// Whether the source binds the name in `namespace` at this declaration.
    const fn is_known_in(&self, namespace: Namespace) -> bool {
        matches!(
            (&self.binding, namespace),
            (
                NameBinding::Local | NameBinding::FunctionImport(_),
                Namespace::Value
            ) | (
                NameBinding::Module(_) | NameBinding::Enum(_) | NameBinding::Type,
                Namespace::Type
            )
        )
    }
}

/// Whether a scope has a glob that can bring in a function or a module and that names no
/// enclosing module of the file. The glob of a module counts only when a glob of a block leads to
/// that module. The glob of a block hides the names of the outer scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UnfollowedGlob {
    Present,
    Absent,
}

pub(super) struct LexicalScope {
    kind:                              ScopeKind,
    /// The parameters and pattern bindings, each with the gates of its `let`.
    variables:                         BTreeMap<String, ConditionalAttributes>,
    declarations:                      BTreeMap<String, Vec<Declaration>>,
    /// The inline `mod` nesting depth of each enclosing module that a glob names, as in
    /// `use super::*`. Depth 0 is the file scope.
    pub(super) enclosing_module_globs: Vec<usize>,
    pub(super) unfollowed_glob:        UnfollowedGlob,
}

impl LexicalScope {
    pub(super) const fn new(kind: ScopeKind) -> Self {
        Self {
            kind,
            variables: BTreeMap::new(),
            declarations: BTreeMap::new(),
            enclosing_module_globs: Vec::new(),
            unfollowed_glob: UnfollowedGlob::Absent,
        }
    }

    /// An ungated variable of the same name stays: it hides the outer names in every build.
    pub(super) fn bind_variables(
        &mut self,
        names: BTreeSet<String>,
        gates: &ConditionalAttributes,
    ) {
        for name in names {
            if gates.is_empty() {
                self.variables.insert(name, gates.clone());
            } else {
                self.variables.entry(name).or_insert_with(|| gates.clone());
            }
        }
    }

    pub(super) fn declare(
        &mut self,
        name: String,
        binding: NameBinding,
        gates: &ConditionalAttributes,
    ) {
        self.declarations
            .entry(name)
            .or_default()
            .push(Declaration {
                binding,
                gates: gates.clone(),
            });
    }
}

/// Whether a name lookup found a binding that every build has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LookupProgress {
    Complete,
    Incomplete,
}

/// The bindings of one name in `namespace` that some build can reach, from the nearest scope
/// outward.
struct NameLookup<'a> {
    namespace: Namespace,
    bindings:  Vec<&'a NameBinding>,
}

impl<'a> NameLookup<'a> {
    fn add(&mut self, binding: &'a NameBinding) {
        if !self.bindings.contains(&binding) {
            self.bindings.push(binding);
        }
    }

    fn add_variable(&mut self, gates: &ConditionalAttributes) -> LookupProgress {
        match self.namespace {
            Namespace::Value => {
                self.add(&NameBinding::Local);
                if gates.is_empty() {
                    LookupProgress::Complete
                } else {
                    LookupProgress::Incomplete
                }
            },
            Namespace::Type => LookupProgress::Incomplete,
        }
    }

    /// Adds the declarations of one name in one scope. A `NameBinding::Unresolved` that exists
    /// in each build of a known binding cannot bind the same namespace (E0252 or E0255), so it
    /// is not a target. A `NameBinding::WrittenModule` does not end the lookup, because
    /// `preserved_imports` or `kept_imports` can still stop its rewrite.
    fn add_declarations(&mut self, declarations: &'a [Declaration]) -> LookupProgress {
        let mut lookup_progress = LookupProgress::Incomplete;
        for declaration in declarations {
            if declaration.is_known_in(self.namespace) {
                self.add(&declaration.binding);
                if declaration.gates.is_empty() {
                    lookup_progress = LookupProgress::Complete;
                }
                continue;
            }
            let is_target = match declaration.binding {
                NameBinding::Unresolved => !declarations.iter().any(|other| {
                    other.is_known_in(self.namespace)
                        && declaration.gates.is_subset_of(&other.gates)
                }),
                NameBinding::WrittenModule(_) => self.namespace == Namespace::Type,
                _ => false,
            };
            if is_target {
                self.add(&declaration.binding);
            }
        }
        lookup_progress
    }
}

pub(super) enum ResolvedName {
    /// The start of the `use` item that a call uses in every build.
    Import(LineColumn),
    /// The start of the `use` item that a call uses in every build. The module name of the rewrite
    /// can name a different module at the call.
    KeptImport(LineColumn),
    /// The call can reach a binding other than the import.
    PreservedName,
    NoImport,
}

/// The scopes that enclose the visited node. There is always an `active_scope`, even at the
/// root, so entering and leaving nested scopes cannot silently discard a local binding.
pub(super) struct LexicalScopes {
    pub(super) active_scope: LexicalScope,
    enclosing_scopes:        Vec<LexicalScope>,
}

impl LexicalScopes {
    pub(super) const fn new() -> Self {
        Self {
            active_scope:     LexicalScope::new(ScopeKind::Module),
            enclosing_scopes: Vec::new(),
        }
    }

    pub(super) fn enter(&mut self, scope: LexicalScope) {
        let enclosing = std::mem::replace(&mut self.active_scope, scope);
        self.enclosing_scopes.push(enclosing);
    }

    pub(super) fn enter_with(&mut self, variables: BTreeSet<String>) {
        let mut scope = LexicalScope::new(ScopeKind::Block);
        scope.bind_variables(variables, &ConditionalAttributes::default());
        self.enter(scope);
    }

    pub(super) fn exit(&mut self) {
        if let Some(enclosing) = self.enclosing_scopes.pop() {
            self.active_scope = enclosing;
        }
    }

    /// Removes the variables of all scopes. An item in a block does not see them.
    pub(super) fn take_variables(&mut self) -> Vec<BTreeMap<String, ConditionalAttributes>> {
        self.scopes_mut()
            .map(|scope| std::mem::take(&mut scope.variables))
            .collect()
    }

    /// Puts back the result of `take_variables`, which has one entry for each scope.
    pub(super) fn restore_variables(
        &mut self,
        variables_by_scope: Vec<BTreeMap<String, ConditionalAttributes>>,
    ) {
        for (scope, variables) in self.scopes_mut().zip(variables_by_scope) {
            scope.variables = variables;
        }
    }

    /// The import that a call of `name` uses. `written_modules` holds the crate path of the module
    /// that the rewrite of each import names, by the start of the `use` item.
    pub(super) fn resolve(
        &self,
        name: &str,
        written_modules: &BTreeMap<LineColumn, Vec<String>>,
    ) -> ResolvedName {
        let bindings = self.lookup(name, Namespace::Value);
        let Some(start) = bindings.iter().find_map(|binding| match binding {
            NameBinding::FunctionImport(start) => Some(*start),
            _ => None,
        }) else {
            return ResolvedName::NoImport;
        };
        if bindings.len() > 1 {
            return ResolvedName::PreservedName;
        }
        if written_modules
            .get(&start)
            .is_none_or(|module_path| self.reaches_module(module_path))
        {
            ResolvedName::Import(start)
        } else {
            ResolvedName::KeptImport(start)
        }
    }

    /// Whether each binding of the last segment of `module_path` that the lookup reaches is that
    /// module. The rewrite can then write the segment in front of `::` or in an import here.
    pub(super) fn reaches_module(&self, module_path: &[String]) -> bool {
        module_path.last().is_some_and(|module_name| {
            self.lookup(module_name, Namespace::Type)
                .into_iter()
                .all(|binding| {
                    matches!(
                        binding,
                        NameBinding::Module(path) | NameBinding::WrittenModule(path)
                            if path.as_slice() == module_path
                    )
                })
        })
    }

    /// Whether the lookup reaches a value `name` other than the import at `own_import`, which the
    /// rewrite removes.
    pub(super) fn binds_value(&self, name: &str, own_import: Option<LineColumn>) -> bool {
        self.lookup(name, Namespace::Value)
            .into_iter()
            .any(|binding| match binding {
                NameBinding::FunctionImport(start) => Some(*start) != own_import,
                _ => true,
            })
    }

    /// Goes outward until each build has a binding of `name`, or until the enclosing module.
    pub(super) fn lookup(&self, name: &str, namespace: Namespace) -> Vec<&NameBinding> {
        let mut name_lookup = NameLookup {
            namespace,
            bindings: Vec::new(),
        };
        for scope in self.scopes().rev() {
            if self.look_in_scope(scope, scope.kind, name, &mut name_lookup)
                == LookupProgress::Complete
                || scope.kind == ScopeKind::Module
            {
                break;
            }
        }
        name_lookup.bindings
    }

    /// Adds what `scope` binds, and then what its globs bring in from an enclosing module. Only
    /// a block has a glob to its own module, and each other glob names a module nearer the file
    /// scope, so the recursion ends. `origin` is the kind of the scope whose globs lead to
    /// `scope`, or the kind of `scope` itself.
    fn look_in_scope<'a>(
        &'a self,
        scope: &'a LexicalScope,
        origin: ScopeKind,
        name: &str,
        name_lookup: &mut NameLookup<'a>,
    ) -> LookupProgress {
        if let Some(gates) = scope.variables.get(name)
            && name_lookup.add_variable(gates) == LookupProgress::Complete
        {
            return LookupProgress::Complete;
        }
        if let Some(declarations) = scope.declarations.get(name)
            && name_lookup.add_declarations(declarations) == LookupProgress::Complete
        {
            return LookupProgress::Complete;
        }
        for depth in &scope.enclosing_module_globs {
            let enclosing_module = self
                .scopes()
                .filter(|enclosing| enclosing.kind == ScopeKind::Module)
                .nth(*depth);
            if let Some(enclosing_module) = enclosing_module
                && self.look_in_scope(enclosing_module, origin, name, name_lookup)
                    == LookupProgress::Complete
            {
                return LookupProgress::Complete;
            }
        }
        if origin == ScopeKind::Block && scope.unfollowed_glob == UnfollowedGlob::Present {
            name_lookup.add(&NameBinding::Unresolved);
        }
        LookupProgress::Incomplete
    }

    /// From the file scope to `active_scope`.
    fn scopes(&self) -> impl DoubleEndedIterator<Item = &LexicalScope> {
        self.enclosing_scopes
            .iter()
            .chain(std::iter::once(&self.active_scope))
    }

    fn scopes_mut(&mut self) -> impl Iterator<Item = &mut LexicalScope> {
        self.enclosing_scopes
            .iter_mut()
            .chain(std::iter::once(&mut self.active_scope))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::LexicalScopes;
    use super::NameBinding;
    use super::Namespace;
    use crate::fixes::imports::ConditionalAttributes;

    #[test]
    fn active_root_and_enclosing_scopes_never_drop_local_bindings() {
        let mut scopes = LexicalScopes::new();
        scopes.exit();
        scopes.active_scope.bind_variables(
            BTreeSet::from(["run".to_string()]),
            &ConditionalAttributes::default(),
        );
        assert_eq!(
            scopes.lookup("run", Namespace::Value),
            [&NameBinding::Local]
        );
        scopes.enter_with(BTreeSet::from(["nested".to_string()]));
        assert_eq!(
            scopes.lookup("run", Namespace::Value),
            [&NameBinding::Local]
        );
        assert_eq!(
            scopes.lookup("nested", Namespace::Value),
            [&NameBinding::Local]
        );
        scopes.exit();
        assert_eq!(
            scopes.lookup("run", Namespace::Value),
            [&NameBinding::Local]
        );
        assert_eq!(
            scopes.lookup("nested", Namespace::Value),
            [] as [&NameBinding; 0]
        );
    }
}
