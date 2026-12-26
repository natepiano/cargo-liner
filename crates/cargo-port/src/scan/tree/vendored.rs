use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use toml::Table;
use toml::Value;
use tui_pane::normalize_path_components;

use crate::constants::CARGO_TOML;
use crate::project::AbsolutePath;
use crate::project::ProjectFields;
use crate::project::RootItem;
use crate::project::RustProject;
use crate::project::VendoredPackage;

#[derive(Clone, Copy)]
enum VendoredDestination {
    Root {
        node_index: usize,
    },
    WorkspaceMember {
        node_index:   usize,
        group_index:  usize,
        member_index: usize,
    },
}

impl VendoredDestination {
    fn adjusted(self, remove_indices: &[usize]) -> Self {
        let adjust = |node_index| {
            node_index
                - remove_indices
                    .iter()
                    .filter(|&&removed_index| removed_index < node_index)
                    .count()
        };
        match self {
            Self::Root { node_index } => Self::Root {
                node_index: adjust(node_index),
            },
            Self::WorkspaceMember {
                node_index,
                group_index,
                member_index,
            } => Self::WorkspaceMember {
                node_index: adjust(node_index),
                group_index,
                member_index,
            },
        }
    }
}

/// Vendoring decision from the workspace members whose path dependencies name the item.
#[derive(Clone, Copy)]
enum DependencyVendoringDecision {
    /// Exactly one workspace member consumes the item.
    UniqueConsumer(VendoredDestination),
    /// No consumer or more than one: directory containment decides.
    TryContainment,
}

/// Vendoring decision from the first other root whose directory contains the item.
#[derive(Clone, Copy)]
enum ContainmentVendoringDecision {
    MoveUnderRoot { node_index: usize },
    KeepAtRoot,
}

enum DependencyManifestInput {
    Parsed(Table),
    Unavailable,
}

enum LocalDependencyPathResolution {
    Resolved(AbsolutePath),
    NoResolvedLocalPath,
}

fn workspace_path_dependencies(workspace_path: &Path) -> HashMap<String, AbsolutePath> {
    let DependencyManifestInput::Parsed(table) = manifest_table(&workspace_path.join(CARGO_TOML))
    else {
        return HashMap::new();
    };
    let Some(dependencies) = table
        .get("workspace")
        .and_then(Value::as_table)
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(Value::as_table)
    else {
        return HashMap::new();
    };

    dependencies
        .iter()
        .filter_map(|(name, value)| {
            match dependency_path(value, workspace_path, name, &HashMap::new()) {
                LocalDependencyPathResolution::Resolved(path) => Some((name.clone(), path)),
                LocalDependencyPathResolution::NoResolvedLocalPath => None,
            }
        })
        .collect()
}

fn package_path_dependencies(
    package_path: &Path,
    workspace_dependencies: &HashMap<String, AbsolutePath>,
) -> HashSet<AbsolutePath> {
    let DependencyManifestInput::Parsed(table) = manifest_table(&package_path.join(CARGO_TOML))
    else {
        return HashSet::new();
    };
    let mut paths = HashSet::new();
    collect_dependency_paths(&table, package_path, workspace_dependencies, &mut paths);
    if let Some(targets) = table.get("target").and_then(Value::as_table) {
        for target in targets.values().filter_map(Value::as_table) {
            collect_dependency_paths(target, package_path, workspace_dependencies, &mut paths);
        }
    }
    paths
}

fn manifest_table(manifest_path: &Path) -> DependencyManifestInput {
    let Ok(contents) = std::fs::read_to_string(manifest_path) else {
        return DependencyManifestInput::Unavailable;
    };
    contents.parse().map_or(
        DependencyManifestInput::Unavailable,
        DependencyManifestInput::Parsed,
    )
}

fn collect_dependency_paths(
    table: &Table,
    package_path: &Path,
    workspace_dependencies: &HashMap<String, AbsolutePath>,
    paths: &mut HashSet<AbsolutePath>,
) {
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        let Some(dependencies) = table.get(section).and_then(Value::as_table) else {
            continue;
        };
        for (name, value) in dependencies {
            if let LocalDependencyPathResolution::Resolved(path) =
                dependency_path(value, package_path, name, workspace_dependencies)
            {
                paths.insert(path);
            }
        }
    }
}

fn dependency_path(
    value: &Value,
    base_path: &Path,
    name: &str,
    workspace_dependencies: &HashMap<String, AbsolutePath>,
) -> LocalDependencyPathResolution {
    let Some(table) = value.as_table() else {
        return LocalDependencyPathResolution::NoResolvedLocalPath;
    };
    if let Some(path) = table.get("path").and_then(Value::as_str) {
        return LocalDependencyPathResolution::Resolved(resolve_dependency_path(path, base_path));
    }
    if table.get("workspace").and_then(Value::as_bool) == Some(true) {
        return workspace_dependencies
            .get(name)
            .map_or(LocalDependencyPathResolution::NoResolvedLocalPath, |path| {
                LocalDependencyPathResolution::Resolved(path.clone())
            });
    }
    LocalDependencyPathResolution::NoResolvedLocalPath
}

fn resolve_dependency_path(path: &str, base_path: &Path) -> AbsolutePath {
    let raw_path = Path::new(path);
    let resolved = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        base_path.join(raw_path)
    };
    AbsolutePath::from(normalize_path_components(&resolved))
}

/// Find standalone items whose path lives inside another item's directory
/// and move them into that item's `vendored` list.
pub(super) fn extract_vendored_new(items: &mut Vec<RootItem>) {
    let parent_paths: Vec<(usize, AbsolutePath)> = items
        .iter()
        .enumerate()
        .map(|(i, item)| (i, item.path().clone()))
        .collect();

    let mut vendored_map: Vec<(usize, VendoredDestination)> = Vec::new();

    for (vi, vitem) in items.iter().enumerate() {
        let has_structure = match vitem {
            RootItem::Rust(RustProject::Workspace(ws)) => {
                ws.groups().iter().any(|g| !g.members().is_empty())
            },
            RootItem::Worktrees(_) => true,
            _ => false,
        };
        if has_structure {
            continue;
        }

        match dependency_vendored_destination(items, vi) {
            DependencyVendoringDecision::UniqueConsumer(destination) => {
                vendored_map.push((vi, destination));
                continue;
            },
            DependencyVendoringDecision::TryContainment => {},
        }

        match contained_vendored_destination(vitem, vi, &parent_paths) {
            ContainmentVendoringDecision::MoveUnderRoot { node_index } => {
                vendored_map.push((vi, VendoredDestination::Root { node_index }));
            },
            ContainmentVendoringDecision::KeepAtRoot => {},
        }
    }

    if vendored_map.is_empty() {
        return;
    }

    let mut remove_indices: Vec<usize> = vendored_map.iter().map(|&(vi, _)| vi).collect();
    remove_indices.sort_unstable();
    remove_indices.dedup();

    // Convert vendored items to `VendoredPackage`
    let mut vendored_projects: Vec<(VendoredDestination, VendoredPackage)> = Vec::new();
    for &(vi, vendored_destination) in &vendored_map {
        let vendored = match &items[vi] {
            RootItem::Rust(RustProject::Package(p)) => VendoredPackage {
                path:            p.path.clone(),
                name:            p.name().map(String::from),
                worktree_status: p.worktree_status.clone(),
                project_info:    p.rust.project_info.clone(),
                cargo:           p.rust.cargo.clone(),
                crates_io:       p.rust.crates_io.clone(),
            },
            RootItem::Rust(RustProject::Workspace(ws)) => VendoredPackage {
                path: ws.path().clone(),
                name: ws.name().map(String::from),
                worktree_status: ws.worktree_status().clone(),
                cargo: ws.cargo.clone(),
                ..VendoredPackage::default()
            },
            RootItem::NonRust(nr) => VendoredPackage {
                path: nr.path().clone(),
                name: nr.name().map(String::from),
                ..VendoredPackage::default()
            },
            _ => continue,
        };
        vendored_projects.push((vendored_destination, vendored));
    }

    for &idx in remove_indices.iter().rev() {
        items.remove(idx);
    }

    for (vendored_destination, vendored) in vendored_projects {
        push_vendored_item(
            items,
            vendored_destination.adjusted(&remove_indices),
            vendored,
        );
    }

    for root_item in items {
        sort_vendored_lists(root_item);
    }
}

fn dependency_vendored_destination(
    items: &[RootItem],
    vendored_index: usize,
) -> DependencyVendoringDecision {
    let vendored_path = items[vendored_index].path();
    let mut consumers = Vec::new();

    for (node_index, root_item) in items.iter().enumerate() {
        let RootItem::Rust(RustProject::Workspace(ws)) = root_item else {
            continue;
        };
        if !vendored_path.starts_with(ws.path().as_path()) {
            continue;
        }

        let workspace_dependencies = workspace_path_dependencies(ws.path().as_path());
        for (group_index, member_group) in ws.groups().iter().enumerate() {
            for (member_index, package) in member_group.members().iter().enumerate() {
                let dependencies =
                    package_path_dependencies(package.path().as_path(), &workspace_dependencies);
                if dependencies.contains(vendored_path) {
                    consumers.push(VendoredDestination::WorkspaceMember {
                        node_index,
                        group_index,
                        member_index,
                    });
                }
            }
        }
    }

    match consumers.as_slice() {
        [vendored_destination] => {
            DependencyVendoringDecision::UniqueConsumer(*vendored_destination)
        },
        _ => DependencyVendoringDecision::TryContainment,
    }
}

fn contained_vendored_destination(
    vendored_root_item: &RootItem,
    vendored_index: usize,
    parent_paths: &[(usize, AbsolutePath)],
) -> ContainmentVendoringDecision {
    parent_paths
        .iter()
        .find_map(|&(node_index, ref parent_path)| {
            if node_index != vendored_index
                && vendored_root_item.path().starts_with(parent_path)
                && vendored_root_item.path() != parent_path
            {
                Some(node_index)
            } else {
                None
            }
        })
        .map_or(ContainmentVendoringDecision::KeepAtRoot, |node_index| {
            ContainmentVendoringDecision::MoveUnderRoot { node_index }
        })
}

fn push_vendored_item(
    items: &mut [RootItem],
    vendored_destination: VendoredDestination,
    vendored_package: VendoredPackage,
) {
    let Some(item) = items.get_mut(match vendored_destination {
        VendoredDestination::Root { node_index }
        | VendoredDestination::WorkspaceMember { node_index, .. } => node_index,
    }) else {
        return;
    };

    match (item, vendored_destination) {
        (RootItem::Rust(RustProject::Workspace(ws)), VendoredDestination::Root { .. }) => {
            ws.vendored_mut().push(vendored_package);
        },
        (
            RootItem::Rust(RustProject::Workspace(ws)),
            VendoredDestination::WorkspaceMember {
                group_index,
                member_index,
                ..
            },
        ) => {
            if let Some(package) = ws
                .groups_mut()
                .get_mut(group_index)
                .and_then(|member_group| member_group.members_mut().get_mut(member_index))
            {
                package.vendored_mut().push(vendored_package);
            }
        },
        (RootItem::Rust(RustProject::Package(package)), VendoredDestination::Root { .. }) => {
            package.vendored_mut().push(vendored_package);
        },
        _ => {},
    }
}

fn sort_vendored_lists(root_item: &mut RootItem) {
    match root_item {
        RootItem::Rust(RustProject::Workspace(ws)) => {
            ws.vendored_mut()
                .sort_by(|left_vendored_package, b| left_vendored_package.path().cmp(b.path()));
            for member_group in ws.groups_mut() {
                for package in member_group.members_mut() {
                    package.vendored_mut().sort_by(|left_vendored_package, b| {
                        left_vendored_package.path().cmp(b.path())
                    });
                }
            }
        },
        RootItem::Rust(RustProject::Package(package)) => {
            package
                .vendored_mut()
                .sort_by(|left_vendored_package, b| left_vendored_package.path().cmp(b.path()));
        },
        _ => {},
    }
}
