use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;

use rustc_hash::FxHashSet;
use syn::Block;
use syn::Expr;
use syn::ExprLit;
use syn::Item;
use syn::ItemMod;
use syn::Lit;
use syn::Macro;
use syn::Token;
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::visit;
use syn::visit::Visit;

use super::ParsedSource;
use super::ParsedSources;
use crate::constants::PACKAGE_ROOT_ENV;

/// One result of an `include!` in a file or in a file that it includes.
enum IncludedSource {
    Text {
        path:          PathBuf,
        parsed_source: Rc<ParsedSource>,
    },
    /// `fs::read_to_string` failed for this path.
    Unreadable(PathBuf),
    /// The `include!` gives `SourceReachEdge::Unresolved`, no recorded package compiles a file
    /// that has `SourceReachEdge::ManifestInclude`, or the included text can have an `include!`
    /// but does not parse as a file.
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
        // The package that compiles `file` also compiles the text of each nested include.
        let manifest_directories = sources.manifest_directories(file);
        let mut visited = FxHashSet::default();
        let mut pending = vec![(file.to_path_buf(), targets)];
        while let Some((including_file, targets)) = pending.pop() {
            for SourceReachTarget {
                inline_module,
                edge,
            } in targets
            {
                let paths = match edge {
                    SourceReachEdge::LiteralInclude(literal) => {
                        vec![including_file.with_file_name(literal)]
                    },
                    SourceReachEdge::ManifestInclude(relative_path) => manifest_directories
                        .iter()
                        .map(|directory| directory.join(&relative_path))
                        .collect(),
                    SourceReachEdge::Unresolved => Vec::new(),
                    SourceReachEdge::UnplacedModule => continue,
                };
                if paths.is_empty() {
                    included_text.push(inline_module, IncludedSource::Unresolved);
                    continue;
                }
                for path in paths {
                    if !visited.insert((inline_module.clone(), sources.path_key(&path))) {
                        continue;
                    }
                    let Ok(parsed_source) = sources.source(&path) else {
                        included_text.push(inline_module.clone(), IncludedSource::Unreadable(path));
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
                        inline_module.clone(),
                        IncludedSource::Text {
                            path,
                            parsed_source,
                        },
                    );
                }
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

    /// Each path of a `SourceReachEdge::LiteralInclude` or `SourceReachEdge::ManifestInclude`,
    /// also when the file cannot be read.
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

/// The path `segments` without `r#`. The file system and the module map have no `r#` in a module
/// name.
pub(crate) fn unraw_segments(segments: &[String]) -> Vec<String> {
    segments
        .iter()
        .map(|segment| unraw_name(segment).to_owned())
        .collect()
}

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
    /// The path in `include!("path")`, relative to the directory of the including file.
    LiteralInclude(String),
    /// The path in `include!(concat!(env!("CARGO_MANIFEST_DIR"), "/path"))`, relative to the
    /// manifest directory of the package that compiles the including file.
    ManifestInclude(String),
    Unresolved,
    UnplacedModule,
}

impl From<&Macro> for SourceReachEdge {
    /// The edge of an `include!` call.
    fn from(include: &Macro) -> Self {
        let arguments = macro_arguments(include);
        let [argument] = arguments.as_slice() else {
            return Self::Unresolved;
        };
        if let Expr::Macro(expr_macro) = argument
            && is_macro(&expr_macro.mac, "concat")
        {
            manifest_relative_path(&expr_macro.mac).map_or(Self::Unresolved, Self::ManifestInclude)
        } else {
            string_literal(argument).map_or(Self::Unresolved, Self::LiteralInclude)
        }
    }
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
        if is_macro(node, "include") {
            self.push(SourceReachEdge::from(node));
        }
        visit::visit_macro(self, node);
    }
}

fn is_macro(call: &Macro, name: &str) -> bool {
    call.path
        .segments
        .last()
        .is_some_and(|segment| segment.ident.unraw() == name)
}

/// The arguments of `call`, or none when they are not a list of expressions.
fn macro_arguments(call: &Macro) -> Vec<Expr> {
    call.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated)
        .map_or_default(|arguments| arguments.into_iter().collect())
}

/// The value of a string literal expression.
pub(super) fn string_literal(expression: &Expr) -> Option<String> {
    let Expr::Lit(ExprLit {
        lit: Lit::Str(literal),
        ..
    }) = expression
    else {
        return None;
    };
    Some(literal.value())
}

/// The text of the string literals after `env!("CARGO_MANIFEST_DIR")` in `concat`, without its
/// first `/`. `Path::join` drops the manifest directory before a path that starts with `/`.
fn manifest_relative_path(concat: &Macro) -> Option<String> {
    let arguments = macro_arguments(concat);
    let [Expr::Macro(expr_macro), literals @ ..] = arguments.as_slice() else {
        return None;
    };
    let variable = macro_arguments(&expr_macro.mac)
        .first()
        .and_then(string_literal)?;
    if !is_macro(&expr_macro.mac, "env") || variable != PACKAGE_ROOT_ENV {
        return None;
    }
    let path = literals
        .iter()
        .map(string_literal)
        .collect::<Option<String>>()?;
    path.strip_prefix('/')
        .map(|path| path.trim_start_matches('/').to_string())
}
