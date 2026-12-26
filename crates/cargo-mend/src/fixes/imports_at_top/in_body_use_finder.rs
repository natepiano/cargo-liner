use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Context;
use proc_macro2::LineColumn;
use syn::Attribute;
use syn::Block;
use syn::File;
use syn::Item;
use syn::ItemMod;
use syn::ItemUse;
use syn::Stmt;
use syn::UseTree;
use syn::spanned::Spanned;
use syn::visit::Visit;

use super::name_uses::ExistingImport;
use super::name_uses::FirstName;
use super::name_uses::MoveConflict;
use super::name_uses::MovedName;
use super::name_uses::TargetModule;
use crate::config::DiagnosticCode;
use crate::fixes::constants::IMPORTS_AT_TOP_MESSAGE;
use crate::fixes::constants::IMPORTS_AT_TOP_SUGGESTION;
use crate::fixes::facade_redirect;
use crate::fixes::imports;
use crate::fixes::imports::ConditionalAttributes;
use crate::fixes::imports::GateSource;
use crate::fixes::imports::GateTracking;
use crate::fixes::imports::ImportGroup;
use crate::fixes::imports::ImportMove;
use crate::fixes::imports::ImportSource;
use crate::fixes::imports::ModuleImports;
use crate::fixes::imports::UseBinding;
use crate::fixes::imports::UseFix;
use crate::fixes::inline_path_qualified_type::MacroBindings;
use crate::fixes::prefer_module_import;
use crate::fixes::prefer_module_import::CrateSources;
use crate::reporting::Finding;
use crate::reporting::FixSupport;
use crate::reporting::ItemVisibility;
use crate::reporting::Severity;
use crate::rust_syntax;
use crate::rust_syntax::PathAnchor;

/// An active module scope required by every import move and insertion.
/// The file scan installs the root scope, and entering a module replaces it
/// until that module's traversal finishes; emission never has an absent scope.
struct ScopedUseFinder {
    /// Byte offset where new `use` lines insert at the top of the scope.
    /// Sits just after the last top-of-scope `use`, or at the first
    /// non-use item, or at the start of the scope when neither exists.
    insertion_offset: usize,
    /// Indent (spaces and/or tabs) to prepend to inserted `use` lines.
    indent:           String,
}

struct InBodyUseFinder<'a> {
    syntax:                 &'a File,
    macro_bindings:         MacroBindings,
    crate_sources:          CrateSources<'a>,
    external_crates:        &'a BTreeSet<String>,
    source:                 &'a ImportSource<'a>,
    text:                   &'a str,
    path:                   &'a Path,
    display_path:           &'a str,
    scope:                  ScopedUseFinder,
    imports:                ModuleImports,
    /// Source text of the `#[cfg]`/`#[cfg_attr]` attributes on every enclosing
    /// construct the visitor is currently inside, outermost first. A nested
    /// `use` that moves to the module scope carries these attributes with it so
    /// the import stays conditionally compiled. Emptied on entering an inline
    /// module (an inner `use` moves only to that module's top, which the
    /// module's own gate already wraps).
    conditional_attributes: ConditionalAttributes,
    result:                 anyhow::Result<()>,
    findings:               Vec<Finding>,
    fixes:                  Vec<UseFix>,
}

impl InBodyUseFinder<'_> {
    fn attributes(&self, attributes: &[Attribute]) -> ConditionalAttributes {
        ConditionalAttributes::from_attributes(self.source, attributes)
    }

    fn try_emit_fix(&mut self, use_item: &ItemUse) -> anyhow::Result<()> {
        // `InBodyUseFinder::try_emit_fix` leaves `use_item` in place when a non-`cfg`
        // attribute on the `use` itself (`#[allow(...)]`, a doc comment, …) can change
        // what the import means.
        if use_item
            .attrs
            .iter()
            .any(|attribute| !imports::is_conditional(attribute))
        {
            return Ok(());
        }

        let Ok(bare_paths) = flatten_use_to_bare_paths(&use_item.tree)
            .map(ImportLeaf::into_named)
            .collect::<Result<Vec<_>, _>>()
        else {
            return Ok(());
        };
        if bare_paths.is_empty() {
            return Ok(());
        }

        if self.changes_name_use(use_item) {
            return Ok(());
        }

        // `conditional_attributes` combines every enclosing `#[cfg]` plus
        // any `#[cfg]` on the `use` itself. Non-empty means the import is
        // conditionally compiled and the attributes travel with it to the top.
        let mut conditional_attributes = self.conditional_attributes.clone();
        conditional_attributes.extend(self.attributes(&use_item.attrs));
        let item_offset = SourcePosition::new(self.source, use_item.span().start())?.offset;
        let movement = self.imports.move_import(
            self.scope.insertion_offset,
            use_item,
            item_offset,
            &conditional_attributes,
        );
        self.emit_move(use_item, &bare_paths, &conditional_attributes, movement)
    }

    /// Whether the move of `use_item` changes what a use of one of its names means.
    fn changes_name_use(&self, use_item: &ItemUse) -> bool {
        let is_absolute = use_item.leading_colon.is_some();
        let insertion_offset = self.scope.insertion_offset;
        let module = rust_syntax::unraw_segments(self.imports.module_at(insertion_offset));
        let target_module = TargetModule {
            syntax:          self.syntax,
            macro_bindings:  &self.macro_bindings,
            path:            &module,
            crate_sources:   self.crate_sources,
            external_crates: self.external_crates,
        };
        imports::collect_use_bindings(&use_item.tree)
            .iter()
            .any(|binding| {
                let UseBinding::Named { name, path } = binding else {
                    return false;
                };
                if name == "_" {
                    return false;
                }
                let existing_import =
                    if self.imports.has_import(insertion_offset, binding, use_item) {
                        ExistingImport::Present
                    } else {
                        ExistingImport::Absent
                    };
                let first_name = path.split("::").next().unwrap_or(path);
                let is_proven = is_absolute
                    || PathAnchor::from(first_name) != PathAnchor::Name
                    || self.imports.has_external_crate(first_name)
                    || self.imports.binds_name(insertion_offset, first_name);
                let move_conflict = target_module.move_conflict(MovedName {
                    name: rust_syntax::unraw_name(name),
                    path,
                    item_start: use_item.span().start(),
                    existing_import,
                    first_name: if is_proven {
                        FirstName::Proven
                    } else {
                        FirstName::Unproven
                    },
                });
                match move_conflict {
                    MoveConflict::Absent => false,
                    MoveConflict::WithValue => is_absolute || self.can_supply_value(&module, path),
                    MoveConflict::Present => true,
                }
            })
    }

    /// Whether the import of `path` in `module` can supply a value.
    fn can_supply_value(&self, module: &[String], path: &str) -> bool {
        let segments = rust_syntax::unraw_segments(&imports::path_segments(path));
        if segments
            .first()
            .is_some_and(|first_name| self.imports.has_external_crate(first_name))
        {
            return true;
        }
        facade_redirect::absolute_use_path(module, &segments).is_none_or(|item_path| {
            item_path.split_last().is_some_and(|(item, item_module)| {
                prefer_module_import::can_supply_value(
                    self.crate_sources,
                    item_module,
                    item,
                    module,
                )
            })
        })
    }

    /// Push the finding and the insertion/deletion fixes for a movable `use`.
    /// Carried gates keep the import conditionally compiled. The shared owner
    /// chooses whether the move needs an insertion or only a deletion.
    fn emit_move(
        &mut self,
        use_item: &ItemUse,
        bare_paths: &[NamedImport],
        conditional_attributes: &ConditionalAttributes,
        movement: ImportMove,
    ) -> anyhow::Result<()> {
        if matches!(movement, ImportMove::Blocked) {
            return Ok(());
        }
        let use_span = use_item.span();
        // `use_span` includes the first attribute. Build the moved text from
        // `use_item.use_token` so `conditional_attributes` are emitted once.
        let attr_start = SourcePosition::new(self.source, use_span.start())?.offset;
        let use_kw = use_item.use_token.span().start();
        let use_location = SourcePosition::new(self.source, use_kw)?;
        let use_kw_start = use_location.offset;
        let use_end = SourcePosition::new(self.source, use_span.end())?.offset;
        let use_end_with_nl = if self.text.as_bytes().get(use_end) == Some(&b'\n') {
            use_end + 1
        } else {
            use_end
        };
        let line_start = line_start_offset(self.text, attr_start);
        let leading = &self.text[line_start..attr_start];
        let delete_start = if leading
            .chars()
            .all(|character| character == ' ' || character == '\t')
        {
            line_start
        } else {
            attr_start
        };

        let group = bare_paths.first().map(|binding| ImportGroup {
            bare_name: binding.name.clone(),
            full_path: binding.path.clone(),
        });

        self.findings.push(Finding {
            disposition:     Finding::disposition(
                DiagnosticCode::ImportsAtTop,
                Severity::Warning,
                FixSupport::ImportsAtTop,
            ),
            diagnostic_code: DiagnosticCode::ImportsAtTop,
            path:            self.display_path.to_string(),
            line:            use_kw.line,
            column:          use_kw.column + 1,
            highlight_len:   (use_end - use_kw_start).max(1),
            source_line:     use_location.source_line.to_string(),
            item:            None,
            message:         IMPORTS_AT_TOP_MESSAGE.to_string(),
            suggestion:      Some(IMPORTS_AT_TOP_SUGGESTION.to_string()),
            related:         None,
            item_visibility: ItemVisibility::default(),
        });

        match movement {
            ImportMove::Blocked | ImportMove::Delete => {},
            ImportMove::Insert => self.emit_insertion(
                conditional_attributes,
                use_kw_start,
                use_end,
                use_kw.line,
                group.as_ref(),
            ),
        }

        self.fixes.push(
            UseFix {
                path:         self.path.to_path_buf(),
                start:        delete_start,
                end:          use_end_with_nl,
                replacement:  String::new(),
                import_group: group,
                finding:      None,
            }
            .with_finding(DiagnosticCode::ImportsAtTop, use_kw.line),
        );
        Ok(())
    }

    /// Insert the proposal chosen by the shared scope import owner.
    fn emit_insertion(
        &mut self,
        conditional_attributes: &ConditionalAttributes,
        use_kw_start: usize,
        use_end: usize,
        line: usize,
        group: Option<&ImportGroup>,
    ) {
        let indent = self.scope.indent.clone();
        let insertion_offset = self.scope.insertion_offset;

        let use_text = &self.text[use_kw_start..use_end];
        let mut insertion = conditional_attributes.render(&indent);
        insertion.push_str(&indent);
        insertion.push_str(use_text);
        insertion.push('\n');
        self.fixes.push(
            UseFix {
                path:         self.path.to_path_buf(),
                start:        insertion_offset,
                end:          insertion_offset,
                replacement:  insertion,
                import_group: group.cloned(),
                finding:      None,
            }
            .with_finding(DiagnosticCode::ImportsAtTop, line),
        );
    }
}

impl GateTracking for InBodyUseFinder<'_> {
    fn gate_source(&self) -> GateSource<'_, '_> {
        GateSource {
            indexed: self.source,
        }
    }

    fn conditional_attributes_mut(&mut self) -> &mut ConditionalAttributes {
        &mut self.conditional_attributes
    }
}

impl Visit<'_> for InBodyUseFinder<'_> {
    imports::gate_tracking_visit!();

    fn visit_item_mod(&mut self, node: &ItemMod) {
        let Some((brace, items)) = &node.content else {
            return;
        };
        let nested_default = format!("{}    ", self.scope.indent);
        let scope = SourcePosition::new(self.source, brace.span.open().end()).and_then(|opening| {
            compute_scope_for_items(
                items,
                self.text,
                self.source,
                &nested_default,
                opening.offset,
            )
        });
        let scope = match scope {
            Ok(scope) => scope,
            Err(error) => {
                self.result = Err(error);
                return;
            },
        };
        // `visit_item_mod` clears `self.conditional_attributes` because `node` opens its own scope:
        // an inner `use` moves only to this module's top, which the module's own gate
        // already wraps, so gates from enclosing constructs no longer apply. Clear the
        // stack for the body and restore it afterward.
        let outer_attributes = std::mem::take(&mut self.conditional_attributes);
        let parent_scope = std::mem::replace(&mut self.scope, scope);
        for item in items {
            self.visit_item(item);
        }
        self.scope = parent_scope;
        self.conditional_attributes = outer_attributes;
    }

    fn visit_block(&mut self, node: &Block) {
        for stmt in &node.stmts {
            if self.result.is_err() {
                return;
            }
            match stmt {
                Stmt::Item(Item::Use(use_item)) => {
                    if let Err(error) = self.try_emit_fix(use_item) {
                        self.result = Err(error);
                        return;
                    }
                },
                Stmt::Item(_) | Stmt::Local(_) | Stmt::Expr(_, _) | Stmt::Macro(_) => {
                    self.visit_stmt(stmt);
                },
            }
        }
    }
}

#[cfg(test)]
pub(super) fn scan(
    syntax: &File,
    text: &str,
    path: &Path,
    display_path: &str,
) -> anyhow::Result<(Vec<Finding>, Vec<UseFix>)> {
    scan_at_module(
        syntax,
        text,
        path,
        display_path,
        &[],
        CrateSources {
            source_root: Path::new("missing-source-root"),
            sources:     &rust_syntax::ParsedSources::default(),
        },
        &BTreeSet::new(),
    )
}

pub(super) fn scan_at_module(
    syntax: &File,
    text: &str,
    path: &Path,
    display_path: &str,
    module: &[String],
    crate_sources: CrateSources<'_>,
    external_crates: &BTreeSet<String>,
) -> anyhow::Result<(Vec<Finding>, Vec<UseFix>)> {
    let indexed = ImportSource::new(text);
    let root_scope = compute_scope_for_items(&syntax.items, text, &indexed, "", 0)?;
    let mut visitor = InBodyUseFinder {
        syntax,
        macro_bindings: MacroBindings::collect(syntax),
        crate_sources,
        external_crates,
        source: &indexed,
        text,
        path,
        display_path,
        scope: root_scope,
        imports: ModuleImports::from_syntax(syntax, &indexed, module)?
            .with_included_text(crate_sources.sources.included_text(path))
            .with_external_crates(external_crates.clone()),
        conditional_attributes: ConditionalAttributes::default(),
        result: Ok(()),
        findings: Vec::new(),
        fixes: Vec::new(),
    };
    for item in &syntax.items {
        visitor.visit_item(item);
    }
    visitor.result?;
    Ok((visitor.findings, visitor.fixes))
}

fn compute_scope_for_items(
    items: &[Item],
    text: &str,
    source: &ImportSource<'_>,
    default_indent: &str,
    empty_offset: usize,
) -> anyhow::Result<ScopedUseFinder> {
    let mut insertion = ScopeInsertion::EmptyModule(empty_offset);
    let mut detected_indent: Option<String> = None;

    for item in items {
        let item_start_lc = item.span().start();
        let item_start = SourcePosition::new(source, item_start_lc)?.offset;
        if let ScopeInsertion::EmptyModule(_) = insertion {
            insertion = ScopeInsertion::BeforeItem(item_start);
        }
        if detected_indent.is_none() {
            detected_indent = Some(indent_for_offset(text, item_start));
        }
        if let Item::Use(item_use) = item {
            let end = SourcePosition::new(source, item_use.span().end())?.offset;
            let end = if text.as_bytes().get(end) == Some(&b'\n') {
                end + 1
            } else {
                end
            };
            insertion = ScopeInsertion::AfterUse(end);
        }
    }

    let insertion_offset = insertion.offset();
    let indent = detected_indent.unwrap_or_else(|| default_indent.to_string());
    Ok(ScopedUseFinder {
        insertion_offset,
        indent,
    })
}

fn indent_for_offset(text: &str, offset: usize) -> String {
    let line_start = line_start_offset(text, offset);
    let leading = &text[line_start..offset];
    if leading
        .chars()
        .all(|character| character == ' ' || character == '\t')
    {
        leading.to_string()
    } else {
        String::new()
    }
}

fn line_start_offset(text: &str, offset: usize) -> usize {
    text[..offset]
        .rfind('\n')
        .map_or(0, |position| position + 1)
}

/// A named import that can participate in move and duplicate planning.
#[derive(Debug, PartialEq)]
struct NamedImport {
    name: String,
    path: String,
}

/// Globs may shadow arbitrary names, so only the named phase can be moved.
#[derive(Debug, PartialEq)]
enum ImportLeaf {
    Named(NamedImport),
    Glob { path: String },
}

impl ImportLeaf {
    fn into_named(self) -> Result<NamedImport, String> {
        match self {
            Self::Named(binding) => Ok(binding),
            Self::Glob { path } => Err(path),
        }
    }
}

/// An empty module inserts at its real opening position, supplied by the caller.
/// It never starts at a placeholder zero that needs repair after scope collection.
enum ScopeInsertion {
    AfterUse(usize),
    BeforeItem(usize),
    EmptyModule(usize),
}

impl ScopeInsertion {
    const fn offset(self) -> usize {
        match self {
            Self::AfterUse(offset) | Self::BeforeItem(offset) | Self::EmptyModule(offset) => offset,
        }
    }
}

fn flatten_use_to_bare_paths(tree: &UseTree) -> impl Iterator<Item = ImportLeaf> {
    imports::collect_use_bindings(tree)
        .into_iter()
        .map(|binding| {
            binding.name().map_or_else(
                || ImportLeaf::Glob {
                    path: binding.path().to_string(),
                },
                |name| {
                    ImportLeaf::Named(NamedImport {
                        name: name.to_string(),
                        path: binding.path().to_string(),
                    })
                },
            )
        })
}

/// A source-bound character position checked before move or insertion planning.
/// Invalid lines and columns are rejected instead of becoming byte zero; diagnostics
/// carry the original source line rather than substituting empty text for a missing line.
/// Character columns are converted to byte offsets against that same source.
struct SourcePosition<'a> {
    offset:      usize,
    source_line: &'a str,
}

impl<'a> SourcePosition<'a> {
    fn new(source: &ImportSource<'a>, position: LineColumn) -> anyhow::Result<Self> {
        let location = source
            .locate(position, position)
            .with_context(|| format!("invalid import source position: {position:?}"))?;
        Ok(Self {
            offset:      location.start(),
            source_line: location.source_line(),
        })
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    clippy::panic,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use proc_macro2::LineColumn;
    use syn::File;
    use syn::Item;
    use syn::UseTree;
    use syn::parse_str;

    use super::ImportLeaf;
    use super::NamedImport;
    use super::flatten_use_to_bare_paths;

    fn named(name: &str, path: &str) -> ImportLeaf {
        ImportLeaf::Named(NamedImport {
            name: name.to_string(),
            path: path.to_string(),
        })
    }

    fn parse_tree(source: &str) -> UseTree {
        let file: File = parse_str(source).expect("parse");
        let item = file
            .items
            .into_iter()
            .next()
            .expect("fixture should produce one item");
        let Item::Use(item_use) = item else {
            panic!("expected use item")
        };
        item_use.tree
    }

    #[test]
    fn checked_positions_reject_invalid_lines_and_columns_and_keep_source_text() {
        let text = "// é\nfn f() { use crate::a::Thing; }\n";
        let source = crate::fixes::imports::ImportSource::new(text);
        let at = |line, column| LineColumn { line, column };
        for position in [at(0, 0), at(4, 0), at(2, 99)] {
            assert!(super::SourcePosition::new(&source, position).is_err());
        }
        let position = super::SourcePosition::new(&source, at(2, 9)).expect("use keyword");
        assert_eq!(position.source_line, "fn f() { use crate::a::Thing; }");
        assert_eq!(&text[position.offset..position.offset + 3], "use");
        let end = super::SourcePosition::new(&source, at(3, 0)).expect("final empty line");
        assert_eq!(end.offset, text.len());
        assert_eq!(end.source_line, "");
    }

    #[test]
    fn finder_rejects_mismatched_source_before_returning_edits() {
        let syntax = syn::parse_file("fn f() { use crate::a::Thing; }").expect("fixture");
        assert!(super::scan(&syntax, "", std::path::Path::new("lib.rs"), "lib.rs").is_err());
    }

    #[test]
    fn local_trait_import_under_parent_glob_stays_free_of_unused_imports() -> anyhow::Result<()> {
        let text = r"pub mod api {
    pub trait Apply { fn apply(self); }
    impl Apply for u8 { fn apply(self) {} }
}
use api::Apply;
pub fn parent() { 1u8.apply(); }
pub mod child {
    use super::*;
    pub fn check() {
        use crate::api::Apply as _;
        1u8.apply();
        parent();
    }
}
";
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("fixture.rs");
        std::fs::write(&path, text)?;
        let syntax = syn::parse_file(text)?;
        let (_, fixes) = super::scan(&syntax, text, &path, "fixture.rs")?;
        let fixes = crate::fixes::imports::ValidatedFixSet::try_from(fixes)?;
        crate::fixes::imports::apply_fixes(&fixes)?;
        let output = std::process::Command::new("rustc")
            .args([
                "--crate-type=lib",
                "--emit=metadata",
                "--deny=unused-imports",
            ])
            .arg(&path)
            .arg("--out-dir")
            .arg(temp.path())
            .output()?;
        assert!(
            output.status.success(),
            "rewritten imports must compile without unused imports: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    /// Applies the fixes of `scan` to each source and compares the result.
    fn assert_imports_moved(cases: &[(&str, &str)]) -> anyhow::Result<()> {
        for (source, expected) in cases {
            let temp = tempfile::tempdir()?;
            let path = temp.path().join("fixture.rs");
            std::fs::write(&path, source)?;
            let syntax = syn::parse_file(source)?;
            let (_, fixes) = super::scan(&syntax, source, &path, "fixture.rs")?;
            let fixes = crate::fixes::imports::ValidatedFixSet::try_from(fixes)?;
            crate::fixes::imports::apply_fixes(&fixes)?;
            let rewritten = std::fs::read_to_string(&path)?;
            syn::parse_file(&rewritten)?;
            assert_eq!(rewritten, *expected, "moved imports: {source}");
        }
        Ok(())
    }

    #[test]
    fn moving_imports_checks_glob_scope_and_cfg_overlap() -> anyhow::Result<()> {
        assert_imports_moved(&[
            (
                "use crate::api::*;\nfn f() { use crate::api::Apply; }\n",
                "use crate::api::*;\nfn f() { use crate::api::Apply; }\n",
            ),
            (
                "mod sibling { use crate::api::*; }\nfn f() { use crate::api::Apply; }\n",
                "use crate::api::Apply;\nmod sibling { use crate::api::*; }\nfn f() {  }\n",
            ),
            (
                "#[cfg(flag)] use crate::api::*;\nfn f() { #[cfg(not(flag))] use crate::api::Apply; }\n",
                "#[cfg(flag)] use crate::api::*;\n#[cfg(not(flag))]\nuse crate::api::Apply;\nfn f() {  }\n",
            ),
        ])
    }

    /// The inner import moved first. Its `tools::run()` then used the import of the outer block.
    #[test]
    fn a_different_import_of_an_outer_block_keeps_the_import() -> anyhow::Result<()> {
        assert_imports_moved(&[(
            "fn f() { { use crate::first::tools; tools::run(); } use crate::second::tools; tools::run(); }\n",
            "use crate::second::tools;\nfn f() { { use crate::first::tools; tools::run(); }  tools::run(); }\n",
        )])
    }

    /// After the move, a binding that stays in a block hides the moved import. In the last row,
    /// that binding supplies the first name of the import path.
    #[test]
    fn a_nearer_binding_that_stays_keeps_the_import() -> anyhow::Result<()> {
        for source in [
            "fn f() { #[allow(unused_imports)] use crate::second::tools; { use crate::first::tools; tools::run(); } }\n",
            "fn f() { mod tools {} { use crate::first::tools; tools::run(); } }\n",
            "fn f() { use crate::second::*; { use crate::first::tools; tools::run(); } }\n",
            "fn f() { use crate::second::*; use crate::first::tools; tools::run(); }\n",
            "fn f() { #[allow(unused_imports)] use tools::v2 as tools; { use tools::run; run(); } }\n",
        ] {
            assert_imports_moved(&[(source, source)])?;
        }
        Ok(())
    }

    /// At the module, `Choice` is not in scope (E0432).
    #[test]
    fn an_import_through_a_block_item_stays() -> anyhow::Result<()> {
        let source = "fn f() { enum Choice { First } use Choice::First; let _ = First; }\n";
        assert_imports_moved(&[(source, source)])
    }

    /// The rows have these bindings:
    ///
    /// - an unrelated name
    /// - the same module
    /// - a binding in a block next to the import
    /// - a binding in a block outside the module of the import
    /// - `use tools::tools`, where the inner `tools` is a function or a macro
    #[test]
    fn a_block_binding_that_cannot_hide_the_import_permits_the_move() -> anyhow::Result<()> {
        assert_imports_moved(&[
            (
                "fn f() { #[allow(unused_imports)] use crate::second::helpers; { use crate::first::tools; tools::run(); } }\n",
                "use crate::first::tools;\nfn f() { #[allow(unused_imports)] use crate::second::helpers; {  tools::run(); } }\n",
            ),
            (
                "fn f() { #[allow(unused_imports)] use crate::first::tools; { use crate::first::tools; tools::run(); } }\n",
                "use crate::first::tools;\nfn f() { #[allow(unused_imports)] use crate::first::tools; {  tools::run(); } }\n",
            ),
            (
                "fn f() { { #[allow(unused_imports)] use crate::second::tools; } use crate::first::tools; tools::run(); }\n",
                "use crate::first::tools;\nfn f() { { #[allow(unused_imports)] use crate::second::tools; }  tools::run(); }\n",
            ),
            (
                "fn f() { #[allow(unused_imports)] use crate::second::tools;\nmod inner {\nfn g() { use crate::first::tools; tools::run(); }\n} }\n",
                "fn f() { #[allow(unused_imports)] use crate::second::tools;\nmod inner {\nuse crate::first::tools;\nfn g() {  tools::run(); }\n} }\n",
            ),
            (
                "fn f() { #[allow(unused_imports)] use tools::tools; { use tools::run; run(); } }\n",
                "use tools::run;\nfn f() { #[allow(unused_imports)] use tools::tools; {  run(); } }\n",
            ),
        ])
    }

    fn assert_imports_stay(sources: &[&str]) -> anyhow::Result<()> {
        for source in sources {
            assert_imports_moved(&[(source, source)])?;
        }
        Ok(())
    }

    /// After the move, the call used the variable and not the function of `tools`.
    #[test]
    fn a_variable_outside_the_block_keeps_the_import() -> anyhow::Result<()> {
        assert_imports_stay(&[
            "fn f(stop: fn()) { use crate::tools::stop; stop(); }\n",
            "fn f() { let LIMIT = 1; { use crate::tools::LIMIT; run(LIMIT); } }\n",
            "fn f() { let stop = run; { use crate::tools::stop; println!(\"{}\", stop()); } }\n",
            "fn f() { let stop = run; { use crate::tools::STOP as stop; println!(\"{stop}\"); } }\n",
            "fn f() { if let Some(stop) = next() { use crate::tools::stop; stop(); } }\n",
            "fn f() { while let Some(stop) = next() { use crate::tools::stop; stop(); } }\n",
            "fn f() { for stop in all() { use crate::tools::stop; stop(); } }\n",
            "fn f() { match next() { Some(stop) => { use crate::tools::stop; stop(); }, None => {} } }\n",
            "fn f() { run(|stop| { use crate::tools::stop; stop(); }); }\n",
            "fn f<const LIMIT: usize>() { use crate::tools::LIMIT; run(LIMIT); }\n",
        ])
    }

    #[test]
    fn a_generic_parameter_outside_the_block_keeps_the_import() -> anyhow::Result<()> {
        assert_imports_stay(&[
            "fn f<Item>() { use crate::tools::Item; let _: Item; }\n",
            "impl<Item> Tool<Item> { fn f() { use crate::tools::Item; let _ = Item::new(); } }\n",
            "trait Tool<Item> { fn f() { use crate::tools::Item; let _: Item; } }\n",
        ])
    }

    /// The moved `Result` replaced the prelude `Result` in the other function.
    #[test]
    fn a_prelude_name_of_other_code_keeps_the_import() -> anyhow::Result<()> {
        assert_imports_stay(&[
            "fn f() { use crate::tools::Result; let _: Result<()>; }\nfn g() -> Result<(), ()> { Ok(()) }\n",
            "fn f() { use crate::tools::drop; drop(1); }\nfn g() { drop(2); }\n",
            "fn f() { { use crate::tools::drop; drop(1); } drop(2); }\n",
            "fn f() { use crate::tools::Ok; Ok(1); }\nfn g() { let Ok(_) = next() else { return }; }\n",
            "fn f() { use crate::tools::None; run(None); }\nfn g() { match next() { None => {}, _ => {} } }\n",
            "fn f() { use crate::tools::vec; vec::run(); }\nfn g() { vec![1]; }\n",
            "fn f() { use crate::tools::Vec; Vec::run(); }\nfn g() { println!(\"{:?}\", Vec::<u8>::new()); }\n",
            "fn f() { use crate::tools::drop; drop(1); }\nmacro_rules! end { () => { drop(2) }; }\n",
            "fn f() { use crate::tools::Eq; let _: Eq; }\n#[derive(PartialEq, Eq)]\nstruct Tool;\n",
            "fn f() { use crate::tools::Result; let _: Result<()>; }\nmod inner { use super::*; fn g() -> Result<(), ()> { Ok(()) } }\n",
            "fn f() { use crate::tools::Result; let _: Result<()>; }\nmod inner { fn g() { use super::*; let _: Result<(), ()> = Ok(()); } }\n",
        ])
    }

    /// At the top of the file, the module `tools::tools` hid the crate `tools` (E0425).
    #[test]
    fn a_module_with_the_name_of_its_crate_keeps_the_import() -> anyhow::Result<()> {
        assert_imports_stay(&[
            "fn f() { use tools::tools; tools::run(); }\nfn g() { tools::stop(); }\n",
            "fn f() { use tools::tools; let _: tools; }\nfn g() { tools::stop(); }\n",
        ])
    }

    /// The macro can declare a nearer `tools`, or the `tools` that the import path uses.
    #[test]
    fn a_name_that_a_macro_of_a_block_can_make_keeps_the_import() -> anyhow::Result<()> {
        assert_imports_stay(&[
            "fn f() { make_tools!(); { use crate::first::tools; tools::run(); } }\n",
            "fn f() { make_tools! {} { use crate::first::tools; tools::run(); } }\n",
            "fn f() { #[make_tools] struct Tool; { use crate::first::tools; tools::run(); } }\n",
            "fn f() { make_tools!(); use tools::run; run(); }\n",
            "fn f() { make_tools!(); { use tools::run; run(); } }\n",
        ])
    }

    /// At the top of the file, `helper` is not in scope (E0432).
    #[test]
    fn an_import_of_a_local_macro_stays() -> anyhow::Result<()> {
        assert_imports_stay(&[
            "fn f() { macro_rules! helper { () => {} } use helper as run; run!(); }\n",
            "fn f() { macro_rules! helper { () => {} } { use helper as run; run!(); } }\n",
            "macro_rules! helper { () => {} }\nfn f() { use helper as run; run!(); }\n",
        ])
    }

    /// The rows have these bindings and uses of the name:
    ///
    /// - a variable that hides the import before and after the move
    /// - a variable, a field, a method and a local function in a different function
    /// - an import of the same name in a different function
    /// - a path that starts at a module
    /// - a child module that does not import the names of its parent
    /// - a statement macro of the standard library
    /// - a derive of the imported standard trait
    /// - an external path beside a macro
    /// - a macro with the name of its crate
    #[test]
    fn a_name_with_the_same_meaning_permits_the_move() -> anyhow::Result<()> {
        assert_imports_moved(&[
            (
                "fn f() { use crate::tools::stop; stop(); let stop = 1; run(stop); }\n",
                "use crate::tools::stop;\nfn f() {  stop(); let stop = 1; run(stop); }\n",
            ),
            (
                "fn f() { use crate::tools::stop; stop(); }\nfn g(stop: Tool) { stop.stop(); run(stop.stop); println!(\"{stop}\"); }\n",
                "use crate::tools::stop;\nfn f() {  stop(); }\nfn g(stop: Tool) { stop.stop(); run(stop.stop); println!(\"{stop}\"); }\n",
            ),
            (
                "fn f() { use crate::tools::stop; stop(); }\nfn g() { stop(); fn stop() {} }\n",
                "use crate::tools::stop;\nfn f() {  stop(); }\nfn g() { stop(); fn stop() {} }\n",
            ),
            (
                "fn f() { use crate::tools::Result; let _: Result<()>; }\nfn g() { #[allow(unused_imports)] use crate::other::Result; let _: Result<()>; }\n",
                "use crate::tools::Result;\nfn f() {  let _: Result<()>; }\nfn g() { #[allow(unused_imports)] use crate::other::Result; let _: Result<()>; }\n",
            ),
            (
                "fn f() { use crate::tools::Result; let _: Result<()>; }\nfn g() -> std::fmt::Result { Ok(()) }\n",
                "use crate::tools::Result;\nfn f() {  let _: Result<()>; }\nfn g() -> std::fmt::Result { Ok(()) }\n",
            ),
            (
                "fn f() { use crate::tools::Result; let _: Result<()>; }\nmod inner { fn g() -> Result<(), ()> { Ok(()) } }\n",
                "use crate::tools::Result;\nfn f() {  let _: Result<()>; }\nmod inner { fn g() -> Result<(), ()> { Ok(()) } }\n",
            ),
            (
                "fn f() { println!(); { use crate::first::tools; tools::run(); } }\n",
                "use crate::first::tools;\nfn f() { println!(); {  tools::run(); } }\n",
            ),
            (
                "fn f() { use std::fmt::Debug; run::<dyn Debug>(); }\n#[derive(Debug)]\nstruct Tool;\n",
                "use std::fmt::Debug;\nfn f() {  run::<dyn Debug>(); }\n#[derive(Debug)]\nstruct Tool;\n",
            ),
            (
                "fn f() { use std::fmt::Debug; run::<dyn Debug>(); }\n#[cfg_attr(test, derive(Debug))]\nstruct Tool;\n",
                "use std::fmt::Debug;\nfn f() {  run::<dyn Debug>(); }\n#[cfg_attr(test, derive(Debug))]\nstruct Tool;\n",
            ),
            (
                "fn f() { make_tools!(); use std::mem; mem::take(tool); }\n",
                "use std::mem;\nfn f() { make_tools!();  mem::take(tool); }\n",
            ),
            (
                "fn f() { use tools::tools; run(tools!(1)); }\nfn g() -> tools::Result<()> { run() }\n",
                "use tools::tools;\nfn f() {  run(tools!(1)); }\nfn g() -> tools::Result<()> { run() }\n",
            ),
        ])
    }

    #[test]
    fn moved_import_keeps_unicode_diagnostic_and_edit_bytes() -> anyhow::Result<()> {
        let line = "fn f() { /* é */ use crate::a::Thing; }";
        let text = format!("// é\n{line}\n");
        let syntax = syn::parse_file(&text)?;
        let (findings, fixes) =
            super::scan(&syntax, &text, std::path::Path::new("lib.rs"), "lib.rs")?;
        assert_eq!(findings[0].source_line, line);
        assert_eq!(findings[0].line, 2);
        assert_eq!(fixes[0].replacement, "use crate::a::Thing;\n");
        assert_eq!(&text[fixes[1].start..fixes[1].end], "use crate::a::Thing;");
        Ok(())
    }

    #[test]
    fn moved_imports_keep_cfg_only_dependency_gates() -> anyhow::Result<()> {
        let text = r#"#[cfg(target_os = "macos")]
extern crate libproc;

#[cfg(target_os = "macos")]
fn process_endpoints() {
    use libproc::proc_pid::pidinfo;
    pidinfo();
}

struct Census;

impl Census {
    #[cfg(target_os = "macos")]
    fn process_details() {
        use libproc::bsd_info::BSDInfo;
        let _: BSDInfo;
    }
}
"#;
        let syntax = syn::parse_file(text)?;
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("fixture.rs");
        std::fs::write(&path, text)?;
        let (findings, fixes) = super::scan(&syntax, text, &path, "fixture.rs")?;
        assert_eq!(findings.len(), 2);
        let fixes = crate::fixes::imports::ValidatedFixSet::try_from(fixes)?;
        crate::fixes::imports::apply_fixes(&fixes)?;
        let rewritten = std::fs::read_to_string(&path)?;
        let rewritten_syntax = syn::parse_file(&rewritten)?;
        let imports = rewritten_syntax
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Use(import) => Some(import),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(imports.len(), 2, "{rewritten}");
        let indexed = crate::fixes::imports::ImportSource::new(&rewritten);
        for import in imports {
            assert_eq!(import.attrs.len(), 1, "{rewritten}");
            let gates = crate::fixes::imports::ConditionalAttributes::from_attributes(
                &indexed,
                &import.attrs,
            );
            assert_eq!(
                gates.render(""),
                "#[cfg(target_os = \"macos\")]\n",
                "{rewritten}"
            );
        }
        assert!(!rewritten.contains("    use libproc::"), "{rewritten}");
        Ok(())
    }

    #[test]
    fn moved_import_combines_enclosing_and_own_gates() -> anyhow::Result<()> {
        let text = r#"#[cfg(feature = "processes")]
impl Census {
    #[cfg(target_os = "macos")]
    fn details() {
        #[cfg_attr(unix, cfg(feature = "details"))]
        let _ = {
            #[cfg(debug_assertions)]
            use libproc::bsd_info::BSDInfo;
        };
    }
}
"#;
        let syntax = syn::parse_file(text)?;
        let (findings, fixes) = super::scan(
            &syntax,
            text,
            std::path::Path::new("fixture.rs"),
            "fixture.rs",
        )?;
        assert_eq!(findings.len(), 1);
        assert_eq!(fixes.len(), 2);
        assert_eq!(
            fixes[0].replacement,
            concat!(
                "#[cfg(feature = \"processes\")]\n",
                "#[cfg(target_os = \"macos\")]\n",
                "#[cfg_attr(unix, cfg(feature = \"details\"))]\n",
                "#[cfg(debug_assertions)]\n",
                "use libproc::bsd_info::BSDInfo;\n",
            )
        );
        Ok(())
    }

    #[test]
    fn moved_import_keeps_only_gates_below_its_module() -> anyhow::Result<()> {
        let text = r#"#[cfg(feature = "processes")]
mod platform {
    trait Census {
        #[cfg(target_os = "macos")]
        fn details() {
            use libproc::bsd_info::BSDInfo;
        }
    }
}
fn other() { use crate::other::Other; }
"#;
        let syntax = syn::parse_file(text)?;
        let (findings, fixes) = super::scan(
            &syntax,
            text,
            std::path::Path::new("fixture.rs"),
            "fixture.rs",
        )?;
        assert_eq!(findings.len(), 2);
        assert_eq!(fixes.len(), 4);
        assert_eq!(
            fixes[0].replacement,
            "    #[cfg(target_os = \"macos\")]\n    use libproc::bsd_info::BSDInfo;\n"
        );
        assert_eq!(&text[fixes[0].start..][..5], "trait");
        assert_eq!(fixes[2].replacement, "use crate::other::Other;\n");
        assert_eq!(fixes[2].start, 0);
        Ok(())
    }

    #[test]
    fn full_file_scan_uses_one_index_for_gated_and_ungated_nodes() -> anyhow::Result<()> {
        for gate in ["", "#[cfg(any(unix, windows))]\n"] {
            let statements = "value();".repeat(128);
            let text =
                format!("mod nested {{ {gate}fn f() {{ use crate::a::Thing; {statements} }} }}");
            let syntax = syn::parse_file(&text)?;
            let before = crate::fixes::imports::ImportSource::construction_count();
            let (findings, fixes) = super::scan(
                &syntax,
                &text,
                std::path::Path::new("fixture.rs"),
                "fixture.rs",
            )?;
            assert_eq!(
                crate::fixes::imports::ImportSource::construction_count() - before,
                1
            );
            assert_eq!(findings.len(), 1);
            assert!(fixes.iter().any(|fix| {
                fix.replacement
                    .contains(&format!("{gate}use crate::a::Thing;"))
            }));
        }
        Ok(())
    }

    #[test]
    fn scope_insertion_uses_the_actual_empty_module_position() {
        let source = crate::fixes::imports::ImportSource::new("// head\nmod a {}");
        let scope = super::compute_scope_for_items(&[], "// head\nmod a {}", &source, "    ", 15)
            .expect("valid empty scope");
        assert_eq!(scope.insertion_offset, 15);
        assert_eq!(scope.indent, "    ");
        assert_eq!(super::ScopeInsertion::AfterUse(7).offset(), 7);
        assert_eq!(super::ScopeInsertion::BeforeItem(3).offset(), 3);
    }

    #[test]
    fn scoped_moves_restore_the_parent_and_leave_globs_in_place() -> anyhow::Result<()> {
        let source = concat!(
            "mod a {\n    fn f() { use crate::a::A; }\n}\n",
            "fn g() { use crate::b::B; }\n",
            "fn h() { use crate::c::*; }\n",
        );
        let syntax = syn::parse_file(source)?;
        let (findings, fixes) = super::scan(
            &syntax,
            source,
            std::path::Path::new("fixture.rs"),
            "fixture.rs",
        )
        .expect("valid source positions");
        assert_eq!(findings.len(), 2);
        assert_eq!(fixes.len(), 4);
        assert!(fixes[0].replacement.starts_with("    use crate::a::A;"));
        assert!(fixes[2].replacement.starts_with("use crate::b::B;"));
        assert_eq!(fixes[2].start, 0);
        Ok(())
    }

    #[test]
    fn flatten_simple_name() {
        let tree = parse_tree("use crate::foo::Bar;");
        assert_eq!(
            flatten_use_to_bare_paths(&tree).collect::<Vec<_>>(),
            vec![named("Bar", "crate::foo::Bar")]
        );
    }

    #[test]
    fn flatten_rename_uses_rename_as_bare() {
        let tree = parse_tree("use crate::foo::Bar as Renamed;");
        assert_eq!(
            flatten_use_to_bare_paths(&tree).collect::<Vec<_>>(),
            vec![named("Renamed", "crate::foo::Bar")]
        );
    }

    #[test]
    fn flatten_group_expands_into_one_entry_per_leaf() {
        let tree = parse_tree("use crate::foo::{Bar, Baz};");
        let result = flatten_use_to_bare_paths(&tree).collect::<Vec<_>>();
        assert!(
            result.contains(&named("Bar", "crate::foo::Bar")),
            "{result:?}"
        );
        assert!(
            result.contains(&named("Baz", "crate::foo::Baz")),
            "{result:?}"
        );
    }

    #[test]
    fn flatten_glob_names_its_phase() {
        let tree = parse_tree("use crate::foo::*;");
        assert_eq!(
            flatten_use_to_bare_paths(&tree).collect::<Vec<_>>(),
            vec![ImportLeaf::Glob {
                path: "crate::foo".to_string(),
            }]
        );
    }
    #[test]
    fn moving_imports_preserves_gate_collisions_and_duplicate_deletion() -> anyhow::Result<()> {
        for (existing, nested, findings, fixes) in [
            ("use crate::a::Thing;", "use crate::a::Thing;", 1, 1),
            (
                "use crate::a::Thing;",
                "#[cfg(test)] use crate::a::Thing;",
                0,
                0,
            ),
            (
                "#[cfg(test)] use crate::a::Thing;",
                "use crate::a::Thing;",
                0,
                0,
            ),
            ("use crate::b::Thing;", "use crate::a::Thing;", 0, 0),
            ("struct Thing;", "use crate::a::Thing;", 0, 0),
            ("", "#[cfg(test)] use crate::a::Thing;", 1, 2),
            ("", "use crate::a::Thing;", 1, 2),
        ] {
            let source = format!("{existing}\nfn f() {{ {nested} }}\n");
            let syntax = syn::parse_file(&source).expect("parse import fixture");
            let (actual_findings, actual_fixes) = super::scan(
                &syntax,
                &source,
                std::path::Path::new("fixture.rs"),
                "fixture.rs",
            )?;
            assert_eq!(
                (actual_findings.len(), actual_fixes.len()),
                (findings, fixes),
                "{source}"
            );
            if existing.is_empty() {
                let insertion = &actual_fixes[0].replacement;
                assert!(insertion.contains("use crate::a::Thing;"), "{insertion}");
                assert_eq!(
                    insertion.contains("#[cfg(test)]"),
                    nested.starts_with("#[cfg(test)]")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_moved_gated_import_blocks_a_later_import_of_the_same_name() {
        let source =
            "fn f() { #[cfg(test)] use crate::a::Thing; }\nfn g() { use crate::a::Thing; }\n";
        let syntax = syn::parse_file(source).expect("parse import fixture");
        let (findings, fixes) = super::scan(
            &syntax,
            source,
            std::path::Path::new("fixture.rs"),
            "fixture.rs",
        )
        .expect("valid source positions");
        assert_eq!(findings.len(), 1);
        assert_eq!(fixes.len(), 2);
        assert!(
            fixes[0]
                .replacement
                .starts_with("#[cfg(test)]\nuse crate::a::Thing;")
        );
    }
}
