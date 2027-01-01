use std::cmp::Ordering;

use super::RootItem;
use crate::constants::WORKTREE;
use crate::constants::WORKTREE_BADGE_SEPARATOR;
use crate::project::ProjectName;
use crate::project::nodes::ProjectFields;
use crate::project::paths;
use crate::project::paths::DisplayPath;
use crate::project::paths::RootDirectoryName;

pub(crate) enum RootProjectName<'a> {
    Named(&'a str),
    Unnamed,
}

pub(crate) enum WorktreeBadgeSuffix {
    Hidden,
    Shown(String),
}

impl RootItem {
    pub(crate) fn name(&self) -> RootProjectName<'_> {
        let name = match self {
            Self::Rust(p) => p.name(),
            Self::NonRust(p) => p.name(),
            Self::Worktrees(g) => g.primary.name(),
        };
        match name {
            ProjectName::Unnamed => RootProjectName::Unnamed,
            ProjectName::Named(name) => RootProjectName::Named(name),
        }
    }

    pub(crate) fn display_path(&self) -> DisplayPath {
        match self {
            Self::Rust(p) => p.display_path(),
            Self::NonRust(p) => p.display_path(),
            Self::Worktrees(g) => g.primary.display_path(),
        }
    }

    /// Project-list order for top-level roots: alphabetical by the label the
    /// list shows (the directory leaf, case-insensitive), then by absolute
    /// path so two roots with the same leaf keep a stable order. Ordering by
    /// path alone grouped roots by include directory, which put every
    /// `~/.claude` root ahead of every `~/rust` root.
    pub(crate) fn list_order(&self, other: &Self) -> Ordering {
        paths::directory_leaf_str(self.path())
            .chars()
            .flat_map(char::to_lowercase)
            .cmp(
                paths::directory_leaf_str(other.path())
                    .chars()
                    .flat_map(char::to_lowercase),
            )
            .then_with(|| self.path().cmp(other.path()))
    }

    /// Directory leaf name for top-level root labels and disambiguation.
    pub(crate) fn root_directory_name(&self) -> RootDirectoryName {
        match self {
            Self::Rust(p) => p.root_directory_name(),
            Self::NonRust(p) => p.root_directory_name(),
            Self::Worktrees(g) => g.primary.root_directory_name(),
        }
    }

    pub(crate) fn worktree_badge_suffix(&self) -> WorktreeBadgeSuffix {
        let visible_worktrees = match self {
            Self::Worktrees(g) if g.renders_as_group() => g.visible_entry_count(),
            _ => 0,
        };
        match visible_worktrees {
            0 => WorktreeBadgeSuffix::Hidden,
            count => {
                WorktreeBadgeSuffix::Shown(format!(" {WORKTREE}{WORKTREE_BADGE_SEPARATOR}{count}"))
            },
        }
    }
}

pub(crate) fn strip_worktree_badge_suffix(label: &str) -> &str {
    let Some((prefix, suffix)) = label.rsplit_once(' ') else {
        return label;
    };
    let Some(count) = suffix
        .strip_prefix(WORKTREE)
        .and_then(|rest| rest.strip_prefix(WORKTREE_BADGE_SEPARATOR))
    else {
        return label;
    };
    if count.is_empty() || !count.chars().all(|ch| ch.is_ascii_digit()) {
        return label;
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_worktree_badge_suffix_removes_project_list_badge_only() {
        assert_eq!(
            strip_worktree_badge_suffix(&format!("bevy_hana {WORKTREE}:4")),
            "bevy_hana"
        );
        assert_eq!(
            strip_worktree_badge_suffix(&format!("bevy_hana [~/rust/bevy_hana] {WORKTREE}:4")),
            "bevy_hana [~/rust/bevy_hana]"
        );
        assert_eq!(
            strip_worktree_badge_suffix(&format!("bevy_hana {WORKTREE}:abc")),
            format!("bevy_hana {WORKTREE}:abc")
        );
        assert_eq!(
            strip_worktree_badge_suffix(&format!("bevy_hana {WORKTREE}:4 extra")),
            format!("bevy_hana {WORKTREE}:4 extra")
        );
    }
}
