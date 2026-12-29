use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

use crate::project::AbsolutePath;
use crate::project::CheckoutEventVisibility;
use crate::project::CheckoutRetention;
use crate::project::GitEventRefresh;

/// `GitEventVisibilityCache` belongs to one watcher entry. The UI never locks this cache.
#[derive(Debug, Default)]
pub(super) struct GitEventVisibilityCache {
    checkouts:    HashMap<AbsolutePath, CheckoutEventVisibility>,
    rule_sources: HashSet<PathBuf>,
}

impl GitEventVisibilityCache {
    pub(super) fn invalidate(&mut self, path: &Path) {
        self.checkouts
            .retain(|_, checkout| matches!(checkout.invalidate(path), CheckoutRetention::Keep));
    }

    pub(super) fn is_rule_source(
        &self,
        root: &AbsolutePath,
        git_dir: &AbsolutePath,
        common_git_dir: &AbsolutePath,
        path: &Path,
    ) -> bool {
        path.starts_with(root) && path.file_name().is_some_and(|name| name == ".gitignore")
            || path == common_git_dir.join("info/exclude")
            || path == common_git_dir.join("config")
            || path == git_dir.join("config.worktree")
            || CheckoutEventVisibility::is_default_config(path)
            || self.rule_sources.contains(path)
    }

    pub(super) fn requires_refresh(
        &mut self,
        root: &AbsolutePath,
        git_dir: &AbsolutePath,
        path: &Path,
    ) -> GitEventRefresh {
        if self
            .checkouts
            .get(root)
            .is_some_and(|checkout| !checkout.sources_are_current())
        {
            self.checkouts.remove(root);
        }
        let checkout = self
            .checkouts
            .entry(root.clone())
            .or_insert_with(|| CheckoutEventVisibility::load(root, git_dir));
        self.rule_sources.extend(checkout.rule_sources().cloned());
        checkout.requires_refresh(path)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, reason = "tests panic on fixture errors")]
mod tests {
    use super::*;

    #[test]
    fn event_visibility_follows_rule_sources_and_directory_replacement() {
        for scenario in ["ignored_rule", "external_rule", "replaced_directory"] {
            let temporary = tempfile::tempdir().expect("fixture");
            let checkout = temporary.path().join("checkout");
            std::fs::create_dir_all(checkout.join("d")).expect("directory");
            crate::test_support::init_git_repo(&checkout);
            let root = AbsolutePath::from(checkout.as_path());
            let git_dir = AbsolutePath::from(checkout.join(".git"));
            let rules = match scenario {
                "external_rule" => temporary.path().join("external-ignore"),
                _ => checkout.join("d/.gitignore"),
            };
            std::fs::write(&rules, "*.log\n").expect("rules");
            if scenario == "ignored_rule" {
                std::fs::write(checkout.join(".gitignore"), "d/.gitignore\n")
                    .expect("ignored rule source");
            }
            if scenario == "external_rule" {
                let status = std::process::Command::new("git")
                    .current_dir(&checkout)
                    .args(["config", "core.excludesfile"])
                    .arg(&rules)
                    .status()
                    .expect("configure excludes");
                assert!(status.success());
            }
            let file = checkout.join("d/a.log");
            std::fs::write(&file, "new file").expect("file");
            let mut cache = GitEventVisibilityCache::default();
            assert_eq!(
                cache.requires_refresh(&root, &git_dir, &file),
                GitEventRefresh::Ignored,
                "{scenario}"
            );
            match scenario {
                "ignored_rule" => {
                    std::fs::remove_file(&rules).expect("remove rules");
                    cache.invalidate(&rules);
                    assert_eq!(
                        cache.requires_refresh(&root, &git_dir, &rules),
                        GitEventRefresh::Required,
                        "ignored rule source"
                    );
                },
                "external_rule" => {
                    std::fs::write(&rules, "").expect("remove external rule");
                    assert_eq!(
                        cache.requires_refresh(&root, &git_dir, &file),
                        GitEventRefresh::Required,
                        "external rule changed"
                    );
                },
                _ => {
                    std::fs::remove_dir_all(checkout.join("d")).expect("remove directory");
                    cache.invalidate(&checkout.join("d"));
                    std::fs::create_dir(checkout.join("d")).expect("replace directory");
                    std::fs::write(&file, "new file").expect("replacement file");
                    assert_eq!(
                        cache.requires_refresh(&root, &git_dir, &file),
                        GitEventRefresh::Required,
                        "directory rules changed"
                    );
                },
            }
        }
    }
}
