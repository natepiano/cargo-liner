use std::collections::BTreeMap;
use std::collections::BTreeSet;

use proc_macro2::TokenStream;
use proc_macro2::TokenTree;
use quote::ToTokens;
use syn::File;
use syn::ItemMod;
use syn::ItemUse;
use syn::Macro;
use syn::Path;
use syn::UseTree;
use syn::visit::Visit;
use syn::visit::visit_item_mod;
use syn::visit::visit_path;

use super::function_imports::ImportTarget;
use super::function_imports::RawCandidate;
use super::inline_calls::InlineCallCandidate;
use super::item_search;
use super::scan::FileScope;
use super::support;
use crate::rust_syntax::FileModulePath;

/// Drop candidates whose rewrite changes the meaning of a name in a descendant module.
///
/// `use super::*;` in `tests.rs` makes the parent's
/// `use super::reset_scene::build_recipe;` binding visible there, so a bare
/// `build_recipe()` in `tests.rs` names it. A child can also import the binding
/// by name, as in `use super::spawn;`, or call `super::build_recipe()` directly.
/// The rewrite to `use super::reset_scene;` does not change these qualified paths.
/// The child's name then stops resolving (E0425), and mend rolls back the whole run.
/// Keep such imports.
///
/// `use super::*;` also brings the new `reset_scene` binding into the child. Keep an import, or
/// the full path of an inline call, when `Descendants::conflict_with_module` finds a different
/// `reset_scene` there.
pub(super) fn drop_candidates_reached_by_descendants(
    scope: &FileScope<'_>,
    module_to_functions: &mut BTreeMap<String, Vec<RawCandidate>>,
    inline_candidates: &mut Vec<InlineCallCandidate>,
) {
    let functions = || module_to_functions.values().flatten();
    let names: BTreeSet<&str> = functions()
        .map(|candidate| candidate.function_name.as_str())
        .chain(
            functions()
                .filter(|candidate| candidate.import_target == ImportTarget::OtherModule)
                .map(|candidate| candidate.module_name.as_str()),
        )
        .chain(
            inline_candidates
                .iter()
                .filter(|candidate| candidate.import_target == ImportTarget::OtherModule)
                .map(|candidate| candidate.module_name.as_str()),
        )
        .collect();
    if names.is_empty() {
        return;
    }
    let descendants = Descendants::collect(scope, &names);

    module_to_functions.retain(|_, functions| {
        functions.retain(|candidate| {
            let mut binding_module = scope.current_module_path.to_vec();
            binding_module.extend(candidate.inline_scope.iter().cloned());
            !descendants.use_function(&binding_module, &candidate.function_name)
                && match candidate.import_target {
                    ImportTarget::ParentModule => true,
                    ImportTarget::OtherModule => !descendants.conflict_with_module(
                        scope,
                        &binding_module,
                        &candidate.absolute_module,
                    ),
                }
        });
        !functions.is_empty()
    });
    inline_candidates.retain(|candidate| match candidate.import_target {
        ImportTarget::ParentModule => true,
        ImportTarget::OtherModule => !descendants.conflict_with_module(
            scope,
            scope.current_module_path,
            &candidate.absolute_module,
        ),
    });
}

/// The accesses in the scanned file, inline modules included, and in the files of its descendant
/// modules.
struct Descendants {
    scanned_file: ModuleBindingAccesses,
    child_files:  Vec<ModuleBindingAccesses>,
}

impl Descendants {
    /// Reads each child file whose text has one of `names`, and the child files between it and the
    /// scanned file. Their globs can supply a name that they do not use.
    fn collect(scope: &FileScope<'_>, names: &BTreeSet<&str>) -> Self {
        let current_module_path = scope.current_module_path;
        let files: Vec<_> = scope
            .module_map
            .declared_files()
            .filter_map(|(file, module_path)| {
                let FileModulePath::Known(module_path) = module_path else {
                    return None;
                };
                if module_path.len() <= current_module_path.len()
                    || !module_path.starts_with(current_module_path)
                {
                    return None;
                }
                Some((module_path, scope.crate_sources.sources.source(file).ok()?))
            })
            .collect();
        let users: Vec<&Vec<String>> = files
            .iter()
            .filter(|(_, source)| names.iter().any(|name| source.text().contains(name)))
            .map(|(module_path, _)| module_path)
            .collect();
        let child_files = files
            .iter()
            .filter(|(module_path, _)| users.iter().any(|user| user.starts_with(module_path)))
            .filter_map(|(module_path, source)| {
                Some(ModuleBindingAccesses::new(
                    module_path.clone(),
                    source.syntax().ok()?,
                ))
            })
            .collect();
        Self {
            scanned_file: ModuleBindingAccesses::new(current_module_path.to_vec(), scope.syntax),
            child_files,
        }
    }

    /// Whether a descendant needs the import of the function `name` in `binding_module`.
    /// `ReferenceCollector` visits inline modules with the rest of the file and rewrites their
    /// glob users. Thus only named imports and qualified paths count in the scanned file.
    fn use_function(&self, binding_module: &[String], name: &str) -> bool {
        self.scanned_file.names(binding_module, name)
            || self
                .child_files
                .iter()
                .any(|child_file| child_file.reaches(binding_module, name))
    }

    /// Whether an import of `absolute_module` in `binding_module` can change the meaning of its
    /// name in a descendant:
    ///
    /// - A descendant has a glob of `binding_module` and a second glob. The second glob supplies a
    ///   different module or value with that name (E0659).
    /// - A child file uses the name for an external crate, or for a module or value that a glob of
    ///   `binding_module` supplies. The new import hides that glob. `ModuleImports::collides` makes
    ///   this check for the scanned file, because it reads the whole file.
    fn conflict_with_module(
        &self,
        scope: &FileScope<'_>,
        binding_module: &[String],
        absolute_module: &[String],
    ) -> bool {
        let Some((module_name, parent)) = absolute_module.split_last() else {
            return false;
        };
        let inline_scope = &binding_module[scope.current_module_path.len()..];
        if scope.imports.imports_module(
            scope.imports.offset_for_scope(inline_scope),
            module_name,
            absolute_module,
        ) {
            // The descendants already see this module.
            return false;
        }
        let supplies_other_module = |glob: &DescendantBindingAccess| {
            item_search::supplies_other_module(
                scope.crate_sources,
                &glob.target_module,
                absolute_module,
                &glob.accessing_module,
            )
        };
        let new_import_can_supply_value = || {
            item_search::can_supply_value(scope.crate_sources, parent, module_name, binding_module)
        };
        let supplies_other_value = |glob: &DescendantBindingAccess| {
            glob.target_module != parent
                && item_search::can_supply_value(
                    scope.crate_sources,
                    &glob.target_module,
                    module_name,
                    &glob.accessing_module,
                )
                && new_import_can_supply_value()
        };
        if std::iter::once(&self.scanned_file)
            .chain(&self.child_files)
            .flat_map(|accesses| accesses.globs_beside_glob_of(binding_module))
            .any(|glob| supplies_other_module(glob) || supplies_other_value(glob))
        {
            return true;
        }
        let used_through_glob = self
            .child_files
            .iter()
            .any(|child_file| child_file.uses_through_glob(binding_module, module_name));
        let used_by_path = || {
            self.child_files
                .iter()
                .flat_map(|child_file| &child_file.accesses)
                .any(|access| access.passes_name(binding_module, module_name))
        };
        if !used_through_glob && !used_by_path() {
            return false;
        }
        (used_through_glob && scope.imports.has_external_crate(module_name))
            || self
                .scanned_file
                .globs_in(binding_module)
                .any(supplies_other_module)
            || (new_import_can_supply_value()
                && item_search::can_glob_supply_value(
                    scope.crate_sources,
                    binding_module,
                    module_name,
                ))
    }
}

/// Imports, qualified paths, and identifiers, including identifiers in macro bodies.
struct ModuleBindingAccesses {
    accesses:    Vec<DescendantBindingAccess>,
    identifiers: BTreeSet<String>,
}

impl ModuleBindingAccesses {
    fn new(module_path: Vec<String>, syntax: &File) -> Self {
        let mut collector = DescendantAccessCollector {
            module_path,
            accesses: Vec::new(),
        };
        Visit::visit_file(&mut collector, syntax);
        let mut identifiers = BTreeSet::new();
        collect_identifiers(syntax.to_token_stream(), &mut identifiers);
        Self {
            accesses: collector.accesses,
            identifiers,
        }
    }

    fn reaches(&self, binding_module: &[String], name: &str) -> bool {
        self.names(binding_module, name) || self.uses_through_glob(binding_module, name)
    }

    /// Whether the file has the identifier `name` and a glob of `binding_module`.
    fn uses_through_glob(&self, binding_module: &[String], name: &str) -> bool {
        self.identifiers.contains(name)
            && self
                .accesses
                .iter()
                .any(|access| access.is_glob_of(binding_module))
    }

    /// Whether an import or a path names the binding `name` of `binding_module`.
    fn names(&self, binding_module: &[String], name: &str) -> bool {
        self.accesses
            .iter()
            .any(|access| access.names(binding_module, name))
    }

    fn globs_in(&self, module: &[String]) -> impl Iterator<Item = &DescendantBindingAccess> {
        self.accesses.iter().filter(move |access| {
            matches!(access.binding, AccessedBinding::Glob) && access.accessing_module == module
        })
    }

    /// The globs that share a module with a different glob of `binding_module`.
    fn globs_beside_glob_of(
        &self,
        binding_module: &[String],
    ) -> impl Iterator<Item = &DescendantBindingAccess> {
        self.accesses
            .iter()
            .filter(move |access| access.is_glob_of(binding_module))
            .flat_map(move |access| {
                self.globs_in(&access.accessing_module)
                    .filter(move |glob| glob.target_module != access.target_module)
            })
    }
}

enum AccessedBinding {
    Glob,
    Named(String),
}

struct DescendantBindingAccess {
    accessing_module: Vec<String>,
    target_module:    Vec<String>,
    binding:          AccessedBinding,
}

impl DescendantBindingAccess {
    /// Whether this is a glob that can bring in a private binding of `binding_module`.
    fn is_glob_of(&self, binding_module: &[String]) -> bool {
        matches!(self.binding, AccessedBinding::Glob)
            && self.targets_ancestor()
            && self.target_module.starts_with(binding_module)
    }

    fn names(&self, binding_module: &[String], name: &str) -> bool {
        matches!(&self.binding, AccessedBinding::Named(accessed) if accessed == name)
            && self.targets_ancestor()
            && self.target_module == binding_module
    }

    /// Whether this path from a descendant goes through `name` below `binding_module`, as in
    /// `super::tools::help()`.
    fn passes_name(&self, binding_module: &[String], name: &str) -> bool {
        self.accessing_module.len() > binding_module.len()
            && self.accessing_module.starts_with(binding_module)
            && self
                .target_module
                .strip_prefix(binding_module)
                .is_some_and(|below| {
                    below.iter().any(|segment| segment == name)
                        || matches!(&self.binding, AccessedBinding::Named(accessed) if accessed == name)
                })
    }

    /// Only a descendant sees the private bindings of a module.
    fn targets_ancestor(&self) -> bool {
        self.accessing_module.len() > self.target_module.len()
            && self.accessing_module.starts_with(&self.target_module)
    }
}

struct DescendantAccessCollector {
    module_path: Vec<String>,
    accesses:    Vec<DescendantBindingAccess>,
}

impl DescendantAccessCollector {
    fn collect(&mut self, tree: &UseTree, prefix: &mut Vec<String>) {
        match tree {
            UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                self.collect(&path.tree, prefix);
                prefix.pop();
            },
            UseTree::Group(group) => {
                for item in &group.items {
                    self.collect(item, prefix);
                }
            },
            UseTree::Glob(_) => self.record(prefix, AccessedBinding::Glob),
            UseTree::Name(name) => {
                self.record(prefix, AccessedBinding::Named(name.ident.to_string()));
            },
            UseTree::Rename(rename) => {
                self.record(prefix, AccessedBinding::Named(rename.ident.to_string()));
            },
        }
    }

    fn record(&mut self, prefix: &[String], binding: AccessedBinding) {
        if let Some(target) = support::resolve_to_absolute(prefix, &self.module_path) {
            self.accesses.push(DescendantBindingAccess {
                accessing_module: self.module_path.clone(),
                target_module: target,
                binding,
            });
        }
    }

    fn record_path(&mut self, segments: &[String]) {
        if let Some((name, prefix)) = segments.split_last() {
            self.record(prefix, AccessedBinding::Named(name.clone()));
        }
    }

    fn collect_macro_paths(&mut self, tokens: TokenStream) {
        let tokens: Vec<TokenTree> = tokens.into_iter().collect();
        let mut remaining = tokens.as_slice();
        while let Some((token, tail)) = remaining.split_first() {
            remaining = tail;
            match token {
                TokenTree::Group(group) => self.collect_macro_paths(group.stream()),
                TokenTree::Ident(first) => {
                    let mut segments = vec![first.to_string()];
                    while let [
                        TokenTree::Punct(first_colon),
                        TokenTree::Punct(second_colon),
                        TokenTree::Ident(segment),
                        tail @ ..,
                    ] = remaining
                    {
                        if first_colon.as_char() != ':' || second_colon.as_char() != ':' {
                            break;
                        }
                        segments.push(segment.to_string());
                        remaining = tail;
                    }
                    if segments.len() > 1 {
                        self.record_path(&segments);
                    }
                },
                TokenTree::Punct(_) | TokenTree::Literal(_) => {},
            }
        }
    }
}

impl Visit<'_> for DescendantAccessCollector {
    fn visit_item_mod(&mut self, node: &ItemMod) {
        if node.content.is_some() {
            self.module_path.push(node.ident.to_string());
            visit_item_mod(self, node);
            self.module_path.pop();
        }
    }

    fn visit_item_use(&mut self, node: &ItemUse) { self.collect(&node.tree, &mut Vec::new()); }

    fn visit_macro(&mut self, node: &Macro) {
        self.visit_path(&node.path);
        self.collect_macro_paths(node.tokens.clone());
    }

    fn visit_path(&mut self, node: &Path) {
        let segments: Vec<String> = node
            .segments
            .iter()
            .map(|segment| segment.ident.to_string())
            .collect();
        self.record_path(&segments);
        visit_path(self, node);
    }
}

fn collect_identifiers(tokens: TokenStream, identifiers: &mut BTreeSet<String>) {
    for token in tokens {
        match token {
            TokenTree::Ident(ident) => {
                identifiers.insert(ident.to_string());
            },
            TokenTree::Group(group) => collect_identifiers(group.stream(), identifiers),
            TokenTree::Punct(_) | TokenTree::Literal(_) => {},
        }
    }
}
