use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;

use tui_pane::PERF_LOG_TARGET;
use tui_pane::expand_home_path;
use walkdir::WalkDir;

use super::BackgroundMsg;
use super::SourceMeasurements;
use super::emit_git_info;
use super::emit_service_signal;
use super::exclude::ExcludeDirs;
use super::tree;
use crate::channel::Sender;
use crate::ci::CiRun;
use crate::config::NonRustInclusion;
use crate::constants::CARGO_TOML;
use crate::constants::GIT_DIR;
use crate::constants::TARGET_DIR;
use crate::http::HttpClient;
use crate::http::RepoMetadataAvailability;
use crate::project;
use crate::project::AbsolutePath;
use crate::project::CratesIoQuery;
use crate::project::GitRepoPresence;
use crate::project::GithubRunCount;
use crate::project::ManifestTargets;
use crate::project::OwnerRepo;
use crate::project::ProjectFields;
use crate::project::ProjectPrData;
use crate::project::RootItem;
use crate::project::Submodule;

/// Shared network context passed to `fetch_project_details`.
#[derive(Clone)]
pub(crate) struct FetchContext {
    pub source_measurements: Arc<SourceMeasurements>,
    pub client:              HttpClient,
}

pub(crate) enum CratesIoDetailFetch<Name> {
    Skip,
    Fetch(Name),
}

pub(crate) struct ProjectDetailRequest<'a> {
    pub sender:          &'a Sender<BackgroundMsg>,
    pub fetch_context:   &'a FetchContext,
    pub abs_path:        &'a Path,
    pub crates_io_fetch: CratesIoDetailFetch<&'a str>,
    pub layout:          ProjectGitLayout,
}

/// The Git layout that a detail job reads from the disk before it starts.
pub(crate) struct ProjectGitLayout {
    repo_presence: GitRepoPresence,
    submodules:    Vec<Submodule>,
}

impl ProjectGitLayout {
    /// Read the repository presence and the declared submodules. Callers on
    /// the frame read the layout on a worker thread first.
    pub(crate) fn read(abs_path: &Path) -> Self {
        let repo_presence = GitRepoPresence::of(abs_path);
        let submodules = match repo_presence {
            GitRepoPresence::InRepo => project::get_submodules(abs_path),
            GitRepoPresence::OutsideRepo => Vec::new(),
        };
        Self {
            repo_presence,
            submodules,
        }
    }
}

/// Cached CI + metadata results keyed by `"owner/repo"`. Shared across
/// background tasks so worktrees on the same repo don't make duplicate
/// HTTP calls.
#[derive(Clone)]
pub(crate) struct CachedRepoData {
    pub(crate) runs:         Vec<CiRun>,
    pub(crate) meta:         RepoMetadataAvailability,
    pub(crate) github_total: GithubRunCount,
    pub(crate) pr_data:      ProjectPrData,
}

pub(crate) type RepoCache = Arc<Mutex<HashMap<OwnerRepo, CachedRepoData>>>;

#[expect(
    clippy::large_enum_variant,
    reason = "a cache hit must not allocate a box for the cached data"
)]
pub(crate) enum RepoCacheLookup {
    Hit(CachedRepoData),
    Miss,
    Poisoned,
}

pub(super) struct Phase1DiscoverStats {
    pub(super) visited_dirs:      usize,
    pub(super) manifests:         usize,
    pub(super) projects:          usize,
    pub(super) non_rust_projects: usize,
}

pub(super) struct Phase1DiscoverResult {
    pub(super) items:        Vec<RootItem>,
    pub(super) disk_entries: Vec<(String, AbsolutePath)>,
    pub(super) stats:        Phase1DiscoverStats,
}

#[expect(
    clippy::large_enum_variant,
    reason = "successful discovery must not allocate a box for the project"
)]
pub(crate) enum ProjectDiscoveryOutcome {
    Discovered(RootItem),
    Unavailable,
}

/// Build a normalized project item for a discovered root directory.
///
/// Unlike `RootItem::from(from_cargo_toml(...))`, this scans nested
/// manifests under the root and runs them through `build_tree()`, so a newly
/// discovered workspace arrives with its member groups already populated.
pub(crate) fn discover_project_item(root_dir: &Path) -> ProjectDiscoveryOutcome {
    let mut root_items = Vec::new();
    let mut iter = WalkDir::new(root_dir).into_iter();
    while let Some(Ok(entry)) = iter.next() {
        if entry.file_type().is_dir() {
            let name = entry.file_name();
            if name == TARGET_DIR || name == GIT_DIR {
                iter.skip_current_dir();
                continue;
            }
        }
        if entry.file_type().is_file()
            && entry.file_name() == CARGO_TOML
            && matches!(
                project::manifest_targets(entry.path()),
                ManifestTargets::Resolvable
            )
        {
            let Ok(parsed) = project::from_cargo_toml(entry.path()) else {
                return ProjectDiscoveryOutcome::Unavailable;
            };
            root_items.push(RootItem::from(parsed));
        }
    }

    if root_items.is_empty() {
        return ProjectDiscoveryOutcome::Unavailable;
    }

    tree::build_tree(&root_items, &[])
        .into_iter()
        .find(|item| item.path() == root_dir)
        .map_or(
            ProjectDiscoveryOutcome::Unavailable,
            ProjectDiscoveryOutcome::Discovered,
        )
}

/// Capture submodule caches before detail work enters the background queue.
pub(crate) fn project_detail_job(req: ProjectDetailRequest<'_>) -> impl FnOnce() + Send + use<> {
    let ProjectGitLayout {
        repo_presence,
        submodules,
    } = req.layout;
    let abs = AbsolutePath::from(req.abs_path);
    let submodule_paths: Vec<_> = submodules.iter().map(|sub| sub.path().clone()).collect();
    req.fetch_context
        .source_measurements
        .replace_submodules(&abs, &submodule_paths);
    let enrichment_jobs: Vec<_> = submodules
        .iter()
        .map(|sub| enrichment_job(sub, req.sender, req.fetch_context))
        .collect();
    let sender = req.sender.clone();
    let fetch_context = req.fetch_context.clone();
    let crates_io_fetch = match req.crates_io_fetch {
        CratesIoDetailFetch::Skip => CratesIoDetailFetch::Skip,
        CratesIoDetailFetch::Fetch(name) => CratesIoDetailFetch::Fetch(name.to_string()),
    };
    move || {
        let request = ProjectDetailRequest {
            sender:          &sender,
            fetch_context:   &fetch_context,
            abs_path:        abs.as_path(),
            crates_io_fetch: match &crates_io_fetch {
                CratesIoDetailFetch::Skip => CratesIoDetailFetch::Skip,
                CratesIoDetailFetch::Fetch(name) => CratesIoDetailFetch::Fetch(name.as_str()),
            },
            layout:          ProjectGitLayout {
                repo_presence,
                submodules,
            },
        };
        fetch_project_details(request, enrichment_jobs);
    }
}

/// Capture source caches before `project_detail_job` enters the background queue.
/// Initial bulk scans batch language and source work across the project tree.
/// `emit_git_info` sends checkout and repository messages for each submodule.
/// The TUI uses `OwnerRepo` to deduplicate queued and running requests for a shared repository.
fn enrichment_job(
    entry: &dyn ProjectFields,
    sender: &Sender<BackgroundMsg>,
    ctx: &FetchContext,
) -> impl FnOnce() + Send + use<> {
    let path: AbsolutePath = entry.path().clone();
    let language_job =
        super::language_enrichment_job(path.clone(), sender.clone(), &ctx.source_measurements);
    let fetch = match entry.crates_io_name() {
        CratesIoQuery::NotApplicable => CratesIoDetailFetch::Skip,
        CratesIoQuery::NamedCrate(name) => CratesIoDetailFetch::Fetch(name.to_string()),
    };
    let sender = sender.clone();
    let ctx = ctx.clone();
    move || {
        emit_git_info(&sender, &path);
        emit_disk(&path, &sender);
        language_job();
        spawn_test_count_scan(path.clone(), sender.clone());
        if let CratesIoDetailFetch::Fetch(name) = fetch {
            emit_crates_io(&name, &path, &sender, &ctx);
        }
    }
}

fn emit_disk(path: &AbsolutePath, sender: &Sender<BackgroundMsg>) {
    let bytes = super::dir_size(path.as_path());
    let _ = sender.send(BackgroundMsg::DiskUsage {
        path: path.clone(),
        bytes,
    });
}

fn spawn_test_count_scan(path: AbsolutePath, sender: Sender<BackgroundMsg>) {
    rayon::spawn(move || {
        let counts = super::collect_test_counts_single(path.as_path());
        let _ = sender.send(BackgroundMsg::TestCountsBatch {
            entries: vec![(path, counts)],
        });
    });
}

fn emit_crates_io(
    name: &str,
    path: &AbsolutePath,
    sender: &Sender<BackgroundMsg>,
    ctx: &FetchContext,
) {
    let _ = sender.send(BackgroundMsg::CratesIoFetchQueued {
        name: name.to_string(),
    });
    let (info, signal) = ctx.client.fetch_crates_io_info(name);
    if let Some(signal) = signal {
        emit_service_signal(sender, signal);
    }
    if let Some(info) = info {
        let _ = sender.send(BackgroundMsg::CratesIoVersion {
            path:    path.clone(),
            release: info,
        });
    }
    let _ = sender.send(BackgroundMsg::CratesIoFetchComplete {
        name: name.to_string(),
    });
}

fn fetch_project_details(req: ProjectDetailRequest<'_>, enrichment_jobs: Vec<impl FnOnce()>) {
    let sender = req.sender;
    let fetch_context = req.fetch_context;
    let abs: AbsolutePath = req.abs_path.to_path_buf().into();
    let ProjectGitLayout {
        repo_presence,
        submodules,
    } = req.layout;
    let client = &fetch_context.client;
    // `emit_git_info` sends local Git metadata, including Git status, but skips
    // `first_commit`, which `schedule_git_first_commit_refreshes` handles separately
    // in batches by repository root.
    match repo_presence {
        GitRepoPresence::InRepo => emit_git_info(sender, &abs),
        GitRepoPresence::OutsideRepo => {
            let _ = sender.send(BackgroundMsg::NoRepository { path: abs.clone() });
        },
    }

    // Register all submodule fetches before the first network request can complete.
    for sub in &submodules {
        if let CratesIoQuery::NamedCrate(name) = sub.crates_io_name() {
            let _ = sender.send(BackgroundMsg::CratesIoFetchQueued {
                name: name.to_string(),
            });
        }
    }

    // `client.fetch_crates_io_info` returns version/download details over the
    // network for `CratesIoVersion`; `emit_service_signal` forwards service observations.
    if let CratesIoDetailFetch::Fetch(name) = req.crates_io_fetch {
        let _ = sender.send(BackgroundMsg::CratesIoFetchQueued {
            name: name.to_string(),
        });
        let (info, signal) = client.fetch_crates_io_info(name);
        if let Some(signal) = signal {
            emit_service_signal(sender, signal);
        }
        if let Some(info) = info {
            let _ = sender.send(BackgroundMsg::CratesIoVersion {
                path:    abs.clone(),
                release: info,
            });
        }
        let _ = sender.send(BackgroundMsg::CratesIoFetchComplete {
            name: name.to_string(),
        });
    }

    // Send `BackgroundMsg::Submodules` first so `at_path_mut` can resolve each
    // submodule before its per-entry enrichment messages arrive. Each submodule's
    // enrichment job emits its own disk-usage message: that path is not
    // covered by the initial batch scan, so `BackgroundMsg::DiskUsage` is its only writer.
    if !submodules.is_empty() {
        let _ = sender.send(BackgroundMsg::Submodules {
            path: abs.clone(),
            submodules,
        });
        for job in enrichment_jobs {
            job();
        }
    }

    let _ = sender.send(BackgroundMsg::ProjectDetailsDeclared { path: abs });

    // Disk usage for the top-level project itself is computed by
    // `spawn_initial_disk_usage` and sent in `BackgroundMsg::DiskUsageBatch`,
    // which folds workspace members under their root and walks each tree once.
    // Deliberately omit a singular `BackgroundMsg::DiskUsage` here: it would
    // re-walk the same tree (an expensive duplicate, especially with large
    // `target/` directories) and feed a second path into the `KeyedPhase::seen`
    // set in `Startup::disk`, where mismatched keys could silently fail to
    // mark the toast item.
}

pub(crate) fn new_repo_cache() -> RepoCache { Arc::new(Mutex::new(HashMap::new())) }

pub(crate) fn load_cached_repo_data(
    repo_cache: &RepoCache,
    owner_repo: &OwnerRepo,
) -> RepoCacheLookup {
    let Ok(cache) = repo_cache.lock() else {
        return RepoCacheLookup::Poisoned;
    };
    cache
        .get(owner_repo)
        .cloned()
        .map_or(RepoCacheLookup::Miss, RepoCacheLookup::Hit)
}

pub(crate) fn store_polled_pull_request_data(
    repo_cache: &RepoCache,
    repo: &OwnerRepo,
    data: &ProjectPrData,
) {
    let RepoCacheLookup::Hit(mut cached_repo_data) = load_cached_repo_data(repo_cache, repo) else {
        return;
    };
    cached_repo_data.pr_data = data.clone();
    store_cached_repo_data(repo_cache, repo, cached_repo_data);
}

pub(crate) fn store_cached_repo_data(
    repo_cache: &RepoCache,
    owner_repo: &OwnerRepo,
    data: CachedRepoData,
) {
    if let Ok(mut cache) = repo_cache.lock() {
        cache.insert(owner_repo.clone(), data);
    }
}

pub(crate) fn invalidate_cached_repo_data(repo_cache: &RepoCache, owner_repo: &OwnerRepo) {
    if let Ok(mut cache) = repo_cache.lock() {
        cache.remove(owner_repo);
    }
}

/// Resolve include-dir entries to absolute paths. `~` and `~/…` entries
/// expand via the user's home directory; already-absolute entries are
/// used as-is; relative entries are joined to the home directory.
/// An empty list returns an empty vec (no fallback).
pub(crate) fn resolve_include_dirs(include_dirs: &[String]) -> Vec<AbsolutePath> {
    include_dirs
        .iter()
        .map(|dir| {
            let expanded = expand_home_path(dir);
            let resolved = if expanded.is_absolute() {
                expanded
            } else {
                dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(&expanded)
            };
            AbsolutePath::from(resolved.canonicalize().unwrap_or(resolved))
        })
        .collect()
}

fn discover_non_rust_project(
    entry_path: &Path,
    root_items: &mut Vec<RootItem>,
    disk_entries: &mut Vec<(String, AbsolutePath)>,
    phase1_discover_stats: &mut Phase1DiscoverStats,
) {
    let project = project::from_git_dir(entry_path);
    let abs_path = project.path().clone();
    phase1_discover_stats.projects += 1;
    phase1_discover_stats.non_rust_projects += 1;

    root_items.push(RootItem::NonRust(project));
    let disk_path = abs_path.to_string_lossy().into_owned();
    disk_entries.push((disk_path, abs_path));
}

/// Walk `scan_dirs`, discover projects, and stream per-project work immediately. Discovery and
/// local metadata collection stay on the dedicated scan thread, while disk and network work are
/// dispatched onto bounded background queues.
pub(super) fn phase1_discover(
    scan_dirs: &[AbsolutePath],
    non_rust: NonRustInclusion,
    exclude_dirs: &ExcludeDirs,
) -> Phase1DiscoverResult {
    let mut root_items = Vec::new();
    let mut disk_entries = Vec::new();
    let mut stats = Phase1DiscoverStats {
        visited_dirs:      0,
        manifests:         0,
        projects:          0,
        non_rust_projects: 0,
    };
    for scan_absolute_path in scan_dirs {
        if !scan_absolute_path.is_dir() {
            continue;
        }
        let mut iter = WalkDir::new(scan_absolute_path).into_iter();
        while let Some(Ok(entry)) = iter.next() {
            if entry.file_type().is_dir() {
                stats.visited_dirs += 1;
                let name = entry.file_name();
                if name == TARGET_DIR || name == GIT_DIR || exclude_dirs.excludes(name) {
                    iter.skip_current_dir();
                    continue;
                }

                if non_rust == NonRustInclusion::Include
                    && entry.path().join(GIT_DIR).is_dir()
                    && !entry.path().join(CARGO_TOML).exists()
                {
                    iter.skip_current_dir();
                    discover_non_rust_project(
                        entry.path(),
                        &mut root_items,
                        &mut disk_entries,
                        &mut stats,
                    );
                    continue;
                }
            }
            if entry.file_type().is_file()
                && entry.file_name() == CARGO_TOML
                && matches!(
                    project::manifest_targets(entry.path()),
                    ManifestTargets::Resolvable
                )
            {
                stats.manifests += 1;
                let manifest_started = std::time::Instant::now();
                let Ok(cargo_parse_result) = project::from_cargo_toml(entry.path()) else {
                    continue;
                };
                tracing::trace!(
                    target: PERF_LOG_TARGET,
                    elapsed_ms = tui_pane::perf_log_ms(manifest_started.elapsed().as_millis()),
                    manifest = %entry.path().display(),
                    "phase1_manifest_parse"
                );
                stats.projects += 1;
                let item = RootItem::from(cargo_parse_result);
                let abs_path = item.path().clone();
                let repo_presence_started = std::time::Instant::now();
                let repo_presence = GitRepoPresence::of(&abs_path);
                tracing::trace!(
                    target: PERF_LOG_TARGET,
                    elapsed_ms = tui_pane::perf_log_ms(repo_presence_started.elapsed().as_millis()),
                    path = %abs_path,
                    in_repo = matches!(repo_presence, GitRepoPresence::InRepo),
                    "phase1_repo_presence"
                );

                root_items.push(item);
                disk_entries.push((abs_path.to_string_lossy().into_owned(), abs_path));
            }
        }
    }
    Phase1DiscoverResult {
        items: root_items,
        disk_entries,
        stats,
    }
}

#[cfg(test)]
mod tests {
    use super::ProjectGitLayout;
    use crate::constants::GIT_DIR;
    use crate::project::GitRepoPresence;

    #[test]
    fn git_layout_reads_the_repo_and_its_submodules() -> std::io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let outside = ProjectGitLayout::read(scratch.path());
        assert_eq!(outside.repo_presence, GitRepoPresence::OutsideRepo);
        assert!(outside.submodules.is_empty());

        std::fs::create_dir(scratch.path().join(GIT_DIR))?;
        std::fs::write(
            scratch.path().join(".gitmodules"),
            "[submodule \"child\"]\n\tpath = child\n\turl = https://example.com/child\n",
        )?;
        let inside = ProjectGitLayout::read(scratch.path());
        assert_eq!(inside.repo_presence, GitRepoPresence::InRepo);
        let paths: Vec<_> = inside
            .submodules
            .iter()
            .map(|submodule| submodule.path.as_path().to_path_buf())
            .collect();
        assert_eq!(paths, vec![scratch.path().join("child")]);
        Ok(())
    }
}
