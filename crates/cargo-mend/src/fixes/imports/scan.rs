use std::ffi::OsStr;
use std::mem;
use std::path::Path;

use anyhow::Context;
use anyhow::Result;
use import_path::ImportSource;
use syn::Block;
use syn::ItemMod;
use syn::ItemUse;
use syn::spanned::Spanned;
use syn::visit;
use syn::visit::Visit;
use walkdir::WalkDir;

use super::ImportScan;
use super::ScopeKind;
use super::UseFix;
use super::ValidatedFixSet;
use super::path as import_path;
use crate::compiler::SOURCE_DIR_SRC;
use crate::config::DiagnosticCode;
use crate::reporting::Finding;
use crate::reporting::FixSupport;
use crate::reporting::ItemVisibility;
use crate::reporting::Severity;
use crate::rust_syntax::ModuleMap;
use crate::rust_syntax::ParsedSources;
use crate::selection::Selection;

#[derive(Debug, Clone)]
struct ShortenImportFact {
    diagnostic_code: DiagnosticCode,
    message:         &'static str,
    path:            String,
    line:            usize,
    column:          usize,
    highlight_len:   usize,
    source_line:     String,
    replacement:     String,
}

#[derive(Debug)]
struct ImportFinding {
    shorten_import_fact: ShortenImportFact,
    use_fix:             UseFix,
}

impl From<ShortenImportFact> for Finding {
    fn from(fact: ShortenImportFact) -> Self {
        let replacement = fact.replacement;
        Self {
            disposition:     Self::disposition(
                fact.diagnostic_code,
                Severity::Warning,
                FixSupport::ShortenImport,
            ),
            diagnostic_code: fact.diagnostic_code,
            path:            fact.path,
            line:            fact.line,
            column:          fact.column,
            highlight_len:   fact.highlight_len,
            source_line:     fact.source_line,
            item:            None,
            message:         fact.message.to_string(),
            suggestion:      Some(format!("consider using: `{replacement}`")),
            related:         None,
            item_visibility: ItemVisibility::default(),
        }
    }
}

struct UseVisitor<'a> {
    analysis_root:       &'a Path,
    path:                &'a Path,
    source:              ImportSource<'a>,
    current_module_path: Vec<String>,
    /// The kind of the scope that holds the visited `use` item.
    scope_kind:          ScopeKind,
    findings:            Vec<ImportFinding>,
}

impl Visit<'_> for UseVisitor<'_> {
    fn visit_block(&mut self, block: &Block) {
        let outer_scope_kind = mem::replace(&mut self.scope_kind, ScopeKind::Block);
        visit::visit_block(self, block);
        self.scope_kind = outer_scope_kind;
    }

    fn visit_item_mod(&mut self, item_mod: &ItemMod) {
        if let Some((_, items)) = &item_mod.content {
            let outer_scope_kind = mem::replace(&mut self.scope_kind, ScopeKind::Module);
            self.current_module_path.push(item_mod.ident.to_string());
            for item in items {
                self.visit_item(item);
            }
            self.current_module_path.pop();
            self.scope_kind = outer_scope_kind;
        }
    }

    fn visit_item_use(&mut self, item_use: &ItemUse) {
        let candidate = import_path::analyze_use_tree(
            &self.current_module_path,
            &item_use.tree,
            self.scope_kind,
        )
        .or_else(|| import_path::analyze_deep_super(&self.current_module_path, &item_use.tree));
        if let Some(candidate) = candidate {
            let span = item_use.span();
            let start = span.start();
            let end = span.end();
            let Some(location) = self.source.locate(start, end) else {
                return;
            };
            let replacement =
                location
                    .text()
                    .replacen(&candidate.original, &candidate.replacement, 1);
            let source_line = location.source_line().to_string();
            let display_path = self
                .path
                .strip_prefix(self.analysis_root)
                .unwrap_or(self.path)
                .to_string_lossy()
                .replace('\\', "/");
            self.findings.push(ImportFinding {
                shorten_import_fact: ShortenImportFact {
                    diagnostic_code: candidate.diagnostic_code,
                    message: candidate.message,
                    path: display_path,
                    line: start.line,
                    column: start.column + 1,
                    highlight_len: candidate.original.len().max(1),
                    source_line,
                    replacement: replacement.clone(),
                },
                use_fix:             UseFix {
                    path: self.path.to_path_buf(),
                    start: location.start(),
                    end: location.end(),
                    replacement,
                    import_group: None,
                    finding: None,
                }
                .with_finding(candidate.diagnostic_code, start.line),
            });
        }
    }
}

pub(in crate::fixes) fn scan_selection(
    selection: &Selection,
    sources: &ParsedSources,
) -> Result<ImportScan> {
    let findings_with_fixes = scan_selection_with_fixes(selection, sources)?;
    let fixes = ValidatedFixSet::try_from((
        findings_with_fixes
            .iter()
            .map(|finding| finding.use_fix.clone())
            .collect::<Vec<_>>(),
        sources,
    ))?;
    Ok(ImportScan {
        findings: findings_with_fixes
            .iter()
            .map(|finding| Finding::from(finding.shorten_import_fact.clone()))
            .collect(),
        fixes,
    })
}

fn scan_selection_with_fixes(
    selection: &Selection,
    sources: &ParsedSources,
) -> Result<Vec<ImportFinding>> {
    let mut import_findings = Vec::new();
    for package_root in &selection.package_roots {
        let source_root = package_root.join(SOURCE_DIR_SRC);
        if !source_root.is_dir() {
            continue;
        }
        let module_map = sources.module_map(&source_root);
        for dir_entry in WalkDir::new(&source_root)
            .into_iter()
            .filter_map(Result::ok)
        {
            let path = dir_entry.path();
            if !dir_entry.file_type().is_file()
                || path.extension().and_then(OsStr::to_str) != Some("rs")
            {
                continue;
            }
            import_findings.extend(scan_file(
                selection.analysis_root.as_path(),
                &source_root,
                path,
                &module_map,
                sources,
            )?);
        }
    }
    import_findings.sort_by(|a, b| {
        (
            &a.shorten_import_fact.path,
            a.shorten_import_fact.line,
            a.shorten_import_fact.column,
            a.shorten_import_fact.diagnostic_code,
        )
            .cmp(&(
                &b.shorten_import_fact.path,
                b.shorten_import_fact.line,
                b.shorten_import_fact.column,
                b.shorten_import_fact.diagnostic_code,
            ))
    });
    import_findings.dedup_by(|a, b| {
        a.shorten_import_fact.path == b.shorten_import_fact.path
            && a.shorten_import_fact.line == b.shorten_import_fact.line
            && a.shorten_import_fact.column == b.shorten_import_fact.column
    });
    Ok(import_findings)
}

fn scan_file(
    analysis_root: &Path,
    source_root: &Path,
    path: &Path,
    module_map: &ModuleMap,
    sources: &ParsedSources,
) -> Result<Vec<ImportFinding>> {
    if sources.is_included(path) {
        return Ok(Vec::new());
    }
    let Some(base_module_path) = module_map.scannable_module_path(source_root, path)? else {
        return Ok(Vec::new());
    };
    let parsed_source = sources
        .source(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let syntax_file = parsed_source
        .syntax()
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let text = parsed_source.text();
    let mut use_visitor = UseVisitor {
        analysis_root,
        path,
        source: import_path::ImportSource::new(text),
        current_module_path: base_module_path,
        scope_kind: ScopeKind::Module,
        findings: Vec::new(),
    };
    use_visitor.visit_file(syntax_file);
    Ok(use_visitor.findings)
}

#[cfg(test)]
mod tests {
    use super::ParsedSources;
    use super::ValidatedFixSet;
    use crate::fixes::imports;

    /// `text` as the crate root, after each fix of `scan_file` is applied.
    fn rewrite_fixture(text: &str) -> anyhow::Result<String> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("lib.rs");
        std::fs::write(&path, text)?;
        let sources = ParsedSources::default();
        let module_map = sources.module_map(dir.path());
        let fixes = super::scan_file(dir.path(), dir.path(), &path, &module_map, &sources)?
            .into_iter()
            .map(|finding| finding.use_fix)
            .collect::<Vec<_>>();
        imports::apply_fixes(&ValidatedFixSet::try_from(fixes)?)?;
        Ok(std::fs::read_to_string(path)?)
    }

    /// The short path `tools::Item` found `other::tools` in the block. The module `inner` in the
    /// block and the last import of `a` are outside the scope of the block.
    #[test]
    fn block_import_of_a_child_module_keeps_its_crate_path() -> anyhow::Result<()> {
        assert_eq!(
            rewrite_fixture(concat!(
                "mod a { pub mod tools { pub struct Item; }\n",
                "fn check() { use crate::other::tools; use crate::a::tools::Item;\n",
                "mod inner { mod deep { pub struct Part; } use crate::a::inner::deep::Part; } }\n",
                "use crate::a::tools::Item as Last; }\n",
            ))?,
            concat!(
                "mod a { pub mod tools { pub struct Item; }\n",
                "fn check() { use crate::other::tools; use crate::a::tools::Item;\n",
                "mod inner { mod deep { pub struct Part; } use deep::Part; } }\n",
                "use tools::Item as Last; }\n",
            )
        );
        Ok(())
    }

    /// A block cannot change the path of an import at the module, or a path that starts with
    /// `super` or `crate`.
    #[test]
    fn safe_import_paths_are_still_rewritten() -> anyhow::Result<()> {
        assert_eq!(
            rewrite_fixture(concat!(
                "mod a { pub mod b { pub struct Item; }\n",
                "use crate::a::b::Item;\n",
                "mod c { fn check() { use crate::a::b::Item; }\n",
                "mod d { fn check() { use super::super::b::Item; } } } }\n",
            ))?,
            concat!(
                "mod a { pub mod b { pub struct Item; }\n",
                "use b::Item;\n",
                "mod c { fn check() { use super::b::Item; }\n",
                "mod d { fn check() { use crate::a::b::Item; } } } }\n",
            )
        );
        Ok(())
    }
}
