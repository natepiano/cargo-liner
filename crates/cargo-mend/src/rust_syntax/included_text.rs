use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use rustc_hash::FxHashSet;
use syn::Block;
use syn::Item;
use syn::ItemMod;
use syn::LitStr;
use syn::Macro;
use syn::Token;
use syn::ext::IdentExt;
use syn::parse::ParseStream;
use syn::visit;
use syn::visit::Visit;

use super::ParsedSource;
use super::ParsedSources;

/// One result of an `include!` in a file or in a file that it includes.
enum IncludedSource {
    Text {
        path:          PathBuf,
        parsed_source: Rc<ParsedSource>,
    },
    /// `fs::read_to_string` failed for this path.
    Unreadable(PathBuf),
    /// The `include!` argument is not a literal, or the included text can have an
    /// `include!` but does not parse as a file.
    Unresolved,
}

struct ModuleInclude {
    inline_module:   Vec<String>,
    included_source: IncludedSource,
}

/// The sources that `include!` adds to each inline module of one file, nested includes too.
/// The syntax of the file has only the macro call, so it does not show their names.
#[derive(Default)]
pub(crate) struct IncludedText {
    includes: Vec<ModuleInclude>,
}

impl IncludedText {
    pub(super) fn for_file(file: &Path, sources: &ParsedSources) -> Self {
        let mut included_text = Self::default();
        let Ok(Ok(targets)) = sources
            .source(file)
            .map(|parsed_source| include_targets(&parsed_source))
        else {
            return included_text;
        };
        let mut visited = FxHashSet::default();
        let mut pending = vec![(file.to_path_buf(), targets)];
        while let Some((including_file, targets)) = pending.pop() {
            for SourceReachTarget {
                inline_module,
                edge,
            } in targets
            {
                let literal = match edge {
                    SourceReachEdge::LiteralInclude(literal) => literal,
                    SourceReachEdge::Unresolved => {
                        included_text.push(inline_module, IncludedSource::Unresolved);
                        continue;
                    },
                    SourceReachEdge::UnplacedModule => continue,
                };
                let path = including_file.with_file_name(literal);
                if !visited.insert((inline_module.clone(), sources.path_key(&path))) {
                    continue;
                }
                let Ok(parsed_source) = sources.source(&path) else {
                    included_text.push(inline_module, IncludedSource::Unreadable(path));
                    continue;
                };
                if let Ok(mut nested_targets) = include_targets(&parsed_source) {
                    // The nested text goes to the module that has the outer `include!`.
                    for target in &mut nested_targets {
                        target.inline_module.clone_from(&inline_module);
                    }
                    pending.push((path.clone(), nested_targets));
                } else {
                    included_text.push(inline_module.clone(), IncludedSource::Unresolved);
                }
                included_text.push(
                    inline_module,
                    IncludedSource::Text {
                        path,
                        parsed_source,
                    },
                );
            }
        }
        included_text
    }

    fn push(&mut self, inline_module: Vec<String>, included_source: IncludedSource) {
        self.includes.push(ModuleInclude {
            inline_module,
            included_source,
        });
    }

    pub(crate) const fn is_empty(&self) -> bool { self.includes.is_empty() }

    /// Whether the text included in `inline_module`, a module path relative to the file, can
    /// have `name`. The text can bind `name` or use the binding of the including file.
    /// Without readable text, each name counts. An `as _` import binds no name.
    pub(crate) fn can_have_name(&self, inline_module: &[String], name: &str) -> bool {
        let name = unraw_name(name);
        name != "_"
            && self
                .includes
                .iter()
                .filter(|include| {
                    inline_module
                        .iter()
                        .map(|segment| unraw_name(segment))
                        .eq(include.inline_module.iter().map(String::as_str))
                })
                .any(|include| match &include.included_source {
                    IncludedSource::Text { parsed_source, .. } => parsed_source.has_word(name),
                    IncludedSource::Unreadable(_) | IncludedSource::Unresolved => true,
                })
    }

    /// Each path that a literal `include!` names, also when the file cannot be read.
    pub(super) fn files(&self) -> impl Iterator<Item = &Path> {
        self.includes
            .iter()
            .filter_map(|include| match &include.included_source {
                IncludedSource::Text { path, .. } | IncludedSource::Unreadable(path) => {
                    Some(path.as_path())
                },
                IncludedSource::Unresolved => None,
            })
    }
}

/// `name` without its `r#` prefix.
pub(crate) fn unraw_name(name: &str) -> &str { name.strip_prefix("r#").unwrap_or(name) }

fn include_targets(parsed_source: &ParsedSource) -> syn::Result<Vec<SourceReachTarget>> {
    // Most files have no include, so the text decides before a syntax visit.
    if !parsed_source.text().contains("include") {
        return Ok(Vec::new());
    }
    let mut source_reach_edges = SourceReachEdges::default();
    source_reach_edges.visit_file(parsed_source.syntax()?);
    Ok(source_reach_edges.targets)
}

pub(super) enum SourceReachEdge {
    LiteralInclude(String),
    Unresolved,
    UnplacedModule,
}

pub(super) struct SourceReachTarget {
    /// The path from the file to the inline `mod` that has `edge`.
    inline_module:   Vec<String>,
    pub(super) edge: SourceReachEdge,
}

#[derive(Default)]
pub(super) struct SourceReachEdges {
    inline_module:      Vec<String>,
    pub(super) targets: Vec<SourceReachTarget>,
}

impl SourceReachEdges {
    fn push(&mut self, edge: SourceReachEdge) {
        self.targets.push(SourceReachTarget {
            inline_module: self.inline_module.clone(),
            edge,
        });
    }
}

impl<'ast> Visit<'ast> for SourceReachEdges {
    fn visit_block(&mut self, node: &'ast Block) {
        // Block-local modules have no crate module path this walk can place.
        // Retaining Unknown protects their files without inventing a mount.
        for statement in &node.stmts {
            if matches!(statement, syn::Stmt::Item(Item::Mod(_))) {
                self.push(SourceReachEdge::UnplacedModule);
            }
        }
        visit::visit_block(self, node);
    }

    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        self.inline_module.push(node.ident.unraw().to_string());
        visit::visit_item_mod(self, node);
        self.inline_module.pop();
    }

    fn visit_macro(&mut self, node: &'ast Macro) {
        if node
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident.unraw() == "include")
        {
            self.push(
                node.parse_body_with(|input: ParseStream<'_>| -> syn::Result<LitStr> {
                    let literal = input.parse()?;
                    input.parse::<Option<Token![,]>>()?;
                    Ok(literal)
                })
                .map_or(SourceReachEdge::Unresolved, |literal| {
                    SourceReachEdge::LiteralInclude(literal.value())
                }),
            );
        }
        visit::visit_macro(self, node);
    }
}
