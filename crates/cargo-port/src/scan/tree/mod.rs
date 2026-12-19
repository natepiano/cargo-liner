use std::cmp::Ordering;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use itertools::Itertools;
use toml::Table;
use toml::Value;

use crate::constants::CARGO_TOML;
use crate::project::AbsolutePath;
use crate::project::MemberGroup;
use crate::project::Package;
use crate::project::ProjectFields;
use crate::project::RootItem;
use crate::project::RustInfo;
use crate::project::RustProject;
use crate::project::WorktreeGroup;

mod build;
mod vendored;
mod worktrees;

pub(crate) use build::build_tree;
pub(crate) use tui_pane::normal_path_segments as normalize_workspace_path;
use vendored::extract_vendored_new;
pub(super) fn merge_worktrees_new(items: &mut Vec<RootItem>) {
    worktrees::merge_worktrees_new(items);
}
