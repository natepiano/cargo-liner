use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::Path;
use std::path::PathBuf;

use anyhow::Context;
use anyhow::Result;
use proc_macro2::LineColumn;
use proc_macro2::Span;
use quote::ToTokens;
use syn::Block;
use syn::File;
use syn::Item;
use syn::ItemMod;
use syn::ItemUse;
use syn::UseTree;
use syn::Visibility;
use syn::spanned::Spanned;
use syn::visit::Visit;
use walkdir::WalkDir;

use super::ConditionalAttributes;
use super::ImportSource;
use super::TaggedFix;
use super::UseBinding;
use super::UseFix;
use super::collect_use_bindings;
use super::import_condition::ImportCondition;
use super::import_scan;
use crate::compiler::SOURCE_DIR_SRC;
use crate::fixes::facade_redirect::IdentifierUse;
use crate::fixes::facade_redirect::NamingTokens;
use crate::reporting::FixKind;
use crate::rust_syntax;
use crate::rust_syntax::FileModulePath;
use crate::rust_syntax::IncludedText;
use crate::rust_syntax::ParsedSources;
use crate::rust_syntax::PathAnchor;

/// Where the lookup of the first name of an import path starts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PathStart {
    Scope,
    /// The path starts with `::`, so its first name is a crate.
    CrateList,
}

impl From<&ItemUse> for PathStart {
    fn from(item_use: &ItemUse) -> Self {
        if item_use.leading_colon.is_some() {
            Self::CrateList
        } else {
            Self::Scope
        }
    }
}

/// A resolved target and the identifier it binds in one lexical scope.
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
struct ImportedName {
    name:   String,
    target: String,
}

impl ImportedName {
    fn resolve(binding: &UseBinding, path_start: PathStart, scope: &ScopeImports) -> Self {
        let module = &scope.module;
        let path = binding.path();
        let segments = path.split("::").collect::<Vec<_>>();
        let target = if path_start == PathStart::CrateList {
            format!("::{path}")
        } else {
            match segments.first().copied() {
                Some("crate") => format!("crate::{}", segments[1..].join("::")),
                Some("self") => {
                    let mut target = module.clone();
                    target.extend(segments[1..].iter().map(|part| (*part).to_string()));
                    format!("crate::{}", target.join("::"))
                },
                Some("super") => {
                    let parents = segments.iter().take_while(|part| **part == "super").count();
                    module.len().checked_sub(parents).map_or_else(
                        || format!("unresolved::{path}"),
                        |retained| {
                            let mut target = module[..retained].to_vec();
                            target
                                .extend(segments[parents..].iter().map(|part| (*part).to_string()));
                            format!("crate::{}", target.join("::"))
                        },
                    )
                },
                Some(first) if matches!(scope.items.get(first), Some(ItemBinding::Module)) => {
                    let mut target = module.clone();
                    target.extend(segments.iter().map(|part| (*part).to_string()));
                    format!("crate::{}", target.join("::"))
                },
                _ => format!("relative::{}::{path}", module.join("::")),
            }
        };
        Self {
            name: binding.name().unwrap_or("*").to_string(),
            target,
        }
    }
}

struct ImportClaim {
    candidate: usize,
    leaf:      usize,
    condition: ImportCondition,
}

enum ItemBinding {
    Module,
    Other,
}

struct ScopeImports {
    range:        Range<usize>,
    module:       Vec<String>,
    names:        BTreeMap<ImportedName, Vec<ImportClaim>>,
    items:        BTreeMap<String, ItemBinding>,
    /// The `macro_rules!` macros of the module. A `use` can name one only below its definition.
    local_macros: BTreeSet<String>,
}

impl ScopeImports {
    /// Whether the import path `path` names a `macro_rules!` macro of the scope.
    fn names_local_macro(&self, path: &str) -> bool {
        self.local_macros.contains(path) && !self.items.contains_key(path)
    }
}

/// One owner for retained imports, scan-time reservations and final proposals.
/// Scanners ask this owner whether a rewrite is safe; they never maintain a
/// second set of imports or decide whether two written paths are duplicates.
pub(in crate::fixes) struct ModuleImports {
    scopes:          Vec<ScopeImports>,
    candidates:      Vec<ImportCandidate>,
    /// The scope index and the name of each binding whose `ItemUse` a `TaggedFix` edits.
    edited_names:    BTreeSet<(usize, String)>,
    /// The `edited_names` that the edited `ItemUse` no longer binds.
    removed_names:   BTreeSet<(usize, String)>,
    included_text:   IncludedText,
    /// The names of the dependencies and of the library of the package.
    external_crates: BTreeSet<String>,
}

enum ImportOrigin {
    Retained(Range<usize>),
    Proposal { edit: usize, range: Range<usize> },
    Reservation,
}

enum ImportLeaf {
    Original,
    Under(ImportCondition),
    Removed,
    ConflictingVisibility,
}

enum ModuleEdits {
    Ready(Vec<TaggedFix>),
    Deferred,
}

struct ImportCandidate {
    scope:  usize,
    item:   ItemUse,
    gates:  ImportCondition,
    origin: ImportOrigin,
    leaves: Vec<ImportLeaf>,
}

struct SelectedImport {
    item:  ItemUse,
    edit:  usize,
    range: Range<usize>,
}

/// A file must have one module path across all Cargo target mounts before
/// relative import edits can be planned for it.
pub(in crate::fixes) enum ModuleContext {
    Known(Vec<String>),
    Unresolved,
}

/// Whether a module proposal needs an import in addition to retained or planned bindings.
pub(in crate::fixes) enum ImportReservation {
    Existing,
    Planned,
    Added,
}

/// A rewrite releases its original binding; an addition releases none.
pub(in crate::fixes) enum ImportProposal {
    Addition,
    RewriteAt(LineColumn),
}

/// The file's naming tokens and the byte ranges of the paths that one module-import fix rewrites
/// to its new binding. A glob in the scope collides with that binding only when the file uses
/// the bound name outside these ranges.
pub(in crate::fixes) struct RewrittenPaths<'a> {
    naming_tokens: &'a NamingTokens<'a>,
    ranges:        &'a [Range<usize>],
}

impl<'a> RewrittenPaths<'a> {
    pub(in crate::fixes) const fn new(
        naming_tokens: &'a NamingTokens<'a>,
        ranges: &'a [Range<usize>],
    ) -> Self {
        Self {
            naming_tokens,
            ranges,
        }
    }

    /// Whether the file uses `name` outside the rewritten paths, macro bodies included.
    fn name_use(&self, name: &str) -> IdentifierUse {
        self.naming_tokens.word_use(self.ranges, name)
    }
}

/// The glob imports of one scope. Mend does not list the names a glob brings in, so an
/// `Unlisted` glob can bring in every name.
enum ScopeGlobs {
    Absent,
    Unlisted,
}

/// Hoisting retains the scanner's conservative collision behavior: a gated
/// binding already at module scope can prevent a move from its nested scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::fixes) enum ImportMove {
    Blocked,
    Delete,
    Insert,
}

impl ModuleImports {
    pub(in crate::fixes) fn from_syntax(
        syntax: &File,
        source: &ImportSource<'_>,
        module: &[String],
    ) -> Result<Self> {
        Self::collect(syntax, source, module, &[])
    }

    /// Let `collides`, `move_import` and `plan_module_imports` see the names that
    /// `include!` adds to this file.
    pub(in crate::fixes) fn with_included_text(self, included_text: IncludedText) -> Self {
        Self {
            included_text,
            ..self
        }
    }

    /// Let `collides` and `has_external_crate` see the external crates that a path can name without
    /// an import.
    pub(in crate::fixes) fn with_external_crates(self, external_crates: BTreeSet<String>) -> Self {
        Self {
            external_crates,
            ..self
        }
    }

    pub(in crate::fixes) fn has_external_crate(&self, name: &str) -> bool {
        names_external_crate(name, &self.external_crates)
    }

    /// Whether the text that `include!` adds to the module at `offset` can use `name`. A fix
    /// must keep the import of such a name, because it cannot change that text.
    pub(in crate::fixes) fn included_text_can_use(&self, offset: usize, name: &str) -> bool {
        self.included_text_can_have(self.scope_at(offset), name)
    }

    fn included_text_can_have(&self, scope: usize, name: &str) -> bool {
        let inline_module = &self.scopes[scope].module[self.scopes[0].module.len()..];
        self.included_text.can_have_name(inline_module, name)
    }

    /// Whether `fixes` add a name that the included text also has, or remove the import of a
    /// name that the included text can use.
    fn conflicts_with_included_text(
        &self,
        fixes: &[TaggedFix],
        proposals: &[SelectedImport],
    ) -> bool {
        let added = proposals
            .iter()
            .map(|proposal| {
                (
                    self.scope_at(fixes[proposal.edit].fix.start),
                    &proposal.item,
                )
            })
            .collect::<Vec<_>>();
        added
            .iter()
            .any(|(scope, item)| self.repeats_included_name(*scope, item))
            || self.removed_names.iter().any(|(scope, name)| {
                self.included_text_can_have(*scope, name)
                    && !self.binds_again(&added, &self.scopes[*scope].module, name)
            })
    }

    /// Whether `item` adds a name to `scope` that the included text also has. A name that a
    /// retained import covers, or that an edited import bound, is not new.
    fn repeats_included_name(&self, scope: usize, item: &ItemUse) -> bool {
        let condition = ImportCondition::from_attributes(&item.attrs);
        collect_use_bindings(&item.tree).iter().any(|binding| {
            binding.name().is_some_and(|name| {
                !self.edited_names.contains(&(scope, name.to_string()))
                    && !self.covered(scope, binding, PathStart::from(item), &condition)
                    && self.included_text_can_have(scope, name)
            })
        })
    }

    /// Whether a retained import or an `added` import binds `name` in `module`.
    fn binds_again(&self, added: &[(usize, &ItemUse)], module: &[String], name: &str) -> bool {
        self.scopes
            .iter()
            .filter(|scope| scope.module == module)
            .any(|scope| scope.names.keys().any(|binding| binding.name == name))
            || added
                .iter()
                .filter(|(scope, _)| self.scopes[*scope].module == module)
                .any(|(_, item)| {
                    collect_use_bindings(&item.tree)
                        .iter()
                        .any(|binding| binding.name() == Some(name))
                })
    }

    /// Include Cargo-declared files even when a target root or `#[path]`
    /// declaration lies outside the conventional source directory.
    pub(in crate::fixes) fn source_files(
        sources: &ParsedSources,
        package_root: &Path,
    ) -> BTreeSet<PathBuf> {
        let source_root = package_root.join(SOURCE_DIR_SRC);
        let module_map = sources.module_map(&source_root);
        let mut paths = module_map
            .declared_files()
            .map(|(path, _)| sources.path_key(path).into_path_buf())
            .collect::<BTreeSet<_>>();
        paths.extend(
            WalkDir::new(&source_root)
                .into_iter()
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.file_type().is_file()
                        && entry.path().extension().and_then(OsStr::to_str) == Some("rs")
                })
                .map(|entry| sources.path_key(entry.path()).into_path_buf()),
        );
        paths
    }

    pub(in crate::fixes) fn file_module(
        sources: &ParsedSources,
        package_roots: &[PathBuf],
        path: &Path,
    ) -> ModuleContext {
        let mut context = ModuleContext::Unresolved;
        for package_root in package_roots {
            let source_root = package_root.join(SOURCE_DIR_SRC);
            let module_map = sources.module_map(&source_root);
            if module_map.is_switched_off(path) {
                continue;
            }
            match module_map.file_module_path(&source_root, path) {
                Some(FileModulePath::Known(module)) => match &context {
                    ModuleContext::Known(previous) if previous != &module => {
                        return ModuleContext::Unresolved;
                    },
                    ModuleContext::Known(_) => {},
                    ModuleContext::Unresolved => context = ModuleContext::Known(module),
                },
                Some(FileModulePath::SeveralParents) => return ModuleContext::Unresolved,
                None => {},
            }
        }
        context
    }

    fn collect(
        syntax: &File,
        source: &ImportSource<'_>,
        module: &[String],
        edits: &[&TaggedFix],
    ) -> Result<Self> {
        let mut imports = Self {
            scopes:          vec![ScopeImports {
                range:        0..usize::MAX,
                module:       module.to_vec(),
                names:        BTreeMap::new(),
                items:        BTreeMap::new(),
                local_macros: BTreeSet::new(),
            }],
            candidates:      Vec::new(),
            edited_names:    BTreeSet::new(),
            removed_names:   BTreeSet::new(),
            included_text:   IncludedText::default(),
            external_crates: BTreeSet::new(),
        };
        let mut collector = RetainedImports {
            source,
            edits,
            imports: &mut imports,
            scope: 0,
            result: Ok(()),
        };
        collector.visit_file(syntax);
        collector.result?;
        imports.reserve_candidates();
        Ok(imports)
    }

    fn scope_at(&self, offset: usize) -> usize {
        self.scopes
            .iter()
            .rposition(|scope| scope.range.contains(&offset))
            .unwrap_or(0)
    }

    /// A new binding of `name` collides with a binding of another target in its scope. In a
    /// scope with a glob, it also collides when the file uses `name` outside `rewritten_paths`.
    /// The same is true when `name` is an external crate. The new binding would hide the crate or
    /// a `name` that the glob may bring in. An ungated binding of the same target already hides
    /// that `name`, so the new binding changes nothing. Without such a binding, a `name` in the
    /// included text also collides.
    pub(in crate::fixes) fn collides(
        &self,
        offset: usize,
        name: &str,
        absolute_module: &[String],
        proposal: &ImportProposal,
        rewritten_paths: &RewrittenPaths<'_>,
    ) -> bool {
        let scope_index = self.scope_at(offset);
        let scope = &self.scopes[scope_index];
        let target = format!("crate::{}", absolute_module.join("::"));
        let other_target = scope.names.iter().any(|(binding, claims)| {
            binding.name == name
                && binding.target != target
                && claims.iter().any(|claim| match proposal {
                    ImportProposal::Addition => true,
                    ImportProposal::RewriteAt(start) => {
                        let candidate = &self.candidates[claim.candidate];
                        !matches!(candidate.origin, ImportOrigin::Retained(_))
                            || candidate.item.span().start() != *start
                    },
                })
        });
        if other_target {
            return true;
        }
        let repeats_included_name = self.included_text_can_have(scope_index, name);
        match self.scope_globs(scope_index, &ImportCondition::Always) {
            ScopeGlobs::Absent if !repeats_included_name && !self.has_external_crate(name) => {
                return false;
            },
            ScopeGlobs::Absent | ScopeGlobs::Unlisted => {},
        }
        if self.imports_module(offset, name, absolute_module) {
            return false;
        }
        if repeats_included_name {
            return true;
        }
        match rewritten_paths.name_use(name) {
            IdentifierUse::Absent => false,
            IdentifierUse::Present | IdentifierUse::Unparseable => true,
        }
    }

    /// Whether the scope at `offset` imports `absolute_module` as `name` in each build.
    pub(in crate::fixes) fn imports_module(
        &self,
        offset: usize,
        name: &str,
        absolute_module: &[String],
    ) -> bool {
        let target = format!("crate::{}", absolute_module.join("::"));
        self.scopes[self.scope_at(offset)]
            .names
            .iter()
            .filter(|(binding, _)| binding.name == name && binding.target == target)
            .flat_map(|(_, claims)| claims)
            .fold(ImportCondition::Never, |coverage, claim| {
                coverage.union(&claim.condition)
            })
            .is_always()
    }

    /// The globs of `scope` that exist under `condition`.
    fn scope_globs(&self, scope: usize, condition: &ImportCondition) -> ScopeGlobs {
        let unlisted = self.candidates.iter().any(|candidate| {
            candidate.scope == scope
                && candidate.gates.overlaps(condition)
                && collect_use_bindings(&candidate.item.tree)
                    .iter()
                    .any(|binding| matches!(binding, UseBinding::Glob { .. }))
        });
        if unlisted {
            ScopeGlobs::Unlisted
        } else {
            ScopeGlobs::Absent
        }
    }

    pub(in crate::fixes) fn reserve_module(
        &mut self,
        offset: usize,
        path: &str,
        gates: &ConditionalAttributes,
    ) -> ImportReservation {
        let item: ItemUse = match syn::parse_str(&format!("{}use {path};", gates.render(""))) {
            Ok(item) => item,
            Err(_) => return ImportReservation::Existing,
        };
        let condition = ImportCondition::from_attributes(&item.attrs);
        let scope = self.scope_at(offset);
        let bindings = collect_use_bindings(&item.tree);
        if bindings
            .iter()
            .all(|binding| self.covered(scope, binding, PathStart::from(&item), &condition))
        {
            let existing = bindings.iter().any(|binding| {
                let key =
                    ImportedName::resolve(binding, PathStart::from(&item), &self.scopes[scope]);
                self.scopes[scope].names.get(&key).is_some_and(|claims| {
                    claims.iter().any(|claim| {
                        matches!(
                            self.candidates[claim.candidate].origin,
                            ImportOrigin::Retained(_)
                        )
                    })
                })
            });
            return if existing {
                ImportReservation::Existing
            } else {
                ImportReservation::Planned
            };
        }
        self.add_candidate(scope, item, ImportOrigin::Reservation);
        self.reserve_candidates();
        ImportReservation::Added
    }

    pub(in crate::fixes) fn offset_for_scope(&self, inline_scope: &[String]) -> usize {
        let mut module = self.scopes[0].module.clone();
        module.extend_from_slice(inline_scope);
        self.scopes
            .iter()
            .find(|scope| scope.module == module)
            .map_or(0, |scope| scope.range.start)
    }

    #[cfg(test)]
    pub(in crate::fixes) fn has_reservations(&self) -> bool {
        self.candidates
            .iter()
            .any(|candidate| matches!(candidate.origin, ImportOrigin::Reservation))
    }

    fn covered(
        &self,
        scope: usize,
        binding: &UseBinding,
        path_start: PathStart,
        condition: &ImportCondition,
    ) -> bool {
        let scope = &self.scopes[scope];
        let key = ImportedName::resolve(binding, path_start, scope);
        scope.names.get(&key).is_some_and(|claims| {
            let coverage = claims
                .iter()
                .fold(ImportCondition::Never, |coverage, claim| {
                    coverage.union(&claim.condition)
                });
            condition.implies(&coverage)
        })
    }

    /// The path of the module at `offset`.
    pub(in crate::fixes) fn module_at(&self, offset: usize) -> &[String] {
        &self.scopes[self.scope_at(offset)].module
    }

    /// Whether an import or an item of the module at `offset` binds `name` in some build.
    pub(in crate::fixes) fn binds_name(&self, offset: usize, name: &str) -> bool {
        let scope = &self.scopes[self.scope_at(offset)];
        scope.items.contains_key(name) || scope.names.keys().any(|binding| binding.name == name)
    }

    /// Whether the module at `offset` has the import `binding` of `item` in each build.
    pub(in crate::fixes) fn has_import(
        &self,
        offset: usize,
        binding: &UseBinding,
        item: &ItemUse,
    ) -> bool {
        self.covered(
            self.scope_at(offset),
            binding,
            PathStart::from(item),
            &ImportCondition::Always,
        )
    }

    /// Plans the move of `item`, which starts at `item_offset`, to the scope at `offset`.
    pub(in crate::fixes) fn move_import(
        &mut self,
        offset: usize,
        item: &ItemUse,
        item_offset: usize,
        gates: &ConditionalAttributes,
    ) -> ImportMove {
        let scope_index = self.scope_at(offset);
        // The carried gate includes conditions on enclosing constructs.
        let Ok(parsed) =
            syn::parse_str::<ItemUse>(&format!("{}{}", gates.render(""), item.to_token_stream()))
        else {
            return ImportMove::Blocked;
        };
        let condition = ImportCondition::from_attributes(&parsed.attrs);
        // A glob can supply named bindings and unnamed traits that we cannot resolve here.
        match self.scope_globs(scope_index, &condition) {
            ScopeGlobs::Unlisted => return ImportMove::Blocked,
            ScopeGlobs::Absent => {},
        }
        if self.enclosing_blocks_conflict(scope_index, item, item_offset, &condition) {
            return ImportMove::Blocked;
        }
        let scope = &self.scopes[scope_index];
        let conditional = !gates.is_empty();
        let bindings = collect_use_bindings(&item.tree);
        let mut duplicate = true;
        for binding in &bindings {
            let key = ImportedName::resolve(binding, PathStart::from(item), scope);
            let names_local_macro =
                item.leading_colon.is_none() && scope.names_local_macro(binding.path());
            if names_local_macro || scope.items.contains_key(&key.name) {
                return ImportMove::Blocked;
            }
            let mut same = false;
            for (existing, claims) in &scope.names {
                if existing.name != key.name {
                    continue;
                }
                if conditional
                    || claims.iter().any(|claim| !claim.condition.is_always())
                    || existing.target != key.target
                {
                    return ImportMove::Blocked;
                }
                same = true;
            }
            if !same && self.included_text_can_have(scope_index, &key.name) {
                return ImportMove::Blocked;
            }
            duplicate &= same;
        }
        if duplicate {
            return ImportMove::Delete;
        }
        let mut moved = item.clone();
        moved.attrs = parsed.attrs;
        self.add_candidate(scope_index, moved, ImportOrigin::Reservation);
        self.reserve_candidates();
        ImportMove::Insert
    }

    /// Whether a block between `item` and `target_scope` conflicts with the move of `item`.
    /// After the move, a nearer binding of the same name would hide the import. A path that
    /// starts with a name of such a block would not resolve in `target_scope`.
    fn enclosing_blocks_conflict(
        &self,
        target_scope: usize,
        item: &ItemUse,
        item_offset: usize,
        condition: &ImportCondition,
    ) -> bool {
        let path_start = PathStart::from(item);
        let bindings = collect_use_bindings(&item.tree);
        self.scopes
            .iter()
            .enumerate()
            .skip(target_scope + 1)
            .filter(|(_, scope)| scope.range.contains(&item_offset))
            .any(|(index, scope)| {
                matches!(self.scope_globs(index, condition), ScopeGlobs::Unlisted)
                    || bindings.iter().any(|binding| {
                        let key = ImportedName::resolve(binding, path_start, scope);
                        scope.items.contains_key(&key.name)
                            || scope.names.iter().any(|(existing, claims)| {
                                existing.name == key.name
                                    && existing.target != key.target
                                    && claims
                                        .iter()
                                        .any(|claim| claim.condition.overlaps(condition))
                            })
                            || (path_start == PathStart::Scope
                                && self.supplies_first_name(index, binding, item_offset, condition))
                    })
            })
    }

    /// Whether `scope` binds the first name of the path of `binding`.
    ///
    /// The import at `item_offset`, which holds `binding`, does not count. Imports such as
    /// `use anyhow` and `use anyhow::anyhow` also do not count. Their own path starts with the
    /// name that they bind, so that name comes from outside `scope`. This is wrong when the inner
    /// `anyhow` is a module, but `ModuleImports` cannot see what an external path names.
    fn supplies_first_name(
        &self,
        scope: usize,
        binding: &UseBinding,
        item_offset: usize,
        condition: &ImportCondition,
    ) -> bool {
        let path = binding.path();
        let first_name = path.split_once("::").map_or(path, |(first, _)| first);
        if PathAnchor::from(first_name) != PathAnchor::Name {
            return false;
        }
        self.scopes[scope].items.contains_key(first_name)
            || self.scopes[scope].names_local_macro(path)
            || self.candidates.iter().any(|candidate| {
                let is_moving_import = matches!(
                    &candidate.origin,
                    ImportOrigin::Retained(range) if range.start == item_offset
                );
                candidate.scope == scope
                    && !is_moving_import
                    && candidate.gates.overlaps(condition)
                    && collect_use_bindings(&candidate.item.tree)
                        .iter()
                        .any(|supplier| {
                            let path = supplier.path();
                            let names_itself = path == first_name
                                || path.split_once("::") == Some((first_name, first_name));
                            supplier.name() == Some(first_name)
                                && (candidate.item.leading_colon.is_some() || !names_itself)
                        })
            })
    }

    fn add_candidate(&mut self, scope: usize, item: ItemUse, origin: ImportOrigin) {
        let leaves = collect_use_bindings(&item.tree)
            .into_iter()
            .map(|_| ImportLeaf::Original)
            .collect();
        self.candidates.push(ImportCandidate {
            scope,
            gates: ImportCondition::from_attributes(&item.attrs),
            item,
            origin,
            leaves,
        });
    }

    fn reserve_candidates(&mut self) {
        for scope in &mut self.scopes {
            scope.names.clear();
        }
        for candidate in &mut self.candidates {
            for leaf in &mut candidate.leaves {
                *leaf = ImportLeaf::Original;
            }
        }
        // Preserve visibility requirements before merging private spellings.
        // A private import may cover only configurations left by a re-export.
        // Within one visibility, broader conditions still precede gated ones.
        let mut order = (0..self.candidates.len()).collect::<Vec<_>>();
        order.sort_by_key(|index| {
            let candidate = &self.candidates[*index];
            (
                matches!(candidate.item.vis, Visibility::Inherited),
                !candidate.gates.is_always(),
            )
        });
        for index in order {
            let candidate = &self.candidates[index];
            let scope_index = candidate.scope;
            let path_start = PathStart::from(&candidate.item);
            let bindings = collect_use_bindings(&candidate.item.tree);
            for (leaf, binding) in bindings.into_iter().enumerate() {
                if matches!(binding.name(), None | Some("_")) {
                    continue;
                }
                let scope = &mut self.scopes[scope_index];
                let key = ImportedName::resolve(&binding, path_start, scope);
                let claims = scope.names.entry(key).or_default();
                Self::reserve_binding(&mut self.candidates, claims, index, leaf);
            }
        }
    }

    /// Keep each visibility requirement in the configurations it can supply.
    fn reserve_binding(
        candidates: &mut [ImportCandidate],
        claims: &mut Vec<ImportClaim>,
        index: usize,
        leaf: usize,
    ) {
        let mut condition = candidates[index].gates.clone();
        if !condition.overlaps(&ImportCondition::Always) {
            // No build compiles this import, so its `ImportClaim` neither supplies nor
            // needs a configuration. The source keeps an `ImportOrigin::Retained` import.
            // A proposal adds the import at most once: when `claims` already holds the
            // name, the leaf becomes `ImportLeaf::Removed`.
            if claims.is_empty() || matches!(candidates[index].origin, ImportOrigin::Retained(_)) {
                claims.push(ImportClaim {
                    candidate: index,
                    leaf,
                    condition,
                });
            } else {
                candidates[index].leaves[leaf] = ImportLeaf::Removed;
            }
            return;
        }
        let visibility = candidates[index].item.vis.to_token_stream().to_string();
        for claim in claims.iter() {
            let existing = &candidates[claim.candidate];
            if existing.item.vis.to_token_stream().to_string() != visibility {
                if !matches!(candidates[index].item.vis, Visibility::Inherited)
                    && condition.overlaps(&claim.condition)
                {
                    candidates[index].leaves[leaf] = ImportLeaf::ConflictingVisibility;
                    break;
                }
                condition = condition.excluding(&claim.condition);
            }
        }
        if matches!(
            candidates[index].leaves[leaf],
            ImportLeaf::ConflictingVisibility
        ) {
            return;
        }
        if !condition.overlaps(&ImportCondition::Always) {
            candidates[index].leaves[leaf] = ImportLeaf::Removed;
            return;
        }
        if !condition.equivalent(&candidates[index].gates) {
            candidates[index].leaves[leaf] = ImportLeaf::Under(condition.clone());
        }
        Self::merge_overlapping_claims(candidates, claims, index, leaf, condition, &visibility);
    }

    /// Coalesce claims with the same visibility, preserving the first spelling.
    fn merge_overlapping_claims(
        candidates: &mut [ImportCandidate],
        claims: &mut Vec<ImportClaim>,
        index: usize,
        leaf: usize,
        mut condition: ImportCondition,
        visibility: &str,
    ) {
        let mut overlapping = Vec::new();
        // Unioning can connect conditions that were previously disjoint.
        loop {
            let mut changed = false;
            for (claim_index, claim) in claims.iter().enumerate() {
                if !overlapping.contains(&claim_index)
                    && candidates[claim.candidate]
                        .item
                        .vis
                        .to_token_stream()
                        .to_string()
                        == visibility
                    && condition.overlaps(&claim.condition)
                {
                    condition = condition.union(&claim.condition);
                    overlapping.push(claim_index);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if overlapping.is_empty() {
            claims.push(ImportClaim {
                candidate: index,
                leaf,
                condition,
            });
            return;
        }
        let winner = overlapping[0];
        let winner_candidate = claims[winner].candidate;
        let winner_leaf = claims[winner].leaf;
        candidates[index].leaves[leaf] = ImportLeaf::Removed;
        for other in overlapping.iter().copied().skip(1) {
            candidates[claims[other].candidate].leaves[claims[other].leaf] = ImportLeaf::Removed;
        }
        if !condition.equivalent(&candidates[winner_candidate].gates) {
            candidates[winner_candidate].leaves[winner_leaf] = ImportLeaf::Under(condition.clone());
        }
        claims[winner].condition = condition;
        let mut claim_index = 0;
        claims.retain(|_| {
            let retain = claim_index == winner || !overlapping.contains(&claim_index);
            claim_index += 1;
            retain
        });
    }

    fn finish(mut self, edits: &mut [TaggedFix], path: &Path) -> ModuleEdits {
        self.reserve_candidates();
        if self.candidates.iter().any(|candidate| {
            candidate
                .leaves
                .iter()
                .any(|leaf| matches!(leaf, ImportLeaf::ConflictingVisibility))
        }) {
            return ModuleEdits::Deferred;
        }
        let mut changes: BTreeMap<usize, Vec<(Range<usize>, String)>> = BTreeMap::new();
        let mut retained_changes = Vec::new();
        for candidate in self.candidates {
            if candidate
                .leaves
                .iter()
                .all(|leaf| matches!(leaf, ImportLeaf::Original))
            {
                continue;
            }
            let replacement = render_candidate(&candidate);
            match candidate.origin {
                ImportOrigin::Retained(range) => retained_changes.push(TaggedFix {
                    fix_kind: Some(FixKind::Import),
                    fix:      UseFix {
                        path: path.to_path_buf(),
                        start: range.start,
                        end: range.end,
                        replacement,
                        import_group: None,
                        finding: None,
                    },
                }),
                ImportOrigin::Proposal { edit, range } => {
                    changes.entry(edit).or_default().push((range, replacement));
                },
                ImportOrigin::Reservation => {},
            }
        }
        for (index, mut replacements) in changes {
            replacements.sort_by_key(|(range, _)| Reverse(range.start));
            for (range, replacement) in replacements {
                edits[index]
                    .fix
                    .replacement
                    .replace_range(range, &replacement);
            }
        }
        // Retained imports are changed through the same typed proposals, never
        // by scanning the edited file for duplicate text.
        ModuleEdits::Ready(retained_changes)
    }
}

fn render_candidate(candidate: &ImportCandidate) -> String {
    let mut rendered = String::new();
    let original = candidate
        .leaves
        .iter()
        .map(|leaf| matches!(leaf, ImportLeaf::Original))
        .collect::<Vec<_>>();
    if original.iter().any(|keep| *keep) {
        let mut item = candidate.item.clone();
        prune_tree(&mut item.tree, &mut original.into_iter());
        rendered.push_str(&item.to_token_stream().to_string());
    }
    for (index, leaf) in candidate.leaves.iter().enumerate() {
        let ImportLeaf::Under(condition) = leaf else {
            continue;
        };
        let mut item = candidate.item.clone();
        prune_tree(
            &mut item.tree,
            &mut (0..candidate.leaves.len()).map(|leaf| leaf == index),
        );
        item.attrs
            .retain(|attribute| !super::is_conditional(attribute));
        if !rendered.is_empty() {
            rendered.push('\n');
        }
        rendered.push_str(&condition.render());
        rendered.push_str(&item.to_token_stream().to_string());
    }
    rendered
}

/// Whether `name` is `core`, `std` or one of `external_crates`, which a path can name without an
/// import.
pub(in crate::fixes) fn names_external_crate(
    name: &str,
    external_crates: &BTreeSet<String>,
) -> bool {
    let name = rust_syntax::unraw_name(name);
    matches!(name, "core" | "std") || external_crates.contains(name)
}

/// Import-safe proposals and the files whose proposals require their owners
/// to rebuild dependent rewrites before any edits can be committed.
pub(in crate::fixes) struct ImportPlan {
    pub(in crate::fixes) fixes:          Vec<TaggedFix>,
    pub(in crate::fixes) declined_files: BTreeSet<PathBuf>,
}

/// Combine only selected fix groups, before range validation and writing.
pub(in crate::fixes) fn plan_module_imports(
    fixes: Vec<TaggedFix>,
    sources: &ParsedSources,
    package_roots: &[PathBuf],
) -> Result<ImportPlan> {
    let mut fixes = import_scan::canonical_fixes(fixes, sources);
    let mut by_file = BTreeMap::new();
    for (index, tagged) in fixes.iter().enumerate() {
        by_file
            .entry(tagged.fix.path.clone())
            .or_insert_with(Vec::new)
            .push(index);
    }
    let mut retained_changes = Vec::new();
    let mut deferred_files = BTreeSet::new();
    for (path, indices) in by_file {
        let proposals = selected_imports(&fixes, &indices)?;
        let included_text = sources.included_text(&path);
        if proposals.is_empty() && included_text.is_empty() {
            // Reference-only edits introduce no bindings. In particular,
            // include! sources need no module context to keep caller edits
            // selected together with a re-export's relocation.
            continue;
        }
        if sources.is_included(&path)
            && proposals.iter().any(|proposal| {
                let fix = &fixes[proposal.edit].fix;
                fix.start == fix.end
            })
        {
            // An inserted import can repeat a name of the file that includes this one.
            // A replaced import binds in the place of the old one, so it stays allowed.
            deferred_files.insert(path);
            continue;
        }
        let parsed = match sources.source(&path) {
            Ok(parsed) => parsed,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("read imports in {}", path.display()));
            },
        };
        let text = parsed.text();
        let syntax = parsed.syntax().context("parse import edit source")?;
        let source = ImportSource::new(text);
        let ModuleContext::Known(module) =
            ModuleImports::file_module(sources, package_roots, &path)
        else {
            // Keep reference edits with their imports when no common module
            // context is valid for every mount of this source file.
            if !proposals.is_empty() {
                deferred_files.insert(path);
            }
            continue;
        };
        let edits = indices
            .iter()
            .map(|index| &fixes[*index])
            .collect::<Vec<_>>();
        let mut imports = ModuleImports::collect(syntax, &source, &module, &edits)?
            .with_included_text(included_text);
        if imports.conflicts_with_included_text(&fixes, &proposals) {
            deferred_files.insert(path);
            continue;
        }
        if proposals.is_empty() {
            continue;
        }
        for proposal in proposals {
            let scope = imports.scope_at(fixes[proposal.edit].fix.start);
            imports.add_candidate(
                scope,
                proposal.item,
                ImportOrigin::Proposal {
                    edit:  proposal.edit,
                    range: proposal.range,
                },
            );
        }
        match imports.finish(&mut fixes, &path) {
            ModuleEdits::Ready(changes) => retained_changes.extend(changes),
            ModuleEdits::Deferred => {
                deferred_files.insert(path);
            },
        }
    }
    fixes.extend(retained_changes);
    fixes.retain(|tagged| {
        !deferred_files.contains(&tagged.fix.path)
            && (tagged.fix.start != tagged.fix.end || !tagged.fix.replacement.trim().is_empty())
    });
    Ok(ImportPlan {
        fixes,
        declined_files: deferred_files,
    })
}

fn selected_imports(fixes: &[TaggedFix], indices: &[usize]) -> Result<Vec<SelectedImport>> {
    let mut imports = Vec::new();
    for &edit in indices {
        let replacement = &fixes[edit].fix.replacement;
        let Ok(proposal) = syn::parse_file(replacement) else {
            continue;
        };
        let source = ImportSource::new(replacement);
        for item in proposal.items {
            if let Item::Use(item) = item {
                imports.push(SelectedImport {
                    range: span_range(&source, item.span())?,
                    item,
                    edit,
                });
            }
        }
    }
    Ok(imports)
}

struct RetainedImports<'a, 'source> {
    source:  &'a ImportSource<'source>,
    edits:   &'a [&'a TaggedFix],
    imports: &'a mut ModuleImports,
    scope:   usize,
    result:  Result<()>,
}

impl RetainedImports<'_, '_> {
    fn in_scope(&mut self, span: Span, module: Vec<String>, visit: impl FnOnce(&mut Self)) {
        match span_range(self.source, span) {
            Ok(range) => {
                let parent = self.scope;
                self.scope = self.imports.scopes.len();
                self.imports.scopes.push(ScopeImports {
                    range,
                    module,
                    names: BTreeMap::new(),
                    items: BTreeMap::new(),
                    local_macros: BTreeSet::new(),
                });
                visit(self);
                self.scope = parent;
            },
            Err(error) => self.result = Err(error),
        }
    }

    /// The bindings of `item` after the edits inside it. An edit that reaches outside
    /// `item`, or that leaves no single `ItemUse`, keeps no binding here. `selected_imports`
    /// gives the imports that such an edit writes.
    fn edited_bindings(&self, item: &ItemUse) -> Result<Vec<UseBinding>> {
        let location = self
            .source
            .locate(item.span().start(), item.span().end())
            .context("import span outside source")?;
        let range = location.start()..location.end();
        let mut edited = location.text().to_string();
        let mut unedited_end = range.end;
        let mut edits = self
            .edits
            .iter()
            .map(|edit| &edit.fix)
            .filter(|fix| fix.start < range.end && range.start < fix.end)
            .collect::<Vec<_>>();
        edits.sort_by_key(|fix| Reverse(fix.start));
        for fix in edits {
            if fix.start < range.start || unedited_end < fix.end {
                return Ok(Vec::new());
            }
            edited.replace_range(
                fix.start - range.start..fix.end - range.start,
                &fix.replacement,
            );
            unedited_end = fix.start;
        }
        Ok(syn::parse_str::<ItemUse>(&edited)
            .map_or_else(|_| Vec::new(), |item| collect_use_bindings(&item.tree)))
    }
}

impl<'ast> Visit<'ast> for RetainedImports<'_, '_> {
    fn visit_item(&mut self, item: &'ast Item) {
        let name = match item {
            Item::Struct(item) => Some(item.ident.to_string()),
            Item::Enum(item) => Some(item.ident.to_string()),
            Item::Union(item) => Some(item.ident.to_string()),
            Item::Fn(item) => Some(item.sig.ident.to_string()),
            Item::Const(item) => Some(item.ident.to_string()),
            Item::Static(item) => Some(item.ident.to_string()),
            Item::Mod(item) => Some(item.ident.to_string()),
            Item::Trait(item) => Some(item.ident.to_string()),
            Item::TraitAlias(item) => Some(item.ident.to_string()),
            Item::Type(item) => Some(item.ident.to_string()),
            Item::ExternCrate(item) => Some(
                item.rename
                    .as_ref()
                    .map_or_else(|| item.ident.to_string(), |(_, name)| name.to_string()),
            ),
            _ => None,
        };
        if let Item::Macro(item_macro) = item
            && let Some(macro_name) = &item_macro.ident
        {
            self.imports.scopes[self.scope]
                .local_macros
                .insert(macro_name.to_string());
        }
        if let Some(name) = name {
            self.imports.scopes[self.scope].items.insert(
                name,
                if matches!(item, Item::Mod(_)) {
                    ItemBinding::Module
                } else {
                    ItemBinding::Other
                },
            );
        }
        syn::visit::visit_item(self, item);
    }

    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        let tree = match span_range(self.source, item.tree.span()) {
            Ok(range) => range,
            Err(error) => {
                self.result = Err(error);
                return;
            },
        };
        if self
            .edits
            .iter()
            .any(|edit| edit.fix.start < tree.end && tree.start < edit.fix.end)
        {
            match self.edited_bindings(item) {
                Ok(kept) => {
                    for binding in collect_use_bindings(&item.tree) {
                        let Some(name) = binding.name() else {
                            continue;
                        };
                        let edited_name = (self.scope, name.to_string());
                        if !kept.iter().any(|kept| kept.name() == Some(name)) {
                            self.imports.removed_names.insert(edited_name.clone());
                        }
                        self.imports.edited_names.insert(edited_name);
                    }
                },
                Err(error) => self.result = Err(error),
            }
            return;
        }
        match span_range(self.source, item.span()) {
            Ok(range) => {
                self.imports
                    .add_candidate(self.scope, item.clone(), ImportOrigin::Retained(range));
            },
            Err(error) => self.result = Err(error),
        }
    }

    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if let Some((brace, _)) = &item.content {
            let mut module = self.imports.scopes[self.scope].module.clone();
            module.push(item.ident.to_string());
            self.in_scope(brace.span.join(), module, |collector| {
                syn::visit::visit_item_mod(collector, item);
            });
        }
    }

    fn visit_block(&mut self, block: &'ast Block) {
        let module = self.imports.scopes[self.scope].module.clone();
        self.in_scope(block.brace_token.span.join(), module, |collector| {
            syn::visit::visit_block(collector, block);
        });
    }
}

fn span_range(source: &ImportSource<'_>, span: Span) -> Result<Range<usize>> {
    let location = source
        .locate(span.start(), span.end())
        .context("import span outside source")?;
    Ok(location.start()..location.end())
}

/// The binding collector supplies one decision per leaf, including globs and
/// renamed self imports. Keeping its traversal order avoids another definition
/// of what name a use tree binds.
fn prune_tree(tree: &mut UseTree, retained: &mut impl Iterator<Item = bool>) -> bool {
    match tree {
        UseTree::Path(path) => prune_tree(&mut path.tree, retained),
        UseTree::Group(group) => {
            let mut items = syn::punctuated::Punctuated::new();
            for mut pair in std::mem::take(&mut group.items).into_pairs() {
                if prune_tree(pair.value_mut(), retained) {
                    items.push_value(pair.value().clone());
                    if let Some(punctuation) = pair.punct() {
                        items.push_punct(*punctuation);
                    }
                }
            }
            group.items = items;
            !group.items.is_empty()
        },
        UseTree::Name(_) | UseTree::Rename(_) | UseTree::Glob(_) => retained.next().unwrap_or(true),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::ops::Range;
    use std::path::Path;

    use anyhow::Result;
    use syn::Item;
    use syn::ItemUse;
    use tempfile::tempdir;

    use super::plan_module_imports;
    use crate::fixes::fixture_analysis;
    use crate::fixes::imports;
    use crate::fixes::imports::TaggedFix;
    use crate::fixes::imports::UseFix;
    use crate::fixes::imports::ValidatedFixSet;
    use crate::rust_syntax::ParsedSources;

    fn tagged_fix(path: &Path, range: &Range<usize>, replacement: &str) -> TaggedFix {
        TaggedFix {
            fix_kind: None,
            fix:      UseFix {
                path:         path.to_path_buf(),
                start:        range.start,
                end:          range.end,
                replacement:  replacement.to_string(),
                import_group: None,
                finding:      None,
            },
        }
    }

    fn apply(source: &str, edits: &[(Range<usize>, &str)]) -> Result<String> {
        let temp = tempdir()?;
        // Match Cargo's canonical package paths, including macOS temp symlinks.
        let root = fs::canonicalize(temp.path())?;
        let path = root.join("src/lib.rs");
        fs::create_dir(root.join("src"))?;

        fs::write(&path, source)?;
        let fixes = edits
            .iter()
            .map(|(range, replacement)| tagged_fix(&path, range, replacement))
            .collect();
        let selection = fixture_analysis::fixture_selection(&root, &["src/lib.rs"]);
        let sources = ParsedSources::for_selection(&selection);
        let fixes = ValidatedFixSet::try_from(
            plan_module_imports(fixes, &sources, &selection.package_roots)?.fixes,
        )?;
        imports::apply_fixes(&fixes)?;
        Ok(fs::read_to_string(path)?)
    }

    #[test]
    fn module_imports_report_unresolved_proposals_but_keep_reference_only_edits() -> Result<()> {
        let temp = tempdir()?;
        let root = fs::canonicalize(temp.path())?;
        let imported = root.join("imported.rs");
        let referenced = root.join("referenced.rs");
        fs::write(&imported, "use crate::old::Item;\n")?;
        fs::write(&referenced, "fn run() { old::run(); }\n")?;
        let fixes = [
            tagged_fix(
                &imported,
                &(0.."use crate::old::Item;".len()),
                "use crate::new::Item;",
            ),
            tagged_fix(&referenced, &(11..19), "new::run"),
        ]
        .into();
        // Both files lie outside a declared target: only the import requires
        // a module context. A reference-only edit must remain usable.
        let plan = plan_module_imports(fixes, &ParsedSources::default(), &[root])?;
        assert_eq!(plan.declined_files, std::iter::once(imported).collect());
        assert_eq!(plan.fixes.len(), 1);
        assert_eq!(plan.fixes[0].fix.path, referenced);
        assert_eq!(plan.fixes[0].fix.replacement, "new::run");
        Ok(())
    }

    /// Plan each edit of `edited` alone. An edit that keeps no fix must decline `edited`.
    fn assert_kept_fixes(
        root: &Path,
        edited: &Path,
        cases: &[(Range<usize>, &str, usize)],
    ) -> Result<()> {
        let selection = fixture_analysis::fixture_selection(root, &["src/lib.rs"]);
        let sources = ParsedSources::for_selection(&selection);
        for (range, replacement, kept_fixes) in cases {
            let fixes = vec![tagged_fix(edited, range, replacement)];
            let plan = plan_module_imports(fixes, &sources, &selection.package_roots)?;
            assert_eq!(plan.fixes.len(), *kept_fixes, "{range:?} {replacement}");
            assert_eq!(
                plan.declined_files.contains(edited),
                *kept_fixes == 0,
                "{range:?} {replacement}"
            );
        }
        Ok(())
    }

    /// The included text cannot follow a repeated (E0255), renamed or removed (E0425) name.
    #[test]
    fn module_imports_decline_a_name_of_an_included_text() -> Result<()> {
        let temp = tempdir()?;
        let root = fs::canonicalize(temp.path())?;
        let including = root.join("src/lib.rs");
        let import = "use crate::old::Item;";
        let unused_import = "use crate::old::Unused;";
        let import_with_newline = 0..import.len() + "\n".len();
        let unused_range = import_with_newline.end..import_with_newline.end + unused_import.len();
        let import_path = "use ".len().."use crate::old".len();
        fs::create_dir(root.join("src"))?;
        fs::write(
            &including,
            format!("{import}\n{unused_import}\ninclude!(\"shared.rs\");\n"),
        )?;
        fs::write(
            root.join("src/shared.rs"),
            "struct Repeated;\nstruct r#type;\nfn shared(_: Item) {}\n",
        )?;
        assert_kept_fixes(
            &root,
            &including,
            &[
                (0..0, "pub(crate) use crate::new::Repeated;\n", 0),
                (0..0, "pub(crate) use crate::new::r#type;\n", 0),
                (0..0, "pub(crate) use crate::new::Other;\n", 1),
                (0..import.len(), "use crate::new::Item;", 1),
                (import_path, "crate::new", 1),
                (0..import.len(), "use crate::new::Renamed;", 0),
                (import_with_newline, "", 0),
                (unused_range, "", 1),
            ],
        )
    }

    #[test]
    fn module_imports_decline_an_insertion_in_an_included_file() -> Result<()> {
        let temp = tempdir()?;
        let root = fs::canonicalize(temp.path())?;
        let included = root.join("src/shared.rs");
        let import = "use crate::old::Item;";
        fs::create_dir(root.join("src"))?;
        fs::write(root.join("src/lib.rs"), "include!(\"shared.rs\");\n")?;
        fs::write(&included, format!("{import}\n"))?;
        assert_kept_fixes(
            &root,
            &included,
            &[
                (0..0, "use crate::new::Other;\n", 0),
                (0..import.len(), "use crate::new::Item;", 1),
            ],
        )
    }

    #[test]
    fn module_imports_rewrite_releases_only_its_original_binding() -> Result<()> {
        let text = "use crate::reconcile::reconcile;\nuse crate::other as worker;\nmod tests { fn reconcile() {} }\n";
        let syntax = syn::parse_file(text)?;
        let source = super::ImportSource::new(text);
        let owner = super::ModuleImports::from_syntax(&syntax, &source, &[])?;
        let Item::Use(original) = &syntax.items[0] else {
            return Err(anyhow::anyhow!("fixture function import"));
        };
        let start = syn::spanned::Spanned::span(original).start();
        let module = ["reconcile".to_string()];
        let naming_tokens = super::NamingTokens::from(text);
        let rewritten_paths = super::RewrittenPaths::new(&naming_tokens, &[]);
        assert!(!owner.collides(
            0,
            "reconcile",
            &module,
            &super::ImportProposal::RewriteAt(start),
            &rewritten_paths,
        ));
        assert!(owner.collides(
            0,
            "reconcile",
            &module,
            &super::ImportProposal::Addition,
            &rewritten_paths,
        ));
        assert!(owner.collides(
            0,
            "worker",
            &["worker".to_string()],
            &super::ImportProposal::RewriteAt(start),
            &rewritten_paths,
        ));
        Ok(())
    }

    #[test]
    fn module_imports_glob_rewrite_collides_only_with_another_use_of_the_name() -> Result<()> {
        let rewritten = "use crate::fold::net_root_face;";
        let module = ["fold".to_string()];
        for (body, collision) in [("fold::fold_faces()", true), ("net_root_face()", false)] {
            let text = format!("use super::*;\n{rewritten}\nfn f() {{ {body}; }}\n");
            let syntax = syn::parse_file(&text)?;
            let source = super::ImportSource::new(&text);
            let owner = super::ModuleImports::from_syntax(&syntax, &source, &[])?;
            let Item::Use(original) = &syntax.items[1] else {
                return Err(anyhow::anyhow!("fixture function import"));
            };
            let start = syn::spanned::Spanned::span(original).start();
            let offset = text
                .find(rewritten)
                .ok_or_else(|| anyhow::anyhow!("fixture function import text"))?;
            let rewritten_range = offset..offset + rewritten.len();
            let ranges = std::slice::from_ref(&rewritten_range);
            assert_eq!(
                owner.collides(
                    0,
                    "fold",
                    &module,
                    &super::ImportProposal::RewriteAt(start),
                    &super::RewrittenPaths::new(&super::NamingTokens::from(text.as_str()), ranges),
                ),
                collision,
                "{body}"
            );
        }
        Ok(())
    }

    #[test]
    fn module_imports_glob_yields_only_to_an_ungated_binding_of_the_same_target() -> Result<()> {
        let module = ["fold".to_string()];
        for (gate, collision) in [("", false), ("#[cfg(test)]\n", true)] {
            let text = format!(
                "use super::*;\n{gate}use crate::fold;\nfn f() {{ fold::fold_faces(); }}\n"
            );
            let syntax = syn::parse_file(&text)?;
            let source = super::ImportSource::new(&text);
            let owner = super::ModuleImports::from_syntax(&syntax, &source, &[])?;
            assert_eq!(
                owner.collides(
                    0,
                    "fold",
                    &module,
                    &super::ImportProposal::Addition,
                    &super::RewrittenPaths::new(&super::NamingTokens::from(text.as_str()), &[]),
                ),
                collision,
                "{gate}"
            );
        }
        Ok(())
    }

    #[test]
    fn module_imports_relative_anchors_share_resolved_targets() -> Result<()> {
        let source = "mod outer { mod m {} mod consumer { use crate::outer::m::{self}; } }";
        let offset = source
            .find("use")
            .ok_or_else(|| anyhow::anyhow!("fixture import"))?;
        let fixed = apply(
            source,
            &[(offset..offset, "use super::m;\nuse crate::outer::m;\n")],
        )?;
        assert_eq!(fixed, source);
        Ok(())
    }

    #[test]
    fn module_imports_ungated_proposal_replaces_kept_test_binding() -> Result<()> {
        let source = "#[cfg(test)] use crate::m::{self};\nuse crate::m::one;\n";
        let offset = source
            .find("use crate::m::one")
            .ok_or_else(|| anyhow::anyhow!("fixture function import"))?;
        let fixed = apply(
            source,
            &[(offset..source.trim_end().len(), "use crate::m;")],
        )?;
        assert_eq!(fixed, "\nuse crate::m;\n");
        Ok(())
    }

    /// A gated import must not take the place of the import that every build needs.
    #[test]
    fn module_imports_constant_gate_keeps_the_ungated_import() -> Result<()> {
        let both = "GATED\nuse crate::m;\n";
        let ungated = "\nuse crate::m;\n";
        let gated = "GATED\n\n";
        let cases = [
            ("#[cfg(false)]", both),
            ("#[cfg(not(true))]", both),
            ("#[cfg(all(unix, false))]", both),
            ("#[cfg_attr(true, cfg(false))]", both),
            ("#[cfg(all(version(\"1.90\"), false))]", both),
            ("#[cfg(test,)]", ungated),
            ("#[cfg(version(\"1.90\"))]", ungated),
            ("#[cfg(all(true, test))]", ungated),
            ("#[cfg_attr(true, cfg(test))]", ungated),
            ("#[cfg(true)]", gated),
            ("#[cfg(not(false))]", gated),
            ("#[cfg_attr(false, cfg(unix))]", gated),
        ];
        let mut fixed = Vec::new();
        let mut expected = Vec::new();
        for (gate, outcome) in cases {
            let kept = format!("{gate} use crate::m::{{self}};");
            let source = format!("{kept}\nuse crate::m::one;\n");
            let function_import = kept.len() + 1..source.trim_end().len();
            fixed.push((gate, apply(&source, &[(function_import, "use crate::m;")])?));
            expected.push((gate, outcome.replace("GATED", &kept)));
        }
        assert_eq!(fixed, expected);
        Ok(())
    }

    #[test]
    fn module_imports_preserve_public_gates_during_reservation_and_planning() -> Result<()> {
        let text = "#[cfg(test)] pub use crate::m::{self};\nuse crate::m::one;\n";
        let syntax = syn::parse_file(text)?;
        let source = super::ImportSource::new(text);
        let mut owner = super::ModuleImports::from_syntax(&syntax, &source, &[])?;
        assert!(matches!(
            owner.reserve_module(0, "crate::m", &super::ConditionalAttributes::default()),
            super::ImportReservation::Added,
        ));
        let module: ItemUse = syn::parse_str("use crate::m;")?;
        let bindings = super::collect_use_bindings(&module.tree);
        assert!(owner.covered(
            0,
            &bindings[0],
            super::PathStart::Scope,
            &super::ImportCondition::Always
        ));
        let offset = text
            .find("use crate::m::one")
            .ok_or_else(|| anyhow::anyhow!("function import"))?;
        let fixed = apply(text, &[(offset..text.trim_end().len(), "use crate::m;")])?;
        assert!(
            fixed.starts_with("#[cfg(test)] pub use crate::m::{self};\n"),
            "{fixed}"
        );
        let syntax = syn::parse_file(&fixed)?;
        let Item::Use(private) = &syntax.items[1] else {
            return Err(anyhow::anyhow!("private import missing: {fixed}"));
        };
        let expected: ItemUse = syn::parse_str("#[cfg(not(test))] use crate::m;")?;
        assert!(matches!(private.vis, syn::Visibility::Inherited));
        assert!(
            super::ImportCondition::from_attributes(&private.attrs)
                .equivalent(&super::ImportCondition::from_attributes(&expected.attrs))
        );
        Ok(())
    }

    #[test]
    fn module_imports_merge_overlapping_gates_without_widening_other_leaves() -> Result<()> {
        let source = "#[cfg(any(test, unix))] use crate::m::{self, Item};\n";
        let fixed = apply(
            source,
            &[(
                source.len()..source.len(),
                "#[cfg(any(test, windows))] use crate::m;\n",
            )],
        )?;
        let syntax = syn::parse_file(&fixed)?;
        let expected_module: ItemUse =
            syn::parse_str("#[cfg(any(test, unix, windows))] use crate::m;")?;
        let expected_item: ItemUse = syn::parse_str("#[cfg(any(test, unix))] use crate::m::Item;")?;
        let mut names = Vec::new();
        for item in syntax.items {
            let Item::Use(item) = item else {
                continue;
            };
            for binding in super::collect_use_bindings(&item.tree) {
                let expected = if binding.name() == Some("m") {
                    &expected_module
                } else {
                    &expected_item
                };
                assert!(
                    super::ImportCondition::from_attributes(&item.attrs)
                        .equivalent(&super::ImportCondition::from_attributes(&expected.attrs)),
                    "wrong binding configurations: {fixed}"
                );
                names.push(binding.name().unwrap_or("*").to_string());
            }
        }
        names.sort();
        assert_eq!(names, ["Item", "m"]);
        Ok(())
    }

    #[test]
    fn module_imports_merge_moves_and_rewrites_without_losing_references() -> Result<()> {
        let source = "use crate::m::one;\nfn run() { one(); }\n";
        let reference = source
            .rfind("one")
            .ok_or_else(|| anyhow::anyhow!("fixture reference"))?;
        let fixed = apply(
            source,
            &[
                (0..0, "use crate::m::{self};\n"),
                (0.."use crate::m::one;".len(), "use crate::m;"),
                (reference..reference + "one".len(), "m::one"),
            ],
        )?;
        assert_eq!(fixed, "use crate::m::{self};\n\nfn run() { m::one(); }\n");
        Ok(())
    }

    #[test]
    fn module_imports_prune_only_duplicate_leaves_and_recognize_renamed_self() -> Result<()> {
        let source = "use crate::m::{self as renamed, Item};\n";
        let fixed = apply(
            source,
            &[(
                source.len()..source.len(),
                "use crate::m as renamed;\nuse crate::m::{Item, Other};\n",
            )],
        )?;
        let syntax = syn::parse_file(&fixed)?;
        let bindings = syntax
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Use(item) => Some(super::collect_use_bindings(&item.tree)),
                _ => None,
            })
            .flatten()
            .map(|binding| binding.name().unwrap_or("*").to_string())
            .collect::<Vec<_>>();
        assert_eq!(bindings, ["renamed", "Item", "Other"]);
        assert!(
            fixed.starts_with(source),
            "retained imports keep their spelling: {fixed}"
        );
        Ok(())
    }

    #[test]
    fn module_imports_reserve_each_inline_module_and_block_separately() -> Result<()> {
        let source =
            "use crate::m;\nmod child { use crate::m; fn f() { use crate::m; } }\nmod other {}\n";
        let other = source
            .find("{}")
            .ok_or_else(|| anyhow::anyhow!("fixture module"))?
            + 1;
        let fixed = apply(source, &[(other..other, "use crate::m;")])?;
        assert_eq!(
            fixed,
            "use crate::m;\nmod child { use crate::m; fn f() { use crate::m; } }\nmod other {use crate::m;}\n"
        );
        Ok(())
    }

    #[test]
    fn module_imports_preserve_cfg_exports_globs_and_unnamed_imports() -> Result<()> {
        let source = "#[cfg(test)] use crate::m;\npub use crate::a::PublicItem;\n";
        let addition = "#[cfg(not(test))] use crate::m;\nuse crate::a::Item;\nuse crate::traits::{self as traits, Trait as _};\nuse crate::traits::*;\nuse crate::traits::Trait as _;\n";
        let fixed = apply(source, &[(source.len()..source.len(), addition)])?;
        assert_eq!(fixed, format!("{source}{addition}"));
        Ok(())
    }

    #[test]
    fn module_imports_deduplicate_identical_edits_before_reserving_names() -> Result<()> {
        let source = "use crate::m::one;\n";
        let edit = (0..source.trim_end().len(), "use crate::m;");
        let fixed = apply(source, &[edit.clone(), edit])?;
        assert_eq!(fixed, "use crate::m;\n");
        Ok(())
    }
}
