use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use sysinfo::Disks;
use tui_pane::HardLinks;
use tui_pane::PERF_LOG_TARGET;
use walkdir::WalkDir;

use super::BackgroundMsg;
use super::background_workers;
use super::cargo_metadata::StreamingScanContext;
use super::disk_measurements::DiskModificationTime;
use crate::config::ScanConfig;
use crate::constants::CARGO_LOCK;
use crate::constants::CARGO_TOML;
use crate::constants::GIT_DIR;
use crate::constants::TARGET_DIR;
use crate::project::AbsolutePath;
use crate::project::RootItem;

/// Storage capacity shared by every visible project root.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProjectStorage {
    /// The volume query has not completed or could not map a project to a volume.
    #[default]
    Unknown,
    /// All visible projects reside on one mounted volume.
    Available(u64),
    /// Visible projects span more than one mounted volume.
    MultipleVolumes,
}

/// How much free space is left on the volume behind
/// [`ProjectStorage::Available`], banded so the project pane's Available row
/// can color it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StorageHeadroom {
    /// Above the configured ample free-space threshold.
    Ample,
    /// From the configured low threshold through the ample threshold.
    Low,
    /// Below the configured low free-space threshold.
    Critical,
}

impl StorageHeadroom {
    /// `available_bytes` is the writable capacity carried by
    /// [`ProjectStorage::Available`].
    pub(crate) const fn classify(available_bytes: u64, scan_config: &ScanConfig) -> Self {
        if available_bytes > scan_config.storage_ample_free.bytes() {
            Self::Ample
        } else if available_bytes >= scan_config.storage_low_free.bytes() {
            Self::Low
        } else {
            Self::Critical
        }
    }
}

/// Query the writable capacity shared by `paths` without walking their trees.
pub(crate) fn project_storage(paths: &[AbsolutePath]) -> ProjectStorage {
    let disks = Disks::new_with_refreshed_list();
    let mut volumes = HashMap::new();

    for path in paths {
        let Some(disk) = disks
            .list()
            .iter()
            .filter(|disk| path.starts_with(disk.mount_point()))
            .max_by_key(|disk| disk.mount_point().components().count())
        else {
            return ProjectStorage::Unknown;
        };
        volumes.insert(disk.mount_point().to_path_buf(), disk.available_space());
    }

    project_storage_for_volumes(&volumes)
}

fn project_storage_for_volumes(volumes: &HashMap<PathBuf, u64>) -> ProjectStorage {
    match volumes.len() {
        0 => ProjectStorage::Unknown,
        1 => volumes
            .values()
            .next()
            .copied()
            .map_or(ProjectStorage::Unknown, ProjectStorage::Available),
        _ => ProjectStorage::MultipleVolumes,
    }
}

pub(super) fn spawn_initial_disk_usage(
    scan_context: &StreamingScanContext,
    disk_entries: &[(String, AbsolutePath)],
) {
    for tree in group_disk_usage_trees(disk_entries) {
        spawn_disk_usage_tree(scan_context, tree);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DiskUsageTree {
    pub(crate) root_abs_path: AbsolutePath,
    pub(crate) entries:       Vec<AbsolutePath>,
}

pub(super) fn group_disk_usage_trees(
    disk_entries: &[(String, AbsolutePath)],
) -> Vec<DiskUsageTree> {
    let mut sorted: Vec<AbsolutePath> = disk_entries.iter().map(|(_, p)| p.clone()).collect();
    sorted.sort_by(|left, right| {
        left.components()
            .count()
            .cmp(&right.components().count())
            .then_with(|| left.cmp(right))
    });

    let mut trees: Vec<DiskUsageTree> = Vec::new();
    for abs_path in sorted {
        if let Some(tree) = trees
            .iter_mut()
            .find(|tree| abs_path.starts_with(&tree.root_abs_path))
        {
            tree.entries.push(abs_path);
        } else {
            let root = abs_path.clone();
            trees.push(DiskUsageTree {
                root_abs_path: root,
                entries:       vec![abs_path],
            });
        }
    }
    trees
}

fn spawn_disk_usage_tree(scan_context: &StreamingScanContext, tree: DiskUsageTree) {
    let tracker = scan_context
        .metadata_store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .disk_usage
        .for_tree(tree.clone());
    tracker.request_rescan();
    let handle = scan_context.client.handle.clone();
    let sender = scan_context.sender.clone();
    let disk_limit = Arc::clone(&scan_context.disk_limit);

    handle.spawn(async move {
        let queue_started = std::time::Instant::now();
        let Ok(_permit) = disk_limit.acquire_owned().await else {
            return;
        };
        let queue_elapsed = queue_started.elapsed();
        tracing::trace!(
            target: PERF_LOG_TARGET,
            elapsed_ms = tui_pane::perf_log_ms(queue_elapsed.as_millis()),
            abs_path = %tree.root_abs_path.display(),
            rows = tree.entries.len(),
            "tokio_disk_queue_wait"
        );
        let run_started = std::time::Instant::now();
        let Ok(results) = tokio::task::spawn_blocking(move || {
            background_workers::measure_files(|| tracker.refresh().entries)
        })
        .await
        else {
            return;
        };
        tracing::trace!(
            target: PERF_LOG_TARGET,
            elapsed_ms = tui_pane::perf_log_ms(run_started.elapsed().as_millis()),
            abs_path = %tree.root_abs_path.display(),
            rows = tree.entries.len(),
            "tokio_disk_usage"
        );
        let _ = sender.send(BackgroundMsg::DiskUsageBatch {
            root_path: tree.root_abs_path,
            entries:   results,
        });
    });
}

/// Per-project disk size breakdown emitted by the tree walker.
///
/// `total = in_project_target + in_project_non_target` by construction —
/// preserves the `disk_usage_bytes` formula for every owner (target is
/// in-tree) and naturally shrinks for a sharer (its `in_project_target
/// == 0` because the real target lives elsewhere under the workspace's
/// redirected `target_directory`).
///
/// "Is this file inside a `target/` subtree?" uses the literal
/// basename heuristic (any ancestor path component named `target`).
/// A workspace that redirects via `CARGO_TARGET_DIR` /
/// `.cargo/config.toml` ends up with `in_project_target = 0` for its
/// members — the sharer semantics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DirSizes {
    pub total:                 u64,
    pub in_project_target:     u64,
    pub in_project_non_target: u64,
    /// Newest mtime among lint-relevant source files (`*.rs`, `Cargo.toml`,
    /// `Cargo.lock`) outside `target/` and `.git/`. Collected from the same
    /// `Metadata` the size walk already reads, so it costs no extra syscalls.
    /// The startup staleness check (`App::kick_off_startup_lints`) compares it
    /// against the last lint's start time. `None` when the tree holds no such
    /// file.
    pub max_source_mtime:      Option<SystemTime>,
}

impl DirSizes {
    pub(super) fn add_file(
        &mut self,
        bytes: u64,
        file_path: &Path,
        modified: DiskModificationTime,
    ) {
        self.total += bytes;
        if file_lives_under_target(file_path) {
            self.in_project_target += bytes;
        } else {
            self.in_project_non_target += bytes;
        }
        if let DiskModificationTime::Available(modified) = modified
            && is_lint_source(file_path)
            && !file_in_excluded_dir(file_path)
        {
            self.max_source_mtime = Some(
                self.max_source_mtime
                    .map_or(modified, |current| current.max(modified)),
            );
        }
    }
}

fn file_lives_under_target(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == TARGET_DIR)
}

/// Skip `target/` and `.git/` when collecting the newest source mtime — build
/// artifacts and git internals churn on every build/commit and would falsely
/// mark a project stale. Matches the watcher's lint-trigger exclusions.
fn file_in_excluded_dir(path: &Path) -> bool {
    path.components().any(|c| {
        let part = c.as_os_str();
        part == TARGET_DIR || part == GIT_DIR
    })
}

/// The file set whose mtime feeds the startup staleness check — the same set
/// the watcher re-lints on: Rust sources plus the manifest and lockfile.
fn is_lint_source(path: &Path) -> bool {
    match path.file_name().and_then(|name| name.to_str()) {
        Some(CARGO_TOML | CARGO_LOCK) => true,
        _ => path.extension().is_some_and(|ext| ext == "rs"),
    }
}

pub(crate) fn dir_sizes_for_tree(tree: &DiskUsageTree) -> Vec<(AbsolutePath, DirSizes)> {
    background_workers::measure_files(|| measure_dir_sizes_for_tree(tree))
}

/// `DiskSizeAggregation` combines measurements from the full disk walk.
pub(super) struct DiskSizeAggregation<'tree> {
    tree:   &'tree DiskUsageTree,
    totals: HashMap<AbsolutePath, DirSizes>,
}

impl<'tree> DiskSizeAggregation<'tree> {
    pub(super) fn new(tree: &'tree DiskUsageTree) -> Self {
        Self {
            tree,
            totals: tree
                .entries
                .iter()
                .map(|path| (path.clone(), DirSizes::default()))
                .collect(),
        }
    }

    pub(super) fn add_file(&mut self, bytes: u64, path: &Path, modified: DiskModificationTime) {
        let mut current = path.parent();
        while let Some(directory) = current {
            if let Some(sizes) = self.totals.get_mut(directory) {
                sizes.add_file(bytes, path, modified);
            }
            if directory == self.tree.root_abs_path.as_path() {
                break;
            }
            current = directory.parent();
        }
    }

    pub(super) fn finish(self) -> Vec<(AbsolutePath, DirSizes)> {
        self.tree
            .entries
            .iter()
            .map(|path| {
                (
                    path.clone(),
                    self.totals.get(path).copied().unwrap_or_default(),
                )
            })
            .collect()
    }
}

fn measure_dir_sizes_for_tree(tree: &DiskUsageTree) -> Vec<(AbsolutePath, DirSizes)> {
    let mut totals = DiskSizeAggregation::new(tree);
    let mut hard_links = HardLinks::default();
    for entry in WalkDir::new(&tree.root_abs_path).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        totals.add_file(
            hard_links.unseen_bytes(&metadata),
            entry.path(),
            DiskModificationTime::from(&metadata),
        );
    }
    totals.finish()
}

pub(crate) fn disk_usage_batch_for_item(item: &RootItem) -> Vec<(AbsolutePath, DirSizes)> {
    let entries = item
        .collect_project_info()
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let tree = DiskUsageTree {
        root_abs_path: item.path().clone(),
        entries,
    };
    dir_sizes_for_tree(&tree)
}

/// Reuse the disk workers for standalone and external target walks too.
pub(crate) fn dir_size(path: &Path) -> u64 {
    background_workers::measure_files(|| tui_pane::dir_size(path))
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use super::*;

    #[test]
    fn project_storage_uses_one_volume_capacity() {
        let volumes = HashMap::from([(PathBuf::from("/"), 123_u64)]);

        assert_eq!(
            project_storage_for_volumes(&volumes),
            ProjectStorage::Available(123)
        );
    }

    #[test]
    fn storage_headroom_bands_available_bytes() {
        let scan_config = crate::config::ScanConfig::default();
        assert_eq!(
            StorageHeadroom::classify(scan_config.storage_ample_free.bytes() + 1, &scan_config),
            StorageHeadroom::Ample
        );
        assert_eq!(
            StorageHeadroom::classify(scan_config.storage_ample_free.bytes(), &scan_config),
            StorageHeadroom::Low,
            "the ample threshold itself is still only low headroom"
        );
        assert_eq!(
            StorageHeadroom::classify(scan_config.storage_low_free.bytes(), &scan_config),
            StorageHeadroom::Low
        );
        assert_eq!(
            StorageHeadroom::classify(scan_config.storage_low_free.bytes() - 1, &scan_config),
            StorageHeadroom::Critical
        );
    }

    #[test]
    fn storage_headroom_uses_custom_config_thresholds() {
        let defaults = crate::config::ScanConfig::default();
        let ample = defaults.storage_ample_free.bytes() * 2;
        let low = defaults.storage_low_free.bytes() / 2;
        let table = toml::from_str(&format!(
            "[scan]\nstorage_ample_free = \"{ample} B\"\nstorage_low_free = \"{low} B\""
        ))
        .expect("custom storage config");
        let config = crate::config::CargoPortConfig::from_table(&table).expect("valid thresholds");
        assert_eq!(
            StorageHeadroom::classify(defaults.storage_ample_free.bytes() + 1, &config.scan),
            StorageHeadroom::Low
        );
        assert_eq!(
            StorageHeadroom::classify(defaults.storage_low_free.bytes() - 1, &config.scan),
            StorageHeadroom::Low
        );
    }

    #[test]
    fn project_storage_marks_multiple_volumes_without_summing_them() {
        let volumes = HashMap::from([
            (PathBuf::from("/"), 123_u64),
            (PathBuf::from("/Volumes/external"), 456_u64),
        ]);

        assert_eq!(
            project_storage_for_volumes(&volumes),
            ProjectStorage::MultipleVolumes
        );
    }

    #[test]
    fn group_disk_usage_trees_merges_nested_projects_under_one_root() {
        let trees = group_disk_usage_trees(&[
            ("~/rust/bevy".to_string(), "/home/user/rust/bevy".into()),
            (
                "~/rust/bevy/crates/bevy_ecs".to_string(),
                "/home/user/rust/bevy/crates/bevy_ecs".into(),
            ),
            (
                "~/rust/bevy/tools/ci".to_string(),
                "/home/user/rust/bevy/tools/ci".into(),
            ),
            ("~/rust/hana".to_string(), "/home/user/rust/hana".into()),
        ]);

        assert_eq!(trees.len(), 2);
        assert_eq!(
            trees[0].root_abs_path,
            *crate::project::normalize_test_path(Path::new("/home/user/rust/bevy"))
        );
        assert_eq!(trees[0].entries.len(), 3);
        assert_eq!(
            trees[1].root_abs_path,
            *crate::project::normalize_test_path(Path::new("/home/user/rust/hana"))
        );
        assert_eq!(trees[1].entries.len(), 1);
    }

    #[test]
    fn dir_sizes_for_tree_accumulates_root_and_child_sizes_from_one_walk() {
        let tmp = tempfile::tempdir().expect("create nested disk-usage test tempdir");
        let root: AbsolutePath = tmp.path().join("bevy").into();
        let child: AbsolutePath = root.join("crates").join("bevy_ecs").into();
        std::fs::create_dir_all(&*child).expect("create nested project directory");
        std::fs::write(root.join("root.txt"), vec![0_u8; 5])
            .expect("write root disk-usage fixture file");
        std::fs::write(child.join("child.txt"), vec![0_u8; 7])
            .expect("write child disk-usage fixture file");

        let sizes = dir_sizes_for_tree(&DiskUsageTree {
            root_abs_path: root.clone(),
            entries:       vec![root.clone(), child.clone()],
        });
        let sizes: HashMap<AbsolutePath, DirSizes> = sizes.into_iter().collect();

        assert_eq!(sizes.get(root.as_path()).map(|s| s.total), Some(12));
        assert_eq!(sizes.get(child.as_path()).map(|s| s.total), Some(7));
    }

    #[test]
    fn dir_sizes_for_tree_splits_target_and_non_target_bytes_in_one_pass() {
        // Confirm the single-pass walker partitions bytes between
        // `in_project_target` and `in_project_non_target` based on
        // whether any ancestor path component is named `target`. A file
        // at `<root>/target/debug/foo` is counted as in-target; one at
        // `<root>/src/main.rs` is not.
        let tmp = tempfile::tempdir().expect("create target-split test tempdir");
        let root: AbsolutePath = tmp.path().join("proj").into();
        let src = root.join("src");
        let target_debug = root.join("target").join("debug");
        std::fs::create_dir_all(&src).expect("create source directory");
        std::fs::create_dir_all(&target_debug).expect("create target debug directory");
        std::fs::write(src.join("main.rs"), vec![0_u8; 3]).expect("write source fixture file");
        std::fs::write(target_debug.join("proj"), vec![0_u8; 17])
            .expect("write target fixture file");

        let sizes = dir_sizes_for_tree(&DiskUsageTree {
            root_abs_path: root.clone(),
            entries:       vec![root],
        });
        let (_, entry) = &sizes[0];
        assert_eq!(entry.total, 20, "total bytes = 3 (src) + 17 (target)");
        assert_eq!(entry.in_project_target, 17, "target bytes isolated");
        assert_eq!(
            entry.in_project_non_target, 3,
            "non-target bytes exclude the target/ subtree"
        );
        assert_eq!(
            entry.in_project_target + entry.in_project_non_target,
            entry.total,
            "breakdown always sums to total"
        );
    }

    #[cfg(unix)]
    #[test]
    fn size_walks_count_a_hard_linked_file_once() {
        // `built` under `deps` is hard-linked into `profile`, matching Cargo's
        // layout so both paths refer to one 11-byte file.
        let tmp = tempfile::tempdir().expect("create hard-link test tempdir");
        let root: AbsolutePath = tmp.path().join("proj").into();
        let profile = root.join("target").join("debug");
        let deps = profile.join("deps");
        std::fs::create_dir_all(&deps).expect("create deps directory");
        let built = deps.join("proj-0123456789abcdef");
        std::fs::write(&built, vec![0_u8; 11]).expect("write built binary fixture");
        std::fs::hard_link(&built, profile.join("proj"))
            .expect("hard-link the binary into the profile directory");
        std::fs::write(root.join("Cargo.toml"), vec![0_u8; 5])
            .expect("write manifest fixture file");

        let sizes = dir_sizes_for_tree(&DiskUsageTree {
            root_abs_path: root.clone(),
            entries:       vec![root.clone()],
        });
        let (_, entry) = &sizes[0];
        assert_eq!(entry.total, 16, "5 (manifest) + 11 (binary, once)");
        assert_eq!(entry.in_project_target, 11, "both links name one file");
        assert_eq!(dir_size(&root), 16, "dir_size counts the binary once too");
    }

    #[test]
    fn dir_sizes_for_tree_captures_newest_source_mtime_excluding_build_artifacts() {
        let tmp = tempfile::tempdir().expect("create source-mtime test tempdir");
        let root: AbsolutePath = tmp.path().join("proj").into();
        let src = root.join("src");
        let target_debug = root.join("target").join("debug");
        std::fs::create_dir_all(&src).expect("create source directory");
        std::fs::create_dir_all(&target_debug).expect("create target debug directory");

        let base = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let older = base;
        let newer = base + std::time::Duration::from_secs(45);
        let newest = base + std::time::Duration::from_secs(90);

        let touch = |path: &Path, mtime: SystemTime| {
            std::fs::write(path, b"x").expect("write mtime fixture file");
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("open mtime fixture file");
            file.set_modified(mtime)
                .expect("set mtime fixture timestamp");
        };

        touch(&root.join("Cargo.toml"), older);
        touch(&src.join("lib.rs"), newer);
        // `dir_sizes_for_tree` must exclude `target_debug/proj` and README.md
        // from `DirSizes::max_source_mtime` despite their `newest` timestamp:
        // one is a build artifact and the other is not lint source.
        touch(&target_debug.join("proj"), newest);
        touch(&root.join("README.md"), newest);

        let sizes = dir_sizes_for_tree(&DiskUsageTree {
            root_abs_path: root.clone(),
            entries:       vec![root],
        });
        let (_, dir) = &sizes[0];
        assert_eq!(
            dir.max_source_mtime,
            Some(newer),
            "newest source mtime ignores target/ and non-source files"
        );
    }
}
