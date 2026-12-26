use syn::UseTree;

/// Whether a `UseBinding::Named` binds its path's leaf spelling, including a rename to that
/// same spelling; a `UseBinding::Glob` is `AliasOrGlob`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::fixes) enum BindingSpelling {
    PathLeaf,
    AliasOrGlob,
}

#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(in crate::fixes) enum UseBinding {
    Named { name: String, path: String },
    Glob { path: String },
}

impl UseBinding {
    pub(in crate::fixes) fn name(&self) -> Option<&str> {
        match self {
            Self::Named { name, .. } => Some(name),
            Self::Glob { .. } => None,
        }
    }

    pub(in crate::fixes) fn path(&self) -> &str {
        match self {
            Self::Named { path, .. } | Self::Glob { path } => path,
        }
    }

    pub(in crate::fixes) fn spelling(&self) -> BindingSpelling {
        match self {
            Self::Named { name, path } => {
                if path.rsplit("::").next() == Some(name.as_str()) {
                    BindingSpelling::PathLeaf
                } else {
                    BindingSpelling::AliasOrGlob
                }
            },
            Self::Glob { .. } => BindingSpelling::AliasOrGlob,
        }
    }
}

/// The segments of a path that `UseBinding` holds.
pub(in crate::fixes) fn path_segments(path: &str) -> Vec<String> {
    path.split("::").map(str::to_owned).collect()
}

pub(super) fn collect_use_bindings(tree: &UseTree) -> Vec<UseBinding> {
    let mut use_bindings = Vec::new();
    collect(tree, &mut Vec::new(), &mut use_bindings);
    use_bindings
}

fn collect(tree: &UseTree, prefix: &mut Vec<String>, bindings: &mut Vec<UseBinding>) {
    match tree {
        UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            collect(&path.tree, prefix, bindings);
            prefix.pop();
        },
        UseTree::Name(name) => {
            let name = name.ident.to_string();
            if name == "self" {
                if let Some(bound_name) = prefix.last() {
                    bindings.push(UseBinding::Named {
                        name: bound_name.clone(),
                        path: prefix.join("::"),
                    });
                }
            } else {
                let mut path = prefix.clone();
                path.push(name.clone());
                bindings.push(UseBinding::Named {
                    name,
                    path: path.join("::"),
                });
            }
        },
        UseTree::Rename(rename) => {
            let mut path = prefix.clone();
            let source_name = rename.ident.to_string();
            if source_name != "self" {
                path.push(source_name);
            }
            if !path.is_empty() {
                bindings.push(UseBinding::Named {
                    name: rename.rename.to_string(),
                    path: path.join("::"),
                });
            }
        },
        UseTree::Group(use_group) => {
            for use_tree in &use_group.items {
                collect(use_tree, prefix, bindings);
            }
        },
        UseTree::Glob(_) => bindings.push(UseBinding::Glob {
            path: prefix.join("::"),
        }),
    }
}
