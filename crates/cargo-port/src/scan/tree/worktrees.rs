use super::AbsolutePath;
use super::HashMap;
use super::HashSet;
use super::Itertools;
use super::Reverse;
use super::RootItem;
use super::RustProject;
use super::WorktreeGroup;
use crate::project::PrimaryWorktreeIdentity;
use crate::project::WorktreeStatus;

fn item_worktree_identity(item: &RootItem) -> Option<&AbsolutePath> {
    match item {
        RootItem::Rust(project) => match project.worktree_status().primary_root() {
            PrimaryWorktreeIdentity::At(root) => Some(root),
            PrimaryWorktreeIdentity::NotDetected => None,
        },
        _ => None,
    }
}

/// Group worktree checkouts under their primary project.
///
/// Wrap a `WorktreeStatus::Primary` project and the `WorktreeStatus::Linked`
/// projects that have its root in a
/// `Worktrees(WorktreeGroup { primary, linked })`. A project without such a
/// match stays a separate item.
/// Each entry independently
/// carries its own `RustProject` kind, so a primary `Package` can hold a
/// linked `Workspace` (or vice versa) when one checkout has been converted
/// and another has not. `NonRust` projects are not grouped.
pub(super) fn merge_worktrees_new(items: &mut Vec<RootItem>) {
    let mut primary_indices: HashMap<AbsolutePath, usize> = HashMap::new();
    let mut worktree_indices: Vec<usize> = Vec::new();

    for (i, root_item) in items.iter().enumerate() {
        let RootItem::Rust(rust_project) = root_item else {
            continue;
        };
        match rust_project.worktree_status() {
            WorktreeStatus::Linked { .. } => worktree_indices.push(i),
            WorktreeStatus::Primary { root } => {
                primary_indices.insert(root.clone(), i);
            },
            WorktreeStatus::NotGit => {},
        }
    }

    let identities_with_worktrees: HashSet<AbsolutePath> = worktree_indices
        .iter()
        .filter_map(|&worktree_index| {
            item_worktree_identity(&items[worktree_index])
                .filter(|id| primary_indices.contains_key(id.as_path()))
                .cloned()
        })
        .collect();

    if identities_with_worktrees.is_empty() {
        return;
    }

    // Sort `moves` by `Reverse(entry.0)` before `items.remove` so removing
    // higher worktree indices preserves lower indices.
    let mut moves: Vec<(usize, AbsolutePath)> = worktree_indices
        .iter()
        .filter_map(|&worktree_index| {
            let id = item_worktree_identity(&items[worktree_index])?.clone();
            primary_indices.get(id.as_path())?;
            Some((worktree_index, id))
        })
        .collect();
    moves.sort_by_key(|entry| Reverse(entry.0));

    let mut extracted: Vec<(RootItem, AbsolutePath)> = Vec::new();
    for (worktree_index, id) in moves {
        let root_item = items.remove(worktree_index);
        extracted.push((root_item, id));
    }

    // Rebuild `primary_map` from remaining `items` because `items.remove`
    // shifted the old `primary_indices`.
    let mut primary_map: HashMap<AbsolutePath, usize> = HashMap::new();
    for (i, root_item) in items.iter().enumerate() {
        let RootItem::Rust(rust_project) = root_item else {
            continue;
        };
        if let WorktreeStatus::Primary { root } = rust_project.worktree_status()
            && identities_with_worktrees.contains(root)
        {
            primary_map.insert(root.clone(), i);
        }
    }

    // `into_group_map` builds `linked_by_id` keyed by primary `AbsolutePath`,
    // preserving `extracted` encounter order within each group.
    let mut linked_by_id: HashMap<AbsolutePath, Vec<RootItem>> = extracted
        .into_iter()
        .map(|(item, id)| (id, item))
        .into_group_map();

    // Replace each primary with a WorktreeGroup wrapping primary + linked.
    // Process in reverse to avoid index shifting.
    let mut replacements: Vec<(usize, RootItem)> = Vec::new();
    for (id, idx) in &primary_map {
        let linked = linked_by_id.remove(id).unwrap_or_default();
        let RootItem::Rust(primary_rust_project) = &items[*idx] else {
            continue;
        };
        let linked_projects: Vec<RustProject> = linked
            .into_iter()
            .filter_map(|root_item| match root_item {
                RootItem::Rust(p) => Some(p),
                _ => None,
            })
            .collect();
        let replacement_root_item = RootItem::Worktrees(WorktreeGroup::new(
            primary_rust_project.clone(),
            linked_projects,
        ));
        replacements.push((*idx, replacement_root_item));
    }

    for (idx, replacement_root_item) in replacements {
        items[idx] = replacement_root_item;
    }
}

#[cfg(test)]
#[allow(clippy::panic, reason = "tests should panic on unexpected values")]
mod tests {
    use super::merge_worktrees_new;
    use crate::project::AbsolutePath;
    use crate::project::Package;
    use crate::project::RootItem;
    use crate::project::RustProject;
    use crate::project::Workspace;
    use crate::project::WorktreeStatus;

    fn status_for(is_linked_worktree: bool, primary_abs: Option<&str>) -> WorktreeStatus {
        match (is_linked_worktree, primary_abs) {
            (_, None) => WorktreeStatus::NotGit,
            (true, Some(p)) => WorktreeStatus::Linked {
                primary: AbsolutePath::from(p.to_string()),
            },
            (false, Some(p)) => WorktreeStatus::Primary {
                root: AbsolutePath::from(p.to_string()),
            },
        }
    }

    fn make_workspace(
        name: Option<&str>,
        abs_path: &str,
        is_linked_worktree: bool,
        primary_abs: Option<&str>,
    ) -> RootItem {
        RootItem::Rust(RustProject::Workspace(Workspace {
            path: AbsolutePath::from(abs_path),
            name: name.map(String::from).into(),
            worktree_status: status_for(is_linked_worktree, primary_abs),
            ..Workspace::default()
        }))
    }

    fn make_package(
        name: Option<&str>,
        abs_path: &str,
        is_linked_worktree: bool,
        primary_abs: Option<&str>,
    ) -> RootItem {
        RootItem::Rust(RustProject::Package(Package {
            path: AbsolutePath::from(abs_path),
            name: name.map(String::from).into(),
            worktree_status: status_for(is_linked_worktree, primary_abs),
            ..Package::default()
        }))
    }

    #[test]
    fn merges_virtual_workspace() {
        let primary_root_item = make_workspace(None, "/home/ws", false, Some("/home/ws"));
        let linked_root_item = make_workspace(None, "/home/ws_feat", true, Some("/home/ws"));
        let mut items = vec![primary_root_item, linked_root_item];
        merge_worktrees_new(&mut items);

        assert_eq!(items.len(), 1, "worktree should be merged into primary");
        let RootItem::Worktrees(worktree_group) = &items[0] else {
            panic!("merged workspace should produce a worktree group")
        };
        assert!(
            matches!(&worktree_group.primary, RustProject::Workspace(_)),
            "primary should be a workspace"
        );
        assert_eq!(
            worktree_group.linked.len(),
            1,
            "should have one linked worktree"
        );
    }

    #[test]
    fn merges_named_workspace() {
        let primary_root_item = make_workspace(Some("my-ws"), "/home/ws", false, Some("/home/ws"));
        let linked_root_item =
            make_workspace(Some("my-ws"), "/home/ws_feat", true, Some("/home/ws"));
        let mut items = vec![primary_root_item, linked_root_item];
        merge_worktrees_new(&mut items);

        assert_eq!(items.len(), 1);
        let RootItem::Worktrees(worktree_group) = &items[0] else {
            panic!("merged named workspace should produce a worktree group")
        };
        assert!(
            matches!(&worktree_group.primary, RustProject::Workspace(_)),
            "primary should be a workspace"
        );
        assert_eq!(worktree_group.linked.len(), 1);
    }

    #[test]
    fn merges_standalone_project() {
        let primary_root_item = make_package(Some("app"), "/home/app", false, Some("/home/app"));
        let linked_root_item = make_package(Some("app"), "/home/app_feat", true, Some("/home/app"));
        let mut items = vec![primary_root_item, linked_root_item];
        merge_worktrees_new(&mut items);

        assert_eq!(items.len(), 1);
        let RootItem::Worktrees(worktree_group) = &items[0] else {
            panic!("merged package should produce a worktree group")
        };
        assert!(
            matches!(&worktree_group.primary, RustProject::Package(_)),
            "primary should be a package"
        );
        assert_eq!(worktree_group.linked.len(), 1);
    }

    #[test]
    fn leaves_different_repos_unmerged() {
        let primary_root_item = make_package(Some("a"), "/home/a", false, Some("/home/a"));
        let unrelated_root_item = make_package(Some("b"), "/home/b", true, Some("/home/b"));
        let mut items = vec![primary_root_item, unrelated_root_item];
        merge_worktrees_new(&mut items);

        assert_eq!(items.len(), 2, "different repos should remain separate");
    }

    #[test]
    fn leaves_items_without_identity_unmerged() {
        let first_root_item = make_package(Some("x"), "/home/x", false, None);
        let second_root_item = make_package(Some("x"), "/home/x2", true, None);
        let mut items = vec![first_root_item, second_root_item];
        merge_worktrees_new(&mut items);

        assert_eq!(
            items.len(),
            2,
            "nodes without identity should not be merged"
        );
    }
}
